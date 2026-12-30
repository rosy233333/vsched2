//! C9-01/09 审核：per-CPU idle 登记及任务内部等待循环；不创建 OS Task、不接管调度决策。

use core::sync::atomic::{AtomicPtr, Ordering};
use spin::mutex::SpinMutex;

use crate::{task_state::TaskStateGuard, ContextType, SchedAction, Task, TaskState, TaskVirtImpl};
#[cfg(feature = "vdso_only")]
use crate::{
    current::{self, get_current_task, get_kernel_scheduler},
    main_loop::{kernel_scope, reap_stacks, KernelScope},
    Irq, IrqVirtImpl, SMPVirtImpl, SMP,
};
#[cfg(feature = "vdso_only")]
use vdso_helper::get_vvar_data;

pub(crate) struct IdleTasks<const N: usize> {
    tasks: [AtomicPtr<()>; N],
    registration: SpinMutex<()>,
}

impl<const N: usize> IdleTasks<N> {
    pub(crate) const fn new() -> Self {
        Self {
            tasks: [const { AtomicPtr::new(core::ptr::null_mut()) }; N],
            registration: SpinMutex::new(()),
        }
    }

    // C9-01 审核：调用方保证指针有效、未入队且只串行登记一个角色；不解引用任意异域指针。
    pub(crate) fn register(&self, cpu: usize, ptr: *mut (), disabled_irq: usize) -> bool {
        let Some(slot) = self.tasks.get(cpu) else {
            return false;
        };
        if ptr.is_null() {
            return false;
        }
        let _registration = self.registration.lock();
        if !slot.load(Ordering::Acquire).is_null() || self.contains(ptr) {
            return false;
        }
        let task = unsafe { TaskVirtImpl::from_ptr(ptr) };
        // C9-08 审核：idle 是任务职责，不限定创建入口；Future 可包装同步 idle_entry。
        // 初始 Trap 仍拒绝，登记不负责伪造中断现场；后续按实际保存的现场恢复。
        if !task.is_kernel()
            || task.pid() != 0
            || !matches!(
                task.context_type(),
                ContextType::Thread | ContextType::Coroutine
            )
        {
            return false;
        }
        let guard = TaskStateGuard::new(task);
        if guard.state() != TaskState::Ready {
            return false;
        }
        task.set_irq_state(disabled_irq);
        guard.set_action(SchedAction::JustBlock);
        drop(guard);
        slot.store(ptr, Ordering::Release);
        true
    }

    pub(crate) fn get(&self, cpu: usize) -> *mut () {
        self.tasks
            .get(cpu)
            .map_or(core::ptr::null_mut(), |slot| slot.load(Ordering::Acquire))
    }

    pub(crate) fn contains(&self, ptr: *const ()) -> bool {
        !ptr.is_null()
            && self
                .tasks
                .iter()
                .any(|slot| slot.load(Ordering::Acquire).cast_const() == ptr)
    }

    // C9-02 审核：只取本核专属恢复权；idle 无任何普通队列成员关系。
    pub(crate) fn ready(&self, cpu: usize) -> &'static TaskVirtImpl {
        let ptr = self.get(cpu);
        assert!(!ptr.is_null(), "idle must be registered before scheduling");
        let task = unsafe { TaskVirtImpl::from_ptr(ptr) };
        assert!(task.is_kernel() && task.pid() == 0);
        // C9-08 审核：初次 Coroutine 走 poll，主动让权/中断后分别走 Thread/Trap 恢复。
        assert_eq!(TaskStateGuard::new(task).state(), TaskState::Ready);
        task
    }

    // C9-03 审核：idle 已保存并离栈，Ready 只留本核槽；不调用普通 finish 的阻塞/释放逻辑。
    pub(crate) fn finish_yield(&self, cpu: usize, task: &'static TaskVirtImpl) {
        assert_eq!(
            self.get(cpu).cast_const(),
            task.to_ptr(),
            "idle moved to another CPU"
        );
        let guard = TaskStateGuard::new(task);
        assert_eq!(guard.state(), TaskState::Running);
        assert_eq!(
            guard.set_action(SchedAction::JustBlock),
            SchedAction::Yield,
            "idle must not block or exit"
        );
        guard.set_state(TaskState::Ready);
    }
}

