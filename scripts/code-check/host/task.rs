//! RF-10：任务接口/状态测试及共用 mock；不是 OS 的寄存器恢复或跨域验证。

use core::{
    sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, AtomicU8, AtomicUsize, Ordering},
    task::Poll,
};
use std::{
    boxed::Box,
    cell::RefCell,
    sync::{Barrier, Once},
    thread,
    vec::Vec,
};

use crate::{block_and_wake::block_queue::BlockQueues, interface::*, task_state::TaskStateGuard};

std::thread_local! {
    // C2-11 审核：断言持锁的是当前测试线程，不仅检查“有别的线程拿着锁”。
    static HELD: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    // R-003 审核：只记录本测试线程的参数，不制造用户映射，不与其它 mock 的 per-CPU 状态耦合。
    static USER_DATA_CALLS: RefCell<Vec<(usize, usize, Option<usize>)>> = const { RefCell::new(Vec::new()) };
}
static INIT: Once = Once::new();

// C3-06 审核：新队列测试复用本文件的 mock，脚本仍统一从一次 cargo test 执行。
#[path = "ready_queue.rs"]
mod ready_queue_tests;

// C6-09 审核：K 测试沿用同一套 Task/TrapInfo vtable，不重复初始化全局 mock。
#[path = "shadow.rs"]
mod shadow_tests;

// C7-08 审核：沿用已注册的 Task/TrapInfo vtable，测试实际 handler/完成辅助函数。
#[path = "trap.rs"]
mod trap_tests;
// C8-12 审核：继续复用 Task/TrapInfo mock；验证循环实际调用的公共核心逻辑。
#[path = "scheduling_loop.rs"]
mod scheduling_loop_tests;
// C9-07 审核：仍复用同一 Task/TrapInfo mock，不为 idle 新建一套接口夹具。
#[path = "idle.rs"]
mod idle_tests;
// C10-07 审核：生命周期测试继续复用现有 Task/队列夹具。
#[path = "process.rs"]
mod process_tests;

// RF-03/04：使用同一组 Task vtable，新增测试仍从原验证入口运行。
#[path = "runtime_task.rs"]
mod runtime_tests;

pub(crate) struct MockTask {
    locked: AtomicBool,
    state: AtomicU8,
    action: AtomicU64,
    kind: ContextType,
    // C6-09 审核：支持验证非内核 K 登记被拒绝；旧测试默认仍为内核任务。
    kernel: AtomicBool,
    // C3-06 审核：复用 C2 TCB mock，只增加只读优先级以覆盖新就绪队列。
    priority: isize,
    pid: AtomicUsize,
    irq: AtomicUsize,
    data: AtomicU64,
    result: AtomicIsize,
    restored: AtomicUsize,
}

impl MockTask {
    pub(crate) fn new(kind: ContextType) -> &'static Self {
        Self::with_priority(kind, HIGHEST_PRIORITY)
    }

    fn with_priority(kind: ContextType, priority: isize) -> &'static Self {
        // 测试进程内保持所有裸任务引用有效；生产环境生命周期仍由 OS 保证。
        Box::leak(Box::new(Self {
            locked: AtomicBool::new(false),
            state: AtomicU8::new(TaskState::Running as u8),
            action: AtomicU64::new(SchedAction::JustBlock.into()),
            kind,
            kernel: AtomicBool::new(true),
            priority,
            pid: AtomicUsize::new(0),
            irq: AtomicUsize::new(0),
            data: AtomicU64::new(0),
            result: AtomicIsize::new(0),
            restored: AtomicUsize::new(0),
        }))
    }

    pub(crate) fn task(&'static self) -> &'static TaskVirtImpl {
        unsafe { TaskVirtImpl::from_ptr(self as *const Self as *const ()) }
    }

    fn address(&self) -> usize {
        self as *const Self as usize
    }
    fn assert_locked(&self) {
        HELD.with(|held| {
            assert!(
                held.borrow().contains(&self.address()),
                "unlocked state/action access"
            )
        });
    }
}

