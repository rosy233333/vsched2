//! C8-01 审核：旧调度循环原样保留供审核；本文件不声明为模块，不参与编译。
//! 调度循环
//!
//! 结构详见：[调度循环结构图](../doc/draft/新版设计/任务切换模型（新版调度算法）.png)
//!
//! 几个函数的运行顺序：`trap_entry` -> `run_task`，`schedule` -> `run_task`，之后在`schedule`和`run_task`中循环，使用`jmp`相互跳转实现循环

use core::{sync::atomic::Ordering, task::Poll};

// C1 审核：循环中的开关中断统一经 Irq vtable，移除直接 kernel_guard 依赖。
// 依据：doc/design/irq-interface.md「规则与不变量」I-01/I-02。
// C2-03 审核：状态/action 通过 TaskStateGuard 访问；IRQ 保护与状态锁分别负责本核和跨核同步。
use crate::{
    arch::{assert_disable_irq, wait_irqs},
    block_and_wake::waker::waker_from_task,
    current::{
        self, get_current_task, get_kernel_scheduler, get_user_data, set_current_task,
        BLOCK_QUEUES, KERNEL_STACKS, STACK_HANDLER, TRAP_WAIT_QUEUES, USER_SCHEDULER,
    },
    get_sp,
    interface::{
        Context, ContextType, ContextVirtImpl, Irq, IrqVirtImpl, SMPVirtImpl, Task, TaskState,
        TaskVirtImpl, TrapInfoVirtImpl, VSpace, VSpaceVirtImpl, SMP,
    },
    jump_to_trampoline,
    schedule::scheduler::Scheduler,
    set_pre_stack,
    stack::{coroutine_trampoline, tep2_trampoline, thread_trampoline},
    task_state::TaskStateGuard,
    SchedAction, Stack, StackVirtImpl, TrapInfo, CPU_NUM,
};
use vdso_helper::{
    get_vvar_data,
    log::{info, warn},
};

