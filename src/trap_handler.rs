//! C7-01～06 审核：固定 handler 的登记、等待和完成责任；依据 trap I-01～I-08/Q-078。
//! 这里只处理内核对象，不进入 VVAR；OS 负责请求内容、子服务任务和对象存活期。

use core::sync::atomic::{AtomicPtr, Ordering};
use spin::mutex::SpinMutex;

use crate::{
    schedule::trap_wait_queue::{TrapItem, TrapWaitQueue},
    shadow::ShadowTasks,
    task_state::TaskStateGuard,
    ContextType, SchedAction, Task, TaskState, TaskVirtImpl, TrapInfo, HIGHEST_PRIORITY,
    LOWEST_PRIORITY,
};

// C7-01 审核：启动登记后指针不再撤销；反查固定队列归属，不根据运行 CPU 重新绑定。
pub(crate) struct TrapHandlers<const N: usize> {
    tasks: [AtomicPtr<()>; N],
    registration: SpinMutex<()>,
}

impl<const N: usize> TrapHandlers<N> {
    pub(crate) const fn new() -> Self {
        Self {
            tasks: [const { AtomicPtr::new(core::ptr::null_mut()) }; N],
            registration: SpinMutex::new(()),
        }
    }

    pub(crate) fn get(&self, cpu: usize) -> *mut () {
        self.tasks
            .get(cpu)
            .map_or(core::ptr::null_mut(), |slot| slot.load(Ordering::Acquire))
    }

    pub(crate) fn cpu_for(&self, task: *const ()) -> Option<usize> {
        if task.is_null() {
            return None;
        }
        self.tasks
            .iter()
            .position(|slot| slot.load(Ordering::Acquire).cast_const() == task)
    }

    pub(crate) fn register(&self, cpu: usize, ptr: *mut (), irq_state: usize) -> bool {
        let Some(slot) = self.tasks.get(cpu) else {
            return false;
        };
        if ptr.is_null() {
            return false;
        }
        let _registration = self.registration.lock();
        if !slot.load(Ordering::Acquire).is_null() || self.cpu_for(ptr).is_some() {
            return false;
        }
        // C7-01 审核：只接受 OS 新建的内核任务；裸地址真实性/未入队由调用方保证。
        let task = unsafe { TaskVirtImpl::from_ptr(ptr) };
        // C7-10 审核：task-model「任务上下文」/1af1c07 允许同步函数包在 Future 入口中；
        // 第一次 poll 调用同步 handler，等待时 resched 保存 Thread，以后恢复原函数栈。
        if !task.is_kernel()
            || !matches!(
                task.context_type(),
                ContextType::Thread | ContextType::Coroutine
            )
        {
            return false;
        }
        // C7-09 审核：沿用 ReadyQueue 的优先级范围，非法登记立即拒绝；不能等首次唤醒才 panic。
        // 当前对象尚未共享；失败不修改状态、action、IRQ 或登记槽。
        if !(HIGHEST_PRIORITY..=LOWEST_PRIORITY).contains(&task.priority()) {
            return false;
        }
        let guard = TaskStateGuard::new(task);
        if !matches!(guard.state(), TaskState::Ready | TaskState::Blocked) {
            return false;
        }
        task.set_irq_state(irq_state);
        guard.set_action(SchedAction::JustBlock);
        guard.set_state(TaskState::Blocked);
        drop(guard);
        slot.store(ptr, Ordering::Release);
        true
    }

    // C7-05 审核：提交者先释放原任务/队列锁，再取 handler 状态锁；不改正在运行的 pid。
    pub(crate) fn wake(
        &self,
        cpu: usize,
        pid: usize,
        publish_ready: impl FnOnce(&'static TaskVirtImpl),
    ) {
        let ptr = self.get(cpu);
        assert!(
            !ptr.is_null(),
            "trap handler is not registered for this CPU"
        );
        let task = unsafe { TaskVirtImpl::from_ptr(ptr) };
        let guard = TaskStateGuard::new(task);
        if guard.state() == TaskState::Blocked {
            task.set_pid(pid);
        }
        assert_ne!(guard.state(), TaskState::Exited, "trap handler exited");
        if guard.notify() {
            publish_ready(task);
        }
    }
}

// C7-05 审核：状态锁覆盖“准备等待→查空”；发布者不持队列锁等待状态锁。
// 查空后到 resched 前到达的通知写 Yield，交接就绪而非错误阻塞；不持锁跨 resched。
pub(crate) fn next_or_wait(
    queue: &TrapWaitQueue,
    handler: &'static TaskVirtImpl,
) -> Option<TrapItem> {
    let guard = TaskStateGuard::new(handler);
    guard.prepare_wait();
    queue.pop_trap()
}

// C7-04 审核：先写完结果，再以目标状态锁发布 Ready；普通任务与 K 的入队规则不同。
// is_shadow 必须与登记一致，不以完成 CPU 猜测归属；不提供跨请求的旧完成凭据识别。
pub(crate) fn complete<const N: usize>(
    shadows: &ShadowTasks<N>,
    ptr: *const (),
    is_shadow: bool,
    publish_ready: impl FnOnce(&'static TaskVirtImpl),
) -> bool {
    if ptr.is_null() || shadows.contains(ptr) != is_shadow {
        return false;
    }
    let task = unsafe { TaskVirtImpl::from_ptr(ptr) };
    if !task.is_kernel() || task.context_type() != ContextType::Trap {
        return false;
    }
    let guard = TaskStateGuard::new(task);
    if guard.state() != TaskState::Blocked {
        return false;
    }
    guard.set_state(TaskState::Ready);
    if !is_shadow {
        publish_ready(task);
    }
    true
}

// C7-06 审核：取出条目后才处理，不持队列/状态锁；返回 1 后不再使用完成目标。
// B2 R-04 保持原 TrapInfo 恰好释放一次；委派方须先移走/复制子任务所需数据。
pub(crate) fn handle_item(item: TrapItem, complete_task: impl FnOnce(*const (), bool) -> bool) {
    let TrapItem {
        trap_info,
        task,
        is_shadow,
    } = item;
    let result = trap_info.handle(task.map(TaskVirtImpl::to_ptr), is_shadow);
    trap_info.dealloc();
    match result {
        0 => {
            if let Some(task) = task {
                // 发布后原任务可以立即恢复/退出，不再访问其指针。
                let _ = complete_task(task.to_ptr(), is_shadow);
            }
        }
        1 => {} // 子服务任务已接管完成责任，甚至可能已在其它核完成。
        _ => panic!("TrapInfo::handle failed or returned an invalid status: {result}"),
    }
}
