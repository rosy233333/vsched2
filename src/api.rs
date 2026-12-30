// C1 审核：IRQ 操作统一从 Irq/IrqGuard 导入，不再直接使用 kernel_guard。
// 依据：doc/design/irq-interface.md「规则与不变量」I-01/I-02。
// C2-05 审核：在 C1 的 IRQ 保护内增加短状态锁；两者不互相替代，依据 Q-076。
#[cfg(feature = "vdso_only")]
use crate::{
    block_and_wake::{block_queue, waker::waker_from_task},
    current::{
        get_current_task, get_kernel_scheduler, get_user_data, BLOCK_QUEUES, KERNEL_SCHEDULER,
        KERNEL_STACKS, STACK_HANDLER, USER_SCHEDULER,
    },
    irq::IrqGuard,
    schedule::{receive_queue::ReceiveEntry, scheduler::Scheduler},
    set_pre_stack,
    stack::StackHandler,
    task_state::TaskStateGuard,
    Irq, IrqVirtImpl, SMPVirtImpl, SchedAction, ShadowRuntime, StackVirtImpl, Task, TaskVirtImpl,
    UserData, VSpace, VSpaceVirtImpl, SMP,
};
#[cfg(feature = "vdso_only")]
use core::sync::atomic::Ordering;
#[cfg(feature = "vdso_only")]
use spin::mutex::SpinMutex;
#[cfg(feature = "vdso_only")]
use vdso_helper::{
    get_vvar_data,
    log::{info, warn},
};

pub use core::task::Poll;
// C5-11 审核：输出凭据供 wrapper/通信侧保存；类型字段不公开，不传目标域函数指针。
pub use crate::block_and_wake::shared_queue::PendingSharedWake;
use vdso_helper::async_api;

/// 在内核的主核心调用的调度器初始化接口。
///
/// 需要调用该函数之后，才能打开中断，因为中断处理涉及本模块的任务调度功能。
///
/// 该函数不会切换任务。初始化完成后若需切换任务，则需再调用`reschedule`函数。
///
/// 参数：
///
/// - `init_stack`：内核初始化使用的栈（也就是当前栈）的`Stack`数据结构指针。
/// - `init_task_ptr`：内核初始化执行流（当前执行流）所属的任务指针。需要内核先创建该任务，再将其指针传入该函数中。
///
/// 需要在关中断环境下调用。
/// C10-01/06 审核：先映射并正确构造 VVAR、注册所需内核 vtable，再在一个 CPU 上调用一次。
/// 本函数只初始化本核执行记录/栈池和共享内核调度器，不创建 K、handler 或 idle。
/// OS 在本核首次 trap/空闲前登记 handler/idle，首次进入用户态前还须登记 K。
/// 重复调用或无效启动顺序报错；构造中失败按启动失败处理，不提供回滚后重试。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn kernel_init_main(init_stack: *mut (), init_task_ptr: *const ()) {
    // C10-01 审核：OS 已注册 IRQ/SMP 等内核 vtable；重复/空参数在任何执行记录写入前拒绝。
    crate::arch::assert_disable_irq("kernel_init_main");
    let _irq = IrqGuard::new();
    assert!(!init_stack.is_null() && !init_task_ptr.is_null());
    let cpu_id = SMPVirtImpl::cpu_id();
    assert!(
        !USER_SCHEDULER.is_inited(),
        "kernel scheduler already initialized"
    );
    assert!(
        crate::current::KERNEL_INIT.begin_main(cpu_id),
        "duplicate/invalid main initialization"
    );

    // 初始化CURRENT_TASK
    get_vvar_data!(CURRENT_TASK)[cpu_id].store(init_task_ptr as *mut (), Ordering::Release);
    // C9-05 审核：旧等待槽已删除；OS 在启动调度前另行创建并登记本核 idle。
    get_vvar_data!(IS_SLEEPING)[cpu_id].store(false, Ordering::Release);
    // info!(
    //     "current task inited: {:#x}!",
    //     get_vvar_data!(CURRENT_TASK)[cpu_id].load(Ordering::Acquire) as usize
    // );

    // 调度器初始化，虽然名称是USER_SCHEDULER，但它是内核调度器的实例，且在内核空间中存储和使用。
    // C3-04 审核：无 sources 自引用，不再构造 Pin；init 不创建 trap handler（Q-071/Q-073）。
    Scheduler::init(&USER_SCHEDULER, 0);
    // C10-01 审核：KERNEL_SCHEDULER 延后到本核栈/执行记录全部可用后才发布。

    // 初始化IN_KERNEL
    get_vvar_data!(IN_KERNEL)[cpu_id].store(true, Ordering::Release);

    // 初始化CURRENT_VSPACE
    get_vvar_data!(CURRENT_VSPACE)[cpu_id].store(0, Ordering::Release);

    // PROCESS_INFO_TABLE无需初始化，因为其默认值已经包含了一个有效的内核进程。

    // C4-03 审核：主核只初始化本 CPU 内核栈池；不写其它核，首次使用前即完成。
    warn!("kernel_init_main: init stack {:#x}", init_stack as usize);
    KERNEL_STACKS[cpu_id].init_once(SpinMutex::new(StackHandler::new()));
    let mut stacks = KERNEL_STACKS[cpu_id].lock();
    stacks.current_stack = Some(unsafe { StackVirtImpl::from_mut(init_stack) });
    // info!(
    //     "set current_stack in kernel_init_main: {:#x}",
    //     init_stack as usize
    // );
    let base = stacks.alloc_trap_stack();
    set_pre_stack!(base);
    drop(stacks);

    // C10-01 审核：先完成本核资源，再发布内核实例和主核就绪；副核 Acquire 后才可开始。
    crate::current::KERNEL_INIT.finish_cpu(cpu_id);
    KERNEL_SCHEDULER.store(
        USER_SCHEDULER.get().unwrap() as *const _ as *mut _,
        Ordering::Release,
    );
    crate::current::KERNEL_INIT.finish_main();

    info!("kernel_init_main complete!");
}

/// 在内核的副核心调用的调度器初始化接口。
///
/// 需要调用该函数之后，才能打开中断，因为中断处理涉及本模块的任务调度功能。
///
/// 该函数不会切换任务。初始化完成后若需切换任务，则需再调用`reschedule`函数。
///
/// 参数：
///
/// - `init_stack`：内核初始化使用的栈（也就是当前栈）的`Stack`数据结构指针。
/// - `init_task_ptr`：内核初始化执行流（当前执行流）所属的任务指针。需要内核先创建该任务，再将其指针传入该函数中。
///
/// 需要在关中断环境下调用。
/// C10-01/06 审核：主核初始化完成后，每个其它 CPU 调用一次，仅建立自己的执行记录和栈池。
/// handler/idle/K 的创建与登记仍由 OS 完成；不能由本接口重复构造共享调度器。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn kernel_init_secondary(init_stack: *mut (), init_task_ptr: *const ()) {
    // C10-01 审核：主核未完成、同核重复及空参数在写 CPU 状态之前拒绝。
    crate::arch::assert_disable_irq("kernel_init_secondary");
    let _irq = IrqGuard::new();
    assert!(!init_stack.is_null() && !init_task_ptr.is_null());
    // 不需初始化调度器，因为其已由`kernel_init_main`在主核心中初始化，并通过vDSO在所有核心中共享。
    let cpu_id = SMPVirtImpl::cpu_id();
    assert!(
        crate::current::KERNEL_INIT.begin_secondary(cpu_id),
        "main not ready or CPU already initialized"
    );
    assert!(!KERNEL_SCHEDULER.load(Ordering::Acquire).is_null());

    // 初始化CURRENT_TASK
    get_vvar_data!(CURRENT_TASK)[cpu_id].store(init_task_ptr as *mut (), Ordering::Release);
    // C9-05 审核：次核同样只清睡眠标量，不创建或复用历史等待容器。
    get_vvar_data!(IS_SLEEPING)[cpu_id].store(false, Ordering::Release);

    // 初始化IN_KERNEL
    get_vvar_data!(IN_KERNEL)[cpu_id].store(true, Ordering::Release);

    // 初始化CURRENT_VSPACE
    get_vvar_data!(CURRENT_VSPACE)[cpu_id].store(0, Ordering::Release);

    // PROCESS_INFO_TABLE无需初始化，因为其默认值已经包含了一个有效的内核进程。

    // C4-03 审核：次核同样只初始化自己的槽；调度器由主核初始化，池/锁不再全局共享。
    warn!(
        "kernel_init_secondary: init stack {:#x}",
        init_stack as usize
    );
    KERNEL_STACKS[cpu_id].init_once(SpinMutex::new(StackHandler::new()));
    let mut stacks = KERNEL_STACKS[cpu_id].lock();
    stacks.current_stack = Some(unsafe { StackVirtImpl::from_mut(init_stack) });
    // info!(
    //     "set current_stack in kernel_init_secondary: {:#x}",
    //     init_stack as usize
    // );
    let base = stacks.alloc_trap_stack();
    set_pre_stack!(base);
    drop(stacks);
    crate::current::KERNEL_INIT.finish_cpu(cpu_id);

    info!("kernel_init_secondary complete!");
}

