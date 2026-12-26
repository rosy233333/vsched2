//! C7-08 审核：复用 C2 mock，验证实际登记/等待/消费/完成逻辑，不模拟硬件或 OS 调度。

use super::{init, MockTask, MockTrap};
use crate::{
    schedule::{
        scheduler::Scheduler,
        trap_wait_queue::{TrapItem, TrapWaitQueue},
    },
    shadow::ShadowTasks,
    task_state::TaskStateGuard,
    trap_handler::{complete, handle_item, next_or_wait, TrapHandlers},
    ContextType, SchedAction, Task, TaskState, TrapInfoVirtImpl, HIGHEST_PRIORITY, LOWEST_PRIORITY,
};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::{
    boxed::Box,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::Barrier,
    thread,
};

fn handler() -> &'static crate::TaskVirtImpl {
    let task = MockTask::new(ContextType::Thread).task();
    TaskStateGuard::new(task).set_state(TaskState::Ready);
    task
}

fn request(status: isize) -> (&'static MockTrap, &'static TrapInfoVirtImpl) {
    let mock = Box::leak(Box::new(MockTrap {
        status,
        last_shadow: AtomicBool::new(false),
        deallocated: AtomicBool::new(false),
    }));
    let info = unsafe { TrapInfoVirtImpl::from_ptr((mock as *const MockTrap).cast()) };
    (mock, info)
}

#[test]
fn c7_registration_is_unique_and_fixed_to_task_identity() {
    init();
    let handlers = TrapHandlers::<2>::new();
    let task = handler();
    let ptr = task.to_ptr() as *mut ();
    assert!(!handlers.register(2, ptr, 0));
    assert!(!handlers.register(0, core::ptr::null_mut(), 0));
    assert!(!handlers.register(
        0,
        MockTask::new(ContextType::Coroutine).task().to_ptr() as *mut (),
        0
    )); // C7-10 审核：拒绝原因是仍在 Running；合法 Ready 包装入口由下面用例覆盖。
    assert!(!handlers.register(
        0,
        MockTask::new(ContextType::Trap).task().to_ptr() as *mut (),
        0
    ));
    assert!(!handlers.register(
        0,
        MockTask::new(ContextType::Thread).task().to_ptr() as *mut (),
        0
    ));
    let user = handler();
    let user_mock = unsafe { &*(user.to_ptr() as *const MockTask) };
    user_mock.kernel.store(false, Ordering::Relaxed);
    assert!(!handlers.register(0, user.to_ptr() as *mut (), 0));
    let exited = handler();
    TaskStateGuard::new(exited).set_state(TaskState::Exited);
    assert!(!handlers.register(0, exited.to_ptr() as *mut (), 0));
    assert!(handlers.register(0, ptr, 0));
    assert!(!handlers.register(0, ptr, 0));
    assert!(!handlers.register(1, ptr, 0));
    assert_eq!(TaskStateGuard::new(task).state(), TaskState::Blocked);
    assert_eq!(task.get_irq_state(), 0);
    let other = handler();
    assert!(handlers.register(1, other.to_ptr() as *mut (), 0));
    assert_eq!(handlers.cpu_for(task.to_ptr()), Some(0));
    assert_eq!(handlers.cpu_for(other.to_ptr()), Some(1));
    assert_eq!(handlers.cpu_for(core::ptr::null()), None);
    assert!(TrapHandlers::<2>::new().get(0).is_null());
    assert!(
        catch_unwind(AssertUnwindSafe(|| TrapHandlers::<1>::new().wake(
            0,
            1,
            |_| {}
        )))
        .is_err()
    );
}

#[test]
fn c7_registration_rejects_invalid_priority_without_mutation() {
    init();
    // C7-09 审核：登记失败不能占槽或先改状态/action/IRQ，之后合法登记仍可成功。
    for kind in [ContextType::Thread, ContextType::Coroutine] {
        let handlers = TrapHandlers::<1>::new();
        for priority in [HIGHEST_PRIORITY - 1, LOWEST_PRIORITY + 1] {
            let task = MockTask::with_priority(kind, priority).task();
            {
                let guard = TaskStateGuard::new(task);
                guard.set_state(TaskState::Ready);
                guard.set_action(SchedAction::Yield);
            }
            task.set_irq_state(42);
            assert!(!handlers.register(0, task.to_ptr() as *mut (), 0));
            assert!(handlers.get(0).is_null());
            let guard = TaskStateGuard::new(task);
            assert_eq!(guard.state(), TaskState::Ready);
            assert_eq!(guard.set_action(SchedAction::Yield), SchedAction::Yield);
            assert_eq!(task.get_irq_state(), 42);
        }
        assert!(handlers.register(0, handler().to_ptr() as *mut (), 0));
    }
}

