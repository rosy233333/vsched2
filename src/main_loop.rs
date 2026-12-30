//! C8 审核：按新版函数图实现的调度循环；旧实现保留在 legacy/main_loop.rs，不参与编译。
//! C8-12 审核：状态/队列交接也在本文件；主机测试复用这些函数，不编译实际切栈/特权入口。

use crate::{
    block_and_wake::{
        block_queue::BlockQueues,
        shared_queue::{is_shared, SharedBlockQueues, SharedWaiter},
    },
    schedule::{receive_queue::ReceiveQueue, scheduler::Scheduler},
    task_state::TaskStateGuard,
    Task, TaskState, TaskVirtImpl,
};
#[cfg(feature = "vdso_only")]
use crate::{
    current::{
        self, get_current_task, get_kernel_scheduler, get_user_data, set_current_task,
        BLOCK_QUEUES, KERNEL_STACKS, STACK_HANDLER, TRAP_WAIT_QUEUES, USER_SCHEDULER,
    },
    set_pre_stack, Context, ContextType, ContextVirtImpl, Irq, IrqVirtImpl, SMPVirtImpl,
    ShadowRuntime, ShadowRuntimeVirtImpl, Stack, StackVirtImpl, VSpace, VSpaceVirtImpl, CPU_NUM,
    SMP,
};
#[cfg(feature = "vdso_only")]
use core::{sync::atomic::Ordering, task::Poll};
#[cfg(feature = "vdso_only")]
use vdso_helper::get_vvar_data;

#[cfg(feature = "vdso_only")]
fn in_kernel() -> bool {
    get_vvar_data!(IN_KERNEL)[SMPVirtImpl::cpu_id()].load(Ordering::Acquire)
}
#[cfg(feature = "vdso_only")]
fn with_stacks<R>(f: impl FnOnce(&mut crate::stack::StackHandler) -> R) -> R {
    let cpu = SMPVirtImpl::cpu_id();
    if in_kernel() {
        f(&mut KERNEL_STACKS[cpu].lock())
    } else {
        f(&mut STACK_HANDLER[cpu].lock())
    }
}

// C8-04/05 审核：切栈前只准备数据并解锁；新栈上的续行才回收已离栈资源。
#[cfg(feature = "vdso_only")]
fn on_empty_stack(next: extern "C" fn() -> !) -> ! {
    let sp = with_stacks(|pool| {
        if pool.current_stack.is_none() {
            pool.current_stack = Some(pool.alloc_stack());
        }
        pool.current_stack.as_ref().unwrap().base() as usize
    });
    assert!(sp != 0 && sp % 16 == 0, "invalid scheduler sp");
    unsafe { crate::arch::switch_stack(sp, next) }
}

// C8-10 审核：只在已恢复的任务栈/新栈上调用；本函数不提前打开中断。
#[cfg(feature = "vdso_only")]
pub(crate) fn reap_stacks() {
    with_stacks(|pool| pool.reap_retired());
}

// C8-09 审核：OS 已把完整现场独立保存到 K/当前内核任务，不借用预保存栈临时帧。
// 原用户栈仅由保存的用户 sp 表示；原内核任务栈由该任务继续持有。
#[cfg(feature = "vdso_only")]
fn prepare_trap_stack(from_user: bool) {
    let cpu = SMPVirtImpl::cpu_id();
    let mut pool = KERNEL_STACKS[cpu].lock();
    pool.reap_retired(); // 入口已实际切到原预保存栈，不能仍在 retired 栈上。
    let active = pool.trap_stack.take().expect("missing presave stack");
    if let Some(old) = pool.current_stack.take() {
        assert!(
            !core::ptr::eq(&*old, &*active),
            "presave stack already active"
        );
        if from_user {
            pool.dealloc_stack(old); // 上次 sret/into_user 已真正离开此内核载体。
        } else {
            let saved = get_current_task().thread_stack();
            assert_eq!(
                old as *mut _ as *mut (), saved,
                "kernel stack not transferred to context"
            );
        }
    }
    pool.current_stack = Some(active);
    let next = pool.alloc_stack();
    let next_sp = next.base();
    pool.trap_stack = Some(next);
    set_pre_stack!(next_sp);
}

