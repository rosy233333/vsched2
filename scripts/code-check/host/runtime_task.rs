//! RF-10：稳定通知、池化 K 和本域清理的原回归集，不冒充真实用户 sret/SMP。
use super::{init, MockTask};

#[test]
fn rf07_cleanup_claim_is_once_and_stale_runtime_never_uses_pointer() {
    let ticket = unsafe { crate::TaskCleanup::new(TaskId { pid: 2, tid: 3 }, 7, 1 as *const ()) };
    assert_eq!(ticket.run(2, 8, |_, _| panic!("old runtime")), -2);
    assert_eq!(
        ticket.run(2, 7, |_, _| {
            assert_eq!(ticket.run(2, 7, |_, _| panic!("recursive cleanup")), -8);
            -8
        }),
        -8
    );
    assert!(!ticket.is_finished());
    assert_eq!(
        ticket.run(2, 7, |_, target| {
            assert_eq!(target.tid, 3);
            0
        }),
        0
    );
    assert!(ticket.is_finished());
    assert_eq!(ticket.run(2, 7, |_, _| panic!("released pointer")), 0);
}

#[test]
fn rf07_cleanup_removes_ready_or_blocked_coroutine_but_rejects_active_frame() {
    use crate::block_and_wake::{
        block_queue::BlockQueues,
        shared_queue::{SharedBlockQueues, SharedWaiter},
    };
    init();
    let ready = Scheduler::new(2);
    let blocked = BlockQueues::new();
    let shared = SharedBlockQueues::new();
    let task = MockTask::new(ContextType::Coroutine).task();
    task.set_pid(2);
    TaskStateGuard::new(task).set_state(TaskState::Ready);
    ready.push_task(task).unwrap();
    assert_eq!(
        crate::shadow::cleanup::remove_task(task, &ready, &blocked, &shared),
        0
    );
    assert!(ready.pop_task().0.is_none());
    assert_eq!(TaskStateGuard::new(task).state(), TaskState::Exited);
    let waiting = MockTask::new(ContextType::Coroutine).task();
    waiting.set_pid(2);
    let id = blocked.alloc().unwrap();
    assert!(blocked.block_or_resume(id, waiting, &TaskStateGuard::new(waiting)));
    assert_eq!(blocked.get(id).unwrap().len(), 1);
    assert_eq!(
        crate::shadow::cleanup::remove_task(waiting, &ready, &blocked, &shared),
        0
    );
    assert_eq!(blocked.get(id).unwrap().len(), 0);
    let service = MockTask::new(ContextType::Coroutine).task();
    service.set_pid(2);
    let id = shared.alloc().unwrap();
    assert!(shared
        .park(
            id,
            SharedWaiter::new(2, service.to_ptr().cast_mut(), 2).unwrap()
        )
        .unwrap());
    TaskStateGuard::new(service).set_state(TaskState::Blocked);
    assert_eq!(
        crate::shadow::cleanup::remove_task(service, &ready, &blocked, &shared),
        0
    );
    assert_eq!(shared.message_count(id), Ok(0));
    for kind in [ContextType::Thread, ContextType::Coroutine] {
        let running = MockTask::new(kind).task();
        assert_eq!(
            crate::shadow::cleanup::remove_task(running, &ready, &blocked, &shared),
            -3
        );
    }
}
use crate::{
    main_loop::drain_receive_registered,
    notification::NotificationRegistry,
    schedule::{
        receive_queue::{ReceiveEntry, ReceiveQueue},
        scheduler::Scheduler,
    },
    shadow::pool::ShadowPool,
    task_state::TaskStateGuard,
    ContextType, ShadowDisposition, ShadowRecord, Task, TaskId, TaskState, UserContinuation,
};
use std::{
    boxed::Box,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Barrier,
    },
    thread,
};

fn allocate(tid: usize) -> *mut ShadowRecord {
    let task = MockTask::new(ContextType::Trap).task();
    Box::into_raw(Box::new(ShadowRecord::new(
        task.to_ptr().cast_mut(),
        TaskId { pid: 0, tid },
    )))
}
fn saved(tid: usize, depth: usize) -> UserContinuation {
    UserContinuation {
        pid: 2,
        epoch: 7,
        target: TaskId { pid: 2, tid },
        user: tid,
        stack: tid + 0x1000,
        raw_pc: 0x4000 + tid,
        priority: 3,
        region_depth: depth,
        entry_window: 0,
    }
}

