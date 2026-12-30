//! C3-02 审核：直接方法替代 EventSource，队列和位图由 Scheduler 的同一把锁保护。
//! 依据：B2 E-03、C3 实施记录；本层不取任务状态锁、不修改 TaskState。

use heapless::Deque;

use crate::{Task, TaskVirtImpl, HIGHEST_PRIORITY, LOWEST_PRIORITY, READY_QUEUE_SIZE};

const PRIORITY_LEVELS: usize = (LOWEST_PRIORITY - HIGHEST_PRIORITY) as usize + 1;

pub(crate) struct ReadyQueue {
    // RF-01 / TODO(Q-087)：按用户确认保留每优先级固定容量；发布方入队失败继续 panic。
    // 按需创建 K 不表示就绪存储无限；将来扩展容量时再统一审核选择/摘要与所有权。
    queues: [Deque<&'static TaskVirtImpl, READY_QUEUE_SIZE>; PRIORITY_LEVELS],
    // C3-02 审核：低位对应较高优先级；0 明确表示空，支持恰好 64 级而不占哨兵位。
    bitmap: u64,
}

impl ReadyQueue {
    pub(crate) const fn new() -> Self {
        assert!(LOWEST_PRIORITY >= HIGHEST_PRIORITY && PRIORITY_LEVELS <= 64);
        Self {
            queues: [const { Deque::new() }; PRIORITY_LEVELS],
            bitmap: 0,
        }
    }

    pub(crate) fn push_task(
        &mut self,
        task: &'static TaskVirtImpl,
    ) -> Result<(), &'static TaskVirtImpl> {
        self.push_with_priority(task, task.priority())
    }

    // RF-04：K 的恢复优先级取用户公布快照，不靠其内核 Task 固定优先级。
    pub(crate) fn push_with_priority(&mut self, task: &'static TaskVirtImpl, priority: isize)
        -> Result<(), &'static TaskVirtImpl> {
        // C3-02 审核：非法优先级也返还原引用，不越界访问、不丢任务；容量仍按优先级计。
        if !(HIGHEST_PRIORITY..=LOWEST_PRIORITY).contains(&priority) {
            return Err(task);
        }
        let index = (priority - HIGHEST_PRIORITY) as usize;
        self.queues[index].push_back(task)?;
        self.bitmap |= 1u64 << index;
        Ok(())
    }

    pub(crate) fn pop_task(&mut self) -> Option<&'static TaskVirtImpl> {
        self.pop_eligible(|_| true)
    }

    // RF-04：扫描一遍保留不合格项原序，不反复取出队首再放回；后续普通内核任务仍可选择。
    pub(crate) fn pop_eligible(&mut self, mut eligible: impl FnMut(*const ()) -> bool)
        -> Option<&'static TaskVirtImpl> {
        for index in 0..PRIORITY_LEVELS {
            let mut selected = None;
            for _ in 0..self.queues[index].len() {
                let task = self.queues[index].pop_front().unwrap();
                if selected.is_none() && eligible(task.to_ptr()) { selected = Some(task); }
                else { self.queues[index].push_back(task).unwrap(); }
            }
            if self.queues[index].is_empty() { self.bitmap &= !(1u64 << index); }
            if selected.is_some() { return selected; }
        }
        None
    }

    pub(crate) fn hightest_priority(&self) -> isize {
        if self.bitmap == 0 {
            LOWEST_PRIORITY + 1
        } else {
            HIGHEST_PRIORITY + self.bitmap.trailing_zeros() as isize
        }
    }

    // RF-07：清理与正常领取共用队列锁；未找到说明可能已经被领取，不能继续析构。
    pub(crate) fn remove_task(&mut self, target: *const ()) -> bool {
        self.pop_eligible(|task| task == target).is_some()
    }

    // RF-04：只读资格检查与实际选择使用同一谓词；不为复查消费任务。
    pub(crate) fn has_eligible(&self, mut eligible: impl FnMut(*const ()) -> bool) -> bool {
        self.queues.iter().any(|q| q.iter().any(|task| eligible(task.to_ptr())))
    }

    // RF-04：本核不可恢复的 K 不应抬高内核候选优先级，遮住其它地址空间。
    // 只计算当前选择快照，不改其它 CPU 仍可能使用的全局摘要。
    pub(crate) fn eligible_priority(&self, mut eligible: impl FnMut(*const ()) -> bool) -> isize {
        self.queues.iter().position(|q| q.iter().any(|task| eligible(task.to_ptr())))
            .map_or(LOWEST_PRIORITY + 1, |index| HIGHEST_PRIORITY + index as isize)
    }
}