/// C8-09 审核：解除 C7 临时门禁；完整保存/清除临时帧是 OS 入口的前置条件。
#[cfg(feature = "vdso_only")]
#[no_mangle]
pub extern "C" fn trap_entry(trap_type: usize, privilege: usize) -> ! {
    assert_eq!(privilege, 0, "user-level interrupts are not supported");
    assert!(trap_type <= 2);
    crate::arch::assert_disable_irq("trap_entry");
    let cpu = SMPVirtImpl::cpu_id();
    // C9-10 审核：trap 已结束本核等待；先于栈/TrapInfo 回调及任何下一任务清零。
    // 不能等 idle 的 wait_irqs 返回，handler 或其它任务可能先运行且不再恢复 idle。
    get_vvar_data!(IS_SLEEPING)[cpu].store(false, Ordering::Release);
    let from_user = !in_kernel();
    let managed = current::USE_SHADOW_POOL.load(Ordering::Acquire);
    if managed {
        current::SHADOW_POOL.reap(cpu, |p| ShadowRuntimeVirtImpl::release(p));
    }
    if trap_type != 2 {
        assert!(
            !current::TRAP_HANDLERS.get(cpu).is_null(),
            "missing trap handler"
        );
    }
    prepare_trap_stack(from_user);
    if from_user && trap_type == 2 {
        // RF-06：into_kernel 真正离开用户调度代码后才清本核标量。
        let state = unsafe { get_user_data(&crate::schedule::user::USER_STATE, None) };
        if state.enabled() {
            state.leave(cpu);
        }
        // RF-06：特殊交接不创建 K；即使 OS 统一采样，也不能把这份快照留给下次普通 trap。
        current::CAPTURED_USER[cpu].lock().take();
    }
    if trap_type != 2 {
        let (task, shadow) = if from_user {
            let user = get_vvar_data!(CURRENT_TASK)[cpu].load(Ordering::Acquire);
            let pid = get_vvar_data!(CURRENT_VSPACE)[cpu].load(Ordering::Acquire);
            let task = if managed {
                let saved = current::CAPTURED_USER[cpu].lock().take().expect("managed trap requires captured continuation");
                assert_eq!(saved.pid, pid);
                assert_eq!(saved.user, user as usize);
                // RF-05：正常保护区不能依赖同步 syscall/缺页完成，违规由 OS 先处理或终止。
                assert!(trap_type == 1 || (saved.region_depth == 0 && saved.entry_window == 0),
                    "synchronous trap inside protected user scheduler");
                current::SHADOW_POOL.begin(cpu, saved);
                unsafe {TaskVirtImpl::from_ptr(current::SHADOW_POOL.current_task(cpu))}
            } else { current::SHADOW_TASKS.begin(cpu, user, pid) };
            set_current_task(task);
            (task, true)
        } else {
            (get_current_task(), false)
        };
        // C9-04 审核：idle 自身故障由 OS 处理，不得把它当业务等待任务阻塞。
        let idle = !shadow && current::IDLE_TASKS.contains(task.to_ptr());
        assert!(!idle || trap_type == 1, "idle fault must be handled by OS");
        get_vvar_data!(IN_KERNEL)[cpu].store(true, Ordering::Release);
        TRAP_WAIT_QUEUES[cpu].submit_saved(task, shadow, trap_type == 1, idle, |ready| {
            get_kernel_scheduler()
                .push_task(ready)
                .expect("kernel ready queue is full");
        });
        // RF-05：此时已在内核预保存/调度栈；区间外交出旧核资源后再允许跨核恢复。
        if managed && from_user {
            let id = current::SHADOW_POOL.trap_for(task.to_ptr());
            let saved = current::SHADOW_POOL.target(id).unwrap();
            assert!(current::SHADOW_POOL.reserve_replacement(cpu, || ShadowRuntimeVirtImpl::allocate()));
            if saved.region_depth == 0 && saved.entry_window == 0 {
                assert!(ShadowRuntimeVirtImpl::prepare_suspend(saved), "user continuation handoff failed");
                let pools = unsafe {get_user_data(&STACK_HANDLER, None)};
                pools[cpu].lock().suspend_shadow(saved.stack);
                get_vvar_data!(CURRENT_TASK)[cpu].store(core::ptr::null_mut(), Ordering::Release);
                assert!(current::SHADOW_POOL.detach(cpu, |task, priority| get_kernel_scheduler().push_shadow(task, priority)));
            }
        }
        current::TRAP_HANDLERS.wake(
            cpu,
            get_vvar_data!(CURRENT_VSPACE)[cpu].load(Ordering::Acquire),
            |handler| {
                get_kernel_scheduler()
                    .push_task(handler)
                    .expect("kernel ready queue is full");
            },
        );
    }
    get_vvar_data!(IN_KERNEL)[cpu].store(true, Ordering::Release);
    on_empty_stack(schedule_current_domain)
}

