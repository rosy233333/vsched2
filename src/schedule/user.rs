//! RF-06：本域用户调度阶段与业务身份。只共享固定布局标量，不访问异域 TCB。
//! 深度非零时保持原核；入口 PC 窗口补足取 CPU 之前的空档。业务栈随 K 保留。

use crate::{TaskId, UserContinuation, CPU_NUM, LOWEST_PRIORITY};
use core::sync::atomic::{fence, AtomicIsize, AtomicUsize, Ordering};

/// 每核用户执行记录；depth 放在首项，受控入口汇编按固定步长更新。
/// 仅当前用户执行流在保护区中写入，内核 trap 在原核停止后读取；不是 TCB 的副本。
#[repr(C)]
pub(crate) struct UserCpu {
    pub(crate) depth: AtomicUsize,
    task: AtomicUsize,
    tid: AtomicUsize,
    priority: AtomicIsize,
}

// RF-06：RV64/x86_64 入口用 32 字节步长；改变布局必须同时修改汇编，不能静默错写槽位。
#[cfg(target_pointer_width = "64")]
const _: () =
    assert!(core::mem::size_of::<UserCpu>() == 32 && core::mem::offset_of!(UserCpu, depth) == 0);

impl UserCpu {
    const fn new() -> Self {
        Self {
            depth: AtomicUsize::new(0),
            task: AtomicUsize::new(0),
            tid: AtomicUsize::new(0),
            priority: AtomicIsize::new(LOWEST_PRIORITY),
        }
    }
}

/// 一份用户 vDSO 私有记录。getter 只在用户调用，不在内核执行用户函数。
/// 配置在用户运行前完成；其后不可更换，避免其它核仍在旧 getter 内时覆盖入口范围。
pub(crate) struct UserScheduler {
    cpu_start: AtomicUsize,
    cpu_end: AtomicUsize,
    cpus: [UserCpu; CPU_NUM],
}

impl UserScheduler {
    pub(crate) const fn new() -> Self {
        Self {
            cpu_start: AtomicUsize::new(0),
            cpu_end: AtomicUsize::new(0),
            cpus: [const { UserCpu::new() }; CPU_NUM],
        }
    }
    pub(crate) fn configure(&self, begin: usize, end: usize) -> bool {
        if begin == 0 || end <= begin || self.cpu_start.load(Ordering::Acquire) != 0 {
            return false;
        }
        self.cpu_end.store(end, Ordering::Relaxed);
        self.cpu_start.store(begin, Ordering::Release);
        true
    }
    pub(crate) fn enabled(&self) -> bool {
        self.cpu_start.load(Ordering::Acquire) != 0
    }
    pub(crate) fn getter_window(&self, pc: usize) -> bool {
        let start = self.cpu_start.load(Ordering::Acquire);
        start != 0 && pc >= start && pc < self.cpu_end.load(Ordering::Relaxed)
    }
    pub(crate) fn begin(&self, cpu: usize) {
        self.cpus[cpu]
            .depth
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_add(1))
            .expect("user scheduler depth overflow");
    }
    pub(crate) fn end(&self, cpu: usize) {
        self.cpus[cpu]
            .depth
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
            .expect("user scheduler depth underflow");
    }
    pub(crate) fn depth(&self, cpu: usize) -> usize {
        self.cpus[cpu].depth.load(Ordering::Acquire)
    }
    pub(crate) fn cpu_records(&self) -> *const () {
        self.cpus.as_ptr().cast()
    }
    /// 身份更新发生在保护内；最后 Release 清深度后，trap 才可把它解释成业务现场。
    pub(crate) fn start_task(&self, cpu: usize, task: usize, tid: usize, priority: isize) {
        assert_eq!(
            self.depth(cpu),
            1,
            "task entry still owns nested scheduler regions"
        );
        assert!(task != 0 && tid != 0);
        assert!((crate::HIGHEST_PRIORITY..=LOWEST_PRIORITY).contains(&priority));
        self.cpus[cpu].task.store(task, Ordering::Relaxed);
        self.cpus[cpu].tid.store(tid, Ordering::Relaxed);
        self.cpus[cpu].priority.store(priority, Ordering::Relaxed);
        fence(Ordering::SeqCst);
        self.end(cpu);
    }
    pub(crate) fn snapshot(
        &self,
        cpu: usize,
        pid: usize,
        epoch: usize,
        user: usize,
        pc: usize,
        entry: bool,
    ) -> UserContinuation {
        let depth = self.depth(cpu);
        let business = depth == 0 && !entry;
        if business {
            assert_eq!(
                self.cpus[cpu].task.load(Ordering::Acquire),
                user,
                "user identity was not published"
            );
        }
        UserContinuation {
            pid,
            epoch,
            user,
            stack: 0,
            raw_pc: pc,
            target: TaskId {
                pid,
                tid: if business {
                    self.cpus[cpu].tid.load(Ordering::Acquire)
                } else {
                    0
                },
            },
            priority: self.cpus[cpu].priority.load(Ordering::Acquire),
            region_depth: depth,
            entry_window: entry as u8,
        }
    }
    /// 新用户调度入口由内核预置；没有旧用户流执行才能覆盖本核槽。
    pub(crate) fn schedule_entry(&self, cpu: usize) {
        self.cpus[cpu].task.store(0, Ordering::Relaxed);
        self.cpus[cpu].tid.store(0, Ordering::Relaxed);
        self.cpus[cpu].depth.store(1, Ordering::Release);
    }
    /// 区间外 K 在目标 CPU 重建业务身份；不能恢复旧共享队列的快照。
    pub(crate) fn restore(&self, cpu: usize, saved: UserContinuation) {
        assert_eq!(self.depth(cpu), 0);
        self.cpus[cpu].task.store(saved.user, Ordering::Relaxed);
        self.cpus[cpu]
            .tid
            .store(saved.target.tid, Ordering::Relaxed);
        self.cpus[cpu]
            .priority
            .store(saved.priority, Ordering::Relaxed);
        self.cpus[cpu]
            .depth
            .store(saved.region_depth, Ordering::Release);
    }
    /// 特殊 into_kernel 已真正离开用户态，才允许下一个执行流复用槽位。
    pub(crate) fn leave(&self, cpu: usize) {
        self.cpus[cpu].task.store(0, Ordering::Relaxed);
        self.cpus[cpu].tid.store(0, Ordering::Relaxed);
        self.cpus[cpu].depth.store(0, Ordering::Release);
    }
}