#[test]
fn rf03_closed_notification_does_not_dereference_reused_target() {
    init();
    let registry = NotificationRegistry::new();
    assert!(registry.bind(7));
    let ready = Scheduler::new(2);
    let queue = ReceiveQueue::new();
    // 已关闭登记故意指向不可解引用地址；消费旧 token 不得构造 Task 引用。
    let old = registry.register(2, 1 as *const ()).unwrap();
    assert!(registry.close(old).unwrap());
    let user = MockTask::new(ContextType::Coroutine);
    user.kernel.store(false, Ordering::Relaxed);
    let task = user.task();
    task.set_pid(2);
    TaskStateGuard::new(task).set_state(TaskState::Blocked);
    let new = registry.register(2, task.to_ptr()).unwrap();
    assert_ne!(old.serial, new.serial);
    queue
        .try_push(ReceiveEntry::registered(old, 99), 0)
        .unwrap();
    queue
        .try_push(ReceiveEntry::registered(new, 42), 0)
        .unwrap();
    assert_eq!(drain_receive_registered(&queue, &ready, 2, &registry), 2);
    assert_eq!(user.data.load(Ordering::Acquire), 42);
    assert!(core::ptr::eq(ready.pop_task().0.unwrap(), task));
    assert!(ready.pop_task().0.is_none());
    assert!(registry.close(new).unwrap() && registry.is_empty());
}

#[test]
fn rf03_close_cannot_cross_an_approved_target_use() {
    init();
    let registry = NotificationRegistry::new();
    registry.bind(3);
    let task = MockTask::new(ContextType::Coroutine).task();
    let key = registry.register(2, task.to_ptr()).unwrap();
    let barrier = Barrier::new(2);
    thread::scope(|scope| {
        scope.spawn(|| {
            registry
                .with_target(key, |_| {
                    barrier.wait();
                    barrier.wait();
                })
                .unwrap()
        });
        barrier.wait();
        assert_eq!(
            registry.close(key),
            Err(crate::notification::NotifyError::Busy)
        );
        barrier.wait();
    });
    assert!(registry.close(key).unwrap());
}

#[test]
fn rf04_pool_empty_allocates_and_reuses_only_after_restore_has_left() {
    init();
    let registry = ShadowPool::<1>::new();
    let ready = Scheduler::new(0);
    assert!(registry.prepare_cpu(0, || allocate(1)));
    let k = registry.current_task(0);
    let id = registry.begin(0, saved(11, 0));
    registry.reserve_replacement(0, || allocate(2));
    assert!(registry.detach(0, |_, _| panic!("incomplete K must not publish")));
    assert_ne!(registry.current_task(0), k);
    assert!(registry.complete(
        id,
        ShadowDisposition::Resume,
        |_| {},
        |t, p| ready.push_shadow(t, p)
    ));
    assert!(!registry.complete(
        id,
        ShadowDisposition::Resume,
        |_| panic!("late writer"),
        |_, _| {}
    ));
    let task = ready
        .pop_eligible(|p| registry.eligible(p, true))
        .0
        .unwrap();
    assert_eq!(task.to_ptr(), k);
    let (context, action) = registry.claim(0, task.to_ptr()).unwrap();
    assert_eq!(context.target, TaskId { pid: 2, tid: 11 });
    assert_eq!(action, ShadowDisposition::Resume);
    registry.retire_after_restore(0, task.to_ptr());
    assert!(registry.has_active_process(2));
    registry.reap(0, |_| panic!("cache not full"));
    assert!(!registry.has_active_process(2));
    let second = registry.begin(0, saved(12, 0));
    registry.reserve_replacement(0, || panic!("must reuse completed K"));
    registry.detach(0, |_, _| {});
    registry.prepare_cpu(0, || panic!("must reuse completed K"));
    assert_eq!(registry.current_task(0), k);
    assert_ne!(id, second);
    assert!(!registry.complete(
        id,
        ShadowDisposition::Resume,
        |_| panic!("old id reused"),
        |_, _| {}
    ));
}

