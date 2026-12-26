//! C9-01 审核：D-006 的内核私有 per-CPU idle 登记；只保存稳定对象，不创建 OS Task。

use core::sync::atomic::{AtomicPtr, Ordering};
use spin::mutex::SpinMutex;

use crate::{task_state::TaskStateGuard, ContextType, SchedAction, Task, TaskState, TaskVirtImpl};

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
        if !task.is_kernel() || task.pid() != 0 || task.context_type() != ContextType::Thread {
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
        assert!(matches!(
            task.context_type(),
            ContextType::Thread | ContextType::Trap
        ));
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
