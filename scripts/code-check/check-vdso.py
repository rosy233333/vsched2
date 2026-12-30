#!/usr/bin/env python3
"""RF-10：一次检查最终全部 vtable、wrapper 和 ELF，不保留逐阶段开关。"""
from pathlib import Path
import argparse
import re
import subprocess

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("output", type=Path, help="包含 so 和生成 API 的目录")
output = parser.parse_args().output.resolve()
source = (output / "libvsched2/src/api.rs").read_text()
expected = [
    "state", "set_state", "set_action", "state_lock_acquire", "state_lock_release",
    "priority", "context_type", "is_kernel", "pid", "set_pid", "resched",
    "restore_thread_context", "restore_trap_context", "poll", "thread_stack",
    "set_return_value", "set_wake_data", "set_irq_state", "get_irq_state", "dealloc",
    "tid",  # RF-09：追加为 Task 第 21 项，原 20 项顺序不变。
]
block = source.split("pub fn init_vtable_Task<T:Task>()", 1)[1].split("pub fn ", 1)[0]
actual = re.findall(r"T::(\w+) as usize", block)
assert actual == expected, (actual, expected)
# RF-09：身份已合入 Task，生成源码和真实动态符号都不能残留独立注册入口。
assert "init_vtable_TaskIdentity" not in source
# VD-03 审核：只检查动态符号表，避免普通符号存在却实际未对外导出时误通过。
symbols = subprocess.check_output(["readelf", "--dyn-syms", "--wide", str(output / "libvsched2.so")], text=True)
assert not re.search(r"\binit_vtable_TaskIdentity(?:@@vdso)?\b", symbols)
exports = ["init_vtable_Irq", "init_vtable_Task", "init_vtable_TrapInfo"]
exports.extend([
    "shared_notify", "retry_shared_wake", "register_shadow_task", "current_shadow_task",
    "register_trap_handler", "complete_trap", "trap_handler", "resume_current_thread",
    "raw_uschedule", "register_idle_task", "idle_entry", "kernel_init_main",
    "kernel_init_secondary", "process_init", "user_init", "process_drop",
])
# RF-05：新增接口与旧 ABI 同时核对，不把仅能编译当作已经正确导出。
assert "enable_managed_shadows" in source, "最终接口缺少池化 K，不能降级跳过检查"
exports.extend(["init_vtable_ShadowRuntime", "register_current_notification", "notification_epoch",
                "close_notification", "notify_registered", "enable_managed_shadows",
                "capture_user_continuation", "shadow_trap_id", "shadow_target_task",
                "finish_shadow_trap", "dispose_shadow_trap"])
# RF-06/07：保持旧导出兼容，同时检查新用户协议与一次性清理入口。
exports.extend(["configure_user_scheduler", "enter_user_scheduler",
                "leave_user_scheduler", "cleanup_user_task"])
for symbol in exports:
    match = re.search(r"\s([0-9a-f]+)\s+\d+\s+FUNC\s+GLOBAL[^\n]*\b" + symbol + r"(?:@@vdso)?\s*$", symbols, re.M)
    assert match, f"missing export: {symbol}"
    address = int(match.group(1), 16)
    section = source.split("// " + symbol + ":", 1)[1]
    offset = int(re.search(r"base \+ 0x([0-9a-f]+)", section).group(1), 16)
    assert address == offset, (symbol, address, offset)
print("vDSO: Task 21 entries (tid last), no standalone identity table, and IRQ/Task/TrapInfo offsets verified")
block = source.split("pub fn init_vtable_ShadowRuntime<T:ShadowRuntime>()", 1)[1].split("pub fn ", 1)[0]
assert re.findall(r"T::(\w+) as usize", block) == [
    "allocate", "release", "prepare_suspend", "prepare_restore", "discard"]
for name in ["finish_shadow_trap", "dispose_shadow_trap", "cleanup_user_task"]:
    assert re.search(r"pub " + name + r': Option<unsafe extern "C" fn\(', source), name
    assert re.search(r"pub unsafe fn " + name + r"\(", source), name
