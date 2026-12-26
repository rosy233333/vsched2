//! 阻塞唤醒相关模块
//!

pub(crate) mod block_queue;
// C5-08 审核：共享等待与原本域 BlockQueues 分开，依据通信 I-09。
pub(crate) mod shared_queue;
#[cfg(feature = "vdso_only")]
pub(crate) mod waker;