impl Task for MockTask {
    fn state(&self) -> TaskState {
        self.assert_locked();
        match self.state.load(Ordering::Relaxed) {
            0 => TaskState::Ready,
            1 => TaskState::Running,
            2 => TaskState::Blocked,
            3 => TaskState::Exited,
            _ => panic!("invalid mock state"),
        }
    }
    fn set_state(&self, state: TaskState) -> TaskState {
        let old = self.state();
        self.state.store(state as u8, Ordering::Relaxed);
        old
    }
    fn set_action(&self, action: SchedAction) -> SchedAction {
        self.assert_locked();
        SchedAction::try_from(self.action.swap(action.into(), Ordering::Relaxed)).unwrap()
    }
    fn state_lock_acquire(&self) -> *const () {
        HELD.with(|held| {
            assert!(
                !held.borrow().contains(&self.address()),
                "recursive task lock"
            )
        });
        while self
            .locked
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            thread::yield_now();
        }
        HELD.with(|held| held.borrow_mut().push(self.address()));
        self as *const Self as *const ()
    }
    fn state_lock_release(&self, lock: *const ()) {
        self.assert_locked();
        assert_eq!(lock as usize, self.address());
        HELD.with(|held| assert_eq!(held.borrow_mut().pop(), Some(self.address())));
        assert!(self.locked.swap(false, Ordering::Release));
    }
    fn priority(&self) -> isize {
        self.priority
    }
    fn context_type(&self) -> ContextType {
        self.kind
    }
    fn is_kernel(&self) -> bool {
        self.kernel.load(Ordering::Relaxed)
    }
    fn pid(&self) -> usize {
        self.pid.load(Ordering::Relaxed)
    }
    fn set_pid(&self, pid: usize) {
        self.pid.store(pid, Ordering::Relaxed);
    }
    fn resched(&self) {
        assert!(!self.locked.load(Ordering::Relaxed));
    }
    fn restore_thread_context(&self) {
        assert!(!self.locked.load(Ordering::Relaxed));
        assert_eq!(self.kind, ContextType::Thread);
        self.restored.store(1, Ordering::Relaxed);
    }
    fn restore_trap_context(&self) {
        assert!(!self.locked.load(Ordering::Relaxed));
        assert_eq!(self.kind, ContextType::Trap);
        self.restored.store(2, Ordering::Relaxed);
    }
    fn poll(&self, _: &mut core::task::Context<'_>) -> Poll<isize> {
        assert!(!self.locked.load(Ordering::Relaxed));
        Poll::Pending
    }
    fn thread_stack(&self) -> *mut () {
        core::ptr::null_mut()
    }
    fn set_return_value(&self, value: isize) {
        self.result.store(value, Ordering::Relaxed);
    }
    fn set_wake_data(&self, value: u64) {
        self.data.store(value, Ordering::Release);
    }
    fn set_irq_state(&self, state: usize) {
        self.irq.store(state, Ordering::Relaxed);
    }
    fn get_irq_state(&self) -> usize {
        self.irq.load(Ordering::Relaxed)
    }
    fn dealloc(&self) {
        assert!(!self.locked.load(Ordering::Relaxed));
    }
    // RF-09：测试对象保活到进程结束，地址可作为本测试内非零且不复用的任务号。
    fn tid(&self) -> usize {
        self.address()
    }
}

struct MockTrap {
    status: isize,
    // C2-13 审核：复用接口 mock，检查 is_shadow 穿过 vtable 后未丢失。
    last_shadow: AtomicBool,
    deallocated: AtomicBool,
}
impl TrapInfo for MockTrap {
    fn from_task(task: *const ()) -> *const Self {
        assert_eq!(
            unsafe { TaskVirtImpl::from_ptr(task) }.context_type(),
            ContextType::Trap
        );
        Box::leak(Box::new(Self {
            status: 0,
            last_shadow: AtomicBool::new(false),
            deallocated: AtomicBool::new(false),
        }))
    }
    fn handle(&self, _: Option<*const ()>, is_shadow: bool) -> isize {
        // C7-08 审核：业务处理不得携带任何 TaskStateGuard，不只是目标任务的锁。
        HELD.with(|held| assert!(held.borrow().is_empty()));
        self.last_shadow.store(is_shadow, Ordering::Release);
        self.status
    }
    fn dealloc(&self) {
        // C7-08 审核：释放请求也在所有任务状态锁之外。
        HELD.with(|held| assert!(held.borrow().is_empty()));
        assert!(!self.deallocated.swap(true, Ordering::Relaxed));
    }
    // C7-02 审核：同步生产 trait 删除动态工厂，不保留额外的旧 vtable 槽。
}

