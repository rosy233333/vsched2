//! C5-08 审核：通信 I-09 的 VVAR 共享等待；一个批处理端点对应一个服务任务。
//! 这里只操作标量和不透明 task，绝不调用异域 Task，也不存私有堆缓冲区。

use core::sync::atomic::{AtomicBool, Ordering};
use spin::mutex::Mutex;

use crate::{HIGHEST_PRIORITY, LOWEST_PRIORITY, PROCESS_NUM, SHARED_BLOCK_QUEUE_NUM};

/// C5-09 审核：复用 Block(u32)，最高位区分共享/本地队列号，MAX 仍为无效号。
pub(crate) const SHARED_QUEUE_BIT: u32 = 1 << 31;

pub(crate) const fn is_shared(id: u32) -> bool {
    id & SHARED_QUEUE_BIT != 0
}

/// 只由所属用户域构造；发送者复制标识，不解释 task 的内容。
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct SharedWaiter {
    pid: usize,
    task: *mut (),
    priority: isize,
}

// C5-08 审核：跨核只转交指针值，不解引用或操作其引用计数；生命周期由通信侧保证。
unsafe impl Send for SharedWaiter {}

impl SharedWaiter {
    pub(crate) fn new(pid: usize, task: *mut (), priority: isize) -> Option<Self> {
        (pid > 0
            && pid < PROCESS_NUM
            && !task.is_null()
            && (HIGHEST_PRIORITY..=LOWEST_PRIORITY).contains(&priority))
        .then_some(Self {
            pid,
            task,
            priority,
        })
    }
}

/// C5-11 审核：失败投递的唯一凭据。仅在调用方本地保存，不是 VVAR 内部指针。
/// 不得复制、丢弃非空凭据或重新通知同一条消息；成功重试会将其清空。
#[repr(C)]
#[must_use = "待投递唤醒必须保留并重试，不能静默丢弃"]
pub struct PendingSharedWake {
    id: u32,
    waiter: SharedWaiter,
    data: u64,
}

impl PendingSharedWake {
    /// 初始化输出参数；空凭据不占用共享队列。
    pub const fn empty() -> Self {
        Self {
            id: u32::MAX,
            waiter: SharedWaiter {
                pid: 0,
                task: core::ptr::null_mut(),
                priority: 0,
            },
            data: 0,
        }
    }

    /// 是否还负有一次尚未完成的投递责任。
    pub fn is_pending(&self) -> bool {
        self.id != u32::MAX
    }
}

impl Default for PendingSharedWake {
    fn default() -> Self {
        Self::empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(isize)]
pub(crate) enum SharedError {
    InvalidQueue = -5,
    Overflow = -6,
    Busy = -8,
}

struct SharedQueue {
    allocated: bool,
    // C5-10 审核：正值为已通知、尚未处理的消息数；0 为空；-1 为唯一服务任务等待。
    messages: isize,
    waiter: Option<SharedWaiter>,
}

impl SharedQueue {
    const fn new() -> Self {
        Self {
            allocated: false,
            messages: 0,
            waiter: None,
        }
    }
}

// C5-14 审核：concurrency-and-idle I-01 禁止内核等待暂停的用户锁。
// 所有公开操作只 try_lock；已发送后的交接用原子标记，避免为清标记再次等待锁。
struct SharedSlot {
    state: Mutex<SharedQueue>,
    in_flight: AtomicBool,
}

impl SharedSlot {
    const fn new() -> Self {
        Self {
            state: Mutex::new(SharedQueue::new()),
            in_flight: AtomicBool::new(false),
        }
    }
}

/// C5-08 审核：固定内联数组，每槽一个短锁；没有共享区外的容器/链表指针。
pub(crate) struct SharedBlockQueues {
    queues: [SharedSlot; SHARED_BLOCK_QUEUE_NUM],
}

impl SharedBlockQueues {
    pub(crate) const fn new() -> Self {
        assert!(SHARED_BLOCK_QUEUE_NUM > 0 && SHARED_BLOCK_QUEUE_NUM < SHARED_QUEUE_BIT as usize);
        Self {
            queues: [const { SharedSlot::new() }; SHARED_BLOCK_QUEUE_NUM],
        }
    }

    // C10-05 审核：只看共享标识，不解引用用户任务；锁忙/残留目标等待者拒绝。
    // 移走的 in_flight 凭据已不含槽内 pid，本检查不能证明它已消失，目标端点关闭仍由通信负责。
    pub(crate) fn can_drop_process(&self, pid: usize) -> bool {
        self.queues.iter().all(|slot| {
            slot.state
                .try_lock()
                .is_some_and(|queue| queue.waiter.is_none_or(|waiter| waiter.pid != pid))
        })
    }

    // RF-07：取消的是唯一服务等待者，不取消其他生产者已提交的请求或账目。
    // 已移入 PendingSharedWake 的引用必须由通信侧先排空，不能仅查本表证明无人引用。
    #[cfg(any(feature = "vdso_only", test))]
    pub(crate) fn remove_waiter(&self, pid: usize, task: *const ()) -> Result<(), SharedError> {
        for slot in &self.queues {
            let mut queue = slot.state.try_lock().ok_or(SharedError::Busy)?;
            if queue.waiter.is_some_and(|waiter| waiter.pid == pid && waiter.task.cast_const() == task) {
                assert_eq!(queue.messages, -1);
                queue.waiter = None;
                queue.messages = 0;
                return Ok(());
            }
        }
        Ok(())
    }

