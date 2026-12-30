//! RF-10：最终 QEMU 测试共用最小内核，保留真实 S 态切栈/恢复，不模拟用户路径。
#![no_std]
#![no_main]
use core::{
    arch::{asm, global_asm},
    cell::UnsafeCell,
    fmt::{self, Write},
    mem::MaybeUninit,
    sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering},
    task::Poll,
};
use vsched2::*;
#[cfg(feature = "idle")]
mod idle_test;
#[cfg(feature = "lifecycle")]
mod lifecycle_test;
#[cfg(feature = "retired-stack")]
mod retired_test;

#[link_section = ".test_vvar"]
#[used] // 地址由库的 ELF/VVAR 定位协议访问，不能被优化器按“无普通读取”移除。
static mut SHARED: MaybeUninit<VvarData> = MaybeUninit::uninit();

global_asm!(
    r#"
    .section .text.boot
    .globl _start
    _start:
        bnez a0, 1f
        .option push
        .option norelax
        la gp, __global_pointer$
        .option pop
        la sp, BOOT_STACK
        li t0, 2097152
        add sp, sp, t0
        tail rust_start
    1:  wfi
        j 1b
"#
);

#[repr(align(16))]
struct Buffer<const N: usize>(UnsafeCell<[u8; N]>);
unsafe impl<const N: usize> Sync for Buffer<N> {}
#[no_mangle]
static BOOT_STACK: Buffer<2097152> = Buffer(UnsafeCell::new([0; 2097152]));
static STACKS: [Buffer<65536>; 8] = [const { Buffer(UnsafeCell::new([0; 65536])) }; 8];
static NEXT_STACK: AtomicUsize = AtomicUsize::new(0);

struct StackImpl {
    top: AtomicUsize,
    released: AtomicBool,
}
static DESCRIPTORS: [StackImpl; 8] = [const {
    StackImpl {
        top: AtomicUsize::new(0),
        released: AtomicBool::new(false),
    }
}; 8];
static ROOT_STACK: StackImpl = StackImpl {
    top: AtomicUsize::new(0),
    released: AtomicBool::new(false),
};
impl Stack for StackImpl {
    fn alloc() -> *mut () {
        let id = NEXT_STACK.fetch_add(1, Ordering::Relaxed);
        assert!(id < STACKS.len(), "test exhausted stack storage");
        DESCRIPTORS[id]
            .top
            .store(STACKS[id].0.get() as usize + 65536, Ordering::Relaxed);
        &DESCRIPTORS[id] as *const _ as *mut ()
    }
    fn dealloc(&mut self) {
        assert!(
            !self.released.swap(true, Ordering::Relaxed),
            "double stack free"
        );
    }
    fn base(&self) -> *mut () {
        self.top.load(Ordering::Relaxed) as *mut ()
    }
    fn alloc_user() -> UserStack {
        panic!("user allocation must not be reached");
    }
}

struct Platform;
impl SMP for Platform {
    fn cpu_id() -> usize {
        0
    }
    fn send_ipi(_: usize) {
        panic!("no IPI in this test");
    }
}
impl Irq for Platform {
    fn disable() -> usize {
        let old;
        unsafe {
            asm!("csrrc {}, sstatus, 2", out(reg) old);
        }
        old
    }
    fn restore(state: usize) {
        unsafe {
            if state & 2 != 0 {
                asm!("csrsi sstatus, 2");
            } else {
                asm!("csrci sstatus, 2");
            }
        }
    }
}
impl Context for Platform {
    fn into_kernel() -> ! {
        panic!("no user path");
    }
    fn into_user(_: usize) {
        panic!("no user path");
    }
}