#[test]
fn rf04_bound_region_and_ineligible_queue_head_keep_kernel_tasks_runnable() {
    init();
    let registry = ShadowPool::<2>::new();
    let ready = Scheduler::new(0);
    registry.prepare_cpu(0, || allocate(1));
    let protected = registry.begin(0, saved(1, 1));
    assert!(!registry.detach(0, |_, _| {}));
    registry.prepare_cpu(1, || allocate(2));
    let detached = registry.begin(1, saved(2, 0));
    registry.reserve_replacement(1, || allocate(3));
    registry.detach(1, |_, _| {});
    registry.complete(
        detached,
        ShadowDisposition::Resume,
        |_| {},
        |t, p| ready.push_shadow(t, p),
    );
    let ordinary = MockTask::with_priority(ContextType::Coroutine, 5).task();
    TaskStateGuard::new(ordinary).set_state(TaskState::Ready);
    ready.push_task(ordinary).unwrap();
    assert!(!registry.user_allowed(0));
    assert_eq!(ready.eligible_priority(|p| registry.eligible(p, false)), 5);
    assert!(core::ptr::eq(
        ready
            .pop_eligible(|p| registry.eligible(p, false))
            .0
            .unwrap(),
        ordinary
    ));
    assert!(ready
        .pop_eligible(|p| registry.eligible(p, false))
        .0
        .is_none());
    assert_eq!(
        ready.eligible_priority(|p| registry.eligible(p, false)),
        crate::LOWEST_PRIORITY + 1
    );
    assert!(ready
        .pop_eligible(|p| registry.eligible(p, true))
        .0
        .is_some());
    registry.complete(
        protected,
        ShadowDisposition::Resume,
        |_| {},
        |_, _| panic!("bound K must not queue"),
    );
    assert!(!registry.bound_ready(0).is_null());
}

#[test]
fn rf04_complete_detach_race_has_one_publication_and_cancel_overrides_ready() {
    init();
    let registry = ShadowPool::<1>::new();
    registry.prepare_cpu(0, || allocate(1));
    let id = registry.begin(0, saved(9, 0));
    registry.reserve_replacement(0, || allocate(2));
    let published = AtomicUsize::new(0);
    let barrier = Barrier::new(2);
    thread::scope(|scope| {
        scope.spawn(|| {
            barrier.wait();
            assert!(registry.complete(
                id,
                ShadowDisposition::Resume,
                |_| {},
                |_, _| {
                    published.fetch_add(1, Ordering::AcqRel);
                }
            ));
        });
        barrier.wait();
        registry.detach(0, |_, _| {
            published.fetch_add(1, Ordering::AcqRel);
        });
    });
    assert_eq!(published.load(Ordering::Acquire), 1);
    registry.dispose(
        id,
        ShadowDisposition::Cancel,
        |_| {},
        |_, _| panic!("already queued"),
    );
    let k = registry.trap_for(1 as *const ());
    assert_eq!(k.0, 0);
    assert_eq!(registry.target(id).unwrap().target.tid, 9);
}

#[test]
fn rf03_domain_and_epoch_are_checked_before_task_use() {
    let registry = NotificationRegistry::new();
    assert!(registry.bind(5));
    let token = registry.register(2, 1 as *const ()).unwrap();
    for stale in [
        crate::NotifyToken { pid: 3, ..token },
        crate::NotifyToken { epoch: 6, ..token },
    ] {
        assert_eq!(
            registry.with_target(stale, |_| panic!("must not dereference stale token")),
            Err(crate::notification::NotifyError::Stale)
        );
        assert_eq!(
            registry.close(stale),
            Err(crate::notification::NotifyError::Stale)
        );
    }
    assert!(registry.close(token).unwrap());
}

#[test]
fn rf04_ineligible_kernel_summary_does_not_hide_user_candidate() {
    use crate::schedule::{process_info::ProcessInfoTable, receive_queue::ReceiveQueues};
    let table = ProcessInfoTable::default();
    let receives = ReceiveQueues::new();
    let pid = table.register_process().unwrap();
    let user = Box::leak(Box::new(Scheduler::new(pid)));
    table.publish_process(pid, 1 as *mut (), user);
    table.table[0].highest_prio.store(0, Ordering::Release);
    table.table[pid].highest_prio.store(4, Ordering::Release);
    assert_eq!(table.highest_prio_process(0, &receives), Some((0, 0)));
    assert_eq!(
        table.highest_prio_with_kernel(0, &receives, Some(crate::LOWEST_PRIORITY + 1)),
        Some((pid, 4))
    );
    assert_eq!(
        table.highest_prio_with_kernel(0, &receives, Some(5)),
        Some((pid, 4))
    );
    assert_eq!(
        table.highest_prio_with_kernel(0, &receives, Some(3)),
        Some((0, 3))
    );
    assert_eq!(table.table[0].highest_prio.load(Ordering::Acquire), 0);
}