/// 在内核态调用的进程初始化接口，每个用户进程初始化一次。
///
/// 在调用此函数前，用户进程的地址空间需要已创建完成，且已映射和加载vDSO。
///
/// 参数：
///
/// - `vspace_ptr`：用户进程的地址空间（页表根节点）的指针，代表该进程所属的地址空间。需要内核先创建该地址空间，并将其指针传入该函数中。
/// 在实现时，一级指针可以放在TCB等位置，从而和进程一同释放。
///
/// 返回值：为该进程分配的pid
///
/// C10-02/03/06 审核：内核初始化完成后调用；vspace 非空，UserData 翻译已可用，目标为
/// 全新的私有映射。同一目标的初始化/注销由 OS 串行；重复 process_init 明确报错。
/// 用户调度器和空栈池构造完成后才发布进程；不在内核预分配用户栈或注册用户 vtable。
/// OS 完成用户 vtable 前不得发布任务/开放通知，使进程被提前选择。
/// 构造失败沿用报错终止语义，不保证回滚已预留的 pid；不得捕获失败后继续使用半初始化对象。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn process_init(vspace: *mut ()) -> usize {
    // C10-02/03 审核：同目标创建由 OS 串行；先核对全新私有映射，不能先占 pid 再发现重复。
    let _irq = IrqGuard::new();
    require_kernel_ready();
    assert!(
        !vspace.is_null(),
        "user process requires an explicit address space"
    );
    let processes = get_vvar_data!(PROCESS_INFO_TABLE);
    assert!(
        !processes.has_vspace(vspace),
        "address space already registered"
    );
    let user_scheduler = unsafe { get_user_data(&USER_SCHEDULER, Some(vspace)) };
    let stack_handler = unsafe { get_user_data(&STACK_HANDLER, Some(vspace)) };
    assert!(
        !user_scheduler.is_inited() && stack_handler.iter().all(|slot| !slot.is_inited()),
        "process_init requires fresh user private data"
    );
    // 初始化PROCESS_INFO_TABLE，分配进程号，填写地址空间。
    let pid = processes
        .register_process()
        .expect("Failed to register process");
    // RF-03：pid 可重用，运行时实例号不能重用；只公布标量，不读用户堆。
    get_vvar_data!(RUNTIME_EPOCH)[pid]
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |epoch| {
            epoch.checked_add(1)
        })
        .expect("runtime epoch exhausted");
    // C5-03 审核：VVAR Default 已构造队列；pid 重用时沿用已排空的序号，不覆盖在途通知。
    assert!(
        get_vvar_data!(RECEIVE_QUEUES)
            .get(pid)
            .unwrap()
            .is_drained(),
        "process_init requires a drained receive queue"
    );
    // C10-02 审核：保留 occupied，但在私有构造完成之前不能设置 valid/vspace 供外界使用。
    // get_vvar_data!(PROCESS_INFO_TABLE).table[pid]
    //     .highest_prio
    //     .store(isize::MAX, Ordering::Release);

    // 初始化用户态vDSO私有数据。
    // 需要在此处初始化的原因是需要初始化进程调度器，之后才能将该进程的任务放入调度器中。
    // C3-04 审核：构造即包含完整就绪队列，不再等待 user_init 填写事件源。
    Scheduler::init(user_scheduler, pid);
    // C4-03 审核：进程首次运行前初始化全部用户 CPU 槽；内核侧仍通过合法用户数据映射访问。
    // C10-04 审核：保留 process_init/user_init 的分工，不在本轮合并 Q-028/Q-047。
    for slot in stack_handler {
        slot.init_once(SpinMutex::new(StackHandler::new()));
    }
    // C10-02 审核：最后一个 Release 发布点，发送方/选程方看见 valid 时构造必须已完成。
    processes.publish_process(
        pid,
        vspace,
        user_scheduler.get().unwrap() as *const _ as *mut _,
    );
    pid
}

/// 在内核态调用的进程销毁接口。
///
/// C10-05 审核：仅用于正常、已静止的进程；OS 先停止新请求/通知，注销 Waker，并等待
/// 在途调用、失败重投、trap/子服务任务及全部任务结束，所有 CPU 已离开该地址空间。
/// 检查可见残留后注销表项，调用 VSpace::dealloc 一次释放登记引用；用户任务/栈与页表由 OS 清理。
/// 本接口不会取消在途业务或释放异域对象；违背前提、重复注销会报错，签名不变。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn process_drop(pid: usize) {
    let _irq = IrqGuard::new();
    require_kernel_ready();
    // C5-03 审核：先停止新投递并等待在途发送/消费是 OS 前提；本检查不能替代关闭协议。
    // C10-05 审核：不自动丢弃/释放异域任务；在途引用和真实映射回收仍由 OS 联调验收。
    assert!(pid != 0 && pid < crate::PROCESS_NUM, "invalid process id");
    let processes = get_vvar_data!(PROCESS_INFO_TABLE);
    assert!(
        processes.table[pid].valid.load(Ordering::Acquire),
        "process is not registered"
    );
    // C10-05 审核：不读用户 Task；即使仅内核代码仍在目标页表运行也不能撤销映射。
    assert!(
        !crate::schedule::process_info::ProcessInfoTable::cpu_uses(
            pid,
            get_vvar_data!(CURRENT_VSPACE)
        ),
        "process address space is still active on a CPU"
    );
    assert!(
        !crate::current::SHADOW_TASKS.has_active_process(pid),
        "process still owns a trap continuation"
    );
    // RF-05：脱离原核槽位的 K 同样保活旧域；不能只扫描旧 per-CPU 槽。
    assert!(
        !crate::current::SHADOW_POOL.has_active_process(pid),
        "process owns a managed continuation"
    );
    assert!(
        get_vvar_data!(RECEIVE_QUEUES)
            .get(pid)
            .unwrap()
            .is_drained(),
        "process_drop requires a drained receive queue"
    );
    assert!(
        get_vvar_data!(SHARED_BLOCK_QUEUES).can_drop_process(pid),
        "shared waiter remains or shared queue busy"
    );
    {
        // C10-05 审核：只通过 UserData 映射读目标私有结构，try_lock 拒绝用户锁忙；不调用用户 vtable。
        let vspace = processes.table[pid].vspace.load(Ordering::Acquire);
        assert!(!vspace.is_null());
        let scheduler = unsafe { get_user_data(&USER_SCHEDULER, Some(vspace)) };
        let scheduler = scheduler.get().expect("missing user scheduler");
        assert_eq!(scheduler.global_index(), pid);
        assert!(
            scheduler.is_quiescent(),
            "ready tasks remain or user scheduler busy"
        );
        let blocked = unsafe { get_user_data(&BLOCK_QUEUES, Some(vspace)) };
        assert!(
            blocked.is_quiescent(),
            "blocked tasks remain or user queue busy"
        );
        // RF-03：正常关闭必须先在所属域注销登记；这里只检查内联结构，不调用用户 Task。
        let notifications = unsafe { get_user_data(&crate::current::NOTIFICATIONS, Some(vspace)) };
        assert!(
            notifications.is_empty(),
            "notification registrations remain or busy"
        );
        let pools = unsafe { get_user_data(&STACK_HANDLER, Some(vspace)) };
        for slot in pools {
            let pool = slot
                .get()
                .expect("missing user stack pool")
                .try_lock()
                .expect("user stack pool busy");
            assert!(pool.is_inactive(), "user execution stack still active");
        }
    }
    // C10-05 审核：所有目标私有借用已结束，撤销发布后释放一次 OS 登记引用，最后归还 pid。
    assert!(processes.unregister_process(pid, |vspace| unsafe {
        VSpaceVirtImpl::from_ptr(vspace).dealloc()
    }));
}

// C10-01/04 审核：内核专用生命周期 API 不接受用户映射或尚未完成启动的 CPU。
#[cfg(feature = "vdso_only")]
fn require_kernel_ready() {
    assert!(
        !KERNEL_SCHEDULER.load(Ordering::Acquire).is_null(),
        "kernel mapping is not initialized"
    );
    let cpu = SMPVirtImpl::cpu_id();
    assert!(
        crate::current::KERNEL_INIT.cpu_ready(cpu),
        "CPU initialization is incomplete"
    );
    assert!(get_vvar_data!(IN_KERNEL)[cpu].load(Ordering::Acquire));
}

