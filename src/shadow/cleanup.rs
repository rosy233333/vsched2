//! RF-07：所属用户域执行的安全清理。只接受已停止 poll 的 Coroutine，Thread/Running 拒绝。
//! OS 先结清服务写入、原始 Waker 和设备引用；本模块不伪装成任意指令点强杀或全域 exec。

use crate::TaskId;
use core::sync::atomic::{AtomicUsize, Ordering};

/// 一次性用户任务清理凭据；由 OS/运行时在合法域中保活，不能放到旧业务栈上。
/// task 不公开，析构结束才记录 Done；重复使用同一凭据不再解引用已释放 Task。
/// 凭据本身仍须存活到所有调用结束，不能拿 generation 替代它的所有权。
#[repr(C)]
#[must_use = "清理凭据必须保活并推进到完成，不能靠丢弃凭据自动取消任务"]
pub struct TaskCleanup {
    target: TaskId,
    epoch: usize,
    task: usize,
    /// 0 等待清理，1 已被一个执行者领取，2 已完成；未成功时保留原凭据重试。
    state: AtomicUsize,
}

impl TaskCleanup {
    /// 创建清理凭据，不取得任务的 Rust 所有权。
    /// # Safety
    /// task 是本域有效 Task，并由调用侧保活到成功清理；目标身份和 epoch 必须匹配。
    /// 执行前必须停止其业务、注销全部原始回调并等待已获准回调/设备写入结束。
    pub unsafe fn new(target: TaskId, epoch: usize, task: *const ()) -> Self {
        assert!(target.pid != 0 && target.tid != 0 && epoch != 0 && !task.is_null());
        Self {
            target,
            epoch,
            task: task as usize,
            state: AtomicUsize::new(0),
        }
    }
    /// 成功为 true 后，目标地址不再用于解析；与清理入口的 Release 配对。
    pub fn is_finished(&self) -> bool {
        self.state.load(Ordering::Acquire) == 2
    }

    /// 只授权一个执行者进入；失败不丢清理责任，可保留原凭据重试。
    pub(crate) fn run(
        &self,
        pid: usize,
        epoch: usize,
        cleanup: impl FnOnce(*const (), TaskId) -> isize,
    ) -> isize {
        if pid != self.target.pid || epoch != self.epoch {
            return -2;
        }
        match self
            .state
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => {}
            Err(2) => return 0,
            Err(_) => return -8,
        }
        let result = cleanup(self.task as *const (), self.target);
        self.state
            .store(if result == 0 { 2 } else { 0 }, Ordering::Release);
        result
    }
}

/// 本域入口的实现；api.rs 只保留导出与 IRQ/区间保护，不在那里堆积生命周期逻辑。
#[cfg(feature = "vdso_only")]
pub(crate) unsafe fn cleanup(record: *const TaskCleanup) -> isize {
    use crate::{
        current::{BLOCK_QUEUES, USER_SCHEDULER},
        SMPVirtImpl, Task, TaskVirtImpl, SMP,
    };
    use vdso_helper::get_vvar_data;
    let Some(record) = (unsafe { record.as_ref() }) else {
        return -2;
    };
    let cpu = SMPVirtImpl::cpu_id();
    if get_vvar_data!(IN_KERNEL)[cpu].load(Ordering::Acquire) {
        return -2;
    }
    let pid = get_vvar_data!(CURRENT_VSPACE)[cpu].load(Ordering::Acquire);
    if pid == 0 || pid >= crate::PROCESS_NUM {
        return -2;
    }
    let epoch = get_vvar_data!(RUNTIME_EPOCH)[pid].load(Ordering::Acquire);
    record.run(pid, epoch, |ptr, target| {
        if get_vvar_data!(CURRENT_TASK)
            .iter()
            .enumerate()
            .any(|(cpu, current)| {
                get_vvar_data!(CURRENT_VSPACE)[cpu].load(Ordering::Acquire) == pid
                    && current.load(Ordering::Acquire).cast_const() == ptr
            })
        {
            return -3;
        }
        let task = unsafe { TaskVirtImpl::from_ptr(ptr) };
        // RF-09：在所属域通过统一 Task 接口核对身份。
        if task.is_kernel() || task.pid() != pid || task.tid() != target.tid {
            return -2;
        }
        let result = remove_task(
            task,
            USER_SCHEDULER.get().unwrap(),
            &BLOCK_QUEUES,
            get_vvar_data!(SHARED_BLOCK_QUEUES),
        );
        if result != 0 {
            return result;
        }
        crate::current::NOTIFICATIONS.close_task(ptr);
        task.dealloc();
        0
    })
}

#[cfg(any(feature = "vdso_only", test))]
pub(crate) fn remove_task(
    task: &'static crate::TaskVirtImpl,
    ready: &crate::schedule::scheduler::Scheduler,
    blocked: &crate::block_and_wake::block_queue::BlockQueues,
    shared: &crate::block_and_wake::shared_queue::SharedBlockQueues,
) -> isize {
    use crate::{task_state::TaskStateGuard, ContextType, Task, TaskState};
    let guard = TaskStateGuard::new(task);
    // K 中暂停的在途 poll 仍为 Running，不能只改 PC 丢弃其 Rust 调用帧。
    if task.context_type() != ContextType::Coroutine || !task.thread_stack().is_null() {
        return -3;
    }
    match guard.state() {
        TaskState::Ready => {
            if !ready.remove_task(task.to_ptr()) {
                return -8;
            }
        }
        TaskState::Blocked => {
            // 端点已停止对这个任务的新发布；忙时尚未删本地成员，可用原凭据重试。
            if shared.remove_waiter(task.pid(), task.to_ptr()).is_err() {
                return -8;
            }
            blocked.remove_task(task.to_ptr());
        }
        _ => return -3,
    }
    guard.set_state(TaskState::Exited);
    0
}
