//! RF-02：本域等待代理与请求责任，依据实现问题 R-022/R-015。
//! 不处理消息内容，不进入 VVAR，不拥有 Task；通信端点必须独立持有这些对象。
//! 全部竞争入口 try_lock/原子决议，Busy 必须保留责任重试，不能等待被中断的同核持锁者。

use crate::{RequestId, TaskId, TrapId};
use core::{
    sync::atomic::{AtomicUsize, Ordering},
    task::Waker,
};
use spin::mutex::SpinMutex;

// RF-02：每个合法调用域独立发号，不回绕；旧对象重建也不能重复命中旧等待。
static NEXT_WAIT: AtomicUsize = AtomicUsize::new(1);

/// 本域内唯一的等待周期；不能当作跨域指针或权限。
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WaitKey(pub usize);

/// 唯一胜出源提交的标量结果；缓冲区等业务资源仍由操作记录保活。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WaitOutcome {
    /// 由通信协议分配的事件源标识。
    pub source: u64,
    /// 业务结果或错误码。
    pub value: isize,
}

/// 失败没有取得完成/关闭权；Busy 必须重试，不能丢弃回调责任。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitError {
    /// 短临界区暂忙。
    Busy,
    /// 本周期已关闭或标识陈旧。
    Closed,
    /// 已有其它源完成本周期。
    Completed,
}

struct WaitState {
    key: WaitKey,
    open: bool,
    waker: Option<Waker>,
    outcome: Option<WaitOutcome>,
}

/// 多源只保存本代理的引用/key，不分别保存原始 Task Waker。
///
/// 持有者保证代理活到所有操作最终完成；`close` 成功后才能释放原任务。
/// `complete` 的回调只在原 Waker 合法域执行；不把本对象放入共享映射。
pub struct WaitRegistration {
    state: SpinMutex<WaitState>,
    callbacks: AtomicUsize,
}

// RF-02：本域正常返回或 Rust 展开都会结清已批准回调；不跨非返回调度持有。
// 生产 panic=abort 时不会继续释放任务，本计数也不冒充设备操作引用。
struct CallbackUse<'a>(&'a AtomicUsize);
impl Drop for CallbackUse<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

impl WaitRegistration {
    /// 在暴露给各个源之前创建；调用方先完成任务的 prepare_wait。
    pub fn new(waker: Waker) -> Self {
        let key = WaitKey(
            NEXT_WAIT
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_add(1))
                .expect("wait generation exhausted"),
        );
        Self {
            state: SpinMutex::new(WaitState {
                key,
                open: true,
                waker: Some(waker),
                outcome: None,
            }),
            callbacks: AtomicUsize::new(0),
        }
    }

    /// 创建者在尚未共享本对象时取得周期标识。
    pub fn key(&self) -> Result<WaitKey, WaitError> {
        self.state.try_lock().map(|s| s.key).ok_or(WaitError::Busy)
    }

    /// 先提交结果，再在锁外调用一次 Waker；失败方自行处理其独立结果。
    pub fn complete(&self, key: WaitKey, outcome: WaitOutcome) -> Result<(), WaitError> {
        // RF-02：结果和唯一获胜权同锁发布；callback 计数先于释放锁，close 无空窗。
        let waker = {
            let mut state = self.state.try_lock().ok_or(WaitError::Busy)?;
            if !state.open || state.key != key {
                return Err(WaitError::Closed);
            }
            if state.outcome.is_some() {
                return Err(WaitError::Completed);
            }
            state.outcome = Some(outcome);
            self.callbacks.fetch_add(1, Ordering::Release);
            state.waker.take().expect("open wait without waker")
        };
        let _callback = CallbackUse(&self.callbacks);
        waker.wake();
        // 不再取代理锁；同核可重入的关闭者可得到 Busy，不会自旋等待本回调。
        Ok(())
    }

    /// 读取结果；锁的 Acquire 与提交配对，不用唤醒次数推断完成。
    pub fn outcome(&self, key: WaitKey) -> Result<Option<WaitOutcome>, WaitError> {
        let state = self.state.try_lock().ok_or(WaitError::Busy)?;
        if state.key != key {
            return Err(WaitError::Closed);
        }
        Ok(state.outcome)
    }

    /// 先禁止新回调；在途 wake 未返回时返回 Busy，原任务还不能析构。
    pub fn close(&self, key: WaitKey) -> Result<(), WaitError> {
        let old = {
            let mut state = self.state.try_lock().ok_or(WaitError::Busy)?;
            if state.key != key {
                return Err(WaitError::Closed);
            }
            state.open = false;
            let old = state.waker.take();
            // RF-02：close 的 Waker::drop 也计为在途；另一个 close 不得提前报告已结清。
            if old.is_some() {
                self.callbacks.fetch_add(1, Ordering::Release);
            }
            old
        };
        // RF-02：Waker 的 drop 也可能有调用侧逻辑，不在短锁内执行。
        if old.is_some() {
            let _callback = CallbackUse(&self.callbacks);
            drop(old);
        }
        if self.callbacks.load(Ordering::Acquire) != 0 {
            return Err(WaitError::Busy);
        }
        Ok(())
    }
}

/// 请求的业务执行阶段，与信号量总消息数独立。
#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestPhase {
    /// 尚未公开，可直接取消。
    Prepared,
    /// 已登记公开责任，端点负责实际提交、计数及重试。
    Published,
    /// 服务已领取业务执行权。
    Claimed,
    /// 领取前取消，已公开条目仍须结清账目。
    Cancelled,
    /// 服务执行中，等待最终完成或取消确认。
    CancelRequested,
    /// 业务已结束，仍可能有待扣账责任。
    Finished,
    /// 业务、回调和账目均已交接完毕。
    Settled,
}

