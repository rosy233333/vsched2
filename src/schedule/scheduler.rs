//! C3-01 审核：调度器只从就绪队列选择任务，不再管理通信事件源。
//! 依据：通信设计 I-01、B2 E-01～E-03；接收队列与新优先级模型留给 C5/C8。

#[cfg(any(feature = "vdso_only", test))]
use lazyinit::LazyInit;
use spin::mutex::Mutex;

use super::ready_queue::ReadyQueue;
use crate::TaskVirtImpl;

/// 每个域一份；内核任务共用 pid=0 的调度器。
pub(crate) struct Scheduler {
    global_index: usize,
    // C3-02 审核：替代 sources 锁/分级锁；队列、位图和摘要在同一短临界区交接。
    // 不持本锁取得任务状态锁；调用方在内核态已关中断，用户态仍依赖 K 协议。
    ready_queue: Mutex<ReadyQueue>,
}

impl Scheduler {
    pub(crate) const fn new(global_index: usize) -> Self {
        Self {
            global_index,
            ready_queue: Mutex::new(ReadyQueue::new()),
        }
    }

    // C3-04 审核：删除自引用及 Pin 初始化；用户/内核使用同一构造过程。
    // 调用方必须在发布调度器、允许其它核使用之前完成初始化。
    #[cfg(any(feature = "vdso_only", test))]
    pub(crate) fn init(slot: &LazyInit<Self>, global_index: usize) {
        // C10-03 审核：重复初始化先报错，不能触及既有摘要/队列；进程可见性由外层最后发布。
        assert!(!slot.is_inited(), "scheduler already initialized");
        slot.init_once(Self::new(global_index));
        slot.publish_priority(crate::LOWEST_PRIORITY + 1);
    }

    pub(crate) fn global_index(&self) -> usize {
        self.global_index
    }

    pub(crate) fn hightest_priority(&self) -> isize {
        self.ready_queue.lock().hightest_priority()
    }

    // C10-05 审核：内核不得等待暂停用户持有的锁；忙和非空都拒绝注销，不消费任务。
    pub(crate) fn is_quiescent(&self) -> bool {
        self.ready_queue
            .try_lock()
            .is_some_and(|queue| queue.hightest_priority() > crate::LOWEST_PRIORITY)
    }

    // C7-11 审核：task-model I-03；本层只发布调用方已独占的就绪执行权，不是状态转换/去重器。
    // 调用方持状态锁到发布完成（或新任务尚未共享），本函数不得再取任务锁造成重入/逆序。
    pub(crate) fn push_task(
        &self,
        task: &'static TaskVirtImpl,
    ) -> Result<(), &'static TaskVirtImpl> {
        let mut queue = self.ready_queue.lock();
        let result = queue.push_task(task);
        if result.is_ok() {
            // C3-02 审核：不能解锁后再写旧快照，否则并发 push/pop 会覆盖新摘要。
            self.publish_priority(queue.hightest_priority());
        }
        result
    }

    /// 返回领取的任务和出队后的优先级；空队列为 LOWEST_PRIORITY + 1。
    pub(crate) fn pop_task(&self) -> (Option<&'static TaskVirtImpl>, isize) {
        let mut queue = self.ready_queue.lock();
        let task = queue.pop_task();
        let priority = queue.hightest_priority();
        self.publish_priority(priority);
        // C3-02 审核：释放队列锁后才能领取任务状态锁或恢复执行，维持 C2 锁序。
        (task, priority)
    }

    // RF-04：登记表到就绪队列的发布；调用方保证唯一发布权，固定容量失败仍按 Q-087 panic。
    pub(crate) fn push_shadow(&self, task: &'static TaskVirtImpl, priority: isize) {
        let mut queue = self.ready_queue.lock();
        queue.push_with_priority(task, priority).expect("kernel ready queue is full");
        self.publish_priority(queue.hightest_priority());
    }
    pub(crate) fn pop_eligible(&self, eligible: impl FnMut(*const ()) -> bool)
        -> (Option<&'static TaskVirtImpl>, isize) {
        let mut queue = self.ready_queue.lock();
        let task = queue.pop_eligible(eligible);
        let priority = queue.hightest_priority();
        self.publish_priority(priority);
        (task, priority)
    }
    pub(crate) fn has_eligible(&self, eligible: impl FnMut(*const ()) -> bool) -> bool {
        self.ready_queue.lock().has_eligible(eligible)
    }
    // RF-07：删除和摘要发布同锁；调用方先取得 Task 状态锁，与普通发布保持相同锁序。
    pub(crate) fn remove_task(&self, task: *const ()) -> bool {
        let mut queue = self.ready_queue.lock();
        let removed = queue.remove_task(task);
        self.publish_priority(queue.hightest_priority());
        removed
    }
    pub(crate) fn eligible_priority(&self, eligible: impl FnMut(*const ()) -> bool) -> isize {
        self.ready_queue.lock().eligible_priority(eligible)
    }

    fn publish_priority(&self, priority: isize) {
        // C3-02 审核：暂兼容原每 CPU 摘要布局；C8 再合并并计入接收队列。
        // 主机测试不映射 VVAR，只检查实际队列及返回摘要，不模拟进程选择。
        #[cfg(feature = "vdso_only")]
        {
            use core::sync::atomic::Ordering;
            use vdso_helper::get_vvar_data;
            // C8-02 审核：同一就绪队列锁内发布唯一摘要；不 store 接收摘要或他域就绪值。
            get_vvar_data!(PROCESS_INFO_TABLE).table[self.global_index]
                .highest_prio
                .store(priority, Ordering::Release);
        }
        #[cfg(not(feature = "vdso_only"))]
        let _ = priority;
    }
}