// C9-09 审核：这是 idle 任务的睡前复查，不是另一套任务选择；范围复用调度器的 K 规则。
#[cfg(feature = "vdso_only")]
fn idle_has_work() -> bool {
    // RF-05：池化模式仍受本核绑定 K 限制；只检查本核有资格的内核候选，不为空转唤醒。
    if current::USE_SHADOW_POOL.load(Ordering::Acquire) {
        let cpu = SMPVirtImpl::cpu_id();
        if !current::SHADOW_POOL.bound_ready(cpu).is_null() { return true; }
        if !current::SHADOW_POOL.user_allowed(cpu) {
            return get_kernel_scheduler().has_eligible(|p| current::SHADOW_POOL.eligible(p, false));
        }
        let priority = get_kernel_scheduler().eligible_priority(|p| current::SHADOW_POOL.eligible(p, true));
        return get_vvar_data!(PROCESS_INFO_TABLE)
            .highest_prio_with_kernel(0, get_vvar_data!(RECEIVE_QUEUES), Some(priority)).is_some();
    }
    let ptr = current::SHADOW_TASKS.get(SMPVirtImpl::cpu_id());
    let shadow = (!ptr.is_null()).then(|| unsafe { TaskVirtImpl::from_ptr(ptr) });
    match kernel_scope(shadow) {
        KernelScope::Shadow => true,
        KernelScope::KernelOnly => {
            get_kernel_scheduler().hightest_priority() <= crate::LOWEST_PRIORITY
        }
        KernelScope::Normal => get_vvar_data!(PROCESS_INFO_TABLE)
            .highest_prio_process(0, get_vvar_data!(RECEIVE_QUEUES))
            .is_some(),
    }
}

// C9-03/09 审核：运行在 idle 的实际栈上；仅等待/主动让权，不持资源锁跨等待。
#[cfg(feature = "vdso_only")]
pub(crate) fn idle_loop() -> ! {
    IrqVirtImpl::disable();
    let cpu = SMPVirtImpl::cpu_id();
    assert!(get_vvar_data!(IN_KERNEL)[cpu].load(Ordering::Acquire));
    assert_eq!(
        current::IDLE_TASKS.get(cpu).cast_const(),
        get_current_task().to_ptr()
    );
    loop {
        reap_stacks();
        let sleeping = &get_vvar_data!(IS_SLEEPING)[cpu];
        if !prepare_sleep(sleeping, idle_has_work) {
            // 原位置保存成 Thread；返回本核时由 resume_current_thread 回收并保持 IRQ 关闭。
            crate::api::yield_now();
            continue;
        }
        crate::arch::wait_irqs();
        // C9-10 审核：真实 IRQ 在 trap_entry 开头就清零，不能等本任务恢复才清。
        // 此处仅兜底无 trap 的 WFI 返回；调用前后关 IRQ，下一轮才重新登记睡眠。
        sleeping.store(false, Ordering::Release);
    }
}

// C9-06 审核：先登记再最后复查；有工作撤销登记，否则保持到硬件返回/trap。
// 由调用者保持 IRQ 关闭，闭包不持资源锁到返回之后；SeqCst 屏障不能替代定时唤醒源。
pub(crate) fn prepare_sleep(
    sleeping: &core::sync::atomic::AtomicBool,
    has_work: impl FnOnce() -> bool,
) -> bool {
    sleeping.store(true, Ordering::SeqCst);
    core::sync::atomic::fence(Ordering::SeqCst);
    if has_work() {
        sleeping.store(false, Ordering::Release);
        false
    } else {
        true
    }
}
