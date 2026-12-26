#!/usr/bin/env python3
"""C2-11 审核：原始状态访问的回归检查，不代替动态测试或人工锁序审核。"""
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
errors = []
# C2-11 审核：允许命名 guard 和当行构造的短 guard；不把普通函数返回的 Task 当成锁。
# 这里只识别目前代码的单行写法，多行/复杂表达式仍需人工审核，不宣称是 Rust 解析器。
GUARDED_RECEIVER = re.compile(
    r"(?:(?<![\w.])(?:guard|state_guard)|\bTaskStateGuard::new\((?:[^()]|\([^()]*\))*\))\s*$"
)
for prefix in ["guard", "state_guard", "TaskStateGuard::new(current)",
               "TaskStateGuard::new(get_current_task())"]:
    assert GUARDED_RECEIVER.search(prefix), prefix
for prefix in ["current", "get_current_task()", "task", "task.guard", "not_guard"]:
    assert not GUARDED_RECEIVER.search(prefix), prefix
for path in sorted((ROOT / "src").rglob("*.rs")):
    # C8-12 审核：旧大段代码保留在非模块 legacy 中，不把未编译对照当成活代码。
    if "legacy" in path.parts:
        continue
    if path.name in {"interface.rs", "task_state.rs"}:
        continue
    for number, line in enumerate(path.read_text().splitlines(), 1):
        code = line.split("//", 1)[0]
        for match in re.finditer(r"\.(state|set_state|set_action)\s*\(", code):
            receiver = GUARDED_RECEIVER.search(code[:match.start()])
            if not receiver:
                errors.append(f"{path.relative_to(ROOT)}:{number}: bare access {match.group(0)}")
        if re.search(r"\bstate_lock_(acquire|release)\s*\(", code):
            errors.append(f"{path.relative_to(ROOT)}:{number}: lock token escaped guard")
        if re.search(r"\bis_coroutine\s*\(|\brestore_context\s*\(|TaskState::Blocking", code):
            errors.append(f"{path.relative_to(ROOT)}:{number}: obsolete C2 API")
interface = (ROOT / "src/interface.rs").read_text()
for signature in [
    "fn context_type(&self) -> ContextType;",
    "fn restore_thread_context(&self);",
    "fn restore_trap_context(&self);",
    "fn set_wake_data(&self, data: u64);",
    # C2-13 审核：签名审计跟随新增 is_shadow，仍复用原审计脚本。
    "fn handle(&self, task: Option<*const ()>, is_shadow: bool) -> isize;",
]:
    if signature not in interface:
        errors.append(f"missing C2 signature: {signature}")
# C7-08 审核：接口已删除动态工厂，不能再把旧签名存在当作通过条件。
if re.search(r"\bfn new_handler\s*\(", interface):
    errors.append("obsolete TrapInfo::new_handler remains")
for error in errors:
    print(error)
print(f"C2 static access audit: {len(errors)} problem(s)")
raise SystemExit(bool(errors))
