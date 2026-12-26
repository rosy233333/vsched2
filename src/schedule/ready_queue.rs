//! C3-02 审核：直接方法替代 EventSource，队列和位图由 Scheduler 的同一把锁保护。
//! 依据：B2 E-03、C3 实施记录；本层不取任务状态锁、不修改 TaskState。

use heapless::Deque;

use crate::{Task, TaskVirtImpl, HIGHEST_PRIORITY, LOWEST_PRIORITY, READY_QUEUE_SIZE};

const PRIORITY_LEVELS: usize = (LOWEST_PRIORITY - HIGHEST_PRIORITY) as usize + 1;

pub(crate) struct ReadyQueue {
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
        let priority = task.priority();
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
        if self.bitmap == 0 {
            return None;
        }
        let index = self.bitmap.trailing_zeros() as usize;
        let task = self.queues[index]
            .pop_front()
            .expect("ready bitmap without task");
        if self.queues[index].is_empty() {
            // C3-02 审核：清位与出队共用锁；摘要读取清位后的值，不用 fetch_and 的旧值。
            self.bitmap &= !(1u64 << index);
        }
        Some(task)
    }

    pub(crate) fn hightest_priority(&self) -> isize {
        if self.bitmap == 0 {
            LOWEST_PRIORITY + 1
        } else {
            HIGHEST_PRIORITY + self.bitmap.trailing_zeros() as isize
        }
    }
}