// 在build_vdso中增加了暴露extern "C"函数的功能，通过以下的写法可以暴露汇编函数接口。
// 在os中使用时，不使用同名函数，而是直接从vtable中获取函数指针，从而避免多余的跳转和函数调用接口的适配。
// C8-06 审核：raw_* 是非返回汇编入口；Rust 声明用于暴露地址，不完整表达汇编传参。
// 只有 raw_trap_entry 仍有下述专用参数；其它入口不再要求旧 s1/s2 等状态寄存器。
// 不设置旧状态寄存器不等于取消正常 ABI：进入时仍须满足栈对齐和各架构的入口约定。
#[cfg(feature = "vdso_only")]
extern "C" {
    /// OS 完成 trap 现场保存及入口解析后，进入内核调度循环。
    ///
    /// C8-06/09 审核：进入前已切到本 CPU 预保存栈；普通 trap 的完整现场独立保存到
    /// K（来自用户态）或当前内核任务的 TCB，不依赖之后会被复用的临时保存帧。
    /// OS 必须保留 trap 前的 IN_KERNEL，不能在本入口分支前提前覆盖成 true。
    ///
    /// os传递给调度器的参数：
    ///
    /// - #1: trap类型
    ///     - 0: 不是外部中断
    ///     - 1: 外部中断
    ///     - 2: 特殊参数的系统调用，仅用于“从用户态调度器进入内核”的情况。
    /// - #2: 代表（trap后的）当前特权级，1为用户态，0为内核态。
    ///   C8-06 审核：它不是被打断任务的原特权级；用户任务进入内核也传 0。
    ///   当前只支持 0，1 是保留值，不表示已支持用户态中断。
    ///
    /// 不同架构下传参使用的寄存器：
    ///
    /// |架构|#1|#2|
    /// |-|-|-|
    /// |riscv|a0|a1|
    /// |x86|ax|bx|
    ///
    /// 内核硬件中断必须关闭，不持任务/队列/栈池锁；实际地址空间与 CURRENT_VSPACE 一致。
    /// 本入口只接收已保存的现场并继续调度，不返回 OS trap 入口函数。
    pub fn raw_trap_entry() -> !;
    /// OS 在线程主动让权、停车或退出时，保存上下文后进入调度循环。
    ///
    /// C8-04/06 审核：无参数，执行域由 IN_KERNEL 决定，不再传旧特权级/栈状态位。
    /// 进入前已设置当前任务的 action，保存其 IRQ/Thread 上下文并交出线程栈记录；
    /// 任务状态与入队由后续交接完成，OS 不得在仍用旧线程栈时提前发布可运行任务。
    ///
    /// 内核侧须关硬件中断；用户侧 Irq 实现为 no-op，不意味着关闭了硬件中断。
    /// 不持任务/队列/栈池锁。本入口不返回；任务以后由 Thread 恢复回到保存的位置。
    pub fn raw_thread_entry() -> !;
    /// 运行已选中的本域任务，不负责保存上一任务或再次选择任务。
    ///
    /// C8-06 审核：进入前 CURRENT_TASK 指向已领取、未重复入队的 Ready 任务，
    /// IN_KERNEL、实际地址空间和本 CPU 栈记录均与当前执行域一致；不持调度相关锁。
    /// 内核侧中断关闭；用户侧不执行特权开关中断操作。
    ///
    /// 旧实现用 s1/s2（x86_64 为 r12/r13，x86 为 di/si）维护特权级及栈状态，
    /// 并要求跳板返回后重新设置这些寄存器；C8 已取消此专用约定，不再沿用旧返回链。
    /// 仍须遵守普通 ABI，不能据此省略任务上下文保存。旧代码保留在 src/legacy/。
    ///
    /// 本入口永不返回。Context::into_user 的新目标是 raw_uschedule，不是本入口；
    /// 用户侧必须先搬运接收通知、选择任务，之后才能运行该任务。
    pub fn raw_run_task() -> !;
    /// 内核初始化完成后，首次进入内核调度循环。
    ///
    /// C8-06 审核：无参数，不依赖旧专用寄存器；本 CPU 的任务/栈记录、内核调度器
    /// 及所需 vtable 已初始化。它不负责保存当前任务；已有任务让权应走线程/协程入口。
    ///
    /// 且在x86下进入该函数需使用call，以平衡堆栈。
    ///
    /// 在内核关中断、不持调度相关锁时进入，永不返回。
    pub fn raw_kschedule() -> !;
    /// Context::into_user 进入用户调度循环的目标，不是直接恢复某个用户任务。
    ///
    /// C8-06/08 审核：无参数；内核已切到目标地址空间，设置 CURRENT_VSPACE、
    /// IN_KERNEL=false，并在给定用户 sp 上进入；目标 per-CPU 栈池有相应入口交接记录。
    /// 从 uschedule 第 1 步搬运接收通知，再选本域任务；无任务则回内核，不在用户态 idle。
    /// 不要求旧专用寄存器，也不返回 Context::into_user 的调用栈。
    pub fn raw_uschedule() -> !;
}

/// 在内核态调用的用户态调度器核验接口，保留原 user_init 名称。
///
/// C10-04/06 审核：事件源已删除，本入口保留以兼容 OS 调用顺序；process_init 后可重复调用，
/// 只核验目标进程表项/私有数据，不重建队列或改写 CPU 状态。调用方保证目标映射存活。
/// 不创建 handler、不分配用户栈、不注册通信队列或用户 vtable；Q-028/Q-047 的合并仍延期。
///
/// 该函数不会切换任务。初始化完成后若需切换任务，则需再调用`reschedule`函数。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn user_init(vspace: *mut ()) {
    // C10-04 审核：保留幂等只读核验，不合并 Q-028/Q-047，也不重写各 CPU 当前任务/栈。
    let _irq = IrqGuard::new();
    require_kernel_ready();
    assert!(!vspace.is_null());
    let scheduler = unsafe { get_user_data(&USER_SCHEDULER, Some(vspace)) };
    assert!(
        scheduler.get().is_some(),
        "user_init requires process_init first"
    );
    let scheduler = scheduler.get().unwrap();
    let pid = scheduler.global_index();
    assert!(pid > 0 && pid < crate::PROCESS_NUM);
    let process = &get_vvar_data!(PROCESS_INFO_TABLE).table[pid];
    assert!(
        process.valid.load(Ordering::Acquire) && process.vspace.load(Ordering::Acquire) == vspace
    );
    assert_eq!(
        process.scheduler.load(Ordering::Acquire).cast_const(),
        scheduler as *const _
    );
    let pools = unsafe { get_user_data(&STACK_HANDLER, Some(vspace)) };
    assert!(pools.iter().all(|slot| slot.is_inited()));
}

/// 将任务放入当前进程、当前特权级的就绪队列。
///
/// task指针指向实现了`Task` trait的类型。
/// C5-05：必须是当前调用域内有效的 Task 指针，不接受来自别的地址空间的裸指针。
/// C7-11 审核：沿用 push_task 的唯一发布权约定；不是可对同一任务重复调用的唤醒接口。
///
/// 返回值表示是否成功放入。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn push_task_into_current(task: *const ()) -> bool {
    // C1 审核：在就绪队列锁之前保护本核，防止中断重入同一把锁。
    // 依据：doc/analysis/reentrancy/outside-loop-apis.md「4. 就绪队列入队 API」。
    let _irq = IrqGuard::new();
    // C5-05 审核：复用本域校验，不能借此入口绕过跨进程接收队列（B2 E-06）。
    push_task(task)
}

/// 将任务放入它所属的就绪队列。
///
/// 可以在内核或用户态调用；只直接入当前调用域的就绪队列。
/// C5-05：内核只接受内核 Task，用户只接受本进程用户 Task；跨域使用 wake_task_into_process。
/// task 必须可由当前域 Task 实现访问；接口不能安全识别任意异域或悬空裸指针。
/// C7-11 审核：task-model I-03；调用方须独占本次就绪发布权，任务为 Ready、现场已保存且
/// 原执行流已离栈，不在任何调度队列、也未被其它 CPU 领取。新建未发布任务满足初始化例外。
/// 已有等待任务须先按状态锁协议取得一次发布权；不得直接用本接口代替 wake/complete_trap。
/// K/idle 不经本接口入队；成功后不得再次发布同一执行权，失败才保留重试责任。
/// 本接口不额外获取状态锁或维护全生命周期去重；内部调用方可能已持有任务锁。
///
/// task指针指向实现了`Task` trait的类型。
///
/// 返回值表示是否成功放入。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn push_task(task: *const ()) -> bool {
    // C1 审核：先保护本核，再读取 cpu_id/IN_KERNEL 和获取就绪队列锁。
    // 依据：doc/analysis/reentrancy/outside-loop-apis.md「4. 就绪队列入队 API」。
    let _irq = IrqGuard::new();
    // C5-05 审核：先拒绝空值，调用者仍须保证非空指针在本域有效。
    if task.is_null() {
        return false;
    }
    let task = unsafe { TaskVirtImpl::from_ptr(task) };
    let cpu_id = SMPVirtImpl::cpu_id();
    let in_kernel = get_vvar_data!(IN_KERNEL)[cpu_id].load(Ordering::Acquire);
    if task.is_kernel() != in_kernel {
        return false;
    }
    if !in_kernel && task.pid() != get_vvar_data!(CURRENT_VSPACE)[cpu_id].load(Ordering::Acquire) {
        return false;
    }
    // C9-04 审核：公开发布也不能把专属 K/idle 放入普通队列，不能只靠调用方注释。
    if in_kernel
        && (crate::current::IDLE_TASKS.contains(task.to_ptr())
            || crate::current::SHADOW_TASKS.contains(task.to_ptr())
            || crate::current::SHADOW_POOL.contains(task.to_ptr()))
    {
        return false;
    }
    // C5-05 审核：任务可使用不同 vspace，但内核 Task 一律属于同一个内核 Scheduler。
    return crate::current::publish_ready_owned(task);
    /* C5-05 审核：旧跨域路由供后续审核对照，已停用；不能经 ProcessInfo.scheduler
       的内核别名直接向目标用户队列入队。C8 重写旧循环时再核对是否可删除。
    let scheduler = if in_kernel {
        if task.is_kernel() {
            USER_SCHEDULER.get().unwrap() // 在内核，USER_SCHEDULER代表内核调度器
        } else {
            // 获取任务pid对应的用户态调度器
            let pid = task.pid();
            if get_vvar_data!(PROCESS_INFO_TABLE).table[pid]
                .valid
                .load(Ordering::Acquire)
                == false
            {
                return false;
            }
            let ptr = get_vvar_data!(PROCESS_INFO_TABLE).table[pid]
                .scheduler
                .load(Ordering::Acquire);
            if ptr.is_null() {
                return false;
            }
            unsafe { &*ptr }
        }
    } else {
        if task.is_kernel() {
            return false;
        }
        let task_pid = task.pid();
        let current_pid = get_vvar_data!(CURRENT_VSPACE)[cpu_id].load(Ordering::Acquire);
        if task_pid != current_pid {
            return false;
        }
        USER_SCHEDULER.get().unwrap()
    };
    scheduler.push_task(task).is_ok()
    */
}

