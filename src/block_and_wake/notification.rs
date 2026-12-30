//! RF-03：所属域稳定通知登记，依据 R-013/R-022；不访问发送方或异域 TCB。
//! 登记锁保持到使用目标完毕；关闭与使用串行，查表后不留下无保护裸引用。

use crate::{TaskVirtImpl, READY_QUEUE_SIZE};
use core::sync::atomic::{AtomicUsize, Ordering};
use heapless::index_map::FnvIndexMap;
use spin::mutex::SpinMutex;

// RF-03：VVAR 的 Default 不能直接派生大数组；包装后仍为固定内联标量布局。
pub(crate) struct RuntimeEpochs([AtomicUsize; crate::PROCESS_NUM]);
impl Default for RuntimeEpochs {
    fn default() -> Self {
        Self([const { AtomicUsize::new(0) }; crate::PROCESS_NUM])
    }
}
impl core::ops::Index<usize> for RuntimeEpochs {
    type Output = AtomicUsize;
    fn index(&self, index: usize) -> &Self::Output {
        &self.0[index]
    }
}

/// 一次通知登记的稳定标量；发送方只转交，不解释为地址。
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotifyToken {
    /// 调度域 pid。
    pub pid: usize,
    /// 运行时实例，进程重建后不得沿用。
    pub epoch: usize,
    /// 本实例内不重复的登记号。
    pub serial: usize,
}

/// Busy 需保留输入重试；Stale 不得解引用任务。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotifyError {
    Busy,
    Stale,
    Full,
}

/// RF-08：本域通知登记及短期使用保护；只在目标域解释 task，发送方只传 token。
pub(crate) struct NotificationRegistry {
    epoch: AtomicUsize,
    next: AtomicUsize,
    tasks: SpinMutex<FnvIndexMap<usize, (usize, usize), READY_QUEUE_SIZE>>,
}

impl NotificationRegistry {
    pub(crate) const fn new() -> Self {
        Self {
            epoch: AtomicUsize::new(0),
            next: AtomicUsize::new(1),
            tasks: SpinMutex::new(FnvIndexMap::new()),
        }
    }
    /// RF-03：首次绑定实例；只接受全新或空闲登记表，不重置 serial。
    pub(crate) fn bind(&self, epoch: usize) -> bool {
        epoch != 0
            && self
                .epoch
                .compare_exchange(0, epoch, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
    }
    pub(crate) fn bound_to(&self, epoch: usize) -> bool {
        epoch != 0 && self.epoch.load(Ordering::Acquire) == epoch
    }
    pub(crate) fn register(&self, pid: usize, task: *const ()) -> Result<NotifyToken, NotifyError> {
        let epoch = self.epoch.load(Ordering::Acquire);
        if epoch == 0 || pid == 0 || pid >= crate::PROCESS_NUM || task.is_null() {
            return Err(NotifyError::Stale);
        }
        let serial = self
            .next
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_add(1))
            .expect("notification generation exhausted");
        let mut tasks = self.tasks.try_lock().ok_or(NotifyError::Busy)?;
        // RF-03：域也属于 token 身份；不能仅凭碰巧相同的 epoch/serial 命中另一域。
        tasks
            .insert(serial, (pid, task as usize))
            .map_err(|_| NotifyError::Full)?;
        Ok(NotifyToken { pid, epoch, serial })
    }
    pub(crate) fn close(&self, token: NotifyToken) -> Result<bool, NotifyError> {
        let mut tasks = self.tasks.try_lock().ok_or(NotifyError::Busy)?;
        if self.epoch.load(Ordering::Acquire) != token.epoch {
            return Err(NotifyError::Stale);
        }
        if tasks
            .get(&token.serial)
            .is_some_and(|(pid, _)| *pid != token.pid)
        {
            return Err(NotifyError::Stale);
        }
        Ok(tasks.remove(&token.serial).is_some())
    }
    /// RF-03：调度循环已结束任务并释放状态锁，析构前撤销全部登记。
    /// 仅所属域调用；与搬运保持同一表锁，不持任务锁等待表锁，避免逆序。
    pub(crate) fn close_task(&self, task: *const ()) {
        let mut tasks = self.tasks.lock();
        tasks.retain(|_, (_, address)| *address != task as usize);
    }
    pub(crate) fn with_target<R>(
        &self,
        token: NotifyToken,
        use_target: impl FnOnce(&'static TaskVirtImpl) -> R,
    ) -> Result<R, NotifyError> {
        let tasks = self.tasks.try_lock().ok_or(NotifyError::Busy)?;
        if self.epoch.load(Ordering::Acquire) != token.epoch {
            return Err(NotifyError::Stale);
        }
        let &(pid, address) = tasks.get(&token.serial).ok_or(NotifyError::Stale)?;
        if pid != token.pid {
            return Err(NotifyError::Stale);
        }
        // RF-03：调用方在 close 成功前持有对象；表锁使 close 不可能穿过本次实际使用。
        Ok(use_target(unsafe {
            TaskVirtImpl::from_ptr(address as *const ())
        }))
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.tasks.try_lock().is_some_and(|tasks| tasks.is_empty())
    }
}
