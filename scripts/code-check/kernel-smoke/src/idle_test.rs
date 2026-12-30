//! RF-10：保留 Thread/Coroutine idle 的定时 trap/sret 用例，不属于库的通用 trap ABI。
use super::*;

pub(super) static IDLE: KernelTask = KernelTask::new(3, TaskState::Ready);
static HANDLER: KernelTask = KernelTask::new(4, TaskState::Ready);
static TICKS: AtomicUsize = AtomicUsize::new(0);
static RESTORES: AtomicUsize = AtomicUsize::new(0);
static IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static PRE_SLEEP_WORK: AtomicBool = AtomicBool::new(false);
static TRAP: TestTrap = TestTrap;
struct TestTrap;
struct Frame(UnsafeCell<[usize; 34]>);
unsafe impl Sync for Frame {}
static FRAME: Frame = Frame(UnsafeCell::new([0; 34]));

impl TrapInfo for TestTrap {
    fn from_task(task: *const ()) -> *const Self {
        assert_eq!(task, IDLE.ptr());
        // C9-11：这个回调早于调度器选择，验证 trap 入口就清零，而非等 idle 恢复。
        assert_awake("TrapInfo::from_task");
        assert!(!IN_FLIGHT.swap(true, Ordering::AcqRel));
        &TRAP
    }
    fn handle(&self, task: Option<*const ()>, shadow: bool) -> isize {
        assert_awake("trap handler");
        assert!(
            task.is_none() && !shadow,
            "idle IRQ must not be a completion target"
        );
        let count = TICKS.load(Ordering::Relaxed);
        let _ = writeln!(Uart, "C9 timer handler #{count}");
        if count == 1 {
            timer_after(100_000);
        } else {
            assert_eq!(count, 2);
            assert!(
                RESTORES.load(Ordering::Relaxed) >= 1,
                "idle was not restored after first IRQ"
            );
            assert!(push_task(A.ptr()));
        }
        0
    }
    fn dealloc(&self) {
        assert!(IN_FLIGHT.swap(false, Ordering::AcqRel));
    }
}

// 首次 Thread 使用与真实 OS 相同的返回包装；handler 保持 IRQ 关闭。
#[cfg(not(feature = "idle-coroutine"))]
extern "C" fn idle_boot() -> ! {
    resume_current_thread();
    line("C9 idle first entry");
    idle_body()
}

// C9-11：不调用 Thread 首次包装、不分配独立栈，实际使用 run_coroutine 的活动空栈。
#[cfg(feature = "idle-coroutine")]
pub(super) fn poll_idle() -> Poll<isize> {
    assert_eq!(
        IDLE.phase.fetch_add(1, Ordering::Relaxed), 0,
        "idle polled twice"
    );
    assert_eq!(IDLE.stack.load(Ordering::Relaxed), 0);
    assert_eq!(
        IDLE.kind.load(Ordering::Relaxed), ContextType::Coroutine as u8
    );
    let flags: usize;
    unsafe { asm!("csrr {}, sstatus", out(reg) flags) };
    assert_eq!(flags & 2, 0, "idle first poll must keep IRQ disabled");
    line("idle Coroutine first poll");
    idle_body()
}

fn idle_body() -> ! {
    // C9-07 审核：在内核已选 idle 后、最终检查前发布工作，须撤销睡眠并主动让权。
    assert!(push_task(B.ptr()));
    idle_entry()
}
extern "C" fn handler_boot() -> ! {
    resume_current_thread();
    trap_handler(core::ptr::null());
    panic!("handler returned")
}
pub(super) fn init_thread(task: &KernelTask, entry: extern "C" fn() -> !) {
    let ptr = StackImpl::alloc();
    task.stack.store(ptr as usize, Ordering::Relaxed);
    task.kind
        .store(ContextType::Thread as u8, Ordering::Relaxed);
    unsafe {
        (*task.context.get())[0] = entry as *const () as usize;
        (*task.context.get())[1] = (*(ptr as *const StackImpl)).base() as usize;
    }
}