/// 兼容旧符号；现在只允许内核将内核任务放入 pid=0 的内核调度器。
/// C5-05：不再支持向任意用户进程的就绪队列直接入队，使用 wake_task_into_process。
/// C7-11 审核：与 push_task 共用单一发布权前提；显式 pid 不赋予重复入队权。
///
/// task指针指向实现了`Task` trait的类型。
///
/// 返回值表示是否成功放入。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn push_task_into_process(task: *const (), pid: usize) -> bool {
    // C1/C5-05 审核：沿用入队前的本核 IRQ 保护，旧跨域路由按 B2 E-06 收窄。
    // 依据：doc/analysis/reentrancy/outside-loop-apis.md「4. 就绪队列入队 API」。
    let _irq = IrqGuard::new();
    // C5-05 审核：先检查显式目标，拒绝时不访问 task；保留公开签名，不保留旧跨域能力。
    let cpu_id = SMPVirtImpl::cpu_id();
    if pid != 0 || !get_vvar_data!(IN_KERNEL)[cpu_id].load(Ordering::Acquire) {
        return false;
    }
    return push_task(task);
    /* C5-05 审核：旧实现注释保留；C8/C10 再核对使用方，不能恢复异域直接入队。
    if get_vvar_data!(PROCESS_INFO_TABLE).table[pid]
        .valid
        .load(Ordering::Acquire)
        == false
    {
        return false;
    }
    let scheduler = get_vvar_data!(PROCESS_INFO_TABLE).table[pid]
        .scheduler
        .load(Ordering::Acquire);
    if scheduler.is_null() {
        false
    } else {
        unsafe {
            (&*scheduler)
                .push_task(TaskVirtImpl::from_ptr(task))
                .is_ok()
        }
    }
    */
}

/// 投递目标用户进程的唤醒通知，不直接修改目标任务或其就绪队列。
///
/// C5-04：task 是目标进程可解释的不透明指针；发送方不得解引用它或调用目标 Task。
/// pid/priority 来自通信协议；调用方保证任务属于 pid，且通知搬运前任务/进程保持有效。
/// 成功返回 0；-1 暂满，-2 无效/未登记/内核 pid，-3 空指针，-4 优先级越界。
/// 失败保留原任务/数据与重试责任；成功仅交付通知，实际状态交接在 C8 的 uschedule 搬运。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn wake_task_into_process(
    pid: usize,
    task: *mut (),
    data: u64,
    priority: isize,
) -> isize {
    // C5-04 审核：内核发布短过程仍使用 C1 IRQ guard；用户 no-op，队列只操作共享原子量。
    // 已知的任务/进程销毁并发限制沿用现有设计；不为校验身份去访问异域 TCB。
    let _irq = IrqGuard::new();
    match get_vvar_data!(RECEIVE_QUEUES).send(
        get_vvar_data!(PROCESS_INFO_TABLE),
        pid,
        ReceiveEntry::direct(task, data),
        priority,
    ) {
        Ok(()) => 0,
        Err((error, _entry)) => error as isize,
    }
}

/// RF-03：在目标用户域登记当前任务，取得可跨域传递的稳定通知标识。
/// 返回 serial；0=登记满/暂忙。epoch 用 notification_epoch 查询，并在外界登记前固定。
/// 注销成功之前任务必须有效；跨域仅发送 token，不调用本域 Waker。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn register_current_notification() -> usize {
    let _irq = IrqGuard::new();
    let cpu = SMPVirtImpl::cpu_id();
    if get_vvar_data!(IN_KERNEL)[cpu].load(Ordering::Acquire) {
        return 0;
    }
    let pid = get_vvar_data!(CURRENT_VSPACE)[cpu].load(Ordering::Acquire);
    if pid == 0 || pid >= crate::PROCESS_NUM {
        return 0;
    }
    let epoch = get_vvar_data!(RUNTIME_EPOCH)[pid].load(Ordering::Acquire);
    let registry = &crate::current::NOTIFICATIONS;
    if !registry.bound_to(epoch) && !registry.bind(epoch) && !registry.bound_to(epoch) {
        return 0;
    }
    let task = get_current_task();
    // RF-03：在 token 暴露之前准备 JustBlock，之后的早到通知以 Yield 保留。
    // RF-03：此刻 token 尚未暴露，任务还在执行；先登记再准备等待，避免
    // 状态锁→登记锁与接收侧登记锁→状态锁逆序。登记失败不修改 action。
    let Ok(token) = registry.register(pid, task.to_ptr()) else {
        return 0;
    };
    TaskStateGuard::new(task).prepare_wait();
    token.serial
}

/// 当前用户运行时实例号；0 表示调用域不合法。登记期间实例号不变。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn notification_epoch() -> usize {
    let _irq = IrqGuard::new();
    let cpu = SMPVirtImpl::cpu_id();
    if get_vvar_data!(IN_KERNEL)[cpu].load(Ordering::Acquire) {
        return 0;
    }
    let pid = get_vvar_data!(CURRENT_VSPACE)[cpu].load(Ordering::Acquire);
    if pid == 0 || pid >= crate::PROCESS_NUM {
        return 0;
    }
    get_vvar_data!(RUNTIME_EPOCH)[pid].load(Ordering::Acquire)
}

/// 关闭本域通知登记；0=已关闭/不存在，-8=正在搬运，须保留任务并重试，-2=异域/旧实例。
/// 关闭后旧通知仍可被消费，但不会再访问任务；业务结果仍由操作所有者结清。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn close_notification(pid: usize, epoch: usize, serial: usize) -> isize {
    let _irq = IrqGuard::new();
    let cpu = SMPVirtImpl::cpu_id();
    if get_vvar_data!(IN_KERNEL)[cpu].load(Ordering::Acquire)
        || pid != get_vvar_data!(CURRENT_VSPACE)[cpu].load(Ordering::Acquire)
    {
        return -2;
    }
    match crate::current::NOTIFICATIONS.close(crate::NotifyToken { pid, epoch, serial }) {
        Ok(_) => 0,
        Err(crate::notification::NotifyError::Busy) => -8,
        Err(_) => -2,
    }
}

/// 跨域发送稳定通知；错误码沿用旧投递接口，-2 也表示实例已过期。
/// RF-03：不取目标私有锁、不解引用 Task；目标域在消费时再验证并取得使用权。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn notify_registered(
    pid: usize,
    epoch: usize,
    serial: usize,
    data: u64,
    priority: isize,
) -> isize {
    let _irq = IrqGuard::new();
    if pid == 0
        || pid >= crate::PROCESS_NUM
        || epoch == 0
        || serial == 0
        || get_vvar_data!(RUNTIME_EPOCH)[pid].load(Ordering::Acquire) != epoch
    {
        return -2;
    }
    let entry = ReceiveEntry::registered(crate::NotifyToken { pid, epoch, serial }, data);
    get_vvar_data!(RECEIVE_QUEUES)
        .send(get_vvar_data!(PROCESS_INFO_TABLE), pid, entry, priority)
        .map_or_else(|(error, _)| error as isize, |()| 0)
}

/// 当前地址空间
///
/// 内部通过 Irq 接口保护 per-CPU 访问；用户实现为 no-op。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn current_vspace() -> usize {
    // C1 审核：保护 cpu_id 与 per-CPU 槽位读取，避免内核中断迁移后使用旧 CPU 编号。
    // 依据：doc/analysis/reentrancy/outside-loop-apis.md「6. 当前任务/栈 API」。
    let _irq = IrqGuard::new();
    get_vvar_data!(CURRENT_VSPACE)[SMPVirtImpl::cpu_id()].load(Ordering::Acquire)
}

/// C6-01：OS 为每个 CPU 创建 K 后登记，重复/非法登记返回 false。
/// 仅用于内核映射；须在首个用户 trap 前完成，SMP/Irq 和内核初始化须已完成。
/// task 必须为有效、未入队、无并发使用的内核现场容器，并保活到 CPU 下线。
/// C10-06 审核：登记时不要求已有 Trap 现场；OS 在首轮 trap 完整保存后才将上下文类型设为 Trap。
/// 不能用本接口检测任意指针的真实性；第一次登记将逻辑空闲状态初始化为 Running。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn register_shadow_task(cpu_id: usize, task: *mut ()) -> bool {
    // RF-05：两种协议不能混合登记；新模式使用 ShadowRuntime 分配，不复用旧裸完成权。
    if crate::current::USE_SHADOW_POOL.load(Ordering::Acquire) {
        return false;
    }
    // C6-01 审核：私有内核初始化标记拦住用户映射，不能先解引用 task 再判断所在域。
    if KERNEL_SCHEDULER.load(Ordering::Acquire).is_null() {
        return false;
    }
    let _irq = IrqGuard::new();
    // C9-01 审核：启动阶段串行登记角色；同一对象不能同时作为 K/idle/handler。
    if crate::current::IDLE_TASKS.contains(task)
        || crate::current::TRAP_HANDLERS.cpu_for(task).is_some()
    {
        return false;
    }
    crate::current::SHADOW_TASKS.register(cpu_id, task)
}

/// C6-02：OS trap 入口读取本 CPU 的 K，未登记/非内核映射返回空。
/// 只读，不修改 CURRENT_TASK、IN_KERNEL 或 K；调用方先保存必要寄存器并保持关中断。
/// 用户陷入内核时应保存到此 K，不得通过内核 Task vtable 访问 CURRENT_TASK 中的用户指针。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn current_shadow_task() -> *mut () {
    // C6-02 审核：不经 VVAR 发布指针，IrqGuard 原样恢复原来的关中断状态。
    if KERNEL_SCHEDULER.load(Ordering::Acquire).is_null() {
        return core::ptr::null_mut();
    }
    let _irq = IrqGuard::new();
    if crate::current::USE_SHADOW_POOL.load(Ordering::Acquire) {
        // RF-04：保持只读；只有下一次真实 trap_entry 才证明已离开上一轮恢复尾部。
        return crate::current::SHADOW_POOL.current_task(SMPVirtImpl::cpu_id());
    }
    crate::current::SHADOW_TASKS.get(SMPVirtImpl::cpu_id())
}

