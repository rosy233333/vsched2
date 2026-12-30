//! RF-04：可选池化 K，依据 R-023/R-010；旧 per-CPU K 路径仍保留。
//! 记录由 OS 分配，登记链/缓存仅在内核私有映射，不在 VVAR 中保存堆容器。

#[cfg(any(feature = "vdso_only", test))]
use crate::{
    task_state::TaskStateGuard, Task, TaskState, TaskVirtImpl, HIGHEST_PRIORITY, LOWEST_PRIORITY,
};
use core::{
    ptr,
    sync::atomic::{AtomicUsize, Ordering},
};
use spin::mutex::SpinMutex;

/// 不变任务身份，与 Task::pid 的当前执行地址空间区别开。
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct TaskId {
    /// 身份所属域；K/handler 自己的身份属于内核域。
    pub pid: usize,
    /// 域内任务号，0 保留给无业务任务的调度阶段。
    pub tid: usize,
}

/// 本次 trap 唯一编号；不重复使用地址来代替周期。
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct TrapId(pub usize);

/// 通信请求的独立编号；一个 trap 可关联多个不同请求。
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct RequestId(pub usize);

/// OS 在原始 PC 尚未改写时提供的标量现场说明；不含可跨域调用的函数指针。
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UserContinuation {
    /// 用户调度域。
    pub pid: usize,
    /// 本轮运行时实例。
    pub epoch: usize,
    /// 业务任务身份；tid=0 表示调度阶段。
    pub target: TaskId,
    /// 原 CURRENT_TASK，只恢复值、不在内核解引用。
    pub user: usize,
    /// 该执行流持有的用户栈对象值；区间外由 capture_user_continuation 采样，OS 无需猜测。
    /// 区间内不读取可能正在更新的栈槽；整体废弃时 OS 按本域资源记录清理。
    pub stack: usize,
    /// trap 原始 PC，必须在改写 syscall 返回 PC 前记录。
    pub raw_pc: usize,
    /// 陷入时优先级快照。
    pub priority: isize,
    /// 非零表示不可交接；未知判定也必须设为非零。
    pub region_depth: usize,
    /// 短入口 PC 窗口命中标记；覆盖取得 CPU 编号但深度尚未发布的空档。
    pub entry_window: u8,
}