struct KernelTask {
    id: usize,
    locked: AtomicBool,
    state: AtomicU8,
    action: AtomicU64,
    kind: AtomicU8,
    irq: AtomicUsize,
    phase: AtomicUsize,
    stack: AtomicUsize,
    context: UnsafeCell<[usize; 14]>,
}
unsafe impl Sync for KernelTask {}
impl KernelTask {
    const fn new(id: usize, state: TaskState) -> Self {
        Self {
            id,
            locked: AtomicBool::new(false),
            state: AtomicU8::new(state as u8),
            action: AtomicU64::new(0),
            kind: AtomicU8::new(ContextType::Coroutine as u8),
            irq: AtomicUsize::new(2),
            phase: AtomicUsize::new(0),
            stack: AtomicUsize::new(0),
            context: UnsafeCell::new([0; 14]),
        }
    }
    fn ptr(&self) -> *const () {
        self as *const _ as *const ()
    }
}
static ROOT: KernelTask = KernelTask::new(0, TaskState::Running);
static A: KernelTask = KernelTask::new(1, TaskState::Ready);
static B: KernelTask = KernelTask::new(2, TaskState::Ready);
static STEP: AtomicUsize = AtomicUsize::new(0);
static DROPS: AtomicUsize = AtomicUsize::new(0);

impl Task for KernelTask {
    fn state(&self) -> TaskState {
        assert!(self.locked.load(Ordering::Relaxed));
        match self.state.load(Ordering::Relaxed) {
            0 => TaskState::Ready,
            1 => TaskState::Running,
            2 => TaskState::Blocked,
            3 => TaskState::Exited,
            _ => unreachable!(),
        }
    }
    fn set_state(&self, state: TaskState) -> TaskState {
        let old = self.state();
        self.state.store(state as u8, Ordering::Relaxed);
        old
    }
    fn set_action(&self, action: SchedAction) -> SchedAction {
        assert!(self.locked.load(Ordering::Relaxed));
        SchedAction::try_from(self.action.swap(action.into(), Ordering::Relaxed)).unwrap()
    }
    fn state_lock_acquire(&self) -> *const () {
        assert!(
            !self.locked.swap(true, Ordering::Acquire),
            "nested test task lock"
        );
        self.ptr()
    }
    fn state_lock_release(&self, token: *const ()) {
        assert_eq!(token, self.ptr());
        assert!(self.locked.swap(false, Ordering::Release));
    }
    fn priority(&self) -> isize {
        // C8-15：先服务并确认 timer，再恢复被打断任务；业务任务不与 handler 同优先级。
        #[cfg(feature = "retired-stack")]
        if self.id != 4 {
            return HIGHEST_PRIORITY + 1;
        }
        HIGHEST_PRIORITY
    }
    fn context_type(&self) -> ContextType {
        match self.kind.load(Ordering::Relaxed) {
            0 => ContextType::Thread,
            1 => ContextType::Coroutine,
            _ => ContextType::Trap,
        }
    }
    fn is_kernel(&self) -> bool {
        true
    }
    fn pid(&self) -> usize {
        0
    }
    fn set_pid(&self, pid: usize) {
        assert_eq!(pid, 0);
    }
    fn resched(&self) {
        assert!(!self.locked.load(Ordering::Relaxed));
        self.stack
            .store(take_current_stack() as usize, Ordering::Relaxed);
        self.kind
            .store(ContextType::Thread as u8, Ordering::Relaxed);
        unsafe {
            save_and_jump(
                self.context.get().cast(),
                raw_thread_entry as *const () as usize,
            );
        }
    }
    fn restore_thread_context(&self) {
        assert!(!self.locked.load(Ordering::Relaxed));
        unsafe {
            restore(self.context.get().cast());
        }
    }
    fn restore_trap_context(&self) {
        #[cfg(feature = "retired-stack")]
        if core::ptr::eq(self, &A) {
            retired_test::restore_target();
        }
        #[cfg(feature = "idle")]
        if core::ptr::eq(self, &idle_test::IDLE) {
            idle_test::restore_idle();
        }
        panic!("no trap path in cooperative smoke");
    }
    fn poll(&self, _: &mut core::task::Context<'_>) -> Poll<isize> {
        assert!(!self.locked.load(Ordering::Relaxed));
        // C9-11：只允许 idle 首次 poll；之后让权/中断必须恢复原在途调用栈。
        #[cfg(feature = "idle-coroutine")]
        if core::ptr::eq(self, &idle_test::IDLE) {
            return idle_test::poll_idle();
        }
        #[cfg(feature = "retired-stack")]
        if self.id == 1 {
            return retired_test::poll();
        }
        #[cfg(feature = "idle")]
        if self.id == 1 {
            idle_test::work();
        }
        #[cfg(feature = "idle")]
        if self.id == 2 {
            return idle_test::before_sleep_work();
        }
        let phase = self.phase.fetch_add(1, Ordering::Relaxed);
        let result = match (self.id, phase) {
            (1, 0) => {
                step(0, "A: poll -> thread yield");
                let canary = [0x12345678_usize; 32];
                core::hint::black_box(&canary);
                yield_now(); // 实际保存为 Thread，切到 B，再恢复原栈和包装。
                assert_eq!(core::hint::black_box(canary[13]), 0x12345678);
                let flags: usize;
                unsafe {
                    asm!("csrr {}, sstatus", out(reg) flags);
                }
                assert_ne!(flags & 2, 0, "thread wrapper did not restore IRQ");
                step(2, "A: thread restored -> poll Pending");
                self.action
                    .store(SchedAction::Yield.into(), Ordering::Relaxed);
                Poll::Pending
            }
            (2, 0) => {
                step(1, "B: poll Pending");
                self.action
                    .store(SchedAction::Yield.into(), Ordering::Relaxed);
                Poll::Pending
            }
            (2, 1) => {
                step(3, "B: poll Ready -> exit");
                Poll::Ready(42)
            }
            (1, 1) => {
                step(4, "A: selected again");
                assert_eq!(DROPS.load(Ordering::Relaxed), 1);
                line("COOPERATIVE SMOKE PASS");
                shutdown(true)
            }
            _ => panic!("unexpected poll"),
        };
        // OS 适配责任：正常 poll 返回后，不再持有独立 Thread 栈现场。
        self.kind
            .store(ContextType::Coroutine as u8, Ordering::Relaxed);
        self.stack.store(0, Ordering::Relaxed);
        result
    }
    fn thread_stack(&self) -> *mut () {
        self.stack.load(Ordering::Relaxed) as *mut ()
    }
    fn set_return_value(&self, value: isize) {
        assert_eq!(value, 42);
    }
    fn set_wake_data(&self, _: u64) {}
    fn set_irq_state(&self, state: usize) {
        self.irq.store(state, Ordering::Relaxed);
    }
    fn get_irq_state(&self) -> usize {
        self.irq.load(Ordering::Relaxed)
    }
    fn dealloc(&self) {
        assert_eq!(self.state.load(Ordering::Relaxed), TaskState::Exited as u8);
        #[cfg(feature = "retired-stack")]
        if self.id == 1 {
            assert_eq!(self.stack.load(Ordering::Relaxed), 0);
            DROPS.fetch_add(1, Ordering::Relaxed);
            return;
        }
        assert_eq!(self.id, 2);
        DROPS.fetch_add(1, Ordering::Relaxed);
    }
    // RF-09：测试场景编号包含 ROOT=0，身份号整体加一，遵守非零 tid 约定。
    fn tid(&self) -> usize {
        self.id + 1
    }
}