/// C8-04 审核：OS 已保存 Thread 并转交其栈；多核/退出先离栈，单核其它情况可借用。
#[cfg(feature = "vdso_only")]
#[no_mangle]
pub extern "C" fn thread_entry() -> ! {
    let task = get_current_task();
    let exiting = {
        let guard = TaskStateGuard::new(task);
        let action = guard.set_action(crate::SchedAction::JustBlock);
        guard.set_action(action);
        action == crate::SchedAction::Exit
    };
    // take_current_stack 通常已由 OS 保存调用；兼容 OS 仅复制描述而未摘除记录的实现。
    with_stacks(|pool| {
        if let Some(stack) = pool.current_stack.take() {
            assert_eq!(stack as *mut _ as *mut (), task.thread_stack());
        }
    });
    if CPU_NUM > 1 || exiting {
        on_empty_stack(thread_entry_phase2)
    } else {
        thread_entry_phase2()
    }
}

// C8-04/11 审核：调用到这里时，多核已在新栈；单核只借用、不回收旧线程栈。
#[cfg(feature = "vdso_only")]
pub(crate) extern "C" fn thread_entry_phase2() -> ! {
    reap_stacks();
    finish_current(None);
    schedule_current_domain()
}

#[cfg(feature = "vdso_only")]
fn finish_current(result: Option<isize>) {
    let task = get_current_task();
    // C9-03 审核：idle 的主动让权只存回本核槽，不得走业务阻塞/退出/普通入队。
    let exited = if current::IDLE_TASKS.contains(task.to_ptr()) {
        assert!(result.is_none());
        current::IDLE_TASKS.finish_yield(SMPVirtImpl::cpu_id(), task);
        false
    } else {
        finish_task(
            task,
            result,
            USER_SCHEDULER.get().unwrap(),
            &BLOCK_QUEUES,
            get_vvar_data!(SHARED_BLOCK_QUEUES),
        )
    };
    // C8-01/09 审核：用户调度器内可以暂时无当前任务，K 只保留原始身份，不解引用过渡值。
    get_vvar_data!(CURRENT_TASK)[SMPVirtImpl::cpu_id()]
        .store(core::ptr::null_mut(), Ordering::Release);
    if exited {
        // RF-03：自动关闭稳定登记后才析构；迟到 token 随后只被消费，不再访问已退出 TCB。
        // 旧裸 Waker/通知仍须调用方提前注销并排空，不能由此推导它们也已安全。
        current::NOTIFICATIONS.close_task(task.to_ptr());
        task.dealloc();
    }
}