/// 同步trap入口
///
/// 切换栈，进入`trap_handle`
///
/// 参数：
///
/// - trap_type: trap类型
///     - 0: 不是外部中断
///     - 1: 外部中断
///     - 2: 特殊参数的系统调用，仅用于“从用户态调度器进入内核”的情况。
/// - privilege: （trap后的）当前特权级
///     - 0: 内核态
///     - 1: 用户态
///
/// 返回值：下一步的跳转目标
///
/// - 0: `trap_handle`
/// - 1: `kschedule`
/// - 2: `uschedule`
/// - 3: `utok_schedule`
// C6-06 审核：旧入口包含跨域 Task 调用与 push_prev_task，禁用保留供 C8 审核，不混用 K。
#[cfg(any())]
pub extern "C" fn legacy_trap_entry(trap_type: usize, privilege: usize) -> usize {
    // C3-05 审核：按 Q-073，中间态没有有效 handler；在改栈、任务状态或入队前拒绝普通 trap。
    // 参数 2 的主动 into_kernel 路径暂沿用；C6/C7 接入 K/登记 handler 后移除此限制。
    assert_eq!(trap_type, 2, "trap processing requires the C6/C7 paths");
    // C1 审核：只有明确位于内核的入口才读取 CSR；用户入口不能执行原来的无条件断言。
    // 依据：doc/design/irq-interface.md「规则与不变量」I-02。
    if privilege == 0 {
        assert_disable_irq("trap_entry");
    }
    match privilege {
        0 => get_vvar_data!(IN_KERNEL)[SMPVirtImpl::cpu_id()].store(true, Ordering::Release),
        1 => get_vvar_data!(IN_KERNEL)[SMPVirtImpl::cpu_id()].store(false, Ordering::Release),
        privilege => unreachable!("unknown privilege level: {privilege}"),
    }
    match trap_type {
        // 普通同步 trap，进入 trap 处理流程。
        0 => {
            if privilege == 0 {
                let cpu_id = SMPVirtImpl::cpu_id();
                // 检查当前核心是否正在休眠，若是则panic，因为同步trap处理流程（异常、系统调用）不应在休眠状态下运行。
                let scheduler_waiting = get_vvar_data!(IS_SLEEPING)[cpu_id].load(Ordering::Acquire);
                assert!(!scheduler_waiting, "trap entry: cpu {cpu_id} is sleeping");
                // C4-05 审核：迁移旧同步 trap 的栈调用点；普通 trap 仍由 C3 入口断言禁用。
                let mut stacks = KERNEL_STACKS[cpu_id].lock();
                // info!("[trap_entry:sync] old_sscratch={:#x}", old_sscratch);
                let new_stack = stacks.alloc_stack();
                // warn!(
                //     "alloc trap stack: {:#x}(base {:#x})",
                //     new_stack as *mut _ as usize,
                //     new_stack.base() as usize
                // );
                set_pre_stack!(new_stack.base());
                // Recycle the old pre-save stack: set it as current_stack so
                // run_task / krun_utask will reuse or dealloc it.
                // if old_sscratch != 0 {
                //     let old_vsi = StackVirtImpl::from_base(old_sscratch as *mut ());
                //     if !old_vsi.is_null() {
                //         let _old = stacks
                //             .set_current_stack(unsafe { &mut *old_vsi }, SMPVirtImpl::cpu_id());
                //         // info!("[trap_entry:sync] set_current_stack ok");
                //     }
                // }
                let current_stack = stacks.set_trap_stack(new_stack).unwrap();
                let old = stacks.set_current_stack(current_stack);
                assert!(old.is_none());
                drop(stacks);
                let current_task = get_current_task();
                // 关于current_task.set_state、push_prev_task和scheduler.push_trap的先后关系：
                //
                // 对于异常/系统调用，需要先set_state和push_prev_task，再push_trap。
                // 因为set_state、push_prev_task和push_trap都有可能修改任务的上下文/状态，
                // 其中push_trap需要使用任务当前的上下文构造TrapInfo，之后，该trap就有可能被处理完成，从而唤醒该任务，修改状态。
                // 而set_state和push_prev_task期望的是在任务当前被trap打断的状态的基础上修改状态和上下文，并且不会将任务放入就绪或阻塞队列。
                // 因此：
                // 一方面，如果任务在set_state和push_prev_task之前已经被唤醒了，就可能导致set_state和push_prev_task获取的上下文不正确。
                // 另一方面，set_state和push_prev_task不会导致任务可能被运行，从而push_trap使用的上下文正确。
                // C2-10 审核：trap 状态和队列发布持同一状态锁，发布 TrapInfo 前完成保存交接。
                let state_guard = TaskStateGuard::new(current_task);
                let prev_state = state_guard.set_state(TaskState::Blocked);
                assert!(prev_state == TaskState::Running);
                push_prev_task_locked(TaskState::Blocked, None, &state_guard);
                // warn!(
                //     "trap entry: current task {:#x}, state {:?} -> Blocked",
                //     current_task as *const _ as usize, prev_state
                // );
                // C3-03 审核：保留请求存储路径供 C6 重写，不再通过 Scheduler 更新事件源优先级。
                TRAP_WAIT_QUEUES[cpu_id]
                    .push_trap(capture_trap_info(current_task), Some(current_task))
                    .unwrap();
                // C2-10 审核：先构造并发布 TrapInfo，再解锁；避免另一核提前唤醒后覆盖保存现场。
                // from_task 读取现场时不再获取本任务状态锁，OS 适配需按 Q-076 一并核对。
                drop(state_guard);

                1
            } else if privilege == 1 {
                // let new_stack_base = STACK_HANDLER.lock().alloc_stack().base;
                // set_user_pre_stack!(new_stack_base);
                unimplemented!("user mode not supported yet");
                2
            } else {
                unreachable!("unknown privilege level: {privilege}")
            }
        }
        // 中断，将当前任务重新放回就绪态后进入对应调度器。
        1 => {
            if privilege == 0 {
                let cpu_id = SMPVirtImpl::cpu_id();
                let current_task = get_current_task();
                // 中断上下文是否在调度器中（等待休眠的核心），由IS_SLEEPING指示；
                // 检查后立即清除，表示本核心已离开休眠状态。
                let scheduler_waiting =
                    get_vvar_data!(IS_SLEEPING)[cpu_id].swap(false, Ordering::AcqRel);
                // C4-05 审核：旧中断/等待分支同样只锁本核内核池；K 接入由 C6 完成。
                let mut stacks = KERNEL_STACKS[cpu_id].lock();
                let current_stack = if scheduler_waiting {
                    // 没有普通任务运行时，WFI指令使用的栈上没有需要恢复的任务。
                    // trap入口当前运行在原trap_stack上，因此将已放弃的WFI指令使用的栈设置为
                    // 下一次trap_stack，之前的trap_stack处理trap。
                    // 普通任务中断走下面的路径。
                    let next_trap_stack =
                        unsafe { StackVirtImpl::from_mut(current_task.thread_stack()) };
                    // warn!(
                    //     "set trap stack: {:#x}(base {:#x})",
                    //     next_trap_stack as *mut _ as usize,
                    //     next_trap_stack.base() as usize
                    // );
                    set_pre_stack!(next_trap_stack.base());
                    let current_stack = stacks
                        .set_trap_stack(next_trap_stack)
                        .expect("scheduler wait context has no trap stack");
                    current_stack
                } else {
                    // info!("[trap_entry:irq] old_sscratch={:#x}", old_sscratch);
                    let new_stack = stacks.alloc_stack();
                    // warn!(
                    //     "alloc trap stack: {:#x}(base {:#x})",
                    //     new_stack as *mut _ as usize,
                    //     new_stack.base() as usize
                    // );
                    set_pre_stack!(new_stack.base());
                    let current_stack = stacks.set_trap_stack(new_stack).unwrap();
                    current_stack
                };
                // Recycle the old pre-save stack: set it as current_stack so
                // run_task / krun_utask will reuse or dealloc it.
                // if old_sscratch != 0 {
                //     let old_vsi = StackVirtImpl::from_base(old_sscratch as *mut ());
                //     if !old_vsi.is_null() {
                //         let _old = stacks
                //             .set_current_stack(unsafe { &mut *old_vsi }, SMPVirtImpl::cpu_id());
                //         // info!("[trap_entry:irq] set_current_stack ok");
                //     }
                // }
                // 关于current_task.set_state、push_prev_task和scheduler.push_trap的先后关系：
                //
                // 对于中断，需要先push_trap，再set_state和push_prev_task，。
                // 因为set_state、push_prev_task和push_trap都有可能修改任务的上下文/状态，
                // 其中push_trap需要使用任务当前的上下文构造TrapInfo，而之后该trap处理完成也不会影响任务的状态。
                // 而set_state和push_prev_task期望的是在任务当前被trap打断的状态的基础上修改状态和上下文，并且会将任务放入就绪队列，导致任务可能被运行。
                // 因此：
                // 一方面，如果任务在push_trap之前已经再次运行了，就可能导致push_trap获取的上下文不正确。
                // 另一方面，push_trap不会导致任务可能被运行，从而set_state和push_prev_task使用的上下文正确。
                let old = stacks.set_current_stack(current_stack);
                assert!(old.is_none());
                drop(stacks);

                // C3-03 审核：中断请求同样属于内核 per-CPU 队列，不贡献 Scheduler 优先级。
                TRAP_WAIT_QUEUES[cpu_id]
                    .push_trap(capture_trap_info(current_task), None)
                    .unwrap();
                if scheduler_waiting {
                    // 等待上下文只为TrapInfo提供稳定快照，不是被中断的普通
                    // 任务，不能修改为Ready或放入共享就绪队列。
                    return 1;
                }
                // C2-10 审核：中断分支的状态变更同样不能无锁；依据 Q-076。
                let state_guard = TaskStateGuard::new(current_task);
                let prev_state = state_guard.set_state(TaskState::Ready);
                assert!(prev_state == TaskState::Running);
                // warn!(
                //     "trap entry: current task {:#x}, state {:?} -> Ready",
                //     current_task as *const _ as usize, prev_state
                // );
                push_prev_task_locked(TaskState::Ready, None, &state_guard);
                drop(state_guard);

                1
            } else if privilege == 1 {
                // C2-10 审核：未支持的用户态中断不应先改任务状态或持锁 panic；依据 OS trap 契约。
                unimplemented!("user-level interrupt handling is not supported");
            } else {
                unreachable!("unknown privilege level: {privilege}")
            }
        }
        // 从用户态调度器主动陷入内核，只需要继续进入内核侧调度。
        2 => 3,
        _ => unreachable!("unknown trap type: {trap_type}"),
    }
}

