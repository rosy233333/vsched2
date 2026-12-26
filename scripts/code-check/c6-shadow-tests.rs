//! C6-09 审核：只验证生产 K/TrapItem 的状态和身份交接，不执行 CSR、sret 或 OS handler。

use super::{init, MockTask};
use crate::{
    schedule::{scheduler::Scheduler, trap_wait_queue::TrapWaitQueue},
    shadow::ShadowTasks,
    task_state::TaskStateGuard,
    ContextType, SchedAction, Task, TaskState, TrapInfo,
};
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
// C6-09 审核：仅测试中捕获拒绝重复操作的预期 panic；不为生产锁声明 unwind 保证。
use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    thread,
};

#[test]
fn c6_registration_is_private_unique_and_rejects_invalid_tasks() {
    init();
    let slots = ShadowTasks::<2>::new();
    let other_mapping = ShadowTasks::<2>::new();
    let k = MockTask::new(ContextType::Trap);
    let ptr = k.task().to_ptr() as *mut ();
    assert!(slots.get(0).is_null());
    assert!(!slots.register(2, ptr));
    assert!(!slots.register(0, core::ptr::null_mut()));
    // C8-09 审核：未执行的 K 创建入口无需伪造 Trap；登记后 Running 不影响普通路径。
    let initial = ShadowTasks::<1>::new();
    let initial_task = MockTask::new(ContextType::Thread).task();
    assert!(initial.register(0, initial_task.to_ptr() as *mut ()));
    assert_eq!(
        TaskStateGuard::new(initial_task).state(),
        TaskState::Running
    );
    let user = MockTask::new(ContextType::Trap);
    user.kernel.store(false, Ordering::Relaxed);
    assert!(!slots.register(0, user.task().to_ptr() as *mut ()));
    let exited = MockTask::new(ContextType::Trap).task();
    TaskStateGuard::new(exited).set_state(TaskState::Exited);
    assert!(!slots.register(0, exited.to_ptr() as *mut ()));
    assert!(slots.register(0, ptr));
    assert!(!slots.register(0, ptr));
    assert!(!slots.register(1, ptr));
    assert!(!slots.register(
        0,
        MockTask::new(ContextType::Trap).task().to_ptr() as *mut ()
    ));
    assert_eq!(slots.get(0), ptr);
    assert!(slots.get(1).is_null());
    assert!(other_mapping.get(0).is_null());
    assert_eq!(TaskStateGuard::new(k.task()).state(), TaskState::Running);
}

#[test]
fn c6_user_trap_keeps_user_state_action_and_always_waits_on_k() {
    init();
    for interrupt in [false, true] {
        let slots = ShadowTasks::<1>::new();
        let k = MockTask::new(ContextType::Trap).task();
        assert!(slots.register(0, k.to_ptr() as *mut ()));
        let user = MockTask::new(ContextType::Coroutine);
        user.kernel.store(false, Ordering::Relaxed);
        {
            // U 可能已被调度器改为 Ready；K 路径不能要求/覆盖它的 Running 状态。
            let guard = TaskStateGuard::new(user.task());
            guard.set_state(TaskState::Ready);
            guard.set_action(SchedAction::Block(7));
        }
        let target = slots.begin(0, user.task().to_ptr() as *mut (), 9);
        assert!(core::ptr::eq(target, k));
        assert_eq!(k.pid(), 9);
        let queue = TrapWaitQueue::new();
        let ready = Scheduler::new(0);
        queue.submit_saved(k, true, interrupt, false, |_| {
            panic!("K must not enter the ready queue")
        });
        let item = queue.pop_trap().unwrap();
        assert!(item.is_shadow);
        assert!(core::ptr::eq(item.task.unwrap(), k));
        assert_eq!(TaskStateGuard::new(k).state(), TaskState::Blocked);
        assert!(ready.pop_task().0.is_none());
        let guard = TaskStateGuard::new(user.task());
        assert_eq!(guard.state(), TaskState::Ready);
        assert_eq!(
            guard.set_action(SchedAction::Block(7)),
            SchedAction::Block(7)
        );
        // C7-08 审核：释放请求不应持有任何任务状态锁；与生产 handler 的释放边界一致。
        drop(guard);
        item.trap_info.dealloc();
    }
}