pub(crate) static USER_STATE: UserScheduler = UserScheduler::new();

/// 只包围正常返回的短 API；跨切栈入口显式 enter，由 start_current_task 结束保护。
pub(crate) struct UserRegion(bool);

impl UserRegion {
    pub(crate) fn new() -> Self {
        #[cfg(feature = "vdso_only")]
        enter();
        Self(USER_STATE.enabled())
    }
}
impl Drop for UserRegion {
    fn drop(&mut self) {
        #[cfg(feature = "vdso_only")]
        if self.0 {
            leave_region();
        }
    }
}

#[cfg(feature = "vdso_only")]
pub(crate) fn enter() {
    let getter = USER_STATE.cpu_start.load(Ordering::Acquire);
    if getter != 0 {
        unsafe { crate::arch::enter_user_region(getter, USER_STATE.cpus.as_ptr().cast()) };
    }
}

#[cfg(feature = "vdso_only")]
pub(crate) fn leave_region() {
    use crate::{SMPVirtImpl, SMP};
    // 这里仍受深度保护；不能在业务阶段直接调用退出。
    if USER_STATE.enabled() {
        USER_STATE.end(SMPVirtImpl::cpu_id());
    }
}

#[cfg(feature = "vdso_only")]
pub(crate) fn start_current_task() {
    use crate::{SMPVirtImpl, Task, SMP};
    if !USER_STATE.enabled() {
        return;
    }
    let task = crate::current::get_current_task();
    let tid = task.tid(); // RF-09：身份直接走同一 Task vtable，不再单独注册。
    USER_STATE.start_task(
        SMPVirtImpl::cpu_id(),
        task.to_ptr() as usize,
        tid,
        task.priority(),
    );
}

#[cfg(feature = "vdso_only")]
pub(crate) fn poll(
    task: &'static crate::TaskVirtImpl,
    cx: &mut core::task::Context<'_>,
) -> core::task::Poll<isize> {
    use crate::Task;
    let getter = USER_STATE.cpu_start.load(Ordering::Acquire);
    if getter == 0 {
        return task.poll(cx);
    }
    let mut result = core::mem::MaybeUninit::uninit();
    start_current_task();
    unsafe {
        crate::arch::poll_user_task(
            task.to_ptr(),
            (cx as *mut core::task::Context<'_>).cast(),
            result.as_mut_ptr(),
            getter,
            USER_STATE.cpus.as_ptr().cast(),
        );
        result.assume_init()
    }
}

/// 汇编的业务调用体不取得 CPU 或保留 per-CPU 引用；返回后的第一段汇编重新建立保护。
#[cfg(any(feature = "vdso_only", test))]
pub(crate) unsafe extern "C" fn poll_body(
    task: *const (),
    cx: *mut (),
    result: *mut core::task::Poll<isize>,
) {
    use crate::Task;
    let task = unsafe { crate::TaskVirtImpl::from_ptr(task) };
    let value = task.poll(unsafe { &mut *cx.cast::<core::task::Context<'_>>() });
    unsafe { result.write(value) };
}

// RF-06：主机测试实际执行相同的受控汇编，不加载 VVAR、不模拟 sret。
#[cfg(all(test, not(feature = "vdso_only")))]
#[path = "../arch/user_region.rs"]
mod test_asm;

#[cfg(test)]
#[path = "../../scripts/code-check/host/user_scheduler.rs"]
mod tests;