// R-003 审核：复用现有 vtable 测试框架；返回原地址仅供透传测试，不能代表真实跨域翻译。
struct MockUserData;
impl UserData for MockUserData {
    fn get_user_data(pos: usize, len: usize, vspace: Option<*mut ()>) -> *mut () {
        USER_DATA_CALLS.with(|calls| {
            calls
                .borrow_mut()
                .push((pos, len, vspace.map(|ptr| ptr as usize)));
        });
        pos as *mut ()
    }

    fn get_user_addr(pos: usize, _: usize, _: Option<*mut ()>) -> *mut () {
        pos as *mut ()
    }
}

pub(crate) fn init() {
    INIT.call_once(|| {
        // C2-11 审核：注册全量目标签名，参数顺序还由 vDSO 生成物检查复核。
        init_vtable_Task(
            MockTask::state as *const () as usize,
            MockTask::set_state as *const () as usize,
            MockTask::set_action as *const () as usize,
            MockTask::state_lock_acquire as *const () as usize,
            MockTask::state_lock_release as *const () as usize,
            MockTask::priority as *const () as usize,
            MockTask::context_type as *const () as usize,
            MockTask::is_kernel as *const () as usize,
            MockTask::pid as *const () as usize,
            MockTask::set_pid as *const () as usize,
            MockTask::resched as *const () as usize,
            MockTask::restore_thread_context as *const () as usize,
            MockTask::restore_trap_context as *const () as usize,
            MockTask::poll as *const () as usize,
            MockTask::thread_stack as *const () as usize,
            MockTask::set_return_value as *const () as usize,
            MockTask::set_wake_data as *const () as usize,
            MockTask::set_irq_state as *const () as usize,
            MockTask::get_irq_state as *const () as usize,
            MockTask::dealloc as *const () as usize,
            MockTask::tid as *const () as usize, // RF-09：追加第 21 槽，保持原槽顺序。
        );
        // C7-02 审核：删除第四项动态工厂，生成的 vtable 必须同步重建。
        init_vtable_TrapInfo(
            MockTrap::from_task as *const () as usize,
            MockTrap::handle as *const () as usize,
            MockTrap::dealloc as *const () as usize,
        );
        // R-003 审核：只初始化一次，参数顺序与 UserData 原有接口一致。
        init_vtable_UserData(
            MockUserData::get_user_data as *const () as usize,
            MockUserData::get_user_addr as *const () as usize,
        );
    });
}

#[test]
fn task_tid_is_stable_and_uses_the_task_vtable() {
    init();
    let first = MockTask::new(ContextType::Coroutine).task();
    let second = MockTask::new(ContextType::Thread).task();
    let tid = first.tid();
    assert_ne!(tid, 0);
    assert_ne!(tid, second.tid());
    first.set_pid(3);
    assert_eq!(first.tid(), tid, "execution pid must not change task identity");
}

#[test]
fn r003_user_data_preserves_current_and_explicit_vspace() {
    init();
    let data = 0x1234_usize;
    let mut address_space = 0_u8;
    let vspace = (&mut address_space as *mut u8).cast::<()>();
    USER_DATA_CALLS.with(|calls| calls.borrow_mut().clear());
    // R-003 审核：未初始化 SMP/CURRENT_VSPACE 也可透传 None，不再读取 pid 来伪造指针。
    for target in [None, Some(vspace)] {
        let result = unsafe { crate::current::get_user_data(&data, target) };
        assert!(core::ptr::eq(result, &data));
    }
    USER_DATA_CALLS.with(|calls| {
        assert_eq!(
            *calls.borrow(),
            [
                (
                    &data as *const usize as usize,
                    core::mem::size_of::<usize>(),
                    None
                ),
                (
                    &data as *const usize as usize,
                    core::mem::size_of::<usize>(),
                    Some(vspace as usize)
                ),
            ]
        );
    });
}

