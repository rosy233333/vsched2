//! C5-01 审核：Q-065 的有界 MPSC 接收队列；不访问异域 Task，不依赖私有堆。
//! 这里只传递通知；目标状态更新、入就绪队列和进程选择在 C8 接入。

use core::{
    cell::UnsafeCell,
    marker::PhantomData,
    mem::MaybeUninit,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

use super::process_info::ProcessInfoTable;
use crate::{HIGHEST_PRIORITY, LOWEST_PRIORITY, PROCESS_NUM, RECEIVE_QUEUE_SIZE};

const PRIORITY_LEVELS: usize = (LOWEST_PRIORITY - HIGHEST_PRIORITY) as usize + 1;
const SUMMARY_BASE: usize = PRIORITY_LEVELS + 1;
const EMPTY_SUMMARY: usize = PRIORITY_LEVELS;

/// C5-01 审核：目标域才能解释 task；复制值不增加引用计数，不访问所指对象。
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReceiveEntry {
    pub(crate) task: *mut (),
    pub(crate) data: u64,
    // RF-03：epoch=0 为旧保活指针协议；非零时 task 仅编码 serial，绝不解引用。
    pub(crate) epoch: usize,
}

impl ReceiveEntry {
    pub(crate) fn direct(task: *mut (), data: u64) -> Self { Self { task, data, epoch: 0 } }
    pub(crate) fn registered(token: crate::NotifyToken, data: u64) -> Self {
        Self { task: token.serial as *mut (), data, epoch: token.epoch }
    }
}

/// C5-04 审核：标量错误码供 C ABI 使用，失败时调用方保留原通知和重试责任。
#[repr(isize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SendError {
    Full = -1,
    InvalidProcess = -2,
    InvalidTask = -3,
    InvalidPriority = -4,
}

struct ReceiveSlot {
    sequence: AtomicUsize,
    entry: UnsafeCell<MaybeUninit<ReceiveEntry>>,
}

impl ReceiveSlot {
    const fn new(sequence: usize) -> Self {
        Self {
            sequence: AtomicUsize::new(sequence),
            entry: UnsafeCell::new(MaybeUninit::uninit()),
        }
    }
}

pub(crate) struct ReceiveQueue {
    head: AtomicUsize,
    tail: AtomicUsize,
    // C5-02 审核：计数与批次最高优先级共用 CAS；不另行 store 清除并发到达的摘要。
    priority_state: AtomicUsize,
    consumer_claimed: AtomicBool,
    entries: [ReceiveSlot; RECEIVE_QUEUE_SIZE],
}

// C5-01 审核：唯一写者由 tail CAS 和槽序号选出；消费者由 consumer_claimed 独占。
// entry 的非原子读写由槽 sequence 的 Release/Acquire 交接，元素指针从不在此解引用。
unsafe impl Sync for ReceiveQueue {}

impl ReceiveQueue {
    pub(crate) const fn new() -> Self {
        assert!(LOWEST_PRIORITY >= HIGHEST_PRIORITY);
        assert!(RECEIVE_QUEUE_SIZE >= 2 && RECEIVE_QUEUE_SIZE.is_power_of_two());
        assert!(RECEIVE_QUEUE_SIZE < isize::MAX as usize / SUMMARY_BASE);
        let mut entries = [const { ReceiveSlot::new(0) }; RECEIVE_QUEUE_SIZE];
        let mut i = 0;
        while i < RECEIVE_QUEUE_SIZE {
            entries[i] = ReceiveSlot::new(i);
            i += 1;
        }
        Self {
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            priority_state: AtomicUsize::new(EMPTY_SUMMARY),
            consumer_claimed: AtomicBool::new(false),
            entries,
        }
    }

    /// 返回本批最高优先级；逻辑空队列为 LOWEST_PRIORITY + 1。
    pub(crate) fn hightest_priority(&self) -> isize {
        HIGHEST_PRIORITY + (self.priority_state.load(Ordering::Acquire) % SUMMARY_BASE) as isize
    }