// C8-11/12 审核：原独立文件中的交接逻辑合回本处；调用者已完成必要离栈。
// finish→状态→发布由同一状态锁保护；退出仅返回标记，由安全栈上的调用者 dealloc。
pub(crate) fn finish_task(
    task: &'static TaskVirtImpl,
    result: Option<isize>,
    scheduler: &Scheduler,
    local: &BlockQueues,
    shared: &SharedBlockQueues,
) -> bool {
    let guard = TaskStateGuard::new(task);
    let (state, queue) = guard.finish(result);
    match state {
        TaskState::Ready => scheduler.push_task(task).expect("ready queue is full"),
        TaskState::Blocked => {
            if let Some(id) = queue {
                let blocked = if is_shared(id) {
                    let waiter = (!task.is_kernel())
                        .then(|| {
                            SharedWaiter::new(task.pid(), task.to_ptr().cast_mut(), task.priority())
                        })
                        .flatten();
                    let parked = waiter.is_some_and(|w| shared.park(id, w).unwrap_or(false));
                    guard.set_state(if parked {
                        TaskState::Blocked
                    } else {
                        TaskState::Ready
                    });
                    parked
                } else {
                    local.block_or_resume(id, task, &guard)
                };
                if !blocked {
                    scheduler.push_task(task).expect("ready queue is full");
                }
            }
        }
        TaskState::Exited => return true,
        TaskState::Running => unreachable!(),
    }
    false
}

#[cfg(feature = "vdso_only")]
extern "C" fn schedule_current_domain() -> ! {
    if in_kernel() {
        match kschedule() {
            0 => run_task(),
            1 => enter_user(),
            2 => run_shadow_task(0),
            _ => unreachable!(),
        }
    } else {
        uschedule()
    }
}

// C8-09/12 审核：K 状态判断与实际选择放在同一文件；Running 表示没有活跃 trap。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum KernelScope {
    Normal,
    KernelOnly,
    Shadow,
}
pub(crate) fn kernel_scope(shadow: Option<&TaskVirtImpl>) -> KernelScope {
    match shadow.map(|task| TaskStateGuard::new(task).state()) {
        None | Some(TaskState::Running) => KernelScope::Normal,
        Some(TaskState::Blocked) => KernelScope::KernelOnly,
        Some(TaskState::Ready) => KernelScope::Shadow,
        Some(TaskState::Exited) => panic!("registered shadow task exited"),
    }
}

/// C8-01/09 审核：只选择内核 Task 或用户进程；K 特殊分支先于正常优先级选择。
#[cfg(feature = "vdso_only")]
#[no_mangle]
pub extern "C" fn kschedule() -> usize {
    crate::arch::assert_disable_irq("kschedule");
    let cpu = SMPVirtImpl::cpu_id();
    // C10-01 审核：初始化中或未初始化的 CPU 不能进入选择/恢复路径。
    assert!(
        current::KERNEL_INIT.cpu_ready(cpu),
        "CPU initialization is incomplete"
    );
    let scheduler = get_kernel_scheduler();
    let managed = current::USE_SHADOW_POOL.load(Ordering::Acquire);
    for _ in 0..crate::PROCESS_NUM {
        let ptr = if managed {current::SHADOW_POOL.current_task(cpu)} else {current::SHADOW_TASKS.get(cpu)};
        let shadow = (!ptr.is_null()).then(|| unsafe { TaskVirtImpl::from_ptr(ptr) });
        let scope = if managed {
            if !current::SHADOW_POOL.bound_ready(cpu).is_null() { KernelScope::Shadow }
            else if current::SHADOW_POOL.user_allowed(cpu) { KernelScope::Normal }
            else { KernelScope::KernelOnly }
        } else {kernel_scope(shadow)};
        if scope == KernelScope::Shadow {
            let task = shadow.unwrap();
            switch_vspace(task.pid());
            set_current_task(task);
            return 2;
        }
        let pid = if scope == KernelScope::KernelOnly {
            0
        } else {
            let kernel_priority = managed.then(|| scheduler.eligible_priority(
                |p| current::SHADOW_POOL.eligible(p, true)));
            match get_vvar_data!(PROCESS_INFO_TABLE)
                .highest_prio_with_kernel(0, get_vvar_data!(RECEIVE_QUEUES), kernel_priority)
            {
                Some((pid, _)) => pid,
                None => break,
            }
        };
        if pid != 0 {
            // 用户入口任何 trap 都需要登记对象；纯内核路径不依赖它们。
            assert!(
                shadow.is_some() && !current::TRAP_HANDLERS.get(cpu).is_null(),
                "user entry requires K/handler registration"
            );
            switch_vspace(pid);
            return 1;
        }
        let selected = if managed {
            scheduler.pop_eligible(|p| current::SHADOW_POOL.eligible(p, scope != KernelScope::KernelOnly))
        } else {scheduler.pop_task()};
        if let (Some(task), _) = selected {
            assert!(task.is_kernel());
            switch_vspace(task.pid());
            set_current_task(task);
            return if managed && current::SHADOW_POOL.contains(task.to_ptr()) {2} else {0};
        }
        if scope == KernelScope::KernelOnly && kernel_scope(shadow) == KernelScope::KernelOnly {
            break;
        }
    }
    // C9-02 审核：队列竞争取空/K 完成后最后复查，不能错过已 Ready 的绑定 K。
    let ptr = if managed {
        current::SHADOW_POOL.bound_ready(cpu)
    } else {
        current::SHADOW_TASKS.get(cpu)
    };
    if !ptr.is_null() {
        let k = unsafe { TaskVirtImpl::from_ptr(ptr) };
        if kernel_scope(Some(k)) == KernelScope::Shadow {
            switch_vspace(k.pid());
            set_current_task(k);
            return 2;
        }
    }
    let task = current::IDLE_TASKS.ready(cpu);
    switch_vspace(0);
    set_current_task(task);
    0
}

