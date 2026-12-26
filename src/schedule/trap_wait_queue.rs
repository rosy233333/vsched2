//! C3-03 审核：trap 队列是内核私有 per-CPU 资源，不是事件源，也不属于 Scheduler。
//! 依据：trap 设计 Q-071、C0 C3；handler 登记及唤醒在 C7 接入。

use heapless::Deque;
use spin::mutex::Mutex;

#[cfg(any(feature = "vdso_only", test))]
use crate::{task_state::TaskStateGuard, ContextType, Task, TaskState, TrapInfo};
use crate::{TaskVirtImpl, TrapInfoVirtImpl, TRAP_WAIT_QUEUE_SIZE};

// C6-04 审核：Q-071/B2 E-04；不依赖处理时的 cpu_id 猜测任务是否为 K。
#[derive(Debug)]
pub(crate) struct TrapItem {
    pub(crate) trap_info: &'static TrapInfoVirtImpl,
    pub(crate) task: Option<&'static TaskVirtImpl>,
    pub(crate) is_shadow: bool,
}

pub(crate) struct TrapWaitQueue {
    queue: Mutex<Deque<TrapItem, TRAP_WAIT_QUEUE_SIZE>>,
}

impl TrapWaitQueue {
    pub(crate) const fn new() -> Self {
        Self {
            queue: Mutex::new(Deque::new()),
        }
    }

    pub(crate) fn push_trap(
        &self,
        trap_info: &'static TrapInfoVirtImpl,
        task: Option<&'static TaskVirtImpl>,
        is_shadow: bool,
    ) -> Result<(), TrapItem> {
        // C3-03 审核：不操作 Task/优先级；失败归还原条目，trap 入口按既定契约 panic。
        self.queue.lock().push_back(TrapItem {
            trap_info,
            task,
            is_shadow,
        })
    }

    pub(crate) fn pop_trap(&self) -> Option<TrapItem> {
        // 消费者在解锁后处理请求，不持队列锁调用 handle 或任务状态接口。
        self.queue.lock().pop_front()
    }

    // C6-05/06 审核：OS 已完成保存/离栈；from_task、状态和请求发布在同一状态临界区。
    // 同步任务先 Blocked 再发布；内核中断先捕获信息/发布请求，再直接放入就绪队列。
    #[cfg(any(feature = "vdso_only", test))]
    pub(crate) fn submit_saved(
        &self,
        task: &'static TaskVirtImpl,
        is_shadow: bool,
        interrupt: bool,
        // C9-04 审核：内核专属 idle 只捕获无目标中断快照，Ready 不发布到普通队列。
        is_idle: bool,
        publish_ready: impl FnOnce(&'static TaskVirtImpl),
    ) {
        assert!(
            !is_idle || (!is_shadow && interrupt),
            "idle fault must be handled by OS"
        );
        assert!(task.is_kernel() && task.context_type() == ContextType::Trap);
        let guard = TaskStateGuard::new(task);
        assert_eq!(
            guard.state(),
            if is_shadow {
                TaskState::Blocked
            } else {
                TaskState::Running
            }
        );
        if !is_shadow && !interrupt {
            guard.set_state(TaskState::Blocked);
        }
        let ptr = TrapInfoVirtImpl::from_task(task.to_ptr());
        assert!(!ptr.is_null(), "TrapInfo::from_task returned null");
        let trap_info = unsafe { TrapInfoVirtImpl::from_ptr(ptr.cast()) };
        self.push_trap(
            trap_info,
            if is_shadow || !interrupt {
                Some(task)
            } else {
                None
            },
            is_shadow,
        )
        .expect("TrapWaitQueue is full");
        if !is_shadow && interrupt {
            guard.set_state(TaskState::Ready);
            if !is_idle {
                publish_ready(task);
            }
        }
        // C7-07 审核：submit 返回释放状态锁后，trap_entry 再唤醒固定 handler；避免双任务锁。
    }
}
