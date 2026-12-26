#!/usr/bin/env python3
"""C2-11 审核：核对 wrapper 注册顺序和 ELF 导出，不加载或运行 vDSO。"""
from pathlib import Path
import re
import subprocess
import sys

output = Path(sys.argv[1]).resolve()
source = (output / "libvsched2/src/api.rs").read_text()
expected = [
    "state", "set_state", "set_action", "state_lock_acquire", "state_lock_release",
    "priority", "context_type", "is_kernel", "pid", "set_pid", "resched",
    "restore_thread_context", "restore_trap_context", "poll", "thread_stack",
    "set_return_value", "set_wake_data", "set_irq_state", "get_irq_state", "dealloc",
]
block = source.split("pub fn init_vtable_Task<T:Task>()", 1)[1].split("pub fn ", 1)[0]
actual = re.findall(r"T::(\w+) as usize", block)
assert actual == expected, (actual, expected)
# VD-03 审核：只检查动态符号表，避免普通符号存在却实际未对外导出时误通过。
symbols = subprocess.check_output(["readelf", "--dyn-syms", "--wide", str(output / "libvsched2.so")], text=True)
exports = ["init_vtable_Irq", "init_vtable_Task", "init_vtable_TrapInfo"]
check_c5 = "--c5" in sys.argv[2:]
if check_c5:
    exports.extend(["shared_notify", "retry_shared_wake"])
# C6-09 审核：两条公开 K API 沿用动态符号/wrapper 偏移检查；内部循环入口不扩为公共 API。
check_c6 = "--c6" in sys.argv[2:]
if check_c6:
    exports.extend(["register_shadow_task", "current_shadow_task"])
# C7-08 审核：校验两个新 API、handler 的导出/偏移及删除工厂后的三槽 TrapInfo ABI。
check_c7 = "--c7" in sys.argv[2:]
if check_c7:
    exports.extend(["register_trap_handler", "complete_trap", "trap_handler"])
# C8-12 审核：核对新出口和最小 OS 供应回调，不能只确认源码编译。
if "--c8" in sys.argv[2:]:
    exports.extend(["resume_current_thread", "raw_uschedule"])
if "--c9" in sys.argv[2:]:
    # C9-07 审核：两个公开 API 的动态符号/生成 wrapper 偏移同样需要核对。
    exports.extend(["register_idle_task", "idle_entry"])
if "--c10" in sys.argv[2:]:
    exports.extend(["kernel_init_main", "kernel_init_secondary", "process_init", "user_init", "process_drop"])
for symbol in exports:
    match = re.search(r"\s([0-9a-f]+)\s+\d+\s+FUNC\s+GLOBAL[^\n]*\b" + symbol + r"(?:@@vdso)?\s*$", symbols, re.M)
    assert match, f"missing export: {symbol}"
    address = int(match.group(1), 16)
    section = source.split("// " + symbol + ":", 1)[1]
    offset = int(re.search(r"base \+ 0x([0-9a-f]+)", section).group(1), 16)
    assert address == offset, (symbol, address, offset)
print("C2 vDSO: Task 20 entries and IRQ/Task/TrapInfo offsets verified")
if check_c5:
    # VD-02/03 审核：不能只确认 ELF；调用表和 wrapper 也必须保留 unsafe/C ABI。
    for name in ["shared_notify", "retry_shared_wake"]:
        assert re.search(r"pub " + name + r': Option<unsafe extern "C" fn\(', source), name
        assert re.search(r"pub unsafe fn " + name + r"\(", source), name
        assert not re.search(r"pub fn " + name + r"\(", source), name
    print("C5 vDSO: two unsafe C exports, wrapper signatures and offsets verified")
if check_c6:
    # 内部 C/汇编入口只要求已定义且参与链接，不要求动态导出，也不生成供用户调用的 wrapper。
    internal_symbols = subprocess.check_output(["readelf", "--syms", "--wide", str(output / "libvsched2.so")], text=True)
    for symbol in ["run_shadow_task", "raw_run_shadow_task"]:
        assert re.search(r"\s(?!UND\b)\S+\s+" + symbol + r"\s*$", internal_symbols, re.M), symbol
    for signature in [r"pub fn register_shadow_task\(cpu_id: usize, task: \*mut \(\)\) -> bool",
                      r"pub fn current_shadow_task\(\) -> \*mut \(\)"]:
        assert re.search(signature, source), signature
    print("C6 vDSO: two K API exports/wrappers and internal shadow restore symbols verified")
if check_c7:
    trap = source.split("pub fn init_vtable_TrapInfo<T:TrapInfo>()", 1)[1].split("pub fn ", 1)[0]
    assert re.findall(r"T::(\w+) as usize", trap) == ["from_task", "handle", "dealloc"]
    for signature in [r"pub fn register_trap_handler\(cpu_id: usize, task: \*mut \(\)\) -> bool",
                      r"pub fn complete_trap\(task: \*const \(\), is_shadow: bool\) -> bool",
                      r"pub fn trap_handler\(_reserved: \*const \(\)\)"]:
        assert re.search(signature, source), signature
    assert "new_handler" not in source
    print("C7 vDSO: fixed handler/completion exports and TrapInfo 3-entry ABI verified")
if "--c8" in sys.argv[2:]:
    for trait, names in [("Context", ["into_kernel", "into_user"]),
                         ("Stack", ["alloc", "dealloc", "base", "alloc_user"])]:
        block = source.split(f"pub fn init_vtable_{trait}<T:{trait}>()", 1)[1].split("pub fn ", 1)[0]
        assert re.findall(r"T::(\w+) as usize", block) == names, trait
    assert not re.search(r"fn into_user_context\s*\(", source)
    # UserStack 由生成 API 对 vsched2 的正常接口依赖提供，不在 api.rs 复制类型定义。
    assert "T::alloc_user as usize" in source
    print("C8 vDSO: user entry/thread resume exports, Context 2 / Stack 4 entries verified")
if "--c9" in sys.argv[2:]:
    assert re.search(r"pub fn register_idle_task\(cpu_id: usize, task: \*mut \(\)\) -> bool", source)
    assert re.search(r"pub fn idle_entry\(\) -> !", source)
    assert "SCHEDULER_WAIT_CONTEXT" not in (Path(__file__).resolve().parents[2] / "src/current.rs").read_text()
    print("C9 vDSO: idle registration/entry exports and removal of the old wait slot verified")
if "--c10" in sys.argv[2:]:
    # C10-07 审核：本次不改变公开生命周期签名，检查生成物确实仍能按原签名调用。
    for signature in [r"pub fn kernel_init_main\(init_stack: \*mut \(\), init_task_ptr: \*const \(\)\)",
                      r"pub fn kernel_init_secondary\(init_stack: \*mut \(\), init_task_ptr: \*const \(\)\)",
                      r"pub fn process_init\(vspace: \*mut \(\)\) -> usize",
                      r"pub fn user_init\(vspace: \*mut \(\)\)",
                      r"pub fn process_drop\(pid: usize\)"]:
        assert re.search(signature, source), signature
    print("C10 vDSO: five lifecycle API exports, unchanged signatures and offsets verified")