// C8-12 审核：这只是测试 OS 的最小 RV64 线程上下文实现，不是 vsched2 的通用保存 ABI。
#[unsafe(naked)]
unsafe extern "C" fn save_and_jump(_ctx: *mut usize, _entry: usize) {
    core::arch::naked_asm!(
        "sd ra, 0(a0)",
        "sd sp, 8(a0)",
        "sd s0, 16(a0)",
        "sd s1, 24(a0)",
        "sd s2, 32(a0)",
        "sd s3, 40(a0)",
        "sd s4, 48(a0)",
        "sd s5, 56(a0)",
        "sd s6, 64(a0)",
        "sd s7, 72(a0)",
        "sd s8, 80(a0)",
        "sd s9, 88(a0)",
        "sd s10, 96(a0)",
        "sd s11, 104(a0)",
        "jr a1"
    );
}
#[unsafe(naked)]
unsafe extern "C" fn restore(_ctx: *const usize) -> ! {
    core::arch::naked_asm!(
        "ld ra, 0(a0)",
        "ld sp, 8(a0)",
        "ld s0, 16(a0)",
        "ld s1, 24(a0)",
        "ld s2, 32(a0)",
        "ld s3, 40(a0)",
        "ld s4, 48(a0)",
        "ld s5, 56(a0)",
        "ld s6, 64(a0)",
        "ld s7, 72(a0)",
        "ld s8, 80(a0)",
        "ld s9, 88(a0)",
        "ld s10, 96(a0)",
        "ld s11, 104(a0)",
        "ret"
    );
}