#[test]
fn c6_resume_transfers_opaque_identity_once_and_reuses_slot() {
    init();
    let slots = ShadowTasks::<1>::new();
    let mock = MockTask::new(ContextType::Trap);
    let k = mock.task();
    assert!(slots.register(0, k.to_ptr() as *mut ()));
    // C6-03 审核：故意不是 Task；生产代码只能把这个值交还，不能通过 Task vtable 访问。
    let mut user_identity = 0_u8;
    let user = (&mut user_identity as *mut u8).cast::<()>();
    let current = AtomicPtr::new(k.to_ptr() as *mut ());
    let in_kernel = AtomicBool::new(true);
    for pid in [1, 2] {
        slots.begin(0, user, pid);
        assert!(catch_unwind(AssertUnwindSafe(|| slots.begin(0, user, pid))).is_err());
        assert_eq!(TaskStateGuard::new(k).state(), TaskState::Blocked);
        // C7 的完成由另一线程模拟，不按完成 CPU 猜 K，也不依赖发送 IPI。
        thread::scope(|scope| {
            scope.spawn(|| {
                k.set_wake_data(42);
                TaskStateGuard::new(k).set_state(TaskState::Ready);
            });
        });
        current.store(k.to_ptr() as *mut (), Ordering::Release);
        in_kernel.store(true, Ordering::Release);
        let restore = slots.resume(0, &current, &in_kernel);
        assert_eq!(current.load(Ordering::Acquire), user);
        assert!(!in_kernel.load(Ordering::Acquire));
        assert_eq!(TaskStateGuard::new(k).state(), TaskState::Running);
        assert_eq!(mock.data.load(Ordering::Acquire), 42);
        restore.restore_trap_context(); // mock 检查没有跨恢复持状态锁。
        assert_eq!(mock.restored.load(Ordering::Relaxed), 2);
        current.store(k.to_ptr() as *mut (), Ordering::Release);
        assert!(catch_unwind(AssertUnwindSafe(|| slots.resume(0, &current, &in_kernel))).is_err());
    }
}

#[test]
fn c6_kernel_trap_publishes_snapshot_before_direct_ready_queue() {
    init();
    for interrupt in [false, true] {
        let queue = TrapWaitQueue::new();
        let task = MockTask::new(ContextType::Trap).task();
        let ready = Scheduler::new(0);
        // 旧 action 不得被 trap 的 push_prev_task 意外消费。
        TaskStateGuard::new(task).set_action(SchedAction::Exit);
        queue.submit_saved(task, false, interrupt, false, |task| {
            assert!(interrupt);
            ready.push_task(task).unwrap();
        });
        let item = queue.pop_trap().unwrap();
        assert!(!item.is_shadow);
        assert_eq!(item.task.is_none(), interrupt);
        let guard = TaskStateGuard::new(task);
        assert_eq!(
            guard.state(),
            if interrupt {
                TaskState::Ready
            } else {
                TaskState::Blocked
            }
        );
        assert_eq!(guard.set_action(SchedAction::Exit), SchedAction::Exit);
        drop(guard);
        assert_eq!(ready.pop_task().0.is_some(), interrupt);
        item.trap_info.dealloc();
    }
}

#[test]
fn c6_retired_stack_is_per_cpu_and_cannot_be_overwritten() {
    let slots = ShadowTasks::<2>::new();
    let mut a = 0_u8;
    let mut b = 0_u8;
    let first = (&mut a as *mut u8).cast::<()>();
    let second = (&mut b as *mut u8).cast::<()>();
    slots.retire_stack(0, first);
    slots.retire_stack(1, second);
    assert!(catch_unwind(AssertUnwindSafe(|| slots.retire_stack(0, second))).is_err());
    assert_eq!(slots.take_retired_stack(0), first);
    assert!(slots.take_retired_stack(0).is_null());
    assert_eq!(slots.take_retired_stack(1), second);
}