    /// C5-01 审核：非空/优先级检查不触碰目标对象；失败返还原条目。
    pub(crate) fn try_push(
        &self,
        entry: ReceiveEntry,
        priority: isize,
    ) -> Result<(), (SendError, ReceiveEntry)> {
        if entry.task.is_null() {
            return Err((SendError::InvalidTask, entry));
        }
        if !(HIGHEST_PRIORITY..=LOWEST_PRIORITY).contains(&priority) {
            return Err((SendError::InvalidPriority, entry));
        }
        let position = self.reserve().map_err(|()| (SendError::Full, entry))?;
        self.publish(position, entry, priority);
        Ok(())
    }

    // C5-01 审核：每次成功 CAS 只取得一个空槽；绝不为满队列分配额外节点。
    fn reserve(&self) -> Result<usize, ()> {
        // RF-01 / TODO(Q-083)：预留者暂停会挡住后续已发布项；必须保证其有机会恢复。
        // 不承诺系统级 lock-free，不在消费者处跳过空洞或等待被暂停的生产者。
        let mut position = self.tail.load(Ordering::Relaxed);
        loop {
            let slot = &self.entries[position & (RECEIVE_QUEUE_SIZE - 1)];
            let sequence = slot.sequence.load(Ordering::Acquire);
            let difference = sequence.wrapping_sub(position) as isize;
            if difference == 0 {
                match self.tail.compare_exchange_weak(
                    position,
                    position.wrapping_add(1),
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => return Ok(position),
                    Err(next) => position = next,
                }
            } else if difference < 0 {
                // 也可能因消费方尚未释放槽而暂满；调用方可以重试，不丢通知。
                return Err(());
            } else {
                position = self.tail.load(Ordering::Relaxed);
            }
        }
    }

    // C5-02 审核：仅 reserve 成功者调用一次；先计入摘要，再发布可读槽。
    fn publish(&self, position: usize, entry: ReceiveEntry, priority: isize) {
        // RF-01 / TODO(Q-083)：只有本次 reserve 的生产者能完成发布；不能取消后丢弃槽位。
        let encoded_priority = (priority - HIGHEST_PRIORITY) as usize;
        self.priority_state
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |old| {
                let count = old / SUMMARY_BASE;
                assert!(count < RECEIVE_QUEUE_SIZE);
                Some((count + 1) * SUMMARY_BASE + (old % SUMMARY_BASE).min(encoded_priority))
            })
            .unwrap();
        let slot = &self.entries[position & (RECEIVE_QUEUE_SIZE - 1)];
        unsafe { (*slot.entry.get()).write(entry) };
        slot.sequence
            .store(position.wrapping_add(1), Ordering::Release);
    }

    /// C5-01 审核：只领取不等待；被中断消费者不让其它 CPU 在此自旋。
    /// 领取权不跨 poll/resched/特权级切换，C8 从目标域取得后再解释条目。
    pub(crate) fn try_consumer(&self) -> Option<ReceiveConsumer<'_>> {
        self.consumer_claimed
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()?;
        Some(ReceiveConsumer {
            queue: self,
            _local: PhantomData,
        })
    }

    // C5-03 审核：只供无新投递/无在途调用前提下的生命周期检查，不是关闭并发发送的屏障。
    pub(crate) fn is_drained(&self) -> bool {
        !self.consumer_claimed.load(Ordering::Acquire) && self.entries_drained()
    }

    fn entries_drained(&self) -> bool {
        self.head.load(Ordering::Acquire) == self.tail.load(Ordering::Acquire)
            && self.priority_state.load(Ordering::Acquire) == EMPTY_SUMMARY
    }
}

/// 领取标记是本地临时对象，不保存进 VVAR，不允许在其它线程推进同一消费者。
pub(crate) struct ReceiveConsumer<'a> {
    queue: &'a ReceiveQueue,
    _local: PhantomData<*mut ()>,
}