/// RF-06：OS 在首次用户运行前安装受控 CPU getter；全部代码页和标记页须已就绪。
/// getter 是用户态 C ABI 叶函数，返回逻辑 CPU 号；完整范围不调用外部函数、不阻塞。
/// 这里只安装数值，不在内核执行用户函数；重复配置、已经运行或无效范围返回 false。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn configure_user_scheduler(pid: usize, cpu_start: usize, cpu_end: usize) -> bool {
    let _irq = IrqGuard::new();
    require_kernel_ready();
    if pid == 0 || pid >= crate::PROCESS_NUM || cpu_start == 0 || cpu_end <= cpu_start {
        return false;
    }
    let table = get_vvar_data!(PROCESS_INFO_TABLE);
    if !table.table[pid].valid.load(Ordering::Acquire)
        || crate::schedule::process_info::ProcessInfoTable::cpu_uses(
            pid,
            get_vvar_data!(CURRENT_VSPACE),
        )
    {
        return false;
    }
    let vspace = table.table[pid].vspace.load(Ordering::Acquire);
    let state = unsafe { get_user_data(&crate::schedule::user::USER_STATE, Some(vspace)) };
    state.configure(cpu_start, cpu_end)
}

/// RF-05：OS 注册 ShadowRuntime vtable 后、首次用户 trap 前，逐核启用池化 K。
/// 必须在内核启动完成后调用，且所有旧 K 槽为空；函数不执行任务入口。
/// 返回 false 表示旧协议已登记或 CPU 无效；实际分配失败沿用宿主失败策略。
/// RF-06/09：库已维护区间和身份；OS 须先 configure_user_scheduler，并在 Task 注册中提供 tid。
/// 原始 PC、可用页和 CPU getter 是宿主契约，不会为未知/未适配用户程序自动授权迁移。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn enable_managed_shadows(cpu_id: usize) -> bool {
    let _irq = IrqGuard::new();
    require_kernel_ready();
    if cpu_id >= crate::CPU_NUM
        || (0..crate::CPU_NUM).any(|i| !crate::current::SHADOW_TASKS.get(i).is_null())
    {
        return false;
    }
    if !crate::current::SHADOW_POOL.prepare_cpu(cpu_id, || crate::ShadowRuntimeVirtImpl::allocate())
    {
        return false;
    }
    crate::current::USE_SHADOW_POOL.store(true, Ordering::Release);
    true
}

/// OS 入口完整保存原始现场后调用一次，再进入 raw_trap_entry。
/// RF-06：只从 saved 使用原始 raw_pc；其余字段由库的实例/身份/区间快照替换。
/// 必须在修改 syscall 返回 PC 前调用；目标运行时已配置，且 getter/标记及实际访问页可用。
/// 内核不解引用用户 Task/Stack；区间内保持绑定，不读取可能更新一半的栈槽。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn capture_user_continuation(saved: crate::UserContinuation) -> bool {
    // RF-05：导出签名只用标识符，内部另作可变绑定，兼容现有 wrapper 的参数解析。
    let mut saved = saved;
    let _irq = IrqGuard::new();
    if KERNEL_SCHEDULER.load(Ordering::Acquire).is_null()
        || !crate::current::USE_SHADOW_POOL.load(Ordering::Acquire)
    {
        return false;
    }
    let cpu = SMPVirtImpl::cpu_id();
    if get_vvar_data!(IN_KERNEL)[cpu].load(Ordering::Acquire) {
        return false;
    }
    // RF-06：pid/epoch/执行身份都来自本核共享记录；调用方只负责提供未改写的原始 PC。
    saved.pid = get_vvar_data!(CURRENT_VSPACE)[cpu].load(Ordering::Acquire);
    if saved.pid == 0 || saved.pid >= crate::PROCESS_NUM {
        return false;
    }
    saved.epoch = get_vvar_data!(RUNTIME_EPOCH)[saved.pid].load(Ordering::Acquire);
    saved.user = get_vvar_data!(CURRENT_TASK)[cpu].load(Ordering::Acquire) as usize;
    if saved.epoch == 0 {
        return false;
    }
    // RF-06/09：从本域已发布标量采样，不在内核调用用户 Task::tid 或其它 Task 方法。
    let state = unsafe { get_user_data(&crate::schedule::user::USER_STATE, None) };
    if !state.enabled() {
        return false;
    }
    let mut entry = state.getter_window(saved.raw_pc);
    for (begin, end) in crate::arch::entry_windows() {
        let user_begin = crate::UserDataVirtImpl::get_user_addr(begin, end - begin, None) as usize;
        if user_begin == 0 {
            return false;
        }
        entry |= saved.raw_pc >= user_begin && saved.raw_pc - user_begin < end - begin;
    }
    saved = state.snapshot(cpu, saved.pid, saved.epoch, saved.user, saved.raw_pc, entry);
    if saved.region_depth == 0 && saved.entry_window == 0 {
        // RF-05：OS 无需猜测库内当前栈描述符。只在可靠判为区间外时读取固定布局，
        // 暂忙拒绝捕获，不能等待被打断的持锁代码；不解引用用户栈对象或调用其方法。
        let pools = unsafe { get_user_data(&STACK_HANDLER, None) };
        let Some(pool) = pools[cpu].try_lock() else {
            return false;
        };
        saved.stack = pool.current_object();
    }
    let mut slot = crate::current::CAPTURED_USER[cpu].lock();
    if slot.is_some() {
        return false;
    }
    *slot = Some(saved);
    true
}

/// RF-06：OS/用户运行时的自定义 resched 入口在取得 CPU/栈槽之前显式调用。
/// 非返回保存交给 raw_thread_entry，返回路径交给 resume_current_thread；不得跨业务等待嵌套持有。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn enter_user_scheduler() {
    crate::schedule::user::enter();
}

/// RF-06：只结束正常返回的自定义短区间；与 enter_user_scheduler 严格配对。
/// 线程恢复使用 resume_current_thread，非返回交接不能在仍依赖 CPU/栈槽时调用此入口。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn leave_user_scheduler() {
    crate::schedule::user::leave_region();
}

/// RF-07：在所属用户域的独立清理执行流中，清理已停止的 Coroutine。
/// 0=已完成（同一凭据重复调用仍为 0），-8=暂忙/已被调度领取，-2=异域/旧实例，-3=非安全清理点。
/// # Safety
/// record 必须指向本域仍存活的 TaskCleanup；其 new 的保活/注销前提持续成立。
/// 调用侧先结清原始 Waker、在途 poll/服务写入、裸通知及失败凭据；不能从受害任务自身栈调用。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cleanup_user_task(record: *const crate::TaskCleanup) -> isize {
    let _irq = IrqGuard::new();
    unsafe { crate::shadow::cleanup::cleanup(record) }
}

/// 在 handler 收到 K 时取得当前 trap 编号，委派前复制给子服务；不能在下轮才用旧指针反查。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn shadow_trap_id(task: *const ()) -> usize {
    let _irq = IrqGuard::new();
    if KERNEL_SCHEDULER.load(Ordering::Acquire).is_null() {
        return 0;
    }
    crate::current::SHADOW_POOL.trap_for(task).0
}

/// 查询本次 trap 的用户目标；tid=0 表示调度执行阶段/不存在。
/// 返回身份快照，不提供对象引用或访问授权。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn shadow_target_task(trap_id: usize) -> crate::TaskId {
    let _irq = IrqGuard::new();
    if KERNEL_SCHEDULER.load(Ordering::Acquire).is_null() {
        return crate::TaskId::default();
    }
    crate::current::SHADOW_POOL
        .target(crate::TrapId(trap_id))
        .map_or(crate::TaskId::default(), |s| s.target)
}

/// 按唯一 trap 编号完成；陈旧/重复返回 false，不接触已复用 K。
/// write 必须是内核可信短回调，先写最终现场后返回；不得阻塞、重入调度 API 或保留指针。
/// UserCleanup/Discard 需要 OS 已按 R-010 结清业务写入并满足安全处置前提。
/// 发布前须已移交/结清 TrapInfo、handler 和子服务对 K 的旧引用；后续只准使用 TrapId，
/// 不能保留旧 task 指针再查询新周期。回调在 K 登记锁内运行，不能再获取其它任务状态锁。
/// # Safety
/// 回调地址和 data 必须在本调用及目标地址空间中合法；本接口不验证任意函数地址。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn finish_shadow_trap(
    trap_id: usize,
    disposition: crate::ShadowDisposition,
    write: unsafe extern "C" fn(*mut (), usize),
    data: usize,
) -> bool {
    let _irq = IrqGuard::new();
    if KERNEL_SCHEDULER.load(Ordering::Acquire).is_null() {
        return false;
    }
    crate::current::SHADOW_POOL.complete(
        crate::TrapId(trap_id),
        disposition,
        |task| unsafe { write(task, data) },
        |task, priority| get_kernel_scheduler().push_shadow(task, priority),
    )
}

/// 撤销尚未领取恢复权的现场，或将已经 Ready 的 K 改为受控清理；不会重复入队。
/// false 表示旧周期/已经领取恢复权，此时不能再修改原现场。
/// # Safety
/// 与 finish_shadow_trap 相同；调用方须先停止本请求的服务写入并结清回调。
/// 对 UserCleanup 还须准备独立用户清理栈，Discard 须保证旧执行流不会再运行。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dispose_shadow_trap(
    trap_id: usize,
    disposition: crate::ShadowDisposition,
    write: unsafe extern "C" fn(*mut (), usize),
    data: usize,
) -> bool {
    let _irq = IrqGuard::new();
    if KERNEL_SCHEDULER.load(Ordering::Acquire).is_null() {
        return false;
    }
    crate::current::SHADOW_POOL.dispose(
        crate::TrapId(trap_id),
        disposition,
        |task| unsafe { write(task, data) },
        |task, priority| get_kernel_scheduler().push_shadow(task, priority),
    )
}