/// C6-05：OS 已按 trap 前域保存上下文后进入；本轮不支持用户态中断。
/// C7 已接线 handler；普通 trap 仍待 C8 选择规则及 R-002 栈交接，参数 2 不修改 U。
#[no_mangle]
pub extern "C" fn trap_entry(trap_type: usize, privilege: usize) -> usize {
    // C7-07 审核：handler 不足以开放完整 trap；C8/R-002 未闭合前继续无副作用拒绝。
    assert_eq!(privilege, 0, "user-level interrupts are not supported");
    assert!(trap_type <= 2, "unknown trap type");
    assert_eq!(
        trap_type, 2,
        "ordinary trap execution requires C8 selection and the R-002 stack handoff"
    );
    assert_disable_irq("trap_entry");
    let cpu = SMPVirtImpl::cpu_id();
    // C7-07 审核：普通 trap 不能在缺失 handler 时先改任务/栈；参数 2 不依赖 handler。
    if trap_type != 2 {
        assert!(
            !current::TRAP_HANDLERS.get(cpu).is_null(),
            "trap handler is not registered for this CPU"
        );
    }
    // C6-05 审核：先保留 trap 前域，不能先 store(true) 再把用户 trap 错当内核 trap。
    // OS 若用 sstatus.SPP 分类，也必须保留与该现场一致的 IN_KERNEL 到本次分支。
    let was_in_kernel = get_vvar_data!(IN_KERNEL)[cpu].load(Ordering::Acquire);
    prepare_trap_stack(cpu, !was_in_kernel);
    if trap_type == 2 {
        get_vvar_data!(IN_KERNEL)[cpu].store(true, Ordering::Release);
        return 1; // Q-059：直接 kschedule，不再返回旧 utok_schedule 分支。
    }

    let (task, is_shadow) = if !was_in_kernel {
        // C6-05 审核：CURRENT_TASK 可能是用户调度器保存/恢复中的身份，只保存原始值。
        let user = get_vvar_data!(CURRENT_TASK)[cpu].load(Ordering::Acquire);
        let pid = get_vvar_data!(CURRENT_VSPACE)[cpu].load(Ordering::Acquire);
        let task = current::SHADOW_TASKS.begin(cpu, user, pid);
        set_current_task(task);
        (task, true)
    } else {
        (get_current_task(), false)
    };
    get_vvar_data!(IN_KERNEL)[cpu].store(true, Ordering::Release);
    get_vvar_data!(IS_SLEEPING)[cpu].store(false, Ordering::Release);
    TRAP_WAIT_QUEUES[cpu].submit_saved(task, is_shadow, trap_type == 1, |ready| {
        // C6-06 审核：仅普通内核外部中断直入就绪队列；K 不进该闭包，也不改 U。
        // C7-07 审核：idle 特例在 C9 接入；当前普通 trap 仍受 C8/R-002 门禁保护。
        get_kernel_scheduler()
            .push_task(ready)
            .expect("kernel ready queue is full");
    });
    // C7-07 审核：submit 已释放原任务和队列锁，才唤醒固定 handler；运行中不改其 pid。
    current::TRAP_HANDLERS.wake(
        cpu,
        get_vvar_data!(CURRENT_VSPACE)[cpu].load(Ordering::Acquire),
        |handler| {
            get_kernel_scheduler()
                .push_task(handler)
                .expect("kernel ready queue is full");
        },
    );
    1
}

// C6-05 审核：进入时 OS 已切预保存栈；旧内核任务栈须已交给保存上下文，不能在此回收。
fn prepare_trap_stack(cpu: usize, from_user: bool) {
    let mut stacks = KERNEL_STACKS[cpu].lock();
    // C6-08 审核：从用户再入时，上一轮 K 恢复所用内核栈已随 sret 离开；
    // 内核任务被打断则必须先由 OS 把其栈交给保存现场，不能据此回收该任务栈。
    let returned_stack = if from_user {
        stacks.current_stack.take()
    } else {
        assert!(
            stacks.current_stack.is_none(),
            "OS must detach the saved kernel stack before trap_entry"
        );
        None
    };
    let next = stacks.alloc_stack();
    let base = next.base();
    let active = stacks
        .set_trap_stack(next)
        .expect("trap stack is not initialized");
    if let Some(stack) = returned_stack {
        assert_ne!(
            stack as *mut StackVirtImpl, active as *mut StackVirtImpl,
            "returned K stack aliases the active trap stack"
        );
        stacks.dealloc_stack(stack);
    }
    assert!(stacks.set_current_stack(active).is_none());
    set_pre_stack!(base);
    // C6-08 审核：现在已在下一次预保存栈，之前 sret 时尚活动的空栈才真正不活动。
    let retired = current::SHADOW_TASKS.take_retired_stack(cpu);
    if !retired.is_null() {
        stacks.dealloc_stack(unsafe { StackVirtImpl::from_mut(retired) });
    }
}