/// C8-03/12 审核：接收搬运合回调度循环；有界消费，不等待暂停的生产者/消费者。
pub(crate) fn drain_receive(queue: &ReceiveQueue, scheduler: &Scheduler, pid: usize) -> usize {
    drain_receive_registered(queue, scheduler, pid, &crate::current::NOTIFICATIONS)
}

// RF-03：与生产搬运使用同一函数，测试可提供独立登记表；不把表放入共享区。
pub(crate) fn drain_receive_registered(
    queue: &ReceiveQueue,
    scheduler: &Scheduler,
    pid: usize,
    registry: &crate::notification::NotificationRegistry,
) -> usize {
    // RF-01 / TODO(Q-083)：有界搬运不等待未发布队头；进展仍要求暂停生产者可恢复。
    let Some(mut consumer) = queue.try_consumer() else {
        return 0;
    };
    let mut count = 0;
    #[cfg(feature = "vdso_only")]
    let mut warned = false;
    for _ in 0..crate::RECEIVE_QUEUE_SIZE {
        let Some(entry) = consumer.peek() else {
            break;
        };
        if entry.epoch != 0 {
            let token = crate::NotifyToken { pid, epoch: entry.epoch, serial: entry.task as usize };
            match registry.with_target(token, |task| deliver_notification(task, entry.data, scheduler, pid)) {
                Err(crate::notification::NotifyError::Busy) => break,
                Err(_) => {
                    // RF-03：只有 token 陈旧才走丢弃，不解引用 task；不把 data 当作待释放指针。
                    // 每次搬运至多告警一次，避免迟到通知淹没日志。
                    #[cfg(feature = "vdso_only")]
                    if !warned { warned = true; vdso_helper::log::warn!("stale notification: pid={} epoch={} serial={}", pid, token.epoch, token.serial); }
                }
                Ok(()) => {},
            }
            assert_eq!(consumer.try_pop(), Some(entry));
            count += 1;
            continue;
        }
        assert_eq!(consumer.try_pop(), Some(entry));
        // RF-03：旧入口仍以通信侧保活为前提，不声称任意裸地址可验证。
        let task = unsafe { TaskVirtImpl::from_ptr(entry.task) };
        deliver_notification(task, entry.data, scheduler, pid);
        count += 1;
    }
    // 摘要由 C5 的槽消费 CAS 更新；不另行 store 最低值，不持 consumer 跨运行。
    count
}