/// OS 为 cpu_id 创建一个运行 trap_handler 的内核任务后登记。
/// C7-10 审核：可直接用同步入口创建 Thread，也可用 Future 包装该同步函数创建 Coroutine。
/// 后者只在初次 poll 进入，等待时 resched 保存为 Thread，之后恢复原函数栈而非重复 poll。
/// task 为有效、未入队、无并发使用的任务，初态 Ready/Blocked；保活到 CPU 下线。
/// C7-09 审核：优先级须在 HIGHEST_PRIORITY..=LOWEST_PRIORITY 内；非法时不占登记槽。
/// 必须在该 CPU 首次 trap 前完成登记；重复/非法登记返回 false，不支持注销。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn register_trap_handler(cpu_id: usize, task: *mut ()) -> bool {
    // C7-01 审核：沿用 K API 的内核映射门禁；任意裸地址真实性仍由 OS 保证。
    if KERNEL_SCHEDULER.load(Ordering::Acquire).is_null() {
        return false;
    }
    let _irq = IrqGuard::new();
    // C9-01 审核：与 idle/K 登记成套检查，避免不同特殊角色共享上下文。
    if crate::current::IDLE_TASKS.contains(task)
        || crate::current::SHADOW_TASKS.contains(task)
        || crate::current::SHADOW_POOL.contains(task)
    {
        return false;
    }
    // C7-03 审核：此时已关中断，再读一次得到“关闭”状态，首次/后续线程恢复均不打开 IRQ。
    let disabled = IrqVirtImpl::disable();
    crate::current::TRAP_HANDLERS.register(cpu_id, task, disabled)
}

/// 发布本次 trap 的完成结果。K 只置 Ready，普通内核任务置 Ready 并入队。
/// 只在内核映射调用；处理方先写完结果，并保证 task 对象有效及本次完成权唯一。
/// 调用后不得再使用该指针或重复调用；false 不能作为重试凭据。
/// 对仍有效对象的非 Blocked/已 Exited 返回 false；不识别跨请求的迟到旧完成。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn complete_trap(task: *const (), is_shadow: bool) -> bool {
    // C7-04 审核：状态锁发布结果；K 不入普通队列，不按完成方 CPU 选 K，也不发送 IPI。
    if KERNEL_SCHEDULER.load(Ordering::Acquire).is_null() {
        return false;
    }
    let _irq = IrqGuard::new();
    // RF-05：池化 K 必须用带代际编号的完成接口；旧裸指针接口不能识别迟到完成。
    if crate::current::SHADOW_POOL.contains(task) {
        return false;
    }
    // C9-04 审核：idle 外部中断条目没有完成目标；自身异常交给 OS，不走普通完成发布。
    if crate::current::IDLE_TASKS.contains(task) {
        return false;
    }
    crate::trap_handler::complete(&crate::current::SHADOW_TASKS, task, is_shadow, |ready| {
        crate::current::get_kernel_scheduler()
            .push_task(ready)
            .expect("kernel ready queue is full");
    })
}

/// 固定 trap 服务线程入口；保留指针参数 ABI，但不再传入/访问 Scheduler。
/// OS 可传空参数；队列归属由登记的当前任务身份确定，迁移后仍消费原队列。
/// 处理期间关中断，不切换 vspace；只在队列为空时让权等待。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn trap_handler(_reserved: *const ()) {
    // C7-03 审核：Q-021/Q-070；不能拿当前 cpu_id 绑定队列，也不持 guard 跨 resched。
    assert!(!KERNEL_SCHEDULER.load(Ordering::Acquire).is_null());
    IrqVirtImpl::disable();
    let handler = get_current_task();
    let cpu = crate::current::TRAP_HANDLERS
        .cpu_for(handler.to_ptr())
        .expect("current task is not a registered trap handler");
    let queue = &crate::current::TRAP_WAIT_QUEUES[cpu];
    loop {
        if let Some(item) = crate::trap_handler::next_or_wait(queue, handler) {
            // RF-05：在 handle/委派可能使 K 立即恢复之前捕获周期；不在完成时拿旧地址反查。
            let id = item.task.map_or(crate::TrapId(0), |task| crate::current::SHADOW_POOL.trap_for(task.to_ptr()));
            // C7-06 审核：不判断业务原因/不切 vspace；0/1/-1 和释放责任由统一消费函数处理。
            crate::trap_handler::handle_item(item, |task, is_shadow| {
                if id.0 != 0 {
                    crate::current::SHADOW_POOL.complete(id, crate::ShadowDisposition::Resume,
                        |_| {}, |task, priority| get_kernel_scheduler().push_shadow(task, priority))
                } else { complete_trap(task, is_shadow) }
            });
        } else {
            // C7-05 审核：不重写 action，保留查空后到达的 Yield；上下文交接沿用 thread_entry。
            handler.set_irq_state(IrqVirtImpl::disable());
            handler.resched();
            // C9-04 审核：C8 的延迟栈在真实恢复后才可回收；handler 不走开 IRQ 的返回包装。
            crate::main_loop::reap_stacks();
            // 恢复后重查条件，不持任何局部 guard 跨迁移；保持 handler 专用的关中断策略。
            IrqVirtImpl::disable();
        }
    }
}

/// OS 使用 idle_entry 创建 pid=0、Ready 的内核任务后，在启动调度前登记。
/// C9-08 审核：同步入口初始 Thread；也允许 Future 包装该不返回入口、初始 Coroutine。
/// C9-01 审核：每 CPU 唯一、不能与 K/handler 重叠；有效未入队对象保活到 CPU 下线。
/// 启动阶段串行登记，不提供注销；用户映射/非法参数/重复登记返回 false。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn register_idle_task(cpu_id: usize, task: *mut ()) -> bool {
    if KERNEL_SCHEDULER.load(Ordering::Acquire).is_null() {
        return false;
    }
    let _irq = IrqGuard::new();
    if crate::current::SHADOW_TASKS.contains(task)
        || crate::current::SHADOW_POOL.contains(task)
        || crate::current::TRAP_HANDLERS.cpu_for(task).is_some()
    {
        return false;
    }
    crate::current::IDLE_TASKS.register(cpu_id, task, IrqVirtImpl::disable())
}

/// 本 CPU 没有合格工作时的内核入口；OS 创建任务后通过 register_idle_task 登记。
/// C9-03/08 审核：Thread 首次包装先调用 resume_current_thread；Coroutine 初次 poll
/// 直接进入本函数，不要求独立栈。内部让权/中断后恢复原 Thread/Trap，不重复 poll。
/// 无资源锁跨等待；不发送 IPI，OS 必须保持可唤醒的定时源有效。自身不可发起业务等待或退出。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn idle_entry() -> ! {
    // C9-09 审核：等待循环属于 idle 任务内部，main_loop 只负责调度交接。
    crate::idle::idle_loop()
}

/// 获取当前任务指针
///
/// 可能未初始化，此时会返回空指针。
///
/// 内部通过 Irq 接口保护 per-CPU 访问；用户实现为 no-op。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn current_task_ptr() -> *const () {
    // C1 审核：把本次 per-CPU 读取的 IRQ 前置条件收进接口，用户实现仍为 no-op。
    // 依据：doc/analysis/reentrancy/outside-loop-apis.md「6. 当前任务/栈 API」。
    let _irq = IrqGuard::new();
    get_vvar_data!(CURRENT_TASK)[SMPVirtImpl::cpu_id()].load(Ordering::Acquire)
}

/// 设置当前任务指针，返回之前的值。
///
/// 内部通过 Irq 接口保护 per-CPU 访问；跨调用的身份交接仍需调用方保护。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn set_current_task_ptr(task: *const ()) -> *const () {
    // C1 审核：只保护本次身份指针交换；跨调用的完整任务交接仍由调用方保护。
    // 依据：doc/analysis/reentrancy/outside-loop-apis.md「6. 当前任务/栈 API」。
    let _irq = IrqGuard::new();
    assert!(
        task.is_null() == false,
        "set_current_task_ptr: task is null"
    );
    get_vvar_data!(CURRENT_TASK)[SMPVirtImpl::cpu_id()].swap(task as *mut (), Ordering::AcqRel)
}

/// 在保存线程上下文时，通过此函数获取当前栈。该核心的current_stack变为None。
///
/// （临时设计）获取当前栈之后，在调度器中实际使用的栈仍是被获取的栈。因为这个栈不会在调度器中再次操作，因此可以设置为None。
///
/// TODO: 修改如上设计和栈的相关设计，避免调度器和线程同时使用一个栈的同步问题。
///
/// 需要在关中断环境下调用。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn take_current_stack() -> *mut () {
    // C1 审核：保护本次 per-CPU 栈访问；不能替代调用方对整个保存/换栈过程的保护。
    // 依据：doc/design/irq-interface.md「resched 与 take_current_stack」。
    let _irq = IrqGuard::new();
    let cpu_id = SMPVirtImpl::cpu_id();
    // 此处使用任务特权级而非当前特权级，这样才能获取与任务对应的栈。
    if get_current_task().is_kernel() {
        // C4-04 审核：先选本 CPU 的池再加锁，公开 ABI 与 C1 的关中断前提不变。
        let res = KERNEL_STACKS[cpu_id].lock().take_current_stack().to_mut();
        res
    } else {
        // C4-04 审核：用户路径只操作本核用户池，不触及内核静态副本。
        STACK_HANDLER[cpu_id].lock().take_current_stack().to_mut()
    }
}

// ----------调度API----------