/// 取消不是操作完成；Claimed 后请求服务协作停止，仍须等待最终完成。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelResult {
    /// 未开始业务；公开责任若存在仍由端点结清。
    CancelledBeforeClaim,
    /// 已开始业务，取消请求已登记，不代表操作停止。
    ServiceMustFinish,
    /// 已完成或已结清，不改变最终结果。
    AlreadyFinished,
}

/// RF-02：端点在公开请求前创建并保活，不能仅由发送任务的局部变量持有。
///
/// 本对象不自动调用 shared_notify，也不保存业务队列；端点负责推进各个阶段。
pub struct RequestRecord {
    id: RequestId,
    association: Option<(TaskId, usize, Option<TrapId>)>,
    phase: AtomicUsize,
}

const ACCOUNTING: usize = 1 << 8;
static NEXT_REQUEST: AtomicUsize = AtomicUsize::new(1);

impl RequestRecord {
    /// 准备阶段的独立责任记录。
    pub fn new() -> Self {
        Self::with_association(None)
    }
    /// 公开前固定关联；epoch 防止所属域重建后混淆，多个请求可共享一个 TrapId。
    /// 无 trap 的普通通信传 None；这些标量不授予任务访问权或保活。
    pub fn with_association(association: Option<(TaskId, usize, Option<TrapId>)>) -> Self {
        if let Some((target, epoch, _)) = association {
            assert!(target.tid != 0 && epoch != 0);
        }
        let id = RequestId(
            NEXT_REQUEST
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_add(1))
                .expect("request generation exhausted"),
        );
        Self {
            id,
            association,
            phase: AtomicUsize::new(RequestPhase::Prepared as usize),
        }
    }
    /// 本合法调用域内不重复的请求号；跨域解释时同时携带所属域及 epoch。
    pub fn id(&self) -> RequestId {
        self.id
    }
    /// 返回不可变身份关联，不返回裸 Task 引用。
    pub fn association(&self) -> Option<(TaskId, usize, Option<TrapId>)> {
        self.association
    }
    /// 请求对消费者可见之前调用；随后即使发送者退出，也由端点继续投递或提交取消条目。
    pub fn publish(&self) -> bool {
        // RF-02：责任与公开资格同一个 CAS，不留下“已公开但无责任”或失败后残留账目窗口。
        self.phase
            .compare_exchange(
                RequestPhase::Prepared as usize,
                RequestPhase::Published as usize | ACCOUNTING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }
    /// 消费者取得业务执行权；被取消条目仍须按端点协议消费和扣账，不再执行业务。
    pub fn claim(&self) -> bool {
        self.phase
            .compare_exchange(
                RequestPhase::Published as usize | ACCOUNTING,
                RequestPhase::Claimed as usize | ACCOUNTING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }
    /// 与 claim 竞争；不终止整个批处理服务，也不丢弃 PendingSharedWake。
    pub fn cancel(&self) -> CancelResult {
        loop {
            let old = self.phase.load(Ordering::Acquire);
            let (new, result) = match old & !ACCOUNTING {
                n if n == RequestPhase::Prepared as usize
                    || n == RequestPhase::Published as usize =>
                {
                    (RequestPhase::Cancelled, CancelResult::CancelledBeforeClaim)
                }
                n if n == RequestPhase::Claimed as usize => (
                    RequestPhase::CancelRequested,
                    CancelResult::ServiceMustFinish,
                ),
                n if n == RequestPhase::CancelRequested as usize => {
                    return CancelResult::ServiceMustFinish
                }
                n if n == RequestPhase::Cancelled as usize => {
                    return CancelResult::CancelledBeforeClaim
                }
                _ => return CancelResult::AlreadyFinished,
            };
            if self
                .phase
                .compare_exchange(
                    old,
                    new as usize | (old & ACCOUNTING),
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                return result;
            }
        }
    }
    /// 服务完成或确认取消后调用；所有设备/缓冲区写入须已停止。
    pub fn finish(&self) -> bool {
        loop {
            let old = self.phase.load(Ordering::Acquire);
            let phase = old & !ACCOUNTING;
            if phase != RequestPhase::Claimed as usize
                && phase != RequestPhase::CancelRequested as usize
            {
                return false;
            }
            if self
                .phase
                .compare_exchange(
                    old,
                    RequestPhase::Finished as usize | (old & ACCOUNTING),
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                return true;
            }
        }
    }
    /// 端点已完成通知重投/唯一消费扣账；仅在业务完成或取消确认后结清。
    pub fn accounting_done(&self) -> bool {
        loop {
            let old = self.phase.load(Ordering::Acquire);
            let phase = old & !ACCOUNTING;
            if phase != RequestPhase::Finished as usize && phase != RequestPhase::Cancelled as usize
            {
                return false;
            }
            if self
                .phase
                .compare_exchange(old, old & !ACCOUNTING, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return true;
            }
        }
    }
    /// 只有操作及账目都结清，才允许释放记录所保有的资源。
    pub fn settle(&self) -> bool {
        let old = self.phase.load(Ordering::Acquire);
        if old != RequestPhase::Finished as usize && old != RequestPhase::Cancelled as usize {
            return false;
        }
        self.phase
            .compare_exchange(
                old,
                RequestPhase::Settled as usize,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }
}

impl Default for RequestRecord {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "../../scripts/code-check/host/wait.rs"]
mod tests;