fn deliver_notification(task: &'static TaskVirtImpl, data: u64, scheduler: &Scheduler, pid: usize) {
        assert!(
            !task.is_kernel() && task.pid() == pid,
            "notification is not local"
        );
    let guard = TaskStateGuard::new(task);
    // RF-03：与正常结束并发时，登记锁仍保证 TCB 存活；已 Exited 不再写入结果。
    // 这不是裸失效指针检测，旧入口仍必须满足其保活前提。
    if guard.state() == TaskState::Exited {
        return;
    }
    task.set_wake_data(data);
        if guard.notify() {
            scheduler.push_task(task).expect("ready queue is full");
        }
}

/// C8-03 审核：从内核进入也从第一步搬运；用户态不预写 CURRENT_VSPACE。
#[cfg(feature = "vdso_only")]
#[no_mangle]
pub extern "C" fn uschedule() -> ! {
    let arrived = with_stacks(|pool| {
        if pool.entry_stack.is_some() {
            pool.adopt_entry();
            true
        } else {
            false
        }
    });
    reap_stacks();
    let scheduler = USER_SCHEDULER
        .get()
        .expect("user scheduler not initialized");
    let pid = scheduler.global_index();
    assert!(pid != 0 && !in_kernel());
    drain_receive(
        get_vvar_data!(RECEIVE_QUEUES).get(pid).unwrap(),
        scheduler,
        pid,
    );
    let local_priority = scheduler.hightest_priority();
    if !arrived
        && get_vvar_data!(PROCESS_INFO_TABLE)
            .highest_prio_process(pid, get_vvar_data!(RECEIVE_QUEUES))
            .is_some_and(|(_, priority)| priority < local_priority)
    {
        leave_user();
    }
    if let (Some(task), _) = scheduler.pop_task() {
        assert!(!task.is_kernel() && task.pid() == pid);
        set_current_task(task);
        run_task();
    }
    leave_user()
}

#[cfg(feature = "vdso_only")]
fn leave_user() -> ! {
    // C8-08 审核：本域交接对象地址/用户 sp，内核不执行用户 base/dealloc；不持锁跨 trap。
    with_stacks(|pool| pool.prepare_user_departure());
    ContextVirtImpl::into_kernel()
}

#[cfg(feature = "vdso_only")]
#[no_mangle]
extern "C" fn enter_user() -> ! {
    let cpu = SMPVirtImpl::cpu_id();
    let pools = unsafe { get_user_data(&STACK_HANDLER, None) };
    // RF-06：覆盖首次 bootstrap、初始化回调及 raw_uschedule 之前的用户入口。
    let state = unsafe { get_user_data(&crate::schedule::user::USER_STATE, None) };
    assert!(
        !current::USE_SHADOW_POOL.load(Ordering::Acquire) || state.enabled(),
        "pool K requires a configured user scheduler"
    );
    if state.enabled() {
        state.schedule_entry(cpu);
    }
    let cached = {
        let mut pool = pools[cpu].lock();
        // RF-05：连续 trap 后未执行的空入口可以直接复用，不能让它占住额外延迟槽。
        pool.reuse_spare_entry();
        pool.entry_stack.as_ref().map(|entry| entry.sp)
    };
    let sp = if let Some(sp) = cached {
        sp
    } else {
        // C8-07 审核：分配时不持用户锁；只按需一条，不能调用普通内核 Stack::alloc 顶替。
        let entry = StackVirtImpl::alloc_user();
        assert!(
            entry.is_valid(),
            "OS did not supply a valid user entry stack"
        );
        let sp = entry.sp;
        let mut pool = pools[cpu].lock();
        assert!(pool.entry_stack.is_none() && pool.current_stack.is_none());
        pool.entry_stack = Some(entry);
        sp
    };
    get_vvar_data!(CURRENT_TASK)[cpu].store(core::ptr::null_mut(), Ordering::Release);
    get_vvar_data!(IN_KERNEL)[cpu].store(false, Ordering::Release);
    ContextVirtImpl::into_user(sp);
    panic!("Context::into_user returned")
}