/// 为当前线程或协程准备一次外部等待，并取得非拥有型 Waker。
///
/// 每个等待周期调用一次，再由外部等待机制同步完成“登记 Waker + 重查条件”。
/// 条件仍不满足时，线程调用 [`park_current`]，协程返回 Pending。
/// 旧 Waker 须先注销；任务退出前须注销全部 Waker 并等待在途唤醒结束。
/// C7-11 审核：Waker 只在可合法访问本域 Task/vtable 的调用域使用：用户侧限本进程用户态，
/// 内核侧使用共用的内核实现。跨核不等于跨调用域；跨进程用户通知走接收队列，
/// 用户到内核的通知须经 OS 授权/中介，当前接收接口不开放 pid=0。
/// 跨域不直接传递并调用这个 Waker，也不与 block queue 或其它唤醒源混用。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn current_task_waker() -> core::task::Waker {
    // C2-12 审核：先准备 JustBlock 再暴露 Waker；此后的提前 wake 以 Yield 保留。
    // 依据 D-007、OS 契约 Q-077；沿用 C1 的 IRQ -> 状态锁顺序。
    let _irq = IrqGuard::new();
    let current = get_current_task();
    TaskStateGuard::new(current).prepare_wait();
    waker_from_task(current)
}

/// 当前线程停车，等待本周期的 Waker；返回后必须重查等待条件。
///
/// 先用 [`current_task_waker`] 准备并登记等待，释放外部队列锁后才能调用本接口。
/// 不进入 block queue；提前 wake 时会重新就绪而非阻塞，允许虚假唤醒。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn park_current() {
    crate::schedule::user::enter(); // RF-06：显式交接保护，不持 RAII guard 跨 resched。
    // C2-12 审核：不能在此写 JustBlock，否则会覆盖登记后、停车前收到的 Yield。
    // IRQ 状态与 yield_now 相同，显式跨 resched 保存，不持局部 guard 跨任务切换。
    let state = IrqVirtImpl::disable();
    let current = get_current_task();
    assert_eq!(
        TaskStateGuard::new(current).state(),
        crate::TaskState::Running
    );
    current.set_irq_state(state);
    current.resched();
    // C8-10 审核：仍只恢复本任务保存的 IRQ，不无条件开中断；统一在真实任务栈上回收后恢复。
    resume_current_thread();
}

/// 在线程已实际恢复的栈上完成延迟回收，并恢复当前任务保存的 IRQ 状态。
///
/// C8-10 审核：yield/block/park 在 resched 返回后统一调用；首次 Thread 则由 OS
/// 启动包装在业务入口前调用一次。所有自定义 resched 返回路径也须遵守同一约定。
/// 调用时 CURRENT_TASK 已指向恢复的任务，内核 IRQ 仍关闭、不持调度相关锁；
/// OS restore_thread_context 不得在尚未离开旧调度栈时提前开中断。
///
/// 保留 C1 的原则：只恢复该任务之前保存的、不透明的同域 IRQ 状态，绝非无条件开中断；
/// 用户 Irq 为 no-op。本函数不切栈、不选择任务，不代替 Trap/K 的最终 sret/iret 恢复。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn resume_current_thread() {
    crate::main_loop::reap_stacks();
    IrqVirtImpl::restore(get_current_task().get_irq_state());
    // RF-06：首次 Thread/恢复的最后一个调度步骤，公布业务身份后结束保护。
    crate::schedule::user::start_current_task();
}

/// 线程让出
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn yield_now() {
    crate::schedule::user::enter(); // RF-06：在 IRQ/CPU/Task 回调之前建立保护。
    // C1 审核：先 disable 再取当前任务；切换跨越函数执行，不能依赖局部 guard 析构。
    // 依据：doc/design/irq-interface.md「resched 与 take_current_stack」。
    let state = IrqVirtImpl::disable();
    let current = get_current_task();
    // C2-05 审核：短锁只覆盖 action 写入，resched 前已释放；依据 OS 契约 Q-076。
    TaskStateGuard::new(current).set_action(SchedAction::Yield);
    current.set_irq_state(state);
    current.resched();
    // C8-10 审核：保留 C1 的本任务 IRQ 恢复原则；共用包装先在任务栈上回收，再按保存值恢复。
    resume_current_thread();
}

/// 协程让出
#[repr(C)]
pub struct YieldFuture(bool);

impl YieldFuture {
    pub fn new() -> Self {
        Self(false)
    }
}

#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn yield_poll(fut: *mut YieldFuture, cx: &mut core::task::Context<'_>) -> Poll<()> {
    // C1 审核：保护当前任务/action 的短访问；poll 返回前恢复 IRQ，实际切换由循环完成。
    // 依据：doc/analysis/reentrancy/outside-loop-apis.md「7. 调度 API」。
    let _irq = IrqGuard::new();
    let fut = unsafe { &mut *fut };
    if fut.0 {
        // 已让出
        Poll::Ready(())
    } else {
        // 未让出
        fut.0 = true;
        let current = get_current_task();
        // C2-05 审核：短锁只覆盖 action 写入，resched 前已释放；依据 OS 契约 Q-076。
        TaskStateGuard::new(current).set_action(SchedAction::Yield);
        Poll::Pending
    }
}

async_api!(yield_now_async, YieldFuture, yield_poll);

/// 线程退出
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn exit() {
    crate::schedule::user::enter(); // RF-06：不返回，保护交给 thread_entry 和下一执行者。
    // C1 审核：退出路径不返回；先保护当前任务，并显式保存状态，不等待 guard 析构。
    // 依据：doc/design/irq-interface.md「resched 与 take_current_stack」。
    let state = IrqVirtImpl::disable();
    let current = get_current_task();
    // C2-05 审核：状态锁不跨退出/非局部跳转；依据 OS 契约 Q-076。
    TaskStateGuard::new(current).set_action(SchedAction::Exit);
    current.set_irq_state(state);
    current.resched();
    unreachable!();
}

/// 协程让出
#[repr(C)]
pub struct ExitFuture(bool);

impl ExitFuture {
    pub fn new() -> Self {
        Self(false)
    }
}

#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn exit_poll(fut: *mut ExitFuture, cx: &mut core::task::Context<'_>) -> Poll<()> {
    // C1 审核：只保护本次 poll 的任务/action 访问；本函数不直接切换或回收任务。
    // 依据：doc/analysis/reentrancy/outside-loop-apis.md「7. 调度 API」。
    let _irq = IrqGuard::new();
    let fut = unsafe { &mut *fut };
    if fut.0 {
        // 已退出
        unreachable!();
    } else {
        // 未退出
        fut.0 = true;
        let current = get_current_task();
        // C2-05 审核：状态锁不跨退出/非局部跳转；依据 OS 契约 Q-076。
        TaskStateGuard::new(current).set_action(SchedAction::Exit);
        Poll::Pending
    }
}

async_api!(exit_async, ExitFuture, exit_poll);

// ----------阻塞队列API----------

/// C5-08：分配 VVAR 共享批处理等待端点；失败返回 u32::MAX。
/// 返回的共享号可传给 block/block_async，但不能传给本域 wake 系列接口。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn alloc_shared_block_queue() -> u32 {
    let _irq = IrqGuard::new();
    get_vvar_data!(SHARED_BLOCK_QUEUES)
        .alloc()
        .unwrap_or(u32::MAX)
}

/// C5-08：关闭生产者和等待者、等待在途调用结束后回收空端点。
/// 存在消息、等待者或未投递凭据时返回 false；不能代替外部关闭/注销同步。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn free_shared_block_queue(id: u32) -> bool {
    let _irq = IrqGuard::new();
    get_vvar_data!(SHARED_BLOCK_QUEUES).free(id)
}

/// C5-10/14：查询已通知但尚未处理的消息数；-1 为等待，MIN 为无效号或暂忙。
/// 唯一服务任务只在计数为正时取下一条请求，不能绕过计数直接消费请求队列。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn shared_message_count(id: u32) -> isize {
    let _irq = IrqGuard::new();
    get_vvar_data!(SHARED_BLOCK_QUEUES)
        .message_count(id)
        .unwrap_or(isize::MIN)
}

/// C5-10/14：唯一服务任务处理完一条请求后递减一次；无计数、无效号或暂忙返回 false。
/// 暂忙时保留“消息已处理、尚未记账”状态并重试此调用，不得重复处理消息。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn shared_consume_message(id: u32) -> bool {
    let _irq = IrqGuard::new();
    get_vvar_data!(SHARED_BLOCK_QUEUES).consume_message(id)
}

// C5-11 审核：只写目标接收队列，投递成功才清空凭据；与直接发送共用错误码。
#[cfg(feature = "vdso_only")]
fn deliver_shared_wake(pending: &mut PendingSharedWake) -> isize {
    get_vvar_data!(SHARED_BLOCK_QUEUES)
        .retry(pending, |pid, task, data, priority| {
            get_vvar_data!(RECEIVE_QUEUES)
                .send(
                    get_vvar_data!(PROCESS_INFO_TABLE),
                    pid,
                    ReceiveEntry::direct(task, data),
                    priority,
                )
                .map_err(|(error, _)| error)
        })
        .map_or_else(|error| error as isize, |()| 0)
}

/// C5-10/11：发布一条业务请求成功后通知一次。0=唤醒已投递，1=仅累计消息。
/// -1..-4 为投递错误，out 接管唯一待投递凭据；此时只重试，不可再次 notify。
/// -5=无效共享号，-6=计数溢出，-7=out 为空指针或仍持待投递凭据；这三种不增加计数。
/// C5-14：-8=共享锁暂忙，尚未计数；保留请求并稍后重试 notify，不能在内核自旋等用户锁。
/// data 只是服务任务唤醒时携带的提示；每条请求的数据仍在业务请求队列，不能靠此传全部消息。
///
/// # Safety
/// out 必须指向当前域独占、有效且已初始化为 PendingSharedWake::empty() 的对象。
/// 通信侧保证请求/目标任务存活，保留失败凭据直到重试成功；不得复制或丢弃非空凭据。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn shared_notify(id: u32, data: u64, out: *mut PendingSharedWake) -> isize {
    let _irq = IrqGuard::new();
    let Some(out) = (unsafe { out.as_mut() }) else {
        return -7;
    };
    if out.is_pending() {
        return -7;
    }
    match get_vvar_data!(SHARED_BLOCK_QUEUES).notify(id, data) {
        Err(error) => error as isize,
        Ok(None) => 1,
        Ok(Some(mut pending)) => {
            let result = deliver_shared_wake(&mut pending);
            if result != 0 {
                *out = pending;
            }
            result
        }
    }
}

