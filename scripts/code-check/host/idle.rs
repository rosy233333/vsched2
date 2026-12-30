//! RF-10：idle 登记/专属交接/睡眠复查测试；硬件等待另由最小内核验证。
use super::{init, MockTask};
use crate::{
    idle::{prepare_sleep, IdleTasks},
    main_loop::{kernel_scope, KernelScope},
    schedule::{scheduler::Scheduler, trap_wait_queue::TrapWaitQueue},
    task_state::TaskStateGuard,
    ContextType, SchedAction, Task, TaskState, TrapInfo,
};
use core::sync::atomic::{AtomicBool, Ordering};

#[test]
fn c9_idle_registration_is_local_unique_and_validated() {
    init();
    let slots = IdleTasks::<2>::new();
    let task = MockTask::new(ContextType::Thread).task();
    TaskStateGuard::new(task).set_state(TaskState::Ready);
    assert!(!slots.register(2, task.to_ptr().cast_mut(), 0));
    assert!(!slots.register(0, core::ptr::null_mut(), 0));
    // C9-11 审核：只拒绝伪造初始 Trap，不再把合法 Coroutine 入口当成非法 idle。
    let invalid = MockTask::new(ContextType::Trap).task();
    TaskStateGuard::new(invalid).set_state(TaskState::Ready);
    assert!(!slots.register(0, invalid.to_ptr().cast_mut(), 0));
    let user = MockTask::new(ContextType::Thread);
    user.kernel.store(false, Ordering::Relaxed);
    TaskStateGuard::new(user.task()).set_state(TaskState::Ready);
    assert!(!slots.register(0, user.task().to_ptr().cast_mut(), 0));
    task.set_pid(2);
    assert!(!slots.register(0, task.to_ptr().cast_mut(), 0));
    task.set_pid(0);
    TaskStateGuard::new(task).set_state(TaskState::Blocked);
    assert!(!slots.register(0, task.to_ptr().cast_mut(), 0));
    TaskStateGuard::new(task).set_state(TaskState::Exited);
    assert!(!slots.register(0, task.to_ptr().cast_mut(), 0));
    TaskStateGuard::new(task).set_state(TaskState::Ready);
    assert!(slots.register(0, task.to_ptr().cast_mut(), 0));
    assert_eq!(task.get_irq_state(), 0);
    assert!(core::ptr::eq(slots.ready(0), task));
    assert!(!slots.register(0, task.to_ptr().cast_mut(), 0));
    assert!(!slots.register(1, task.to_ptr().cast_mut(), 0));
    assert!(slots.get(1).is_null());
    let other = MockTask::new(ContextType::Thread).task();
    TaskStateGuard::new(other).set_state(TaskState::Ready);
    assert!(slots.register(1, other.to_ptr().cast_mut(), 0));
    assert!(core::ptr::eq(slots.ready(1), other));
    assert!(core::ptr::eq(slots.ready(0), task));
    assert!(!IdleTasks::<2>::new().contains(task.to_ptr()));
}

#[test]
fn c9_idle_coroutine_can_register_and_be_selected_without_a_thread_stack() {
    init();
    let slots = IdleTasks::<1>::new();
    let idle = MockTask::new(ContextType::Coroutine).task();
    TaskStateGuard::new(idle).set_state(TaskState::Ready);
    assert!(slots.register(0, idle.to_ptr().cast_mut(), 0));
    assert!(core::ptr::eq(slots.ready(0), idle));
    assert_eq!(idle.context_type(), ContextType::Coroutine);
    // C9-11 审核：mock 未分配线程栈；真实首次 poll/恢复由同一 QEMU 用例验证。
    assert!(idle.thread_stack().is_null());
    assert_eq!(idle.get_irq_state(), 0);
    TaskStateGuard::new(idle).set_state(TaskState::Running);
    TaskStateGuard::new(idle).set_action(SchedAction::Yield);
    slots.finish_yield(0, idle);
    assert!(core::ptr::eq(slots.ready(0), idle));
}

#[test]
fn c9_idle_yield_keeps_ready_in_cpu_slot_and_does_not_touch_k() {
    init();
    let slots = IdleTasks::<1>::new();
    let idle = MockTask::new(ContextType::Thread).task();
    TaskStateGuard::new(idle).set_state(TaskState::Ready);
    assert!(slots.register(0, idle.to_ptr().cast_mut(), 0));
    let ready = Scheduler::new(0);
    let k = MockTask::new(ContextType::Trap).task();
    for state in [TaskState::Blocked, TaskState::Ready, TaskState::Running] {
        TaskStateGuard::new(k).set_state(state);
        TaskStateGuard::new(idle).set_state(TaskState::Running);
        TaskStateGuard::new(idle).set_action(SchedAction::Yield);
        slots.finish_yield(0, idle);
        assert!(core::ptr::eq(slots.ready(0), idle));
        assert_eq!(TaskStateGuard::new(k).state(), state);
        assert!(ready.pop_task().0.is_none());
        assert_eq!(
            kernel_scope(Some(k)),
            match state {
                TaskState::Blocked => KernelScope::KernelOnly,
                TaskState::Ready => KernelScope::Shadow,
                _ => KernelScope::Normal,
            }
        );
    }
}

#[test]
fn c9_idle_interrupt_retains_snapshot_without_ready_queue_publication() {
    init();
    let task = MockTask::new(ContextType::Trap).task();
    let queue = TrapWaitQueue::new();
    queue.submit_saved(task, false, true, true, |_| {
        panic!("idle must never be queued")
    });
    assert_eq!(TaskStateGuard::new(task).state(), TaskState::Ready);
    let item = queue.pop_trap().unwrap();
    assert!(!item.is_shadow && item.task.is_none());
    item.trap_info.dealloc();
    assert!(queue.pop_trap().is_none());
}

#[test]
fn c9_sleep_final_recheck_cancels_for_work_and_retains_registration_until_wake() {
    let sleeping = AtomicBool::new(false);
    assert!(!prepare_sleep(&sleeping, || {
        assert!(sleeping.load(Ordering::Acquire));
        true // 工作在初次检查后、最后复查时已经发布。
    }));
    assert!(!sleeping.load(Ordering::Acquire));
    assert!(prepare_sleep(&sleeping, || false));
    assert!(sleeping.load(Ordering::Acquire));
    // 最后复查后到达的工作不能靠此布尔量唤醒，实际测试必须另验证定时源。
    sleeping.store(false, Ordering::Release);
    assert!(!prepare_sleep(&sleeping, || true));
}