#[test]
fn c2_interfaces_and_restore_signatures() {
    init();
    for kind in [
        ContextType::Thread,
        ContextType::Coroutine,
        ContextType::Trap,
    ] {
        let mock = MockTask::new(kind);
        let task = mock.task();
        assert_eq!(task.context_type(), kind);
        task.set_wake_data(0x1234_5678_9abc_def0);
        assert_eq!(mock.data.load(Ordering::Acquire), 0x1234_5678_9abc_def0);
        task.set_irq_state(usize::MAX);
        assert_eq!(task.get_irq_state(), usize::MAX);
        match kind {
            ContextType::Thread => task.restore_thread_context(),
            ContextType::Trap => task.restore_trap_context(),
            ContextType::Coroutine => (),
        }
        assert_eq!(
            mock.restored.load(Ordering::Relaxed),
            match kind {
                ContextType::Thread => 1,
                ContextType::Trap => 2,
                _ => 0,
            }
        );
    }
    let task = MockTask::new(ContextType::Trap).task();
    let info = unsafe {
        TrapInfoVirtImpl::from_ptr(TrapInfoVirtImpl::from_task(task.to_ptr()) as *const ())
    };
    assert_eq!(info.handle(Some(task.to_ptr()), false), 0);
    info.dealloc();
    for status in [-1, 0, 1] {
        let mock = MockTrap {
            status,
            last_shadow: AtomicBool::new(false),
            deallocated: AtomicBool::new(false),
        };
        let info = unsafe { TrapInfoVirtImpl::from_ptr(&mock as *const MockTrap as *const ()) };
        for is_shadow in [false, true] {
            assert_eq!(info.handle(None, is_shadow), status);
            assert_eq!(mock.last_shadow.load(Ordering::Acquire), is_shadow);
        }
    }
    // C7-02 审核：固定 handler 不再通过 TrapInfo 构造，登记行为由 C7 用例覆盖。
}

#[test]
fn c2_action_handoff_and_lock_release() {
    init();
    // C2-12 审核：JustBlock 对线程合法；交接不再需要 coroutine 参数。
    let mock = MockTask::new(ContextType::Thread);
    let task = mock.task();
    for (action, result, expected) in [
        (SchedAction::Yield, None, (TaskState::Ready, None)),
        (SchedAction::Block(7), None, (TaskState::Blocked, Some(7))),
        (SchedAction::Exit, None, (TaskState::Exited, None)),
        (SchedAction::JustBlock, None, (TaskState::Blocked, None)),
        (SchedAction::Block(7), Some(42), (TaskState::Exited, None)),
    ] {
        let guard = TaskStateGuard::new(task);
        guard.set_state(TaskState::Running);
        guard.set_action(action);
        assert_eq!(guard.finish(result), expected);
        assert_eq!(guard.state(), expected.0);
        assert_eq!(
            guard.set_action(SchedAction::JustBlock),
            SchedAction::JustBlock
        );
        drop(guard);
        assert!(!mock.locked.load(Ordering::Relaxed));
    }
    assert_eq!(mock.result.load(Ordering::Relaxed), 42);
    let panic = std::panic::catch_unwind(|| {
        let guard = TaskStateGuard::new(task);
        assert_eq!(guard.state(), TaskState::Exited);
        // 保留原 guard 提前退出的验证，但不再把线程 JustBlock 当作错误。
        panic!("test guard cleanup during unwind");
    });
    assert!(panic.is_err());
    assert!(!mock.locked.load(Ordering::Relaxed));
}

#[test]
fn c2_external_wait_preserves_early_and_late_wakes() {
    init();
    // C2-12 审核：复用状态锁 mock，覆盖准备 -> 提前通知 -> 交接和先阻塞再通知。
    for kind in [ContextType::Thread, ContextType::Coroutine] {
        let task = MockTask::new(kind).task();
        TaskStateGuard::new(task).prepare_wait();
        assert!(!TaskStateGuard::new(task).notify());
        let guard = TaskStateGuard::new(task);
        assert_eq!(guard.finish(None), (TaskState::Ready, None));
        assert!(!guard.notify());
        guard.set_state(TaskState::Running);
        guard.set_action(SchedAction::Yield); // 上一周期未停车，留下的通知。
        guard.prepare_wait(); // 在新 Waker 对外登记前清理旧 action。
        assert_eq!(guard.finish(None), (TaskState::Blocked, None));
        drop(guard);
        assert!(TaskStateGuard::new(task).notify());
        assert!(!TaskStateGuard::new(task).notify());
        assert_eq!(TaskStateGuard::new(task).state(), TaskState::Ready);
    }
}

