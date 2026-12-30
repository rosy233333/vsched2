//! RF-10：调度循环局部测试全部保留；真实切栈另由 QEMU 冒烟验证。
use super::{init, MockTask};
use crate::{
    block_and_wake::{
        block_queue::BlockQueues,
        shared_queue::{SharedBlockQueues, SharedWaiter},
    },
    main_loop::{drain_receive, finish_task, kernel_scope, KernelScope},
    schedule::{
        process_info::ProcessInfoTable,
        receive_queue::{ReceiveEntry, ReceiveQueue, ReceiveQueues},
        scheduler::Scheduler,
    },
    task_state::TaskStateGuard,
    ContextType, SchedAction, Task, TaskState,
};
use core::sync::atomic::Ordering;

#[test]
fn c8_kernel_a_yield_b_yield_a_exit_handoff() {
    init();
    let ready = Scheduler::new(0);
    let waits = BlockQueues::new();
    let shared = SharedBlockQueues::new();
    let a = MockTask::new(ContextType::Coroutine).task();
    let b = MockTask::new(ContextType::Coroutine).task();
    TaskStateGuard::new(b).set_state(TaskState::Ready);
    ready.push_task(b).unwrap();
    TaskStateGuard::new(a).set_action(SchedAction::Yield);
    assert!(!finish_task(a, None, &ready, &waits, &shared));
    assert!(core::ptr::eq(ready.pop_task().0.unwrap(), b));
    TaskStateGuard::new(b).set_state(TaskState::Running);
    TaskStateGuard::new(b).set_action(SchedAction::Yield);
    assert!(!finish_task(b, None, &ready, &waits, &shared));
    assert!(core::ptr::eq(ready.pop_task().0.unwrap(), a));
    TaskStateGuard::new(a).set_state(TaskState::Running);
    assert!(finish_task(a, Some(42), &ready, &waits, &shared));
    assert_eq!(TaskStateGuard::new(a).state(), TaskState::Exited);
    assert!(core::ptr::eq(ready.pop_task().0.unwrap(), b));
    assert!(ready.pop_task().0.is_none());
}

#[test]
fn c8_receive_before_wait_sets_yield_and_blocked_notification_publishes_once() {
    init();
    let ready = Scheduler::new(3);
    let queue = ReceiveQueue::new();
    let mock = MockTask::new(ContextType::Coroutine);
    mock.kernel.store(false, Ordering::Relaxed);
    let task = mock.task();
    task.set_pid(3);
    queue
        .try_push(
            ReceiveEntry {
                task: task.to_ptr().cast_mut(),
                data: 7,
                epoch: 0,
            },
            0,
        )
        .unwrap();
    assert_eq!(drain_receive(&queue, &ready, 3), 1);
    assert_eq!(mock.data.load(Ordering::Acquire), 7);
    assert_eq!(
        TaskStateGuard::new(task).set_action(SchedAction::JustBlock),
        SchedAction::Yield
    );
    assert!(ready.pop_task().0.is_none());
    TaskStateGuard::new(task).set_state(TaskState::Blocked);
    for data in [8, 9] {
        queue
            .try_push(
                ReceiveEntry {
                    task: task.to_ptr().cast_mut(),
                    data,
                    epoch: 0,
                },
                0,
            )
            .unwrap();
    }
    assert_eq!(drain_receive(&queue, &ready, 3), 2);
    assert!(core::ptr::eq(ready.pop_task().0.unwrap(), task));
    assert!(ready.pop_task().0.is_none());
    assert!(queue.is_drained());
    assert_eq!(mock.data.load(Ordering::Acquire), 9);
    let consumer = queue.try_consumer().unwrap();
    assert_eq!(drain_receive(&queue, &ready, 3), 0); // 不等待暂停的消费者。
    drop(consumer);
}