/// C6-07：C8 在 K Ready 分支完成选择后调用；不走普通 Task 的入队/Running 路径。
#[no_mangle]
pub extern "C" fn run_shadow_task(stack_status: usize) -> ! {
    assert_disable_irq("run_shadow_task");
    assert!(stack_status <= 1, "invalid scheduler stack status");
    let cpu = SMPVirtImpl::cpu_id();
    let ptr = current::SHADOW_TASKS.get(cpu);
    assert!(!ptr.is_null(), "shadow task is not registered");
    assert_eq!(
        get_vvar_data!(CURRENT_TASK)[cpu].load(Ordering::Acquire),
        ptr
    );
    let task = unsafe { TaskVirtImpl::from_ptr(ptr) };
    assert_eq!(TaskStateGuard::new(task).state(), TaskState::Ready);
    // C6-07 审核：目标设计将此操作放在 kschedule Ready 分支；C8 前在独立入口再检查/切换。
    // switch_vspace 是按 pid 幂等的；最终恢复方法不负责切换，也不能改成 into_user_context。
    switch_vspace(task.pid());
    let saved_stack = task.thread_stack();
    assert!(!saved_stack.is_null(), "K has no saved kernel stack");
    {
        let mut stacks = KERNEL_STACKS[cpu].lock();
        if let Some(old) = stacks.current_stack.take() {
            let old_ptr = old as *mut StackVirtImpl as *mut ();
            // C6-08 审核：本函数仍在 old 上执行；先挂起回收，不能立即放入可分配池。
            assert_eq!(
                stack_status, 0,
                "nonempty scheduler stack must already belong to its context"
            );
            assert_ne!(
                old_ptr, saved_stack,
                "K stack must not alias active scheduler stack"
            );
            current::SHADOW_TASKS.retire_stack(cpu, old_ptr);
        }
        stacks.current_stack = Some(unsafe { StackVirtImpl::from_mut(saved_stack) });
    }
    let task = current::SHADOW_TASKS.resume(
        cpu,
        &get_vvar_data!(CURRENT_TASK)[cpu],
        &get_vvar_data!(IN_KERNEL)[cpu],
    );
    // C6-07 审核：状态锁/栈池锁均已释放，IRQ 仍关闭；sret 恢复用户 sp 和中断状态。
    task.restore_trap_context();
    unreachable!("shadow trap restore returned");
}