print("RF vDSO: stable notification / managed K exports, five-slot vtable and unsafe signatures verified")
# 入口范围取自最终链接符号，不硬编码 VA 或依赖源码行号。
final_symbols = subprocess.check_output(["readelf", "--syms", "--wide", str(output / "libvsched2.so")], text=True)
for begin, end in [("__vsched_region_begin", "__vsched_region_end"), ("__vsched_poll_return", "__vsched_poll_end")]:
    def address(name):
        match = re.search(r"\s([0-9a-f]+)\s+\d+\s+\S+\s+\S+\s+\S+\s+(?!UND)\S+\s+" + name + r"\s*$", final_symbols, re.M)
        assert match, name
        return int(match.group(1), 16)
    assert address(begin) < address(end), (begin, end)
print("RF user scheduler: Task tid slot, cleanup ABI and linked entry windows verified")
# VD-02/03 审核：不能只确认 ELF；调用表和 wrapper 也必须保留 unsafe/C ABI。
for name in ["shared_notify", "retry_shared_wake"]:
    assert re.search(r"pub " + name + r': Option<unsafe extern "C" fn\(', source), name
    assert re.search(r"pub unsafe fn " + name + r"\(", source), name
    assert not re.search(r"pub fn " + name + r"\(", source), name
print("vDSO: two unsafe C exports, wrapper signatures and offsets verified")
# 内部 C/汇编入口只要求已定义且参与链接，不要求动态导出，也不生成供用户调用的 wrapper。
internal_symbols = subprocess.check_output(["readelf", "--syms", "--wide", str(output / "libvsched2.so")], text=True)
for symbol in ["run_shadow_task", "raw_run_shadow_task"]:
    assert re.search(r"\s(?!UND\b)\S+\s+" + symbol + r"\s*$", internal_symbols, re.M), symbol
for signature in [r"pub fn register_shadow_task\(cpu_id: usize, task: \*mut \(\)\) -> bool",
                  r"pub fn current_shadow_task\(\) -> \*mut \(\)"]:
    assert re.search(signature, source), signature
print("vDSO: two K API exports/wrappers and internal shadow restore symbols verified")
trap = source.split("pub fn init_vtable_TrapInfo<T:TrapInfo>()", 1)[1].split("pub fn ", 1)[0]
assert re.findall(r"T::(\w+) as usize", trap) == ["from_task", "handle", "dealloc"]
for signature in [r"pub fn register_trap_handler\(cpu_id: usize, task: \*mut \(\)\) -> bool",
                  r"pub fn complete_trap\(task: \*const \(\), is_shadow: bool\) -> bool",
                  r"pub fn trap_handler\(_reserved: \*const \(\)\)"]:
    assert re.search(signature, source), signature
assert "new_handler" not in source
print("vDSO: fixed handler/completion exports and TrapInfo 3-entry ABI verified")
for trait, names in [("Context", ["into_kernel", "into_user"]),
                     ("Stack", ["alloc", "dealloc", "base", "alloc_user"])]:
    block = source.split(f"pub fn init_vtable_{trait}<T:{trait}>()", 1)[1].split("pub fn ", 1)[0]
    assert re.findall(r"T::(\w+) as usize", block) == names, trait
assert not re.search(r"fn into_user_context\s*\(", source)
# UserStack 由生成 API 对 vsched2 的正常接口依赖提供，不在 api.rs 复制类型定义。
assert "T::alloc_user as usize" in source
print("vDSO: user entry/thread resume exports, Context 2 / Stack 4 entries verified")
assert re.search(r"pub fn register_idle_task\(cpu_id: usize, task: \*mut \(\)\) -> bool", source)
assert re.search(r"pub fn idle_entry\(\) -> !", source)
assert "SCHEDULER_WAIT_CONTEXT" not in (Path(__file__).resolve().parents[2] / "src/current.rs").read_text()
print("vDSO: idle registration/entry exports and removal of the old wait slot verified")
# C10-07 审核：本次不改变公开生命周期签名，检查生成物确实仍能按原签名调用。
for signature in [r"pub fn kernel_init_main\(init_stack: \*mut \(\), init_task_ptr: \*const \(\)\)",
                  r"pub fn kernel_init_secondary\(init_stack: \*mut \(\), init_task_ptr: \*const \(\)\)",
                  r"pub fn process_init\(vspace: \*mut \(\)\) -> usize",
                  r"pub fn user_init\(vspace: \*mut \(\)\)",
                  r"pub fn process_drop\(pid: usize\)"]:
    assert re.search(signature, source), signature
print("vDSO: five lifecycle API exports, unchanged signatures and offsets verified")