#[test]
fn c8_shared_park_does_not_double_consume_local_permit_does() {
    init();
    let ready = Scheduler::new(2);
    let waits = BlockQueues::new();
    let shared = SharedBlockQueues::new();
    let task = MockTask::new(ContextType::Coroutine).task();
    let id = waits.alloc().unwrap();
    assert!(waits.get(id).unwrap().unpark_one().is_none());
    TaskStateGuard::new(task).set_action(SchedAction::Block(id));
    assert!(!finish_task(task, None, &ready, &waits, &shared));
    assert!(ready.pop_task().0.is_some());
    TaskStateGuard::new(task).set_state(TaskState::Running);
    TaskStateGuard::new(task).set_action(SchedAction::Block(id));
    assert!(!finish_task(task, None, &ready, &waits, &shared));
    assert_eq!(waits.get(id).unwrap().len(), 1);

    let mock = MockTask::new(ContextType::Coroutine);
    mock.kernel.store(false, Ordering::Relaxed);
    let user = mock.task();
    user.set_pid(2);
    let id = shared.alloc().unwrap();
    assert!(shared.notify(id, 0).unwrap().is_none());
    TaskStateGuard::new(user).set_action(SchedAction::Block(id));
    assert!(!finish_task(user, None, &ready, &waits, &shared));
    assert_eq!(shared.message_count(id), Ok(1));
    assert!(shared.consume_message(id));
    assert_eq!(shared.message_count(id), Ok(0));
    assert!(shared
        .park(
            id,
            SharedWaiter::new(2, user.to_ptr().cast_mut(), 0).unwrap()
        )
        .unwrap());
    let _pending = shared.notify(id, 0).unwrap().unwrap();
    assert_eq!(shared.message_count(id), Ok(1));
}

#[test]
fn c8_process_selection_uses_single_ready_and_receive_summary() {
    let processes = ProcessInfoTable::default();
    let receives = ReceiveQueues::new();
    assert_eq!(processes.highest_prio_process(0, &receives), None);
    processes.table[1].valid.store(true, Ordering::Release);
    receives
        .get(1)
        .unwrap()
        .try_push(
            ReceiveEntry {
                task: core::ptr::without_provenance_mut(1),
                data: 1,
                epoch: 0,
            },
            2,
        )
        .unwrap();
    assert_eq!(processes.highest_prio_process(0, &receives), Some((1, 2)));
    processes.table[0].highest_prio.store(2, Ordering::Release);
    assert_eq!(processes.highest_prio_process(0, &receives), Some((0, 2)));
    assert_eq!(processes.highest_prio_process(1, &receives), Some((1, 2)));
    processes.table[1].valid.store(false, Ordering::Release);
    assert_eq!(processes.highest_prio_process(0, &receives), Some((0, 2)));
}

#[test]
fn c8_shadow_scope_precedes_normal_priority_and_initial_running_is_inactive() {
    init();
    assert_eq!(kernel_scope(None), KernelScope::Normal);
    let task = MockTask::new(ContextType::Trap).task();
    assert_eq!(kernel_scope(Some(task)), KernelScope::Normal);
    TaskStateGuard::new(task).set_state(TaskState::Blocked);
    assert_eq!(kernel_scope(Some(task)), KernelScope::KernelOnly);
    TaskStateGuard::new(task).set_state(TaskState::Ready);
    assert_eq!(kernel_scope(Some(task)), KernelScope::Shadow);
}

#[test]
fn c8_shadow_restores_an_empty_transitional_current_task_identity() {
    // C8-09 审核：完成上一任务交接后、尚未选下一任务的用户调度代码也允许被 trap。
    init();
    let slots = crate::shadow::ShadowTasks::<1>::new();
    let k = MockTask::new(ContextType::Trap).task();
    assert!(slots.register(0, k.to_ptr().cast_mut()));
    slots.begin(0, core::ptr::null_mut(), 2);
    TaskStateGuard::new(k).set_state(TaskState::Ready);
    let current = core::sync::atomic::AtomicPtr::new(k.to_ptr().cast_mut());
    let in_kernel = core::sync::atomic::AtomicBool::new(true);
    slots.resume(0, &current, &in_kernel);
    assert!(current.load(Ordering::Acquire).is_null());
    assert!(!in_kernel.load(Ordering::Acquire));
    assert_eq!(kernel_scope(Some(k)), KernelScope::Normal);
}
