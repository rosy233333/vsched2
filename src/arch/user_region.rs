//! RF-06：建立用户区间的短入口与 poll 返回闸门；在取得 CPU 前不执行 Rust 回调。
//! getter 的独立叶函数范围由 OS 配置；入口自身范围由最终 ELF 标签给出。

unsafe extern "C" {
    static __vsched_region_begin: u8;
    static __vsched_region_end: u8;
    static __vsched_poll_return: u8;
    static __vsched_poll_end: u8;
}

pub(crate) fn entry_windows() -> [(usize, usize); 2] {
    // RF-06：即使只做入口检查，也必须让包含标签的函数体参与 codegen/链接。
    let _ = core::hint::black_box(poll_user_task as *const ());
    [
        (
            core::ptr::addr_of!(__vsched_region_begin) as usize,
            core::ptr::addr_of!(__vsched_region_end) as usize,
        ),
        (
            core::ptr::addr_of!(__vsched_poll_return) as usize,
            core::ptr::addr_of!(__vsched_poll_end) as usize,
        ),
    ]
}

#[cfg(target_arch = "riscv64")]
#[unsafe(naked)]
pub(crate) unsafe extern "C" fn enter_user_region(_getter: usize, _cpus: *const ()) -> usize {
    core::arch::naked_asm!(
        ".option push", ".option arch, +a",
        ".globl __vsched_region_begin, __vsched_region_end",
        ".hidden __vsched_region_begin, __vsched_region_end", "__vsched_region_begin:",
        "addi sp, sp, -32", "sd ra, 24(sp)", "sd s0, 16(sp)", "mv s0, a1",
        "jalr a0", "li t0, {count}", "bgeu a0, t0, 9f",
        "slli t0, a0, 5", "add t0, s0, t0", "li t1, 1",
        "amoadd.d.aqrl t1, t1, (t0)", "li t0, -1", "beq t0, t1, 9f",
        "ld s0, 16(sp)", "ld ra, 24(sp)", "addi sp, sp, 32", "ret",
        "9: unimp", "__vsched_region_end:", ".option pop", count = const crate::CPU_NUM,
    );
}

#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
pub(crate) unsafe extern "C" fn enter_user_region(_getter: usize, _cpus: *const ()) -> usize {
    core::arch::naked_asm!(
        ".globl __vsched_region_begin, __vsched_region_end",
        ".hidden __vsched_region_begin, __vsched_region_end", "__vsched_region_begin:",
        "push rbx", "mov rbx, rsi", "call rdi", "cmp rax, {count}", "jae 9f",
        "mov rcx, rax", "shl rcx, 5", "add rbx, rcx", "mov rdx, 1",
        "lock xadd qword ptr [rbx], rdx", "cmp rdx, -1", "je 9f", "pop rbx", "ret",
        "9: ud2", "__vsched_region_end:", count = const crate::CPU_NUM,
    );
}

#[cfg(target_arch = "riscv64")]
#[unsafe(naked)]
pub(crate) unsafe extern "C" fn poll_user_task(
    _task: *const (),
    _cx: *mut (),
    _result: *mut core::task::Poll<isize>,
    _getter: usize,
    _cpus: *const (),
) {
    core::arch::naked_asm!(
        "addi sp, sp, -32", "sd ra, 24(sp)", "sd s0, 16(sp)", "sd s1, 8(sp)",
        "mv s0, a3", "mv s1, a4", "call {poll}",
        ".globl __vsched_poll_return, __vsched_poll_end",
        ".hidden __vsched_poll_return, __vsched_poll_end",
        "__vsched_poll_return:", "mv a0, s0", "mv a1, s1", "call {enter}",
        "ld s1, 8(sp)", "ld s0, 16(sp)", "ld ra, 24(sp)", "addi sp, sp, 32", "ret",
        "__vsched_poll_end:",
        poll = sym crate::schedule::user::poll_body, enter = sym enter_user_region,
    );
}

#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
pub(crate) unsafe extern "C" fn poll_user_task(
    _task: *const (),
    _cx: *mut (),
    _result: *mut core::task::Poll<isize>,
    _getter: usize,
    _cpus: *const (),
) {
    core::arch::naked_asm!(
        "push rbx", "push r12", "sub rsp, 8", "mov rbx, rcx", "mov r12, r8", "call {poll}",
        ".globl __vsched_poll_return, __vsched_poll_end",
        ".hidden __vsched_poll_return, __vsched_poll_end",
        "__vsched_poll_return:", "mov rdi, rbx", "mov rsi, r12", "call {enter}",
        "add rsp, 8", "pop r12", "pop rbx", "ret", "__vsched_poll_end:",
        poll = sym crate::schedule::user::poll_body, enter = sym enter_user_region,
    );
}
