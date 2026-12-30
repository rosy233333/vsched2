//! RF-10：完整保留 timer→handler→sret→poll 返回四分支，不在测试侧代做 reap。
use super::*;
use core::task::Waker;

static HANDLER: KernelTask = KernelTask::new(4, TaskState::Ready);
static IDLE: KernelTask = KernelTask::new(3, TaskState::Ready);
static PHASE: AtomicUsize = AtomicUsize::new(0);
static CHECKED: AtomicUsize = AtomicUsize::new(0);
static TRAPS: AtomicUsize = AtomicUsize::new(0);
static RESTORES: AtomicUsize = AtomicUsize::new(0);
static IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static BLOCK_ID: AtomicUsize = AtomicUsize::new(0);
struct Saved<T>(UnsafeCell<T>);
unsafe impl<T> Sync for Saved<T> {}
static FRAME: Saved<[usize; 34]> = Saved(UnsafeCell::new([0; 34]));
static TARGET_WAKE: Saved<Option<Waker>> = Saved(UnsafeCell::new(None));
static CHECKER_WAKE: Saved<Option<Waker>> = Saved(UnsafeCell::new(None));
struct TestTrap;
static TRAP: TestTrap = TestTrap;

impl TrapInfo for TestTrap {
    fn from_task(task: *const ()) -> *const Self {
        assert_eq!(task, A.ptr());
        assert!(!IN_FLIGHT.swap(true, Ordering::AcqRel));
        &TRAP
    }
    fn handle(&self, task: Option<*const ()>, shadow: bool) -> isize {
        assert!(task.is_none() && !shadow);
        0
    }
    fn dealloc(&self) {
        assert!(IN_FLIGHT.swap(false, Ordering::AcqRel));
    }
}

extern "C" fn handler_boot() -> ! {
    resume_current_thread();
    trap_handler(core::ptr::null());
    panic!("handler returned")
}
extern "C" fn idle_boot() -> ! {
    resume_current_thread();
    panic!("retirement test lost runnable work")
}

pub(super) fn start() -> ! {
    line("C8 retired stack smoke starting");
    idle_test::init_thread(&HANDLER, handler_boot);
    idle_test::init_thread(&IDLE, idle_boot);
    idle_test::init_thread(&B, checker);
    init_vtable_TrapInfo(
        TestTrap::from_task as *const () as usize,
        TestTrap::handle as *const () as usize,
        TestTrap::dealloc as *const () as usize,
    );
    assert!(register_trap_handler(0, HANDLER.ptr().cast_mut()));
    assert!(register_idle_task(0, IDLE.ptr().cast_mut()));
    BLOCK_ID.store(alloc_block_queue() as usize, Ordering::Relaxed);
    unsafe {
        asm!("csrw stvec, {}", in(reg) idle_test::timer_vector as *const () as usize);
        asm!("csrs sie, {}", in(reg) 1usize << 5);
    }
    assert!(push_task(A.ptr()));
    unsafe { raw_kschedule() }
}

pub(super) fn poll() -> Poll<isize> {
    let phase = PHASE.fetch_add(1, Ordering::Relaxed);
    assert_eq!(CHECKED.load(Ordering::Relaxed), phase);
    assert!(phase < 4);
    Platform::disable();
    if phase == 1 {
        // 单核、关 IRQ 下交接非拥有型 Waker；B 在 A 返回 Pending 后消费并销毁。
        unsafe { *TARGET_WAKE.0.get() = Some(current_task_waker()) };
    }
    let canary = [0xface_cafe_1234_usize; 32];
    core::hint::black_box(&canary);
    idle_test::timer_after(10_000);
    unsafe { asm!("csrsi sstatus, 2") };
    while RESTORES.load(Ordering::Acquire) == phase {
        core::hint::spin_loop();
    }
    Platform::disable();
    assert_eq!(TRAPS.load(Ordering::Relaxed), phase + 1);
    assert_eq!(core::hint::black_box(canary[11]), 0xface_cafe_1234);
    assert!(!IN_FLIGHT.load(Ordering::Acquire));
    // 正常 poll 归还活动栈/类型；这里故意不调用 resume_current_thread 或任何 reap。
    A.stack.store(0, Ordering::Relaxed);
    A.kind
        .store(ContextType::Coroutine as u8, Ordering::Relaxed);
    let action = match phase {
        0 => SchedAction::Yield,
        1 => SchedAction::JustBlock,
        2 => SchedAction::Block(BLOCK_ID.load(Ordering::Relaxed) as u32),
        _ => SchedAction::JustBlock,
    };
    A.action.store(action.into(), Ordering::Relaxed);
    if phase == 0 {
        assert!(push_task(B.ptr()));
    } else {
        unsafe { (*CHECKER_WAKE.0.get()).take().unwrap() }.wake();
    }
    if phase == 3 {
        Poll::Ready(42)
    } else {
        Poll::Pending
    }
}

extern "C" fn checker() -> ! {
    resume_current_thread();
    for phase in 0..4 {
        assert_eq!(PHASE.load(Ordering::Relaxed), phase + 1);
        assert_eq!(RESTORES.load(Ordering::Relaxed), phase + 1);
        let expected = match phase {
            0 => TaskState::Ready,
            1 | 2 => TaskState::Blocked,
            _ => TaskState::Exited,
        };
        assert_eq!(A.state.load(Ordering::Relaxed), expected as u8);
        let _ = writeln!(Uart, "retired branch {phase} PASS");
        CHECKED.fetch_add(1, Ordering::Relaxed);
        if phase == 3 {
            assert_eq!(DROPS.load(Ordering::Relaxed), 1);
            assert!(free_block_queue(BLOCK_ID.load(Ordering::Relaxed) as u32));
            line("RETIRED STACK SMOKE PASS");
            shutdown(true)
        }
        unsafe { *CHECKER_WAKE.0.get() = Some(current_task_waker()) };
        match phase {
            1 => unsafe { (*TARGET_WAKE.0.get()).take().unwrap() }.wake(),
            2 => assert!(wake(BLOCK_ID.load(Ordering::Relaxed) as u32)),
            _ => {}
        }
        park_current();
    }
    unreachable!()
}

pub(super) extern "C" fn timer_saved(frame: *const [usize; 34]) -> ! {
    let cause: usize;
    unsafe { asm!("csrr {}, scause", out(reg) cause) };
    assert_eq!(cause, (1usize << 63) | 5);
    assert_eq!(current_task_ptr(), A.ptr());
    idle_test::set_timer(usize::MAX);
    unsafe { FRAME.0.get().write(frame.read()) };
    A.stack
        .store(take_current_stack() as usize, Ordering::Relaxed);
    A.kind.store(ContextType::Trap as u8, Ordering::Relaxed);
    TRAPS.fetch_add(1, Ordering::Relaxed);
    unsafe {
        asm!("jr {entry}", entry = in(reg) raw_trap_entry as *const () as usize,
            in("a0") 1usize, in("a1") 0usize, options(noreturn));
    }
}

pub(super) fn restore_target() -> ! {
    RESTORES.fetch_add(1, Ordering::Release);
    unsafe { idle_test::restore_frame(FRAME.0.get().cast()) }
}