/// C8-04/05 审核：Coroutine 只在空调度栈上 poll；Thread/Trap 的活动旧栈延后回收。
#[cfg(feature = "vdso_only")]
#[no_mangle]
pub extern "C" fn run_task() -> ! {
    let task = get_current_task();
    if task.context_type() == ContextType::Coroutine {
        on_empty_stack(run_coroutine)
    } else {
        let target = task.thread_stack();
        assert!(!target.is_null(), "saved context has no stack");
        with_stacks(|pool| {
            if pool
                .current_stack
                .as_ref()
                .is_some_and(|s| *s as *const _ as *mut () != target)
            {
                pool.retire_current();
            }
            if pool.current_stack.is_none() {
                pool.current_stack = Some(unsafe { StackVirtImpl::from_mut(target) });
            }
        });
        run_thread()
    }
}

#[cfg(feature = "vdso_only")]
pub(crate) extern "C" fn run_coroutine() -> ! {
    reap_stacks();
    let task = get_current_task();
    {
        let guard = TaskStateGuard::new(task);
        assert_eq!(guard.set_state(TaskState::Running), TaskState::Ready);
        // C8-03 审核：不清 action，保留 Ready/领取后到 poll 前到达的通知。
    }
    let waker = crate::block_and_wake::waker::waker_from_task(task);
    let mut cx = core::task::Context::from_waker(&waker);
    IrqVirtImpl::restore(task.get_irq_state());
    // RF-06：业务期间退出保护，汇编返回闸门先重建保护，再执行后续调度操作。
    let result = crate::schedule::user::poll(task, &mut cx);
    task.set_irq_state(IrqVirtImpl::disable());
    // C8-13 审核：在途 poll 可能经 trap/sret 恢复，未经过 Thread 返回包装。
    // 此刻已在该 poll 的实际栈上；回收上一轮已离开的调度栈，再发布/销毁任务，
    // 统一覆盖 Ready 和全部 Pending action。不能挪到 restore_trap 前回收尚活动的栈。
    reap_stacks();
    // C8-04 审核：协程中 resched 可暂存 Thread；正常 poll 返回后 OS 必须交还其栈/类型。
    assert_eq!(
        task.context_type(),
        ContextType::Coroutine,
        "poll return must relinquish Thread context ownership"
    );
    finish_current(match result {
        Poll::Ready(value) => Some(value),
        Poll::Pending => None,
    });
    schedule_current_domain()
}

#[cfg(feature = "vdso_only")]
pub(crate) extern "C" fn run_thread() -> ! {
    let task = get_current_task();
    assert_eq!(
        TaskStateGuard::new(task).set_state(TaskState::Running),
        TaskState::Ready
    );
    // C8-10 审核：IRQ 此时仍关闭；Thread 返回包装/首次 bootstrap 才恢复，Trap 用 sret。
    match task.context_type() {
        ContextType::Thread => task.restore_thread_context(),
        ContextType::Trap => task.restore_trap_context(),
        ContextType::Coroutine => unreachable!(),
    }
    panic!("context restore returned")
}

