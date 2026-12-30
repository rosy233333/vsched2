//! C6-03 审核：Q-058/Q-072 的内核私有 per-CPU K；不访问用户 TCB，不放入 VVAR。
//! 只保存登记对象及一次 trap 的交接信息，处理/完成由 C7、选择由 C8 接入。

use core::sync::atomic::{AtomicPtr, Ordering};
use spin::mutex::SpinMutex;

use crate::{task_state::TaskStateGuard, ContextType, Task, TaskState, TaskVirtImpl, PROCESS_NUM};

/// RF-08：旧绑定协议的单核槽；task 是内核 K，user 只保存原用户身份值，不能在内核解引用。
/// 槽位与 CPU 一一对应；运行状态在 K 的状态锁下维护，槽内不另造一套任务状态。
struct ShadowSlot {
    /// OS 创建并登记的内核 K；保存区属于它，登记后保活到 CPU 停止。
    task: AtomicPtr<()>,
    /// 本次 trap 前的 CURRENT_TASK 值；可能为空/过渡值，不能据它推断可修改某个 U。
    user: AtomicPtr<()>,
    // C8-04 审核：旧 C6 回收槽保留供后续审核；活跃路径已统一用本域 StackHandler.retired_stack。
    retired_stack: AtomicPtr<()>,
}

impl ShadowSlot {
    const fn new() -> Self {
        Self {
            task: AtomicPtr::new(core::ptr::null_mut()),
            user: AtomicPtr::new(core::ptr::null_mut()),
            retired_stack: AtomicPtr::new(core::ptr::null_mut()),
        }
    }
}

/// RF-08：原 per-CPU 绑定 K 登记表。新池化协议在 pool.rs，二者不混合登记。
pub(crate) struct ShadowTasks<const N: usize> {
    slots: [ShadowSlot; N],
    // C6-01 审核：只保护启动登记/跨 CPU 去重；trap/完成/恢复均不等待这把注册锁。
    registration: SpinMutex<()>,
}

impl<const N: usize> ShadowTasks<N> {
    pub(crate) const fn new() -> Self {
        Self {
            slots: [const { ShadowSlot::new() }; N],
            registration: SpinMutex::new(()),
        }
    }

    pub(crate) fn register(&self, cpu: usize, ptr: *mut ()) -> bool {
        let Some(slot) = self.slots.get(cpu) else {
            return false;
        };
        if ptr.is_null() {
            return false;
        }
        let _registration = self.registration.lock();
        if !slot.task.load(Ordering::Acquire).is_null()
            || self
                .slots
                .iter()
                .any(|other| other.task.load(Ordering::Acquire) == ptr)
        {
            return false;
        }
        // C6-01 审核：调用方提供有效、未入队且无并发使用的内核对象，不能验证任意裸地址。
        let task = unsafe { TaskVirtImpl::from_ptr(ptr) };
        // C8-09 审核：初始入口不被执行，登记无需伪造 Trap 现场；真正 begin 时再检查已保存的 Trap。
        if !task.is_kernel() {
            return false;
        }
        let guard = TaskStateGuard::new(task);
        if guard.state() == TaskState::Exited {
            return false;
        }
        guard.set_state(TaskState::Running);
        drop(guard);
        slot.task.store(ptr, Ordering::Release);
        true
    }

    pub(crate) fn get(&self, cpu: usize) -> *mut () {
        self.slots.get(cpu).map_or(core::ptr::null_mut(), |slot| {
            slot.task.load(Ordering::Acquire)
        })
    }

    // C7-04 审核：跨核完成按登记指针识别 K，不能用完成方的 cpu_id；不读取 U。
    pub(crate) fn contains(&self, task: *const ()) -> bool {
        !task.is_null()
            && self
                .slots
                .iter()
                .any(|slot| slot.task.load(Ordering::Acquire).cast_const() == task)
    }

    // C10-05 审核：K 是内核对象，只获取短内核状态锁；不碰用户 TCB。
    // 注销方已停止涉及目标进程的执行/完成；Running 的旧 pid 不代表仍持有用户现场。
    pub(crate) fn has_active_process(&self, pid: usize) -> bool {
        self.slots.iter().any(|slot| {
            let ptr = slot.task.load(Ordering::Acquire);
            if ptr.is_null() {
                return false;
            }
            let task = unsafe { TaskVirtImpl::from_ptr(ptr) };
            let guard = TaskStateGuard::new(task);
            task.pid() == pid && guard.state() != TaskState::Running
        })
    }

    // C6-05 审核：OS 已把上下文保存到 K；U 可能正在调度器中，绝不解引用/修改其状态。
    pub(crate) fn begin(&self, cpu: usize, user: *mut (), pid: usize) -> &'static TaskVirtImpl {
        assert!(
            pid > 0 && pid < PROCESS_NUM,
            "invalid interrupted user environment"
        );
        let ptr = self.get(cpu);
        assert!(
            !ptr.is_null() && ptr != user,
            "shadow task is missing or aliases U"
        );
        let task = unsafe { TaskVirtImpl::from_ptr(ptr) };
        assert!(task.is_kernel() && task.context_type() == ContextType::Trap);
        let guard = TaskStateGuard::new(task);
        assert_eq!(
            guard.state(),
            TaskState::Running,
            "previous shadow trap has not finished"
        );
        let slot = &self.slots[cpu];
        assert!(
            slot.user.load(Ordering::Acquire).is_null(),
            "shadow task still owns U"
        );
        task.set_pid(pid);
        slot.user.store(user, Ordering::Release);
        guard.set_state(TaskState::Blocked);
        task
    }

    // C8-09 审核：K 自带完整现场；调用者准备地址空间和合法内核恢复载体，不依赖旧预保存帧。
    pub(crate) fn resume(
        &self,
        cpu: usize,
        current: &AtomicPtr<()>,
        in_kernel: &core::sync::atomic::AtomicBool,
    ) -> &'static TaskVirtImpl {
        let ptr = self.get(cpu);
        assert!(
            !ptr.is_null() && current.load(Ordering::Acquire) == ptr,
            "CURRENT_TASK must select K"
        );
        let task = unsafe { TaskVirtImpl::from_ptr(ptr) };
        let guard = TaskStateGuard::new(task);
        assert_eq!(guard.state(), TaskState::Ready, "shadow trap is not ready");
        let user = self.slots[cpu]
            .user
            .swap(core::ptr::null_mut(), Ordering::AcqRel);
        // C8-01/09 审核：用户调度过程的 CURRENT_TASK 可为空；只恢复原始身份值。
        guard.set_state(TaskState::Running);
        current.store(user, Ordering::Release);
        // 内核仍关中断，下一条非局部恢复返回用户；不能此处调用 Irq::restore 提前开中断。
        in_kernel.store(false, Ordering::Release);
        drop(guard);
        task
    }

    pub(crate) fn retire_stack(&self, cpu: usize, stack: *mut ()) {
        // C6-08 审核：每核最多挂一条，必须在下一次 trap 已离栈后先回收，不能覆盖泄漏。
        assert!(!stack.is_null());
        assert!(
            self.slots[cpu]
                .retired_stack
                .compare_exchange(
                    core::ptr::null_mut(),
                    stack,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok(),
            "unreclaimed shadow return stack"
        );
    }

    pub(crate) fn take_retired_stack(&self, cpu: usize) -> *mut () {
        self.slots[cpu]
            .retired_stack
            .swap(core::ptr::null_mut(), Ordering::AcqRel)
    }
}