impl ReceiveConsumer<'_> {
    /// RF-03：消费前复查本域登记是否可领取，Busy 时保留队头；不能先弹出再丢通知。
    pub(crate) fn peek(&self) -> Option<ReceiveEntry> {
        let position = self.queue.head.load(Ordering::Relaxed);
        let slot = &self.queue.entries[position & (RECEIVE_QUEUE_SIZE - 1)];
        if slot.sequence.load(Ordering::Acquire) != position.wrapping_add(1) { return None; }
        Some(unsafe { (*slot.entry.get()).assume_init_read() })
    }
    /// 暂未发布的队头返回 None；不能据此直接认定队列已排空。
    pub(crate) fn try_pop(&mut self) -> Option<ReceiveEntry> {
        // RF-01 / TODO(Q-083)：None 也可能是队头尚未发布，不等于排空/可销毁。
        let position = self.queue.head.load(Ordering::Relaxed);
        let slot = &self.queue.entries[position & (RECEIVE_QUEUE_SIZE - 1)];
        if slot.sequence.load(Ordering::Acquire) != position.wrapping_add(1) {
            return None;
        }
        // C5-01 审核：Acquire 确认发布后再读取；生产者在消费者释放 sequence 前不得重用槽。
        let entry = unsafe { (*slot.entry.get()).assume_init_read() };
        self.queue
            .priority_state
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |old| {
                let count = old / SUMMARY_BASE;
                assert!(count > 0);
                Some(if count == 1 {
                    EMPTY_SUMMARY
                } else {
                    (count - 1) * SUMMARY_BASE + old % SUMMARY_BASE
                })
            })
            .unwrap();
        self.queue
            .head
            .store(position.wrapping_add(1), Ordering::Release);
        slot.sequence
            .store(position.wrapping_add(RECEIVE_QUEUE_SIZE), Ordering::Release);
        Some(entry)
    }

    pub(crate) fn is_drained(&self) -> bool {
        self.queue.entries_drained()
    }
}

impl Drop for ReceiveConsumer<'_> {
    fn drop(&mut self) {
        // C5-01 审核：消费执行权交给后续 CPU；此 guard 不能代替目标 TCB 的状态锁。
        self.queue.consumer_claimed.store(false, Ordering::Release);
    }
}

/// C5-03 审核：独立于 ProcessInfo 的内联数组，Default 构造会初始化每个槽的序号。
pub(crate) struct ReceiveQueues {
    queues: [ReceiveQueue; PROCESS_NUM],
}

impl ReceiveQueues {
    pub(crate) const fn new() -> Self {
        Self {
            queues: [const { ReceiveQueue::new() }; PROCESS_NUM],
        }
    }

    pub(crate) fn get(&self, pid: usize) -> Option<&ReceiveQueue> {
        self.queues.get(pid)
    }

    pub(crate) fn send(
        &self,
        processes: &ProcessInfoTable,
        pid: usize,
        entry: ReceiveEntry,
        priority: isize,
    ) -> Result<(), (SendError, ReceiveEntry)> {
        // RF-01 / TODO(Q-085)：VVAR 全局可写，合法调用依靠保活/登记协议，不提供恶意进程隔离。
        // C5-04 审核：只查共享有效位，不从 task 指针猜 pid/priority，也不访问目标 Scheduler。
        let Some(process) = processes.table.get(pid).filter(|_| pid != 0) else {
            return Err((SendError::InvalidProcess, entry));
        };
        if !process.valid.load(Ordering::Acquire) {
            return Err((SendError::InvalidProcess, entry));
        }
        self.queues[pid].try_push(entry, priority)
    }
}

impl Default for ReceiveQueues {
    fn default() -> Self {
        Self::new()
    }
}

// C5-07 审核：测试沿用统一目录及一次 cargo test，不映射真实 VVAR。
#[cfg(test)]
#[path = "../../scripts/code-check/host/receive_queue.rs"]
mod tests;