/// C8-09 审核：完整现场在 K 内，当前内核栈仅作恢复载体，允许同栈且不读取 K.thread_stack。
#[cfg(feature = "vdso_only")]
#[no_mangle]
pub extern "C" fn run_shadow_task(_stack_status: usize) -> ! {
    crate::arch::assert_disable_irq("run_shadow_task");
    let cpu = SMPVirtImpl::cpu_id();
    if current::USE_SHADOW_POOL.load(Ordering::Acquire) {
        let task = get_current_task();
        if current::SHADOW_POOL.current_task(cpu).cast_const() == task.to_ptr() {
            assert!(
                current::SHADOW_POOL.reserve_replacement(cpu, || ShadowRuntimeVirtImpl::allocate())
            );
        }
        let (saved, disposition) = current::SHADOW_POOL
            .claim(cpu, task.to_ptr())
            .expect("managed K was not eligible");
        // RF-05：先取得下一次 trap 容器；不在恢复汇编读完前把当前 K 还给缓存。
        assert!(current::SHADOW_POOL.prepare_cpu(cpu, || ShadowRuntimeVirtImpl::allocate()));
        if disposition == crate::ShadowDisposition::Discard {
            // RF-05：整体终止已停止该域执行；保护区可能有未完成的栈交接，
            // 不能按普通脱离假定 current/entry/retired 的组合，由 OS 结清整个域。
            ShadowRuntimeVirtImpl::discard(saved);
            current::SHADOW_POOL.retire_after_restore(cpu, task.to_ptr());
            current::SHADOW_POOL.reap(cpu, |p| ShadowRuntimeVirtImpl::release(p));
            get_vvar_data!(CURRENT_TASK)[cpu].store(core::ptr::null_mut(), Ordering::Release);
            schedule_current_domain();
        }
        assert_eq!(
            get_vvar_data!(RUNTIME_EPOCH)[saved.pid].load(Ordering::Acquire),
            saved.epoch,
            "old runtime cannot resume"
        );
        let resumed =
            ShadowRuntimeVirtImpl::prepare_restore(task.to_ptr().cast_mut(), saved, disposition);
        assert!(
            resumed.pid == saved.pid && resumed.epoch == saved.epoch,
            "managed restore preparation failed or changed runtime"
        );
        if disposition != crate::ShadowDisposition::UserCleanup {
            assert_eq!(
                resumed.user, saved.user,
                "normal resume changed execution identity"
            );
        }
        // RF-05：区间内未脱离，原核槽位仍属旧续体；区间外在目标核按标量重建栈记录。
        if saved.region_depth == 0 && saved.entry_window == 0 {
            let pools = unsafe { get_user_data(&STACK_HANDLER, None) };
            pools[cpu].lock().restore_shadow(resumed.stack);
            let state = unsafe { get_user_data(&crate::schedule::user::USER_STATE, None) };
            state.restore(cpu, resumed);
        }
        TaskStateGuard::new(task).set_state(TaskState::Running);
        current::SHADOW_POOL.retire_after_restore(cpu, task.to_ptr());
        // RF-05：清理入口有自己的执行身份，不能在回调之后又覆盖为已取消的 U。
        get_vvar_data!(CURRENT_TASK)[cpu].store(resumed.user as *mut (), Ordering::Release);
        get_vvar_data!(IN_KERNEL)[cpu].store(false, Ordering::Release);
        task.restore_trap_context();
        panic!("managed shadow restore returned");
    }
    let task = current::SHADOW_TASKS.resume(
        cpu,
        &get_vvar_data!(CURRENT_TASK)[cpu],
        &get_vvar_data!(IN_KERNEL)[cpu],
    );
    task.restore_trap_context();
    panic!("shadow restore returned")
}

// C8-01 审核：实际切换成功后才发布 CURRENT_VSPACE；空 vspace 保留实际页表身份。
#[cfg(feature = "vdso_only")]
fn switch_vspace(pid: usize) {
    let cpu = SMPVirtImpl::cpu_id();
    if get_vvar_data!(CURRENT_VSPACE)[cpu].load(Ordering::Acquire) == pid {
        return;
    }
    let ptr = get_vvar_data!(PROCESS_INFO_TABLE).table[pid]
        .vspace
        .load(Ordering::Acquire);
    if ptr.is_null() {
        assert_eq!(pid, 0);
        return;
    }
    unsafe {
        VSpaceVirtImpl::from_mut(ptr).into_vspace();
    }
    get_vvar_data!(CURRENT_VSPACE)[cpu].store(pid, Ordering::Release);
}
