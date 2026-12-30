//! 任务调度相关的数据结构与操作

// C3-01 审核：删除事件源模块；通信结果接入由 C5/C8 的接收队列负责（D-003）。
pub(crate) mod process_info;
pub(crate) mod ready_queue;
// C5-01 审核：通信通知的队列独立于 Scheduler，不恢复事件源接入。
pub(crate) mod receive_queue;
pub(crate) mod scheduler;
pub(crate) mod trap_wait_queue;
// RF-06：用户执行身份和调度区间，独立于就绪/通信队列。
pub(crate) mod user;