/// C5-11：重试失败的唤醒投递，不再增加消息数；0 成功并清空凭据，错误时保留。
///
/// # Safety
/// pending 指向当前域独占的有效初始化对象；非空值须是同一端点发出的原始唯一凭据。
/// 必须满足 shared_notify 的存活和关闭约定；不得复制凭据或与另一线程并发重试。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn retry_shared_wake(pending: *mut PendingSharedWake) -> isize {
    let _irq = IrqGuard::new();
    let Some(pending) = (unsafe { pending.as_mut() }) else {
        return -7;
    };
    deliver_shared_wake(pending)
}

/// 可用的阻塞队列数量，也就是队列号的上界。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn block_queue_count() -> usize {
    crate::BLOCK_QUEUE_NUM
}

/// 分配一个阻塞队列号。
///
/// 返回值：分配到的队列号；若没有空闲队列，则返回`u32::MAX`。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn alloc_block_queue() -> u32 {
    let _irq = IrqGuard::new(); // RF-06：补齐没有保护的本地登记入口。
    BLOCK_QUEUES.alloc().unwrap_or(u32::MAX)
}

/// 归还一个阻塞队列号，返回是否成功。
///
/// 要求该队列上没有阻塞的任务，否则返回`false`且不归还。
/// R-009 审核：调用方须先停止旧使用者、等待在途 block/wake/free 结束并撤销旧 id/引用；
/// 成功释放同时清除缓存通知与永久放行。这里只落实既有回收前提，不提供并发强制注销。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn free_block_queue(id: u32) -> bool {
    // C1 审核：释放时会获取阻塞队列锁，必须先保护本核，避免中断同锁重入。
    // 依据：doc/design/irq-interface.md「规则与不变量」；队列生命周期不在 C1 改动。
    let _irq = IrqGuard::new();
    BLOCK_QUEUES.free(id)
}

/// 取得阻塞队列号对应的队列指针（不透明），不存在时返回空指针。
///
/// 该指针只应在创建它的地址空间中使用，且不应用作跨地址空间的标识。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn current_block_queue_ptr(id: u32) -> *const () {
    let _irq = IrqGuard::new(); // RF-06：与其它本域查询使用相同嵌套规则。
    match BLOCK_QUEUES.get(id) {
        Some(queue) => queue as *const _ as *const (),
        None => core::ptr::null(),
    }
}

/// 查询阻塞在指定队列上的任务数量；队列不存在时返回0。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn block_queue_len(id: u32) -> usize {
    // C1 审核：查询也会取得阻塞队列锁，不能只给写操作加 IRQ 保护。
    // 依据：doc/design/irq-interface.md「规则与不变量」。
    let _irq = IrqGuard::new();
    match BLOCK_QUEUES.get(id) {
        Some(queue) => queue.len(),
        None => 0,
    }
}

// /// 取得当前任务挂起所在的阻塞队列号；未挂起时返回`u32::MAX`。
// #[cfg(feature = "vdso_only")]
// #[unsafe(no_mangle)]
// pub extern "C" fn current_task_block_queue_id() -> u32 {
//     block_queue::current_task_block_queue_id()
// }

/// 线程阻塞到指定的阻塞队列。
///
/// 返回时，当前线程已被唤醒，或者因为取得了通知而无需阻塞。
/// C5-09：共享号由 alloc_shared_block_queue 分配，只用于单个用户批处理服务任务；
/// 有消息时无需阻塞但不会消耗消息数，处理后须调用 shared_consume_message。
/// C5-14：共享端点暂忙时也可能直接返回；线程/协程恢复后都必须重新检查消息计数。
///
/// 需要与 [`block_wake`] / [`block_wake_all`] / [`block_wake_task`] 配合使用：
/// 不能用Waker唤醒阻塞在本队列上的线程。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn block(id: u32) {
    crate::schedule::user::enter(); // RF-06：显式保存/切栈，恢复包装才释放保护。
    // C1 审核：先 disable 再读取当前任务；显式保存 IRQ 状态跨越阻塞/恢复过程。
    // 依据：doc/design/irq-interface.md「resched 与 take_current_stack」。
    let state = IrqVirtImpl::disable();
    let current = get_current_task();
    // C2-05 审核：只记录意图，不在上下文保存前发布 Blocked；依据 thread_entry 时序。
    TaskStateGuard::new(current).set_action(SchedAction::Block(id));
    current.set_irq_state(state);
    current.resched();
    // C8-10 审核：只在本任务重新运行后按保存值恢复 IRQ；公共包装先回收，不能无条件开中断。
    resume_current_thread();
}

/// 协程阻塞的状态数据。
///
/// 用户不应直接构造该类型，而应使用 [`block_async`]。
#[repr(C)]
pub struct BlockFuture {
    /// 要阻塞到的阻塞队列号。
    id: u32,
    /// 是否已经阻塞过：为`true`表示本次阻塞已经结束（已被唤醒）。
    parked: bool,
}

impl BlockFuture {
    /// 创建一个阻塞到队列号为`id`的阻塞队列的Future状态。
    ///
    /// C5-09：id 可为本域队列或共享批处理队列号，必须保持已分配且尚未关闭。
    pub fn new(id: u32) -> Self {
        Self { id, parked: false }
    }
}

/// 协程阻塞到指定的阻塞队列。
///
/// 该Future由 [`block_async`] 使用。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn block_poll(fut: *mut BlockFuture, cx: &mut core::task::Context<'_>) -> Poll<()> {
    // C1 审核：短暂保护当前任务/action；guard 不跨 Poll::Pending 后的调度过程。
    // 依据：doc/analysis/reentrancy/outside-loop-apis.md「7. 调度 API」。
    let _irq = IrqGuard::new();
    let _ = cx;
    let fut = unsafe { &mut *fut };
    if fut.parked {
        // 已经被唤醒
        return Poll::Ready(());
    }
    let current = get_current_task();
    // C2-05 审核：action 与异步唤醒互斥；实际阻塞留到 poll 返回之后。
    TaskStateGuard::new(current).set_action(SchedAction::Block(fut.id));
    fut.parked = true;
    Poll::Pending
}

async_api!(block_async, BlockFuture, block_poll);

/// 唤醒一个阻塞在指定队列上的任务。
/// C5-06：队列及任务均属于当前调用域；跨进程通知不能复用本接口。
///
/// 返回值：是否取出了任务。返回`false`表示没有阻塞中的任务，本次调用只缓存了一个通知。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn wake(id: u32) -> bool {
    // C1 审核：在阻塞队列锁之前关本核 IRQ，函数返回时按原状态恢复。
    // 依据：doc/design/irq-interface.md「规则与不变量」；不改变通知计数语义。
    let _irq = IrqGuard::new();
    block_queue::wake(id)
}

/// 唤醒当前阻塞在指定队列上的全部任务，返回被唤醒的任务数。
/// C5-06：只消费本域 BLOCK_QUEUES，不访问异域用户任务。
///
/// 之后到来的任务仍然需要等待（若要使之后的任务也不阻塞，使用
/// [`block_wake_all_including_future`]）。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn wake_all(id: u32) -> usize {
    // C1 审核：保护整次批量唤醒中的队列操作；与嵌套 push_task 的 guard 按原状态配对。
    // 依据：doc/design/irq-interface.md「验证」的嵌套 disable/restore 要求。
    let _irq = IrqGuard::new();
    block_queue::wake_all(id, false)
}

/// 唤醒当前及之后阻塞在指定队列上的全部任务，返回当前被唤醒的任务数。
/// C5-06/09：永久放行只作用于本域队列；共享批处理使用 shared_notify。
///
/// 该函数把队列置为“永久放行”状态，因此之后到来的任务也不会阻塞。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn wake_all_including_future(id: u32) -> usize {
    // C1 审核：永久放行同样访问队列锁，需要先做本核保护；保留原唤醒语义。
    // 依据：doc/design/irq-interface.md「规则与不变量」。
    let _irq = IrqGuard::new();
    block_queue::wake_all(id, true)
}

/// 定向唤醒一个任务，返回是否成功。
/// C5-06：task 必须为本域有效指针；异域只可使用 wake_task_into_process 转交通知。
///
/// 只有阻塞在指定队列上的任务才能被该函数唤醒。若任务不在该队列上（例如已经
/// 被唤醒、尚未入队或阻塞在其它队列上），返回`false`且不修改任何状态。
/// 本函数不做降级处理，是否需要改为 [`block_wake`] 由调用方决定。
#[cfg(feature = "vdso_only")]
#[unsafe(no_mangle)]
pub extern "C" fn wake_task(id: u32, task: *const ()) -> bool {
    // C1 审核：定向唤醒也必须在获取队列锁、修改任务状态前保护本核。
    // 依据：doc/analysis/reentrancy/outside-loop-apis.md「7. 调度 API」。
    let _irq = IrqGuard::new();
    // C5-06 审核：不能对空值构造引用；非空不代表已验证任务归属或存活。
    if task.is_null() {
        return false;
    }
    let task = unsafe { TaskVirtImpl::from_ptr(task) };
    block_queue::wake_task(id, task)
}