#[test]
fn rf04_claim_freezes_disposition_and_late_completion_cannot_write() {
    init();
    let registry = ShadowPool::<1>::new();
    registry.prepare_cpu(0, || allocate(1));
    let k = registry.current_task(0);
    let id = registry.begin(0, saved(2, 0));
    registry.reserve_replacement(0, || allocate(2));
    registry.detach(0, |_, _| {});
    registry.complete(id, ShadowDisposition::Resume, |_| {}, |_, _| {});
    assert!(registry.dispose(
        id,
        ShadowDisposition::Cancel,
        |_| {},
        |_, _| panic!("duplicate publish")
    ));
    assert_eq!(registry.claim(0, k).unwrap().1, ShadowDisposition::Cancel);
    assert!(!registry.dispose(
        id,
        ShadowDisposition::Discard,
        |_| panic!("claimed context must not change"),
        |_, _| {}
    ));
    assert!(!registry.complete(
        id,
        ShadowDisposition::Resume,
        |_| panic!("late completion"),
        |_, _| {}
    ));
    assert!(registry.claim(0, k).is_none());
}

#[test]
fn rf03_busy_registry_keeps_notification_in_receive_queue() {
    init();
    let registry = NotificationRegistry::new();
    registry.bind(6);
    let ready = Scheduler::new(2);
    let queue = ReceiveQueue::new();
    let user = MockTask::new(ContextType::Coroutine);
    user.kernel.store(false, Ordering::Relaxed);
    let task = user.task();
    task.set_pid(2);
    TaskStateGuard::new(task).set_state(TaskState::Blocked);
    let token = registry.register(2, task.to_ptr()).unwrap();
    queue
        .try_push(ReceiveEntry::registered(token, 73), 0)
        .unwrap();
    registry
        .with_target(token, |_| {
            assert_eq!(drain_receive_registered(&queue, &ready, 2, &registry), 0);
            assert!(!queue.is_drained());
            assert!(ready.pop_task().0.is_none());
        })
        .unwrap();
    assert_eq!(drain_receive_registered(&queue, &ready, 2, &registry), 1);
    assert_eq!(user.data.load(Ordering::Acquire), 73);
    assert!(core::ptr::eq(ready.pop_task().0.unwrap(), task));
    registry.close_task(task.to_ptr());
    assert_eq!(
        registry.with_target(token, |_| panic!("closed task")),
        Err(crate::notification::NotifyError::Stale)
    );
}

#[test]
fn rf04_protected_context_rejects_cleanup_without_touching_active_frames() {
    init();
    let unknown = UserContinuation::default();
    assert!(unknown.region_depth != 0 && unknown.entry_window != 0);
    let registry = ShadowPool::<1>::new();
    registry.prepare_cpu(0, || allocate(1));
    let id = registry.begin(0, saved(2, 1));
    assert!(!registry.complete(
        id,
        ShadowDisposition::UserCleanup,
        |_| panic!("protected frames"),
        |_, _| {}
    ));
    assert!(!registry.dispose(
        id,
        ShadowDisposition::UserCleanup,
        |_| panic!("protected frames"),
        |_, _| {}
    ));
    assert!(registry.bound_ready(0).is_null());
    assert!(registry.complete(
        id,
        ShadowDisposition::Resume,
        |_| {},
        |_, _| panic!("bound K cannot queue")
    ));
}

#[test]
#[should_panic(expected = "kernel ready queue is full")]
fn rf01_kernel_ready_overflow_keeps_explicit_panic_policy() {
    init();
    let queue = Scheduler::new(0);
    for _ in 0..=crate::READY_QUEUE_SIZE {
        let task = MockTask::new(ContextType::Trap).task();
        queue.push_shadow(task, 3);
    }
}