#[test]
fn c2_early_and_duplicate_notification() {
    init();
    let task = MockTask::new(ContextType::Coroutine).task();
    let guard = TaskStateGuard::new(task);
    assert!(!guard.notify());
    assert_eq!(guard.finish(None).0, TaskState::Ready);
    assert!(!guard.notify()); // 已 Ready，不再入队。
    guard.set_state(TaskState::Blocked);
    assert!(guard.notify());
    assert!(!guard.notify());
    guard.set_state(TaskState::Running);
    guard.set_action(SchedAction::Exit);
    assert!(!guard.notify());
    assert_eq!(guard.finish(None).0, TaskState::Exited);
    assert!(!guard.notify());
}

#[test]
fn c2_pending_racing_with_wake_publishes_once() {
    init();
    for _ in 0..128 {
        let task = MockTask::new(ContextType::Coroutine).task();
        let barrier = Barrier::new(2);
        let published = AtomicUsize::new(0);
        thread::scope(|scope| {
            scope.spawn(|| {
                barrier.wait();
                let guard = TaskStateGuard::new(task);
                if guard.notify() {
                    published.fetch_add(1, Ordering::Relaxed);
                }
            });
            barrier.wait();
            let guard = TaskStateGuard::new(task);
            if guard.finish(None).0 == TaskState::Ready {
                published.fetch_add(1, Ordering::Relaxed);
            }
        });
        assert_eq!(TaskStateGuard::new(task).state(), TaskState::Ready);
        assert_eq!(published.load(Ordering::Relaxed), 1);
    }
}

#[test]
fn c2_block_registration_racing_with_notification() {
    init();
    let queues = BlockQueues::new();
    let id = queues.alloc().unwrap();
    for _ in 0..128 {
        let task = MockTask::new(ContextType::Thread).task();
        let barrier = Barrier::new(2);
        let published = AtomicUsize::new(0);
        thread::scope(|scope| {
            scope.spawn(|| {
                barrier.wait();
                if let Some(woken) = queues.get(id).unwrap().unpark_one() {
                    let guard = TaskStateGuard::new(woken);
                    assert_eq!(guard.state(), TaskState::Blocked);
                    assert!(guard.notify());
                    published.fetch_add(1, Ordering::Relaxed);
                }
            });
            barrier.wait();
            let guard = TaskStateGuard::new(task);
            guard.set_action(SchedAction::Block(id));
            guard.finish(None);
            if !queues.block_or_resume(id, task, &guard) {
                published.fetch_add(1, Ordering::Relaxed);
            }
        });
        assert_eq!(TaskStateGuard::new(task).state(), TaskState::Ready);
        assert_eq!(published.load(Ordering::Relaxed), 1);
        assert_eq!(queues.get(id).unwrap().len(), 0);
    }
}

#[test]
fn c2_wake_all_snapshot_excludes_late_waiters() {
    init();
    let queues = BlockQueues::new();
    let id = queues.alloc().unwrap();
    let queue = queues.get(id).unwrap();
    let first = MockTask::new(ContextType::Thread).task();
    let second = MockTask::new(ContextType::Thread).task();
    let late = MockTask::new(ContextType::Thread).task();
    for task in [first, second] {
        let guard = TaskStateGuard::new(task);
        assert!(queues.block_or_resume(id, task, &guard));
    }
    let mut inserted = false;
    assert_eq!(
        queue.notify_all(false, |task| {
            assert!(TaskStateGuard::new(task).notify());
            if !inserted {
                inserted = true;
                assert!(queues.block_or_resume(id, late, &TaskStateGuard::new(late)));
            }
        }),
        2
    );
    assert_eq!(queue.len(), 1);
    assert!(core::ptr::eq(queue.unpark_one().unwrap(), late));
    assert!(TaskStateGuard::new(late).notify());
    assert_eq!(
        queue.notify_all(true, |_| panic!("queue should be empty")),
        0
    );
    let task = MockTask::new(ContextType::Thread).task();
    assert!(!queues.block_or_resume(id, task, &TaskStateGuard::new(task)));
    assert!(queue.unpark_one().is_none());
}