// C2-04 审核：from_task 仅接收本域内核 Trap 现场；用户 trap/K 的正确入口由 C6 提供。
// 不把旧路径中直接访问用户 TCB 的行为当作目标接口支持，依据 B2 R-05/Q-064。
fn capture_trap_info(task: &'static TaskVirtImpl) -> &'static TrapInfoVirtImpl {
    assert!(
        task.is_kernel(),
        "user trap capture requires the C6 shadow task path"
    );
    assert_eq!(
        task.context_type(),
        ContextType::Trap,
        "trap capture requires a saved trap context"
    );
    unsafe { &*TrapInfoVirtImpl::from_task(task.to_ptr()) }
}

// /// 用户态同步trap入口
// ///
// /// 保存上下文，切换栈，进入`trap_handle`
// #[no_mangle]
// pub extern "C" fn utrap_entry(trap_type: usize) -> usize {
//     todo!()
// }

/// 从线程进入调度器的入口，也就是触发线程重新调度的函数。
///
/// 如果CPU数量大于1，或当前保存的是线程上下文，则进入调度器时需要切换到空栈，防止调度器复用线程栈的同时，线程在本核等待或在其它核心上运行导致同步问题。
///
/// 无论是否切换栈，都会进入thread_entry_phase2中进行后续操作。
/// 该函数的返回值即为thread_entry_phase2的返回值
#[no_mangle]
pub extern "C" fn thread_entry() -> usize {
    // C1 审核：移除共享路径的 sstatus 断言；内核入口关中断仍由 resched 调用约定保证。
    // 依据：doc/design/irq-interface.md「resched 与 take_current_stack」「I-02」。
    // C2-01 审核：Thread/Trap 均走保存寄存器与栈的路径，依据 Q-064。
    if CPU_NUM > 1 || get_current_task().context_type() != ContextType::Coroutine {
        let in_kernel = get_vvar_data!(IN_KERNEL)[SMPVirtImpl::cpu_id()]
            .load(core::sync::atomic::Ordering::Acquire);
        // 切换栈
        let new_sp = {
            // C4-05 审核：thread_entry 的换栈条件暂不改；只迁移本核池/锁（Q-016/C8）。
            let cpu_id = SMPVirtImpl::cpu_id();
            let mut stack_handler = if !in_kernel {
                STACK_HANDLER[cpu_id].lock()
            } else {
                KERNEL_STACKS[cpu_id].lock()
            };
            stack_handler.get_empty_stack(1)
        };
        jump_to_trampoline!(tep2_trampoline, new_sp);
    } else {
        thread_entry_phase2()
    }
}

/// 1. 修改当前任务状态
/// 2. 根据任务状态执行对任务的操作（例如，放回就绪队列、退出）
/// 3. 判断当前特权级并返回
///
/// 返回值：通过第0和第1位分别存储当前特权级（1为用户态，0为内核态）和栈状态（0为空栈，1为非空栈）
#[no_mangle]
pub(crate) extern "C" fn thread_entry_phase2() -> usize {
    // C2-06 审核：上下文已保存且已换到安全栈，锁内消费 action 并完成队列交接。
    // 依据：scheduling-loop/design.md「thread_entry」、OS 契约 Q-076。
    // C2-12 审核：线程 JustBlock 是合法的外部 Waker 等待，依据 D-007。
    finish_current_task(None);
    let in_kernel = get_vvar_data!(IN_KERNEL)[SMPVirtImpl::cpu_id()]
        .load(core::sync::atomic::Ordering::Acquire);
    let mut res: usize = if CPU_NUM == 1 { 2 } else { 0 };
    if !in_kernel {
        res += 1;
    }
    res
}

// /// 同步trap处理函数
// ///
// /// 获取trap处理任务并传入当前上下文，设置trap处理任务为当前上下文，进入`run_task`
// #[no_mangle]
// pub extern "C" fn trap_handle() {
//     let current_task = get_current_task();
//     let handler_ptr = TrapInfoVirtImpl::get_handler(current_task.to_ptr());
//     assert!(!handler_ptr.is_null(), "Trap Handler should not be null");
//     let handler_task = unsafe { TaskVirtImpl::from_ptr(handler_ptr) };
//     handler_task.set_pid(current_task.pid());
//     // handler_task.set_state(TaskState::Running);
//     set_current_task(handler_task);
// }

/// 内核的调度与地址空间、特权级切换函数
///
/// 上一任务放回调度器，选定优先级最高的调度器，从调度器取出下一任务，切换到目标地址空间，进入`run_task`或`krun_utask`
///
/// 返回值：
///
/// - 0: 需要进入`run_task`
/// - 1: 需要进入`krun_utask`
#[no_mangle]
pub extern "C" fn kschedule() -> usize {
    // C4-02 审核：Q-019，内核调度器改从内核映射私有数据访问；选择逻辑仍待 C8。
    let scheduler = get_kernel_scheduler();
    let current_pid = scheduler.global_index();
    assert!(current_pid == 0);
    loop {
        let next_pid = process_schedule(scheduler);
        let res = ktask_schedule(next_pid);
        if res != 2 {
            break res;
        }
        // TODO: Q-026：此处可以改为循环多次后才进入睡眠，但仍无法完全解决bug。
        wait_for_runnable_task(scheduler);
    }
}

/// 用户进程的调度与地址空间、特权级切换函数
///
/// 上一任务放回调度器，选定优先级最高的调度器，从调度器取出下一任务并进入`run_task`，或陷入内核
///
/// 参数：
///
/// - `stack_status`: 代表栈的状态，0为空栈，1为非空栈。
#[no_mangle]
pub extern "C" fn uschedule(stack_status: usize) {
    let scheduler = USER_SCHEDULER.get().unwrap();
    loop {
        let next_pid = process_schedule(scheduler);

        let res = utask_schedule(next_pid, stack_status);
        if res == 0 {
            break;
        }
        // 用户态不能直接修改sstatus.SIE。当前地址空间无任务时使用现
        // 有的into_kernel入口，由内核侧调度循环等待中断。
        ContextVirtImpl::into_kernel();
    }
}

/// 从`uschedule`陷入内核后，执行的调度函数
///
/// 已选出优先级最高的调度器，从调度器取出下一任务，切换到目标地址空间，进入`run_task`或`krun_utask`
///
/// 返回值：
///
/// - 0: 需要进入`run_task`
/// - 1: 需要进入`krun_utask`
#[no_mangle]
pub extern "C" fn utok_schedule() -> usize {
    let mut next_pid =
        get_vvar_data!(CURRENT_VSPACE)[SMPVirtImpl::cpu_id()].load(Ordering::Acquire);
    loop {
        let res = ktask_schedule(next_pid);
        if res != 2 {
            break res;
        }

        // C4-02 审核：旧 utok 路径保留到 C8，但不再读取已删除的 VVAR 槽。
        let scheduler = get_kernel_scheduler();
        wait_for_runnable_task(scheduler);
        // info!("after get scheduler");
        next_pid = process_schedule(scheduler);
        // info!("after process schedule");
    }
}

/// 切换到稳定的调度器等待上下文，在确认仍无任务后执行WFI。
///
/// 在第二次检查调度器之前设置本CPU的`IS_SLEEPING`，使多核发布者能够
/// 在任务入队后判断本CPU是否正在（或即将）休眠，从而决定是否发送IPI唤醒；
/// 若第二次检查发现已有任务，则在返回前清除`IS_SLEEPING`，不会进入休眠。
/// 这样无论任务入队发生在检查之前还是之后，都不会出现休眠后无法被唤醒的情况。
fn wait_for_runnable_task(current_scheduler: &Scheduler) {
    assert_disable_irq("wait_for_runnable_task");
    let cpu_id = SMPVirtImpl::cpu_id();
    let wait_context = get_vvar_data!(SCHEDULER_WAIT_CONTEXT)[cpu_id].load(Ordering::Acquire);
    assert!(
        !wait_context.is_null(),
        // C7-02 审核：动态工厂已删除；保留旧代码供 C9 对照，不允许运行旧等待路径。
        "legacy wait context is disabled; idle registration requires C9"
    );
    set_current_task(unsafe { TaskVirtImpl::from_ptr(wait_context) });
    // 在第二次检查调度器之前发布“即将休眠”的状态。
    // 设置后保持该值直至发现任务返回或真正进入WFI休眠。
    get_vvar_data!(IS_SLEEPING)[cpu_id].store(true, Ordering::Release);
    // 为了多核同步，需要清一次缓存，使IS_SLEEPING的发布在第二次检查之前全局可见
    core::sync::atomic::fence(Ordering::SeqCst);

    let next_pid = process_schedule(current_scheduler);
    let next_prio = get_vvar_data!(PROCESS_INFO_TABLE).table[next_pid].highest_prio[cpu_id]
        .load(Ordering::Acquire);
    if next_prio <= crate::LOWEST_PRIORITY {
        // 第二次检查发现有任务：不需要休眠，清除IS_SLEEPING后返回
        get_vvar_data!(IS_SLEEPING)[cpu_id].store(false, Ordering::Release);
        return;
    }
    wait_irqs();
}

/// 切换地址空间，只会在内核态调用
// 改成pub(crate)是因为需要在trap_wait_queue.rs中调用
pub(crate) fn switch_vspace(vspace_pid: usize) {
    let prev_vspace_pid =
        get_vvar_data!(CURRENT_VSPACE)[SMPVirtImpl::cpu_id()].swap(vspace_pid, Ordering::AcqRel);
    if vspace_pid != prev_vspace_pid {
        let vspace = get_vvar_data!(PROCESS_INFO_TABLE).table[vspace_pid]
            .vspace
            .load(Ordering::Acquire);
        if vspace.is_null() {
            // 代表下一进程可以在所有地址空间下运行，当前实现中只有单页表情况下的内核进程符合该条件，因此切换到该进程时不需要切换地址空间。
            return;
        }
        // 切换地址空间理论上不会影响代码的执行，因为此处的数据均位于内核子空间中，而切换只会影响到用户子空间。
        // 需要确认？
        unsafe { VSpaceVirtImpl::from_mut(vspace).into_vspace() };
    }
}

/// 根据上一任务（也就是已运行过的CURRENT_TASK）的状态，
/// 将上一任务放入对应的位置。
///
/// `wait_queue_id`只在状态为`TaskState::Blocked`时有效，表示要阻塞到的阻塞队列号；
/// 为`None`表示该任务不进入阻塞队列（例如等待外部Waker的一般Future阻塞）。
///
/// 状态为`TaskState::Blocked`时，本函数在同一临界区内完成“检测阻塞队列的通知”与
/// “加入阻塞队列”：若取得了通知，则任务实际上不阻塞，改为放回就绪队列。
// C2-06 审核：调用方已保存上下文；状态锁覆盖决策直到队列发布，不跨下一任务运行。
// C2-12 审核：线程 park 与协程 Pending 复用同一 action 交接，不再传上下文形式。
fn finish_current_task(result: Option<isize>) {
    let task = get_current_task();
    let guard = TaskStateGuard::new(task);
    let (state, queue) = guard.finish(result);
    if state == TaskState::Exited {
        // 不能持锁销毁 TCB；Exited 已终止可运行性，存活引用仍由 OS 契约保证。
        drop(guard);
        task.dealloc();
    } else {
        push_prev_task_locked(state, queue, &guard);
    }
}

// C2-06 审核：trap 与主动交接共用队列发布，必须持有当前任务的状态锁，避免重复获取。
fn push_prev_task_locked(state: TaskState, wait_queue_id: Option<u32>, guard: &TaskStateGuard<'_>) {
    match state {
        TaskState::Ready => {
            let current_task = get_current_task();
            // C5-12 审核：访问-02/Q-065；主动交接属于本域，不能解引用内核写入的用户别名。
            USER_SCHEDULER
                .get()
                .expect("local scheduler initialized")
                .push_task(current_task)
                .expect("failed to publish ready task");
            /* C5-12：保留旧跨域路由供 C8 对照，不再运行。
            // C2 中保留旧路由；跨域 Task 访问由 C3/C6/C8 删除，不在此重写进程选择。
            let target = if current_task.is_kernel() {
                // C4-02 审核：沿用旧本域路由，内核目标使用私有指针；C8 再统一路由。
                get_kernel_scheduler()
            } else {
                let ptr = get_vvar_data!(PROCESS_INFO_TABLE).table[current_task.pid()]
                    .scheduler
                    .load(Ordering::Acquire);
                if ptr.is_null() {
                    // C4-02 审核：降级目标也不得从用户副本取得空内核指针，助手会明确拒绝。
                    get_kernel_scheduler()
                } else {
                    unsafe { &*ptr }
                }
            };
            target
                .push_task(current_task)
                .expect("failed to publish ready task");
            */
        }
        TaskState::Blocked => {
            if let Some(id) = wait_queue_id {
                // C2-07 审核：锁序为状态锁 -> 阻塞队列锁；通知提前到达则在同一锁内改 Ready。
                // C5-09 审核：共享等待只登记不透明标识；持任务锁到入队/状态稳定，依据 I-09。
                let blocked = if crate::block_and_wake::shared_queue::is_shared(id) {
                    use crate::block_and_wake::shared_queue::SharedWaiter;
                    let task = get_current_task();
                    let waiter = (!task.is_kernel())
                        .then(|| {
                            SharedWaiter::new(task.pid(), task.to_ptr().cast_mut(), task.priority())
                        })
                        .flatten();
                    let blocked = waiter.is_some_and(|waiter| {
                        get_vvar_data!(SHARED_BLOCK_QUEUES)
                            .park(id, waiter)
                            .unwrap_or(false)
                    });
                    // 有通知/无效端点/重复等待都不能覆盖已有等待者，也不能丢失当前任务。
                    guard.set_state(if blocked {
                        TaskState::Blocked
                    } else {
                        TaskState::Ready
                    });
                    blocked
                } else {
                    BLOCK_QUEUES.block_or_resume(id, get_current_task(), guard)
                };
                if !blocked {
                    push_prev_task_locked(TaskState::Ready, None, guard);
                }
            }
        }
        _ => panic!("invalid queued handoff state: {:?}", state),
    }
}

/// 1. 更新当前调度器最高优先级
/// 2. 选择优先级最高的进程
///
/// 返回值：下一个任务所在的进程id
fn process_schedule(current_scheduler: &Scheduler) -> usize {
    // let prio = current_scheduler.hightest_priority();
    let pid = current_scheduler.global_index();
    // get_vvar_data!(PROCESS_INFO_TABLE).table[pid]
    //     .highest_prio
    //     .store(prio, Ordering::Release);
    let cpu_id = SMPVirtImpl::cpu_id();
    get_vvar_data!(PROCESS_INFO_TABLE).highest_prio_process(pid, cpu_id)
}

/// 仅内核态调用，决定了运行next_pid进程后的工作：
///
/// 1. 从调度器获取下一任务、更新调度器的最高优先级
/// 2. 设置CURRENT_VSPACE、切换地址空间（1、2的顺序可能反过来，取决于是用户调度器还是内核调度器）
/// 3. 设置下一任务状态为Running、设置CURRENT_TASK。
///
/// 返回值：
///
/// - 0：接下来调用run_task
/// - 1：接下来调用krun_utask
/// - 2：未获取到任务，需要重新获取任务后重新调用ktask_schedule。
fn ktask_schedule(next_pid: usize) -> usize {
    if next_pid == 0 {
        // 从当前调度器获取下一任务并运行
        // C4-02 审核：内核任务的 Scheduler 仍是同一实例，只改变指针存放位置。
        let kscheduler = get_kernel_scheduler();
        // info!("before pop task");
        if let (Some(next_task), new_prio) = kscheduler.pop_task() {
            // get_vvar_data!(PROCESS_INFO_TABLE).table[0]
            //     .highest_prio
            //     .store(new_prio, Ordering::Release);
            // info!("after pop task");
            switch_vspace(next_task.pid());
            // next_task.set_state(TaskState::Running);
            // info!("after switch vspace");
            set_current_task(next_task);
            // info!("after set current task");
            return 0; // 一定是内核态任务
        } else {
            // info!("after pop task=null");
            return 2;
        }
    } else {
        // 切换地址空间和调度器后获取下一任务并运行
        switch_vspace(next_pid);

        let uscheduler = unsafe { get_user_data(&USER_SCHEDULER, None) };
        if let (Some(next_task), new_prio) = uscheduler.pop_task() {
            // get_vvar_data!(PROCESS_INFO_TABLE).table[next_pid]
            //     .highest_prio
            //     .store(new_prio, Ordering::Release);
            // next_task.set_state(TaskState::Running);
            set_current_task(next_task);
            return 1; // 一定是用户态任务
        } else {
            return 2;
        }
    }
}

/// 仅用户态调用，决定了运行next_pid进程后的工作：
///
/// - 若next_pid == current_pid，则在当前调度器中选择优先级最高任务并运行
/// - 否则更新CURRENT_VSPACE变量、回收栈并进入内核。
///
/// 返回值：
///
/// - 0：接下来调用run_task
/// - 1：未获取到任务，需要重新获取任务后重新调用utask_schedule。
fn utask_schedule(next_pid: usize, stack_status: usize) -> usize {
    let uscheduler = USER_SCHEDULER.get().unwrap();
    let current_pid = uscheduler.global_index();
    if next_pid == current_pid {
        // 从当前调度器获取下一任务并运行
        if let (Some(next_task), new_prio) = uscheduler.pop_task() {
            // get_vvar_data!(PROCESS_INFO_TABLE).table[current_pid]
            //     .highest_prio
            //     .store(new_prio, Ordering::Release);
            // next_task.set_state(TaskState::Running);
            set_current_task(next_task);
            return 0;
        } else {
            return 1;
        }
    } else {
        // 更新CURRENT_VSPACE变量、回收栈并进入内核
        get_vvar_data!(CURRENT_VSPACE)[SMPVirtImpl::cpu_id()].store(next_pid, Ordering::Release);
        // todo: 检查栈切换是否会影响函数返回
        {
            // C4-05 审核：用户主动陷内核前的栈操作也必须使用本 CPU 槽；回收时序留 C8。
            let mut stack_handler = STACK_HANDLER[SMPVirtImpl::cpu_id()].lock();
            stack_handler.get_thread_stack(None, stack_status);
        };
        ContextVirtImpl::into_kernel();
    }
}

/// 运行当前地址空间和特权级中的任务
///
/// 根据任务类型（线程或协程）切换或回收栈，并恢复上下文
///
/// 参数：
///
/// - privilege: 特权级
///     - 0: 内核态
///     - 1: 用户态
/// - `stack_status`: 代表栈的状态，0为空栈，1为非空栈。
///
/// 返回值（从`run_coroutine`中返回）：
///
/// - 特权级
///     - 0: 内核态
///     - 1: 用户态
///
/// 函数调用过程：
/// ```
/// raw_run_task
///     call run_task
///         ↓ 保存 ra（= li a1, 0）
///         coroutine_trampoline
///             mv sp, new_sp
///             mv ra, ret_addr
///             j run_coroutine
///                 ↓
///                 run_coroutine_inner()
///                 ↓
///                 asm!("ret")
/// → raw_run_task (li a1, 0)
/// ```
#[no_mangle]
pub extern "C" fn run_task(privilege: usize, stack_status: usize) -> usize {
    // warn!("run task: {:#x}", get_current_task() as *const _ as usize);
    // C2-01 审核：仅 Coroutine 进入 poll；Thread/Trap 在 run_thread 中分别恢复。
    if get_current_task().context_type() == ContextType::Coroutine {
        // 切换或回收栈
        let new_sp = {
            // C4-05 审核：Coroutine 分支按执行域选择本核池；不改变实际跳板换栈流程。
            let cpu_id = SMPVirtImpl::cpu_id();
            let mut stack_handler = if privilege != 0 {
                STACK_HANDLER[cpu_id].lock()
            } else {
                KERNEL_STACKS[cpu_id].lock()
            };
            // warn!("run_coroutine: coroutine use stack:");
            stack_handler.get_empty_stack(stack_status)
        };
        // unsafe {
        //     core::arch::asm!("call coroutine_trampoline", in("a0") new_sp, in("a1") ret_addr, options(noreturn));
        // }
        jump_to_trampoline!(coroutine_trampoline, new_sp);
    } else {
        let thread_stack = get_current_task().thread_stack();
        {
            // C4-05 审核：Thread/Trap 分支使用同样的本核池选择；C8 核对回收/离栈时序。
            let cpu_id = SMPVirtImpl::cpu_id();
            let mut stack_handler = if privilege != 0 {
                STACK_HANDLER[cpu_id].lock()
            } else {
                KERNEL_STACKS[cpu_id].lock()
            };
            let thread_stack = unsafe { StackVirtImpl::from_mut(thread_stack) };
            // warn!("run_thread: thread use stack:");
            stack_handler.get_thread_stack(Some(thread_stack), stack_status);
        };
        // unsafe {
        //     core::arch::asm!("call thread_trampoline", in("a0") thread_stack, in("a1") ret_addr, options(noreturn));
        // }
        // let thread_stack_base = unsafe { StackVirtImpl::from_mut(thread_stack) }.base();
        // jump_to_trampoline!(thread_trampoline, thread_stack_base);
        unsafe {
            run_thread();
        }
    }
    unreachable!();
}

/// 在内核态运行用户态任务
///
/// 根据任务类型（线程或协程）切换或回收栈，再返回用户态的`run_task`函数（用户协程）或线程上下文（用户线程）中
///
/// 参数：
///
/// - `stack_status`: 代表栈的状态，0为空栈，1为非空栈。
#[no_mangle]
pub extern "C" fn krun_utask(stack_status: usize) {
    // C4-05 审核：仍由调度模块访问用户 StackHandler；先定位用户数据，再锁本 CPU 槽。
    // into_user(ustack) 签名及旧跨域路径不在本片重写，依据 Q-035/B2 S-03。
    let cpu_id = SMPVirtImpl::cpu_id();
    // C2-10 审核：旧跨域入口暂保留，但类型判断改用 Q-064 的 ContextType。
    if get_current_task().context_type() == ContextType::Coroutine {
        let user_sp = {
            let stack_handler = unsafe { get_user_data(&STACK_HANDLER, None) };
            let mut stack_handler = stack_handler[cpu_id].lock();
            stack_handler.get_empty_stack(stack_status)
        };
        {
            KERNEL_STACKS[cpu_id]
                .lock()
                .get_thread_stack(None, stack_status);
        }
        unsafe {
            // 这里实际上没有发生换栈，换栈发生在into_user和into_user_context中，因此不需要跳板
            // core::arch::asm!("call coroutine_into_user_trampoline", in("a0") user_sp, options(noreturn));
            run_coroutine_into_user(user_sp);
        }
    } else {
        {
            KERNEL_STACKS[cpu_id]
                .lock()
                .get_thread_stack(None, stack_status);
        }
        // get_current_task().set_state(TaskState::Running);
        unsafe {
            // core::arch::asm!("call coroutine_into_user_trampoline", in("a0") user_sp, options(noreturn));
            run_thread_into_user();
        }
    }
}

// 下面的两个函数我认为也属于调度循环的部分，也放在这里了。
// 跳板代码涉及到寄存器切换，不应该属于这里。

/// 运行协程
///
/// 返回值：
///
/// - 特权级
///     - 0: 内核态
///     - 1: 用户态
#[no_mangle]
pub(crate) unsafe extern "C" fn run_coroutine() -> usize {
    let current_task = get_current_task();
    {
        // C2-09 审核：先在短锁内领取运行权，poll 前释放；依据 run_task 时序与 Q-076。
        let guard = TaskStateGuard::new(current_task);
        let previous = guard.set_state(TaskState::Running);
        // C3-01 审核：已无直接提供 Blocked 任务的事件源，普通候选只能来自就绪队列。
        assert_eq!(previous, TaskState::Ready);
        assert_eq!(
            guard.set_action(SchedAction::JustBlock),
            SchedAction::JustBlock
        );
    }
    let waker = waker_from_task(current_task);
    let mut cx = core::task::Context::from_waker(&waker);
    // C1 审核：poll 前经本域 Irq 接口恢复，不在用户态读取特权 CSR。
    IrqVirtImpl::restore(current_task.get_irq_state());
    let result = current_task.poll(&mut cx);
    // C1 审核：上下文已随 poll 返回保存，再 disable 进入交接，不跨切换持有 IRQ guard。
    current_task.set_irq_state(IrqVirtImpl::disable());
    // C2-06 审核：从消费 action 到 Blocked/Ready 发布连续持锁，避免提前唤醒被覆盖。
    // C2-12 审核：线程/协程的 JustBlock 共用语义，Ready 返回值仍优先结束任务。
    finish_current_task(match result {
        Poll::Ready(value) => Some(value),
        Poll::Pending => None,
    });
    if get_vvar_data!(IN_KERNEL)[SMPVirtImpl::cpu_id()].load(Ordering::Acquire) {
        0
    } else {
        1
    }
}

/// 运行线程或恢复 trap 现场。
#[no_mangle]
pub(crate) unsafe extern "C" fn run_thread() -> ! {
    let task = get_current_task();
    {
        // C2-09 审核：状态锁只覆盖 Running 发布，不能跨上下文恢复持锁。
        let guard = TaskStateGuard::new(task);
        let previous = guard.set_state(TaskState::Running);
        // C3-01 审核：Blocked 必须先经通知发布 Ready，不能绕过就绪交接直接恢复。
        assert_eq!(previous, TaskState::Ready);
    }
    // C2-01 审核：不再让 OS 猜测 restore_context 的语义；依据 Q-064/ B2 T-07。
    match task.context_type() {
        ContextType::Thread => task.restore_thread_context(),
        ContextType::Trap => task.restore_trap_context(),
        ContextType::Coroutine => unreachable!("coroutine must run through poll"),
    }
    unreachable!("context restore returned");
}

/// 从内核态运行用户态的协程
#[no_mangle]
pub(crate) unsafe extern "C" fn run_coroutine_into_user(user_sp: usize) -> ! {
    // C2-10 审核：旧跨域入口暂保留至 C8；状态访问仍按 Q-076 持锁。
    TaskStateGuard::new(get_current_task()).set_state(TaskState::Running);
    get_vvar_data!(IN_KERNEL)[SMPVirtImpl::cpu_id()].store(false, Ordering::Release);
    ContextVirtImpl::into_user(user_sp);
    unreachable!();
}

/// 从内核态运行用户态的线程
#[no_mangle]
unsafe extern "C" fn run_thread_into_user() -> ! {
    // C2-10 审核：旧跨域入口暂保留至 C8；状态访问仍按 Q-076 持锁。
    TaskStateGuard::new(get_current_task()).set_state(TaskState::Running);
    get_vvar_data!(IN_KERNEL)[SMPVirtImpl::cpu_id()].store(false, Ordering::Release);
    ContextVirtImpl::into_user_context(get_current_task() as *const TaskVirtImpl as *const ());
    unreachable!();
}