pub(super) fn start() -> ! {
    line("C9 idle/timer smoke starting");
    #[cfg(not(feature = "idle-coroutine"))]
    init_thread(&IDLE, idle_boot);
    init_thread(&HANDLER, handler_boot);
    init_vtable_TrapInfo(
        TestTrap::from_task as *const () as usize,
        TestTrap::handle as *const () as usize,
        TestTrap::dealloc as *const () as usize,
    );
    assert!(register_idle_task(0, IDLE.ptr().cast_mut()));
    assert!(!register_idle_task(0, IDLE.ptr().cast_mut()));
    assert!(!register_shadow_task(0, IDLE.ptr().cast_mut()));
    assert!(
        !push_task(IDLE.ptr()),
        "idle leaked into normal ready queue"
    );
    assert!(register_trap_handler(0, HANDLER.ptr().cast_mut()));
    unsafe {
        asm!("csrw stvec, {}", in(reg) timer_vector as *const () as usize);
        asm!("csrs sie, {}", in(reg) 1usize << 5);
    }
    timer_after(100_000);
    unsafe { raw_kschedule() }
}

pub(super) fn timer_after(delta: usize) {
    let now: usize;
    unsafe {
        asm!("rdtime {}", out(reg) now);
    }
    set_timer(now.wrapping_add(delta));
}
pub(super) fn set_timer(deadline: usize) {
    // SBI TIME；仅为测试 OS 编程定时源，库不解释或调度平台时钟。
    let error: usize;
    unsafe {
        asm!("ecall", inlateout("a0") deadline => error, lateout("a1") _,
            in("a6") 0usize, in("a7") 0x54494d45usize, options(nostack));
    }
    assert_eq!(error, 0, "SBI TIME unavailable");
}

pub(super) fn restore_idle() -> ! {
    RESTORES.fetch_add(1, Ordering::Relaxed);
    assert_eq!(IDLE.state.load(Ordering::Relaxed), TaskState::Running as u8);
    unsafe {
        restore_frame(FRAME.0.get().cast());
    }
}

pub(super) fn work() -> ! {
    Platform::disable();
    assert_awake("normal work selected before idle returns");
    assert_eq!(TICKS.load(Ordering::Relaxed), 2);
    assert!(RESTORES.load(Ordering::Relaxed) >= 1);
    assert!(!IN_FLIGHT.load(Ordering::Acquire));
    assert!(PRE_SLEEP_WORK.load(Ordering::Acquire));
    #[cfg(feature = "idle-coroutine")]
    assert_eq!(IDLE.phase.load(Ordering::Relaxed), 1, "idle was repolled");
    assert_eq!(IDLE.state.load(Ordering::Relaxed), TaskState::Ready as u8);
    assert_eq!(
        HANDLER.state.load(Ordering::Relaxed),
        TaskState::Blocked as u8
    );
    line("C9 idle restored, second timer published work, work selected");
    #[cfg(not(feature = "lifecycle"))]
    line("IDLE SMOKE PASS");
    #[cfg(feature = "lifecycle")]
    line("LIFECYCLE SMOKE PASS");
    shutdown(true)
}

pub(super) fn before_sleep_work() -> Poll<isize> {
    assert_awake("work found by final sleep recheck");
    assert!(!PRE_SLEEP_WORK.swap(true, Ordering::AcqRel));
    assert_eq!(IDLE.state.load(Ordering::Relaxed), TaskState::Ready as u8);
    assert_eq!(IDLE.kind.load(Ordering::Relaxed), ContextType::Thread as u8);
    line("C9 final recheck cancelled sleep; work selected; idle will resume Thread");
    // B 停车后只剩 idle；恢复其 Thread 回到 yield 包装，然后才执行真正 WFI。
    Poll::Pending
}

// C9-11：直接观察同一测试 VVAR，不添加用于测试的公开接口，也不替库修改睡眠标记。
fn assert_awake(position: &str) {
    let shared = unsafe { &*core::ptr::addr_of!(SHARED).cast::<VvarData>() };
    assert!(
        !shared.IS_SLEEPING[0].load(Ordering::Acquire),
        "sleeping at {position}"
    );
}