#[no_mangle]
extern "C" fn rust_start() -> ! {
    line("kernel smoke starting");
    let _ = writeln!(
        Uart,
        "test VVAR=0x{:x} size=0x{:x}",
        core::ptr::addr_of!(SHARED) as usize,
        core::mem::size_of::<VvarData>()
    );
    unsafe {
        core::ptr::addr_of_mut!(SHARED).write_volatile(MaybeUninit::new(VvarData::default()));
    }
    macro_rules! addr {
        ($f:path) => {
            $f as *const () as usize
        };
    }
    init_vtable_Irq(addr!(Platform::disable), addr!(Platform::restore));
    init_vtable_SMP(addr!(Platform::cpu_id), addr!(Platform::send_ipi));
    init_vtable_Stack(
        addr!(StackImpl::alloc),
        addr!(StackImpl::dealloc),
        addr!(StackImpl::base),
        addr!(StackImpl::alloc_user),
    );
    init_vtable_Context(addr!(Platform::into_kernel), addr!(Platform::into_user));
    init_vtable_Task(
        addr!(KernelTask::state),
        addr!(KernelTask::set_state),
        addr!(KernelTask::set_action),
        addr!(KernelTask::state_lock_acquire),
        addr!(KernelTask::state_lock_release),
        addr!(KernelTask::priority),
        addr!(KernelTask::context_type),
        addr!(KernelTask::is_kernel),
        addr!(KernelTask::pid),
        addr!(KernelTask::set_pid),
        addr!(KernelTask::resched),
        addr!(KernelTask::restore_thread_context),
        addr!(KernelTask::restore_trap_context),
        addr!(KernelTask::poll),
        addr!(KernelTask::thread_stack),
        addr!(KernelTask::set_return_value),
        addr!(KernelTask::set_wake_data),
        addr!(KernelTask::set_irq_state),
        addr!(KernelTask::get_irq_state),
        addr!(KernelTask::dealloc),
        addr!(KernelTask::tid), // RF-09：与生产 Task 的第 21 槽一致。
    );
    ROOT_STACK
        .top
        .store(BOOT_STACK.0.get() as usize + 2097152, Ordering::Relaxed);
    Platform::disable();
    kernel_init_main(&ROOT_STACK as *const _ as *mut (), ROOT.ptr());
    #[cfg(feature = "lifecycle")]
    lifecycle_test::check();
    #[cfg(feature = "retired-stack")]
    retired_test::start();
    #[cfg(all(feature = "idle", not(feature = "retired-stack")))]
    idle_test::start();
    #[cfg(not(feature = "idle"))]
    {
        assert!(push_task(A.ptr()));
        assert!(push_task(B.ptr()));
        let _ = writeln!(Uart, "queued A/B; library base=0x{:x}", unsafe {
            helper_base(4096)
        });
        unsafe {
            raw_kschedule();
        }
    }
}

extern "Rust" {
    #[link_name = "get_code_base"]
    fn helper_base(page: usize) -> usize;
}

fn step(expected: usize, message: &str) {
    assert_eq!(STEP.fetch_add(1, Ordering::Relaxed), expected);
    line(message);
}
struct Uart;
impl Write for Uart {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for byte in text.bytes() {
            unsafe {
                while core::ptr::read_volatile(0x10000005 as *const u8) & 0x20 == 0 {}
                core::ptr::write_volatile(0x10000000 as *mut u8, byte);
            }
        }
        Ok(())
    }
}
fn line(text: &str) {
    let _ = writeln!(Uart, "{text}");
}
fn shutdown(success: bool) -> ! {
    unsafe {
        core::ptr::write_volatile(0x100000 as *mut u32, if success { 0x5555 } else { 0x3333 });
    }
    loop {
        core::hint::spin_loop();
    }
}
#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    let _ = writeln!(Uart, "KERNEL SMOKE FAIL: {info}");
    shutdown(false)
}