#[test]
fn c2_full_and_targeted_block_queue() {
    init();
    let queues = BlockQueues::new();
    let id = queues.alloc().unwrap();
    let mut tasks = Vec::new();
    for _ in 0..BLOCK_QUEUE_SIZE {
        let task = MockTask::new(ContextType::Thread).task();
        assert!(queues.block_or_resume(id, task, &TaskStateGuard::new(task)));
        tasks.push(task);
    }
    let extra = MockTask::new(ContextType::Thread).task();
    assert!(!queues.block_or_resume(id, extra, &TaskStateGuard::new(extra)));
    let queue = queues.get(id).unwrap();
    assert_eq!(queue.len(), BLOCK_QUEUE_SIZE);
    assert!(queue.unpark_task(tasks[0]));
    assert!(!queue.unpark_task(tasks[0]));
    assert!(TaskStateGuard::new(tasks[0]).notify());
    assert_eq!(
        queue.notify_all(false, |task| {
            assert!(TaskStateGuard::new(task).notify());
        }),
        BLOCK_QUEUE_SIZE - 1
    );
    assert!(queues.free(id));
}

#[test]
fn r009_reallocated_queue_does_not_inherit_notifications_or_permanent_release() {
    init();
    for permanent in [false, true] {
        let queues = BlockQueues::new();
        let id = queues.alloc().unwrap();
        let queue = queues.get(id).unwrap();
        // R-009 审核：分别留下缓存通知和永久放行，旧 free 会把二者带给下一任使用者。
        if permanent {
            assert_eq!(queue.notify_all(true, |_| panic!("unexpected waiter")), 0);
        } else {
            assert!(queue.unpark_one().is_none());
            assert!(queue.unpark_one().is_none());
        }
        assert!(queues.free(id));
        assert!(!queues.free(id));
        assert_eq!(queues.alloc(), Some(id));
        let task = MockTask::new(ContextType::Thread).task();
        assert!(queues.block_or_resume(id, task, &TaskStateGuard::new(task)));
        assert_eq!(queues.get(id).unwrap().len(), 1);
        assert!(queues.get(id).unwrap().unpark_task(task));
        assert!(TaskStateGuard::new(task).notify());
        assert!(queues.free(id));
    }
}

#[test]
fn r009_free_rejects_live_waiters_and_invalid_ids() {
    init();
    let queues = BlockQueues::new();
    assert!(!queues.free(u32::MAX));
    let id = queues.alloc().unwrap();
    let task = MockTask::new(ContextType::Thread).task();
    assert!(queues.block_or_resume(id, task, &TaskStateGuard::new(task)));
    // R-009 审核：失败不能重置仍有等待者的通知数，否则下一次 wake 会丢失队列关系。
    assert!(!queues.free(id));
    let queue = queues.get(id).unwrap();
    assert_eq!(queue.len(), 1);
    assert!(core::ptr::eq(queue.unpark_one().unwrap(), task));
    assert!(TaskStateGuard::new(task).notify());
    assert!(queues.free(id));
}

#[test]
fn c5_receive_entry_can_use_existing_early_and_late_wake_handoff() {
    // C5-07 审核：复用 C2 的本域 Task/状态锁 mock，只走查 C8 将使用的交接顺序。
    // 这里手工消费接收条目，不表示生产 uschedule 已实现搬运，也不模拟跨地址空间映射。
    use crate::schedule::receive_queue::{ReceiveEntry, ReceiveQueue};
    init();
    for already_blocked in [false, true] {
        let mock = MockTask::new(ContextType::Thread);
        let task = mock.task();
        TaskStateGuard::new(task).prepare_wait();
        if already_blocked {
            assert_eq!(TaskStateGuard::new(task).finish(None).0, TaskState::Blocked);
        }
        let queue = ReceiveQueue::new();
        queue
            .try_push(
                ReceiveEntry {
                    task: task.to_ptr() as *mut (),
                    data: 42,
                    epoch: 0,
                },
                HIGHEST_PRIORITY,
            )
            .unwrap();
        let notification = queue.try_consumer().unwrap().try_pop().unwrap();
        let target = unsafe { TaskVirtImpl::from_ptr(notification.task) };
        target.set_wake_data(notification.data);
        let guard = TaskStateGuard::new(target);
        assert_eq!(guard.notify(), already_blocked);
        if !already_blocked {
            assert_eq!(guard.finish(None).0, TaskState::Ready);
        }
        assert_eq!(guard.state(), TaskState::Ready);
        assert!(!guard.notify());
        assert_eq!(mock.data.load(Ordering::Acquire), 42);
        assert!(queue.is_drained());
    }
}
