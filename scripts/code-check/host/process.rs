//! RF-10：进程预留/发布/注销与启动检查；不模拟 OS 的跨域取消或页表回收。
use super::{init, MockTask};
use crate::{
    block_and_wake::{
        block_queue::BlockQueues,
        shared_queue::{SharedBlockQueues, SharedWaiter},
    },
    current::KernelInit,
    schedule::{
        process_info::ProcessInfoTable,
        receive_queue::{ReceiveEntry, ReceiveQueues, SendError},
        scheduler::Scheduler,
    },
    shadow::ShadowTasks,
    task_state::TaskStateGuard,
    ContextType, Task, TaskState, LOWEST_PRIORITY, PROCESS_NUM,
};
use core::sync::atomic::{AtomicUsize, Ordering};
use lazyinit::LazyInit;
use std::{
    boxed::Box,
    panic::{catch_unwind, AssertUnwindSafe},
    thread,
    vec::Vec,
};

#[test]
fn c10_reserved_process_is_hidden_until_publish_and_unregister_releases_once() {
    let table = ProcessInfoTable::default();
    let receives = ReceiveQueues::new();
    let pid = table.register_process().unwrap();
    let vspace = core::ptr::without_provenance_mut(0x1000);
    let scheduler = Box::leak(Box::new(Scheduler::new(pid)));
    let entry = ReceiveEntry {
        task: core::ptr::without_provenance_mut(7),
        data: 42,
        epoch: 0,
    };
    table.table[pid].highest_prio.store(0, Ordering::Release);
    assert_eq!(table.highest_prio_process(0, &receives), None);
    assert_eq!(
        receives.send(&table, pid, entry, 0),
        Err((SendError::InvalidProcess, entry))
    );
    table.publish_process(pid, vspace, scheduler);
    assert!(table.has_vspace(vspace));
    assert_eq!(table.highest_prio_process(0, &receives), Some((pid, 0)));
    assert_eq!(receives.send(&table, pid, entry, 0), Ok(()));
    assert!(!receives.get(pid).unwrap().is_drained());
    assert_eq!(
        receives.get(pid).unwrap().try_consumer().unwrap().try_pop(),
        Some(entry)
    );
    let calls = AtomicUsize::new(0);
    assert!(table.unregister_process(pid, |ptr| {
        assert_eq!(ptr, vspace);
        assert!(!table.table[pid].valid.load(Ordering::Acquire));
        assert!(table.table[pid].scheduler.load(Ordering::Acquire).is_null());
        calls.fetch_add(1, Ordering::Relaxed);
    }));
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(
        table.table[pid].highest_prio.load(Ordering::Acquire),
        LOWEST_PRIORITY + 1
    );
    assert!(table.table[pid].vspace.load(Ordering::Acquire).is_null());
    assert!(!table.unregister_process(pid, |_| panic!("duplicate release")));
    assert!(!table.unregister_process(0, |_| panic!("kernel release")));
    assert!(!table.unregister_process(PROCESS_NUM, |_| panic!("invalid release")));
    assert_eq!(table.highest_prio_process(0, &receives), None);
    assert!(!table.has_vspace(vspace));
}

#[test]
fn c10_pid_scan_is_bounded_exhaustion_and_release_cannot_reuse_early() {
    let table = ProcessInfoTable::default();
    let mut ids = Vec::new();
    for _ in 1..PROCESS_NUM {
        ids.push(table.register_process().unwrap());
    }
    ids.sort_unstable();
    assert_eq!(ids, (1..PROCESS_NUM).collect::<Vec<_>>());
    assert_eq!(table.register_process(), None);
    let pid = ids[0];
    table.publish_process(
        pid,
        core::ptr::without_provenance_mut(1),
        core::ptr::without_provenance_mut(2),
    );
    assert!(table.unregister_process(pid, |_| {
        assert_eq!(
            table.register_process(),
            None,
            "pid reused during VSpace release"
        );
    }));
    assert_eq!(table.register_process(), Some(pid));
    assert!(!table.table[pid].valid.load(Ordering::Acquire));
    assert_eq!(table.register_process(), None);
}

#[test]
fn c10_concurrent_reservations_do_not_publish_or_duplicate_ids() {
    let table = ProcessInfoTable::default();
    let mut ids = thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    (0..16)
                        .map(|_| table.register_process().unwrap())
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>()
    });
    let before = ids.len();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), before);
    for pid in ids {
        assert!(pid != 0 && !table.table[pid].valid.load(Ordering::Acquire));
    }
}

#[test]
fn c10_kernel_startup_rejects_duplicate_and_secondary_before_main() {
    let init = KernelInit::<2>::new();
    assert!(!init.begin_secondary(1));
    assert!(!init.begin_main(2));
    assert!(init.begin_main(0));
    assert!(!init.begin_main(1));
    assert!(!init.begin_secondary(1));
    assert!(!init.cpu_ready(0));
    init.finish_cpu(0);
    assert!(!init.cpu_ready(0));
    init.finish_main();
    assert!(init.cpu_ready(0));
    assert!(!init.begin_secondary(0));
    assert!(init.begin_secondary(1));
    assert!(!init.cpu_ready(1));
    init.finish_cpu(1);
    assert!(init.cpu_ready(1));
    assert!(!init.begin_secondary(1));
    assert!(!init.cpu_ready(2));
}

#[test]
fn c10_duplicate_scheduler_init_preserves_existing_tasks_and_waits_are_detected() {
    init();
    let slot = LazyInit::new();
    Scheduler::init(&slot, 1);
    let ready = slot.get().unwrap();
    let task = MockTask::new(ContextType::Coroutine).task();
    assert!(ready.is_quiescent());
    ready.push_task(task).unwrap();
    assert!(!ready.is_quiescent());
    assert!(catch_unwind(AssertUnwindSafe(|| Scheduler::init(&slot, 2))).is_err());
    assert_eq!(ready.global_index(), 1);
    assert!(core::ptr::eq(ready.pop_task().0.unwrap(), task));
    let blocked = BlockQueues::new();
    let id = blocked.alloc().unwrap();
    assert!(blocked.is_quiescent());
    let guard = TaskStateGuard::new(task);
    assert!(blocked.block_or_resume(id, task, &guard));
    drop(guard);
    assert!(!blocked.is_quiescent());
    assert!(blocked.get(id).unwrap().unpark_one().is_some());
    assert!(blocked.is_quiescent());
}

#[test]
fn c10_active_cpu_shadow_and_shared_waiters_prevent_normal_drop() {
    init();
    let cpus = [AtomicUsize::new(0), AtomicUsize::new(3)];
    assert!(ProcessInfoTable::cpu_uses(3, &cpus));
    assert!(!ProcessInfoTable::cpu_uses(2, &cpus));
    let slots = ShadowTasks::<1>::new();
    let k = MockTask::new(ContextType::Trap).task();
    assert!(slots.register(0, k.to_ptr().cast_mut()));
    slots.begin(0, core::ptr::null_mut(), 3);
    assert!(slots.has_active_process(3));
    TaskStateGuard::new(k).set_state(TaskState::Ready);
    assert!(slots.has_active_process(3));
    TaskStateGuard::new(k).set_state(TaskState::Running);
    assert!(!slots.has_active_process(3));
    let shared = SharedBlockQueues::new();
    let id = shared.alloc().unwrap();
    assert!(shared.can_drop_process(3));
    assert!(shared
        .park(
            id,
            SharedWaiter::new(3, core::ptr::without_provenance_mut(1), 0).unwrap()
        )
        .unwrap());
    assert!(!shared.can_drop_process(3));
    assert!(shared.can_drop_process(2));
}