#[test]
fn c7_future_wrapper_can_register_and_use_existing_wait_handoff() {
    init();
    // C7-10 审核：验证 Future 初态的登记/唤醒/等待衔接；不冒充 OS 的真实 Thread 保存。
    let handlers = TrapHandlers::<1>::new();
    let task = MockTask::new(ContextType::Coroutine).task();
    TaskStateGuard::new(task).set_state(TaskState::Ready);
    assert!(handlers.register(0, task.to_ptr() as *mut (), 0));
    let ready = Scheduler::new(0);
    handlers.wake(0, 2, |t| ready.push_task(t).unwrap());
    assert!(core::ptr::eq(ready.pop_task().0.unwrap(), task));
    assert_eq!(task.get_irq_state(), 0);
    TaskStateGuard::new(task).set_state(TaskState::Running);
    assert!(next_or_wait(&TrapWaitQueue::new(), task).is_none());
    // 真实 resched 在空队列时把 Coroutine 保存成 Thread；这里只执行保存后的状态交接。
    assert_eq!(
        TaskStateGuard::new(task).finish(None),
        (TaskState::Blocked, None)
    );
    handlers.wake(0, 3, |t| ready.push_task(t).unwrap());
    assert!(core::ptr::eq(ready.pop_task().0.unwrap(), task));
    assert_eq!(task.pid(), 3);
}

#[test]
fn c7_wake_sets_pid_only_when_blocked_and_enqueues_once() {
    init();
    let handlers = TrapHandlers::<1>::new();
    let task = handler();
    assert!(handlers.register(0, task.to_ptr() as *mut (), 0));
    let ready = Scheduler::new(0);
    handlers.wake(0, 3, |t| ready.push_task(t).unwrap());
    assert_eq!(task.pid(), 3);
    assert_eq!(TaskStateGuard::new(task).state(), TaskState::Ready);
    handlers.wake(0, 4, |_| panic!("duplicate enqueue"));
    assert_eq!(task.pid(), 3);
    assert!(core::ptr::eq(ready.pop_task().0.unwrap(), task));
    TaskStateGuard::new(task).set_state(TaskState::Running);
    handlers.wake(0, 5, |_| panic!("running handler enqueue"));
    assert_eq!(task.pid(), 3);
    assert_eq!(
        TaskStateGuard::new(task).set_action(SchedAction::JustBlock),
        SchedAction::Yield
    );
    assert!(ready.pop_task().0.is_none());
}

#[test]
fn c7_empty_check_and_concurrent_wake_do_not_lose_request() {
    init();
    for _ in 0..16 {
        let handlers = TrapHandlers::<1>::new();
        let task = handler();
        assert!(handlers.register(0, task.to_ptr() as *mut (), 0));
        TaskStateGuard::new(task).set_state(TaskState::Running);
        let queue = TrapWaitQueue::new();
        let ready = Scheduler::new(0);
        let (_, info) = request(0);
        // 查空到真正保存/停车之间到达请求，Running 路径必须留下 Yield。
        assert!(next_or_wait(&queue, task).is_none());
        let barrier = Barrier::new(2);
        thread::scope(|scope| {
            scope.spawn(|| {
                barrier.wait();
                queue.push_trap(info, None, false).unwrap();
                handlers.wake(0, 7, |t| ready.push_task(t).unwrap());
            });
            barrier.wait();
            let guard = TaskStateGuard::new(task);
            let (state, queue_id) = guard.finish(None);
            assert!(queue_id.is_none());
            if state == TaskState::Ready {
                ready.push_task(task).unwrap();
            }
        });
        assert_eq!(TaskStateGuard::new(task).state(), TaskState::Ready);
        assert!(core::ptr::eq(ready.pop_task().0.unwrap(), task));
        assert!(ready.pop_task().0.is_none());
        TaskStateGuard::new(task).set_state(TaskState::Running);
        handle_item(next_or_wait(&queue, task).unwrap(), |_, _| {
            panic!("IRQ has no target")
        });
        assert!(next_or_wait(&queue, task).is_none());
    }
}

#[test]
fn c7_bound_queue_remains_independent_of_running_cpu() {
    init();
    let handlers = TrapHandlers::<2>::new();
    let task = handler();
    assert!(handlers.register(0, task.to_ptr() as *mut (), 0));
    TaskStateGuard::new(task).set_state(TaskState::Running);
    let queues = [TrapWaitQueue::new(), TrapWaitQueue::new()];
    let (first, info) = request(0);
    let (second, other) = request(0);
    queues[0].push_trap(info, None, false).unwrap();
    queues[1].push_trap(other, None, false).unwrap();
    // 模拟由另一宿主线程继续 handler；真实迁移/resched 仍由 C8/OS 验证。
    thread::scope(|scope| {
        scope.spawn(|| {
            let cpu = handlers.cpu_for(task.to_ptr()).unwrap();
            assert_eq!(cpu, 0);
            handle_item(next_or_wait(&queues[cpu], task).unwrap(), |_, _| false);
        });
    });
    assert!(first.deallocated.load(Ordering::Relaxed));
    assert!(!second.deallocated.load(Ordering::Relaxed));
    handle_item(queues[1].pop_trap().unwrap(), |_, _| false);
}