// 全整数现场先放入预保存栈；Rust 入口再复制到独立的 idle 现场。
#[unsafe(naked)]
#[unsafe(link_section = ".text.timer_vector")]
pub(super) unsafe extern "C" fn timer_vector() -> ! {
    core::arch::naked_asm!(
        ".balign 4",
        "csrrw sp, sscratch, sp", "addi sp, sp, -272",
        "sd zero, 0(sp)", // C9-07：复制整个整数现场时 x0 槽也须已初始化。
        "sd t0, 40(sp)", "csrr t0, sscratch", "sd t0, 16(sp)",
        "sd ra, 8(sp)", "sd gp, 24(sp)", "sd tp, 32(sp)",
        "sd t1, 48(sp)", "sd t2, 56(sp)", "sd s0, 64(sp)", "sd s1, 72(sp)",
        "sd a0, 80(sp)", "sd a1, 88(sp)", "sd a2, 96(sp)", "sd a3, 104(sp)",
        "sd a4, 112(sp)", "sd a5, 120(sp)", "sd a6, 128(sp)", "sd a7, 136(sp)",
        "sd s2, 144(sp)", "sd s3, 152(sp)", "sd s4, 160(sp)", "sd s5, 168(sp)",
        "sd s6, 176(sp)", "sd s7, 184(sp)", "sd s8, 192(sp)", "sd s9, 200(sp)",
        "sd s10, 208(sp)", "sd s11, 216(sp)",
        "sd t3, 224(sp)", "sd t4, 232(sp)", "sd t5, 240(sp)", "sd t6, 248(sp)",
        "csrr t0, sepc", "sd t0, 256(sp)", "csrr t0, sstatus", "sd t0, 264(sp)",
        "mv a0, sp", "tail {next}", next = sym timer_saved,
    );
}
extern "C" fn timer_saved(frame: *const [usize; 34]) -> ! {
    // C8-15：沿用同一整数现场汇编；回收专项使用独立现场/处理逻辑，不另抄一套向量。
    #[cfg(feature = "retired-stack")]
    super::retired_test::timer_saved(frame);
    #[cfg(not(feature = "retired-stack"))]
    timer_saved_idle(frame)
}
#[cfg(not(feature = "retired-stack"))]
fn timer_saved_idle(frame: *const [usize; 34]) -> ! {
    let cause: usize;
    unsafe {
        asm!("csrr {}, scause", out(reg) cause);
    }
    assert_eq!(cause, (1usize << 63) | 5, "unexpected test trap");
    assert_eq!(current_task_ptr(), IDLE.ptr());
    let shared = unsafe { &*core::ptr::addr_of!(SHARED).cast::<VvarData>() };
    assert!(
        shared.IS_SLEEPING[0].load(Ordering::Acquire),
        "idle did not register sleep"
    );
    set_timer(usize::MAX); // 确认 pending；下一次由 handler 重新编程。
    TICKS.fetch_add(1, Ordering::Relaxed);
    unsafe {
        FRAME.0.get().write(frame.read());
    }
    IDLE.stack
        .store(take_current_stack() as usize, Ordering::Relaxed);
    IDLE.kind.store(ContextType::Trap as u8, Ordering::Relaxed);
    unsafe {
        asm!("jr {entry}", entry = in(reg) raw_trap_entry as *const () as usize,
            in("a0") 1usize, in("a1") 0usize, options(noreturn));
    }
}

#[unsafe(naked)]
pub(super) unsafe extern "C" fn restore_frame(_frame: *const usize) -> ! {
    core::arch::naked_asm!(
        "mv t6, a0",
        "ld t0, 256(t6)",
        "csrw sepc, t0",
        "ld t0, 264(t6)",
        "csrw sstatus, t0",
        "ld ra, 8(t6)",
        "ld sp, 16(t6)",
        "ld gp, 24(t6)",
        "ld tp, 32(t6)",
        "ld t0, 40(t6)",
        "ld t1, 48(t6)",
        "ld t2, 56(t6)",
        "ld s0, 64(t6)",
        "ld s1, 72(t6)",
        "ld a0, 80(t6)",
        "ld a1, 88(t6)",
        "ld a2, 96(t6)",
        "ld a3, 104(t6)",
        "ld a4, 112(t6)",
        "ld a5, 120(t6)",
        "ld a6, 128(t6)",
        "ld a7, 136(t6)",
        "ld s2, 144(t6)",
        "ld s3, 152(t6)",
        "ld s4, 160(t6)",
        "ld s5, 168(t6)",
        "ld s6, 176(t6)",
        "ld s7, 184(t6)",
        "ld s8, 192(t6)",
        "ld s9, 200(t6)",
        "ld s10, 208(t6)",
        "ld s11, 216(t6)",
        "ld t3, 224(t6)",
        "ld t4, 232(t6)",
        "ld t5, 240(t6)",
        "ld t6, 248(t6)",
        "sret",
    );
}