// RF-05：未知现场默认不允许脱离。调用侧必须明确提供可信判定，
// 不能只填 pid/身份再依靠 Default 的零值意外授权跨核恢复。
impl Default for UserContinuation {
    fn default() -> Self {
        Self {
            pid: 0,
            epoch: 0,
            target: TaskId::default(),
            user: 0,
            stack: 0,
            raw_pc: 0,
            priority: 0,
            region_depth: 1,
            entry_window: 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Free,
    /// 已为当前 CPU 或替代槽预留，但没有活跃用户现场；不在就绪队列。
    Slot,
    /// 保留原核恢复权；未完成时只允许原核继续调度普通内核任务。
    Bound,
    /// 原核已交出资源；done 后只有一份内核就绪发布权。
    Detached,
    /// 已取得唯一恢复权，完成方不能再修改现场。
    Selected,
    /// 恢复汇编尚可能读取；下一次真实 trap 才可转 Free。
    Restoring,
}

/// OS 分配的 K 及独立保存记录；字段私有，避免外界绕过状态机。
pub struct ShadowRecord {
    /// OS 内核任务地址及其独立身份；不复用用户 TaskId 冒充 K。
    task: usize,
    identity: TaskId,
    /// 内核登记链；仅在池锁内维护，不是共享区中的跨域链表。
    next: *mut ShadowRecord,
    /// K 交接阶段独立于 TaskState，不能用 Ready/Blocked 代替绑定关系。
    phase: Phase,
    trap: TrapId,
    /// 只保存标量，用户 Task/栈对象仍由所属域访问。
    saved: UserContinuation,
    done: bool,
    disposition: ShadowDisposition,
}

// RF-04：仅注册表锁/唯一恢复权的持有者修改记录，用户永不访问此对象。
unsafe impl Send for ShadowRecord {}

impl ShadowRecord {
    /// OS 提供全新的、未入队的内核 K；task 与记录都交给调度模块保活到 release 回调。
    pub fn new(task: *mut (), identity: TaskId) -> Self {
        Self {
            task: task as usize,
            identity,
            next: ptr::null_mut(),
            phase: Phase::Free,
            trap: TrapId(0),
            saved: UserContinuation {
                pid: 0,
                epoch: 0,
                target: TaskId { pid: 0, tid: 0 },
                user: 0,
                stack: 0,
                raw_pc: 0,
                priority: 0,
                region_depth: 0,
                entry_window: 1,
            },
            done: false,
            disposition: ShadowDisposition::Resume,
        }
    }
    /// 取得 OS 负责释放的任务地址；只能在 allocate/release 或静止关闭时使用。
    pub fn task(&self) -> *mut () {
        self.task as *mut ()
    }
}

/// 完成/取消共同决定恢复去向；不会自动销毁 U 或执行其 Drop。
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShadowDisposition {
    /// 继续原现场。
    Resume,
    /// OS 已在合法上下文中写入取消返回值，恢复后由业务协作退出。
    Cancel,
    /// OS 已完成安全检查并改造为本域清理入口。
    UserCleanup,
    /// 旧域整体关闭，不再执行现场。
    Discard,
}

#[cfg(any(feature = "vdso_only", test))]
/// RF-08：池化 K 的唯一登记/状态机入口；登记锁只保护交接，不跨分配、切栈或 sret。
pub(crate) struct ShadowPool<const N: usize> {
    state: SpinMutex<ShadowPoolState<N>>,
    next: AtomicUsize,
}
#[cfg(any(feature = "vdso_only", test))]
/// RF-08：内核私有登记表；head 串联 OS 交付且仍由模块保活的 K，绝不映射到 VVAR。
/// slots 为每核下一次 trap 容器，spares 是发布旧 K 前准备的替代容器，retired 等待恢复尾部离开。
struct ShadowPoolState<const N: usize> {
    head: *mut ShadowRecord,
    slots: [*mut ShadowRecord; N],
    // RF-04：先准备替代实体，再原子交出槽位；不能先发布旧 K 后才发现分配失败。
    spares: [*mut ShadowRecord; N],
    retired: [*mut ShadowRecord; N],
}
#[cfg(any(feature = "vdso_only", test))]
unsafe impl<const N: usize> Send for ShadowPoolState<N> {}

#[cfg(any(feature = "vdso_only", test))]
impl<const N: usize> ShadowPool<N> {
    pub(crate) const fn new() -> Self {
        Self {
            state: SpinMutex::new(ShadowPoolState {
                head: ptr::null_mut(),
                slots: [ptr::null_mut(); N],
                spares: [ptr::null_mut(); N],
                retired: [ptr::null_mut(); N],
            }),
            next: AtomicUsize::new(1),
        }
    }
    pub(crate) fn current_task(&self, cpu: usize) -> *mut () {
        let state = self.state.lock();
        state
            .slots
            .get(cpu)
            .filter(|p| !p.is_null())
            .map_or(ptr::null_mut(), |p| unsafe { (**p).task() })
    }
    /// RF-04：锁内只找缓存；缓存空先解锁再调用 OS 分配，绝不退回等待用户释放 K。
    pub(crate) fn prepare_cpu(
        &self,
        cpu: usize,
        allocate: impl FnOnce() -> *mut ShadowRecord,
    ) -> bool {
        self.supply_into(cpu, false, allocate)
    }
    pub(crate) fn reserve_replacement(
        &self,
        cpu: usize,
        allocate: impl FnOnce() -> *mut ShadowRecord,
    ) -> bool {
        self.supply_into(cpu, true, allocate)
    }
    fn supply_into(
        &self,
        cpu: usize,
        spare: bool,
        allocate: impl FnOnce() -> *mut ShadowRecord,
    ) -> bool {
        {
            let mut state = self.state.lock();
            if cpu >= N {
                return false;
            }
            if !(if spare {
                state.spares[cpu]
            } else {
                state.slots[cpu]
            })
            .is_null()
            {
                return true;
            }
            let mut p = state.head;
            while !p.is_null() {
                let record = unsafe { &mut *p };
                if record.phase == Phase::Free {
                    record.phase = Phase::Slot;
                    if spare {
                        state.spares[cpu] = p;
                    } else {
                        state.slots[cpu] = p;
                    }
                    return true;
                }
                p = record.next;
            }
        }
        let p = allocate();
        assert!(!p.is_null(), "shadow allocation failed");
        let record = unsafe { &mut *p };
        assert!(record.task != 0 && record.identity.pid == 0 && record.identity.tid != 0);
        let task = unsafe { TaskVirtImpl::from_ptr(record.task as *const ()) };
        assert!(task.is_kernel());
        TaskStateGuard::new(task).set_state(TaskState::Running);
        let mut state = self.state.lock();
        assert!(
            (if spare {
                state.spares[cpu]
            } else {
                state.slots[cpu]
            })
            .is_null(),
            "concurrent supply on same CPU"
        );
        let mut other = state.head;
        while !other.is_null() {
            assert!(
                other != p
                    && unsafe { (*other).task } != record.task
                    && unsafe { (*other).identity } != record.identity,
                "duplicate shadow allocation/identity"
            );
            other = unsafe { (*other).next };
        }
        record.next = state.head;
        record.phase = Phase::Slot;
        state.head = p;
        if spare {
            state.spares[cpu] = p;
        } else {
            state.slots[cpu] = p;
        }
        true
    }
    pub(crate) fn begin(&self, cpu: usize, saved: UserContinuation) -> TrapId {
        assert!(saved.pid > 0 && saved.pid < crate::PROCESS_NUM && saved.epoch != 0);
        assert!((HIGHEST_PRIORITY..=LOWEST_PRIORITY).contains(&saved.priority));
        let state = self.state.lock();
        let p = state.slots[cpu];
        assert!(!p.is_null(), "managed shadow slot missing");
        let record = unsafe { &mut *p };
        assert_eq!(record.phase, Phase::Slot);
        let id = TrapId(
            self.next
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_add(1))
                .expect("trap generation exhausted"),
        );
        record.saved = saved;
        record.trap = id;
        record.done = false;
        record.phase = Phase::Bound;
        record.disposition = ShadowDisposition::Resume;
        let task = unsafe { TaskVirtImpl::from_ptr(record.task as *const ()) };
        assert!(task.is_kernel() && task.context_type() == crate::ContextType::Trap);
        let guard = TaskStateGuard::new(task);
        assert_eq!(
            guard.state(),
            TaskState::Running,
            "K was not idle before capture"
        );
        task.set_pid(saved.pid);
        guard.set_state(TaskState::Blocked);
        id
    }
    /// 完整保存并实际离开原执行栈后才可脱离；区间内绝不脱离。
    pub(crate) fn detach(
        &self,
        cpu: usize,
        publish: impl FnOnce(&'static TaskVirtImpl, isize),
    ) -> bool {
        let mut state = self.state.lock();
        let p = state.slots[cpu];
        if p.is_null() {
            return false;
        }
        let record = unsafe { &mut *p };
        if record.phase != Phase::Bound
            || record.saved.region_depth != 0
            || record.saved.entry_window != 0
        {
            return false;
        }
        assert!(
            !state.spares[cpu].is_null(),
            "replacement K must be prepared before detach"
        );
        record.phase = Phase::Detached;
        state.slots[cpu] = core::mem::replace(&mut state.spares[cpu], ptr::null_mut());
        if record.done {
            publish(
                unsafe { TaskVirtImpl::from_ptr(record.task as *const ()) },
                record.saved.priority,
            );
        }
        true
    }
    fn find(state: &ShadowPoolState<N>, id: TrapId) -> *mut ShadowRecord {
        let mut p = state.head;
        while !p.is_null() {
            if unsafe {
                (*p).trap == id
                    && matches!((*p).phase, Phase::Bound | Phase::Detached | Phase::Selected)
            } {
                return p;
            }
            p = unsafe { (*p).next };
        }
        ptr::null_mut()
    }
    pub(crate) fn trap_for(&self, task: *const ()) -> TrapId {
        let state = self.state.lock();
        let mut p = state.head;
        while !p.is_null() {
            let record = unsafe { &*p };
            if record.task == task as usize
                && matches!(
                    record.phase,
                    Phase::Bound | Phase::Detached | Phase::Selected
                )
            {
                return record.trap;
            }
            p = record.next;
        }
        TrapId(0)
    }
    pub(crate) fn target(&self, id: TrapId) -> Option<UserContinuation> {
        let state = self.state.lock();
        let p = Self::find(&state, id);
        (!p.is_null()).then(|| unsafe { (*p).saved })
    }
    /// RF-04：写结果回调与完成/取消同锁；不得阻塞、嵌套调用调度 API 或保留指针。
    pub(crate) fn complete(
        &self,
        id: TrapId,
        disposition: ShadowDisposition,
        write: impl FnOnce(*mut ()),
        publish: impl FnOnce(&'static TaskVirtImpl, isize),
    ) -> bool {
        let state = self.state.lock();
        let p = Self::find(&state, id);
        if p.is_null() {
            return false;
        }
        let record = unsafe { &mut *p };
        if record.done || record.phase == Phase::Selected {
            return false;
        }
        // RF-05：调度区间的活跃帧不能被伪造清理入口覆盖；须先原核完成交接，
        // 或由 OS 停止整个域后按 Discard 结清，不能仅靠改 PC 跳过持锁/栈责任。
        if disposition == ShadowDisposition::UserCleanup
            && (record.saved.region_depth != 0 || record.saved.entry_window != 0)
        {
            return false;
        }
        write(record.task());
        record.disposition = disposition;
        record.done = true;
        let task = unsafe { TaskVirtImpl::from_ptr(record.task as *const ()) };
        TaskStateGuard::new(task).set_state(TaskState::Ready);
        if record.phase == Phase::Detached {
            publish(task, record.saved.priority);
        }
        true
    }
    pub(crate) fn priority(&self, task: *const ()) -> Option<isize> {
        let state = self.state.try_lock()?;
        let mut p = state.head;
        while !p.is_null() {
            let r = unsafe { &*p };
            if r.task == task as usize && r.phase == Phase::Detached {
                return Some(r.saved.priority);
            }
            p = r.next;
        }
        None
    }
    pub(crate) fn contains(&self, task: *const ()) -> bool {
        let state = self.state.lock();
        let mut p = state.head;
        while !p.is_null() {
            if unsafe { (*p).task == task as usize } {
                return true;
            }
            p = unsafe { (*p).next };
        }
        false
    }
    pub(crate) fn bound_ready(&self, cpu: usize) -> *mut () {
        let state = self.state.lock();
        let p = state.slots[cpu];
        if p.is_null() {
            return ptr::null_mut();
        }
        let r = unsafe { &*p };
        if r.phase == Phase::Bound && r.done {
            r.task()
        } else {
            ptr::null_mut()
        }
    }
    pub(crate) fn user_allowed(&self, cpu: usize) -> bool {
        let state = self.state.lock();
        let p = state.slots[cpu];
        p.is_null() || unsafe { (*p).phase == Phase::Slot }
    }
    /// 队列锁内只 try_lock，避免完成方 registry→queue 与选择方 queue→registry 死锁。
    pub(crate) fn eligible(&self, task: *const (), user_allowed: bool) -> bool {
        let Some(state) = self.state.try_lock() else {
            return false;
        };
        let mut p = state.head;
        while !p.is_null() {
            let r = unsafe { &*p };
            if r.task == task as usize {
                return user_allowed && r.phase == Phase::Detached && r.done;
            }
            p = r.next;
        }
        true
    }
    pub(crate) fn has_active_process(&self, pid: usize) -> bool {
        let state = self.state.lock();
        let mut p = state.head;
        while !p.is_null() {
            let r = unsafe { &*p };
            if r.saved.pid == pid && !matches!(r.phase, Phase::Free | Phase::Slot) {
                return true;
            }
            p = r.next;
        }
        false
    }
    pub(crate) fn claim(
        &self,
        cpu: usize,
        task: *const (),
    ) -> Option<(UserContinuation, ShadowDisposition)> {
        let mut state = self.state.lock();
        let mut p = state.head;
        while !p.is_null() {
            let r = unsafe { &mut *p };
            if r.task == task as usize
                && r.done
                && matches!(r.phase, Phase::Bound | Phase::Detached)
            {
                if r.phase == Phase::Bound && state.slots[cpu] != p {
                    return None;
                }
                if r.phase == Phase::Detached {
                    let slot = state.slots[cpu];
                    if !slot.is_null() && unsafe { (*slot).phase != Phase::Slot } {
                        return None;
                    }
                }
                r.phase = Phase::Selected;
                if state.slots[cpu] == p {
                    assert!(
                        !state.spares[cpu].is_null(),
                        "bound restore requires a replacement K"
                    );
                    state.slots[cpu] = core::mem::replace(&mut state.spares[cpu], ptr::null_mut());
                }
                return Some((r.saved, r.disposition));
            }
            p = r.next;
        }
        None
    }
    /// 完成已发布但尚未恢复时，允许生命周期处置取代普通恢复；不重复发布。
    pub(crate) fn dispose(
        &self,
        id: TrapId,
        disposition: ShadowDisposition,
        write: impl FnOnce(*mut ()),
        publish: impl FnOnce(&'static TaskVirtImpl, isize),
    ) -> bool {
        if disposition == ShadowDisposition::Resume {
            return false;
        }
        let state = self.state.lock();
        let p = Self::find(&state, id);
        if p.is_null() {
            return false;
        }
        let r = unsafe { &mut *p };
        if r.phase == Phase::Selected || r.disposition != ShadowDisposition::Resume {
            return false;
        }
        if disposition == ShadowDisposition::UserCleanup
            && (r.saved.region_depth != 0 || r.saved.entry_window != 0)
        {
            return false;
        }
        write(r.task());
        let was_done = r.done;
        r.done = true;
        r.disposition = disposition;
        let task = unsafe { TaskVirtImpl::from_ptr(r.task as *const ()) };
        TaskStateGuard::new(task).set_state(TaskState::Ready);
        if !was_done && r.phase == Phase::Detached {
            publish(task, r.saved.priority);
        }
        true
    }
    pub(crate) fn retire_after_restore(&self, cpu: usize, task: *const ()) {
        let mut state = self.state.lock();
        assert!(state.retired[cpu].is_null());
        let mut p = state.head;
        while !p.is_null() {
            let r = unsafe { &mut *p };
            if r.task == task as usize && r.phase == Phase::Selected {
                r.phase = Phase::Restoring;
                state.retired[cpu] = p;
                return;
            }
            p = r.next;
        }
        panic!("shadow restore was not claimed");
    }
    /// 下一次已进入内核，证明上一轮恢复汇编不再读取记录；此时才可复用。
    pub(crate) fn reap(&self, cpu: usize, release: impl FnOnce(*mut ShadowRecord)) {
        let mut state = self.state.lock();
        let p = core::mem::replace(&mut state.retired[cpu], ptr::null_mut());
        if !p.is_null() {
            let r = unsafe { &mut *p };
            assert_eq!(r.phase, Phase::Restoring);
            r.phase = Phase::Free;
            r.trap = TrapId(0);
            r.saved = UserContinuation::default();
            let task = unsafe { TaskVirtImpl::from_ptr(r.task as *const ()) };
            TaskStateGuard::new(task).set_state(TaskState::Running);
            // RF-04：缓存满才移除；释放回调不在登记锁内运行，不能释放仍在恢复的 K。
            let mut free = 0;
            let mut cursor = state.head;
            while !cursor.is_null() {
                if unsafe { (*cursor).phase == Phase::Free } {
                    free += 1;
                }
                cursor = unsafe { (*cursor).next };
            }
            if free > crate::STACK_POOL_SIZE {
                let mut link = &mut state.head as *mut *mut ShadowRecord;
                unsafe {
                    while *link != p {
                        link = &mut (**link).next;
                    }
                    *link = (*p).next;
                    (*p).next = ptr::null_mut();
                }
                drop(state);
                release(p);
            }
        }
    }
}