#[test]
fn c7_inline_releases_request_before_publishing_completion() {
    init();
    let shadows = ShadowTasks::<1>::new();
    let ready = Scheduler::new(0);
    let task = MockTask::new(ContextType::Trap).task();
    TaskStateGuard::new(task).set_state(TaskState::Blocked);
    let (mock, info) = request(0);
    handle_item(
        TrapItem {
            trap_info: info,
            task: Some(task),
            is_shadow: false,
        },
        |ptr, shadow| {
            assert!(mock.deallocated.load(Ordering::Relaxed));
            complete(&shadows, ptr, shadow, |t| ready.push_task(t).unwrap())
        },
    );
    assert_eq!(TaskStateGuard::new(task).state(), TaskState::Ready);
    assert!(core::ptr::eq(ready.pop_task().0.unwrap(), task));
    assert!(!complete(&shadows, task.to_ptr(), false, |_| panic!(
        "duplicate enqueue"
    )));
}

#[test]
fn c7_delegated_request_leaves_completion_to_child() {
    init();
    let shadows = ShadowTasks::<1>::new();
    let k = MockTask::new(ContextType::Trap).task();
    assert!(shadows.register(0, k.to_ptr() as *mut ()));
    shadows.begin(0, 1usize as *mut (), 2); // 不透明 U，永不解引用。
    let (mock, info) = request(1);
    handle_item(
        TrapItem {
            trap_info: info,
            task: Some(k),
            is_shadow: true,
        },
        |_, _| panic!("handler completed delegated request"),
    );
    assert!(mock.last_shadow.load(Ordering::Acquire));
    assert!(mock.deallocated.load(Ordering::Relaxed));
    assert_eq!(TaskStateGuard::new(k).state(), TaskState::Blocked);
    // OS 子任务在此模拟为另一宿主线程；调用后不再使用完成指针。
    thread::scope(|scope| {
        scope.spawn(|| {
            k.set_wake_data(42);
            assert!(complete(&shadows, k.to_ptr(), true, |_| panic!(
                "K enqueue"
            )));
        });
    });
    assert_eq!(TaskStateGuard::new(k).state(), TaskState::Ready);
}

#[test]
fn c7_failure_and_invalid_status_release_once_then_panic() {
    init();
    for status in [-1, 2] {
        let (mock, info) = request(status);
        assert!(catch_unwind(AssertUnwindSafe(|| handle_item(
            TrapItem {
                trap_info: info,
                task: None,
                is_shadow: false
            },
            |_, _| panic!("must not complete failure"),
        )))
        .is_err());
        assert!(mock.deallocated.load(Ordering::Relaxed));
    }
}

#[test]
fn c7_completion_checks_identity_state_and_concurrent_publication() {
    init();
    let shadows = ShadowTasks::<1>::new();
    let k = MockTask::new(ContextType::Trap).task();
    assert!(shadows.register(0, k.to_ptr() as *mut ()));
    shadows.begin(0, 1usize as *mut (), 2);
    assert!(!complete(&shadows, k.to_ptr(), false, |_| panic!(
        "K enqueue"
    )));
    assert!(complete(&shadows, k.to_ptr(), true, |_| panic!(
        "K enqueue"
    )));
    assert!(!complete(&shadows, k.to_ptr(), true, |_| panic!(
        "K enqueue"
    )));
    assert!(!complete(&shadows, core::ptr::null(), false, |_| {}));
    let user = MockTask::new(ContextType::Trap);
    user.kernel.store(false, Ordering::Relaxed);
    assert!(!complete(&shadows, user.task().to_ptr(), false, |_| {}));
    assert!(!complete(
        &shadows,
        MockTask::new(ContextType::Thread).task().to_ptr(),
        false,
        |_| {}
    ));
    let mock = MockTask::new(ContextType::Trap);
    let task = mock.task();
    assert!(!complete(&shadows, task.to_ptr(), true, |_| {}));
    for state in [TaskState::Running, TaskState::Ready, TaskState::Exited] {
        TaskStateGuard::new(task).set_state(state);
        assert!(!complete(&shadows, task.to_ptr(), false, |_| panic!(
            "invalid completion"
        )));
    }
    TaskStateGuard::new(task).set_state(TaskState::Blocked);
    let ready = Scheduler::new(0);
    let completed = AtomicUsize::new(0);
    thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                if complete(&shadows, task.to_ptr(), false, |t| {
                    ready.push_task(t).unwrap()
                }) {
                    completed.fetch_add(1, Ordering::Relaxed);
                }
            });
        }
    });
    // 仅验证仍有效对象的重复状态检查，不赋予调用方重复完成的权限。
    assert_eq!(completed.load(Ordering::Relaxed), 1);
    assert!(core::ptr::eq(ready.pop_task().0.unwrap(), task));
    assert!(ready.pop_task().0.is_none());
}