    fn slot(&self, id: u32) -> Result<&SharedSlot, SharedError> {
        if !is_shared(id) || id == u32::MAX {
            return Err(SharedError::InvalidQueue);
        }
        self.queues
            .get((id & !SHARED_QUEUE_BIT) as usize)
            .ok_or(SharedError::InvalidQueue)
    }

    pub(crate) fn alloc(&self) -> Option<u32> {
        for (index, slot) in self.queues.iter().enumerate() {
            let Some(mut queue) = slot.state.try_lock() else {
                continue;
            };
            if !queue.allocated {
                *queue = SharedQueue::new();
                queue.allocated = true;
                return Some(SHARED_QUEUE_BIT | index as u32);
            }
        }
        None
    }

    // C5-08 审核：调用方先停止端点使用并等待在途调用；此检查不能撤销已经发出的旧 id。
    pub(crate) fn free(&self, id: u32) -> bool {
        let Ok(slot) = self.slot(id) else {
            return false;
        };
        let Some(mut queue) = slot.state.try_lock() else {
            return false;
        };
        if !queue.allocated
            || queue.messages != 0
            || queue.waiter.is_some()
            || slot.in_flight.load(Ordering::Acquire)
        {
            return false;
        }
        *queue = SharedQueue::new();
        true
    }

    /// C5-09 审核：调用方持本域任务状态锁、已保存上下文，再登记等待；发送者不取任务锁。
    /// 有消息时不等待且不消费消息；已存在等待/投递说明违背单服务任务约定，不覆盖它。
    pub(crate) fn park(&self, id: u32, waiter: SharedWaiter) -> Result<bool, SharedError> {
        let slot = self.slot(id)?;
        let mut queue = slot.state.try_lock().ok_or(SharedError::Busy)?;
        if !queue.allocated {
            return Err(SharedError::InvalidQueue);
        }
        if queue.waiter.is_some() || slot.in_flight.load(Ordering::Acquire) {
            return Err(SharedError::Busy);
        }
        if queue.messages > 0 {
            return Ok(false);
        }
        assert_eq!(queue.messages, 0);
        queue.messages = -1;
        queue.waiter = Some(waiter);
        Ok(true)
    }

    pub(crate) fn message_count(&self, id: u32) -> Result<isize, SharedError> {
        let slot = self.slot(id)?;
        let queue = slot.state.try_lock().ok_or(SharedError::Busy)?;
        if !queue.allocated {
            return Err(SharedError::InvalidQueue);
        }
        Ok(queue.messages)
    }

    /// C5-10 审核：只由唯一服务任务在处理完一条已计数消息后调用；不再经过本地 block 递减。
    pub(crate) fn consume_message(&self, id: u32) -> bool {
        let Ok(slot) = self.slot(id) else {
            return false;
        };
        let Some(mut queue) = slot.state.try_lock() else {
            return false;
        };
        if !queue.allocated || queue.messages <= 0 {
            return false;
        }
        queue.messages -= 1;
        true
    }

    /// C5-10/11 审核：业务请求成功发布后恰好调用一次；锁内记账并取得唯一等待者。
    /// 解锁后再投递接收队列，不在共享锁内执行通信/任务代码。
    pub(crate) fn notify(
        &self,
        id: u32,
        data: u64,
    ) -> Result<Option<PendingSharedWake>, SharedError> {
        let slot = self.slot(id)?;
        let mut queue = slot.state.try_lock().ok_or(SharedError::Busy)?;
        if !queue.allocated {
            return Err(SharedError::InvalidQueue);
        }
        if queue.messages == isize::MAX {
            return Err(SharedError::Overflow);
        }
        if let Some(waiter) = queue.waiter.take() {
            assert_eq!(queue.messages, -1);
            assert!(!slot.in_flight.load(Ordering::Acquire));
            // 撤销等待记账并计入首条消息；不能 -1+1 后把首条消息丢成 0。
            queue.messages = 1;
            slot.in_flight.store(true, Ordering::Release);
            Ok(Some(PendingSharedWake { id, waiter, data }))
        } else {
            assert!(queue.messages >= 0);
            queue.messages += 1;
            Ok(None)
        }
    }

    /// C5-11 审核：重试只投递，不重新记账。失败保留凭据；成功后才释放在途标记。
    pub(crate) fn retry<E>(
        &self,
        pending: &mut PendingSharedWake,
        send: impl FnOnce(usize, *mut (), u64, isize) -> Result<(), E>,
    ) -> Result<(), E> {
        if !pending.is_pending() {
            return Ok(());
        }
        send(
            pending.waiter.pid,
            pending.waiter.task,
            pending.data,
            pending.waiter.priority,
        )?;
        let slot = self.slot(pending.id).expect("valid pending wake");
        // free/再次 park 都检查在途标记；发布后即使接收方已经运行，也不会回收此槽。
        assert!(slot.in_flight.swap(false, Ordering::Release));
        *pending = PendingSharedWake::empty();
        Ok(())
    }
}

impl Default for SharedBlockQueues {
    fn default() -> Self {
        Self::new()
    }
}

// C5-13 审核：继续使用同一主机测试入口，覆盖共享等待、提前通知、计数与失败重投。
#[cfg(test)]
#[path = "../../scripts/code-check/host/shared_queue.rs"]
mod tests;
