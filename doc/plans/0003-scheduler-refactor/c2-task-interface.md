---
status: active
applies_to:
  - src/interface.rs
  - src/task_state.rs
  - src/main_loop.rs
  - src/api.rs
  - src/block_and_wake
  - src/schedule/trap_wait_queue.rs
  - scripts/code-check
---

# C2：任务接口与状态锁实施记录

> 本文记录 C2 阶段的改动和验证。C3 已删除旧 sources 与旧 handler 处理逻辑，下面的“中间态”描述保留为 C2 时点记录；当前状态、复核结论和所有阶段的问题统一见 [实现过程问题记录](实现过程问题记录.md)。

## 范围与审核方式

首轮基线为 `4c17599` 加已审核的 C1 工作树；本次在 `f465ccd` 上补齐学长新增的 C2 要求（设计已同步至 `bd6acc9`）。依据 [C0·C2](c0-slices.md#c2tasktrapinfo-接口基线)、[OS 契约](../../analysis/scheduler-refactor/os-contract.md#状态action-同步约定) 和 [Q-064](../../analysis/scheduler-refactor/q-064-context-restore.md)。

只实施 C2，不启动 C3/C6/C7/C8，不改 OS 仓或既有设计/台账。实现问题统一记入 [实现过程问题记录](实现过程问题记录.md)。代码改动使用 `C2-xx 审核：` 编号，用户审核后再决定正式文档同步与提交。

## 接口变更

| 编号 | 原接口/模型 | C2 后 | 依据 |
|---|---|---|---|
| C2-01 | is_coroutine、restore_context、Blocking | ContextType 的 Thread/Coroutine/Trap、拆分 restore_thread_context/restore_trap_context；删除 Blocking | Q-064、C0 C2 |
| C2-02 | 无唤醒数据接口 | Task::set_wake_data(u64)；接收方写入 | B2 T-03 |
| C2-03 | state/action 调用方同步不统一 | 访问器不自行加锁；内部短 guard 包住完整状态交接 | Q-076、B2 T-09 |
| C2-04 | TrapInfo::handle 返回 () | 返回 isize；0/1/-1 契约；new_handler 暂保留 | Q-075、C0 C2/C7 |
| C2-12 | 线程无法取得 Waker，JustBlock 被视为错误 | 新增 current_task_waker() -> Waker、park_current()；线程/协程共用 JustBlock 状态交接 | [D-007](../../decisions/0007-thread-external-wake.md)、Q-077 |
| C2-13 | handle(task) -> isize | handle(task, is_shadow: bool) -> isize；旧 handler 传 false，K 路径在 C6/C7 接入 | OS 契约、Q-075/Q-078 |

from_task 的参数契约为“保存 trap 上下文的内核任务”，K 不增加特殊接口。实际 K 保存/入口由 C6 实施。Context::into_user_context 的删除和特权级路径整体重写仍在 C8。

## 修改分组与数据结构

| 编号 | 关注点 |
|---|---|
| C2-05 | 主动让权 API 在 IRQ 保护下短暂持有状态锁，resched/poll 前后不遗留锁 |
| C2-06 | 线程/协程交接在同一状态锁内读取并重置 action、确定状态、接入等待队列 |
| C2-07 | 阻塞队列与通知交接；删除当前任务的无锁特例；批量唤醒只消费当前快照 |
| C2-08 | Waker 在锁内处理提前/重复唤醒，不重复领取同一就绪任务 |
| C2-09 | 恢复入口先短锁领取执行权，解锁后按 ContextType 恢复；旧跨域路径留待 C8 |
| C2-10 | trap 旧路径补状态锁；handle 返回值适配仅限 C2 基线，不提前解决委派所有权 |
| C2-11 | scripts/code-check 统一验证入口、C1/C2 测试夹具与生成物检查 |
| C2-12 | 取得 Waker 时准备新的等待周期；停车不覆盖提前通知，线程 JustBlock 正常阻塞 |
| C2-13 | TrapInfo::handle 增加 is_shadow 参数并通过现有接口 mock 核对传递 |
| C2-14 | 复用原测试与编译检查，默认缩减为主机测试和一次 RISC-V 四核编译 |

| 结构 | 本次内容 | 位置与生命周期 |
|---|---|---|
| ContextType | repr(u8)，Thread=0、Coroutine=1、Trap=2 | OS/运行时在最近一次上下文保存完成后维护；本库只读取，不新增独立 TCB |
| TaskState | 保留原 Ready=0、Running=1、Blocked=2、Exited=3；删除 Blocking=4 | OS 的任务状态；库内访问均通过状态锁 |
| TaskStateGuard | 任务借用、OS 锁 token、零大小不可跨线程标记 | 短调用的局部栈上；Drop 交回同一任务释放锁，无堆分配 |
| Task_TABLE | trait_interface 生成的私有函数表，由 18 项增至 20 项 | 本域 vDSO 私有区，替换一项并新增两个净槽位；OS 必须重新生成 wrapper 并注册全部实现 |
| TrapInfo_TABLE | 仍为 4 项；handle 改为 (task, is_shadow) -> isize | new_handler 暂保留；旧 handle 实现不可继续混用 |

不修改队列、栈池或 VVAR 布局，也不提供 OS 的 TCB 实现。set_wake_data 的 u64 存储和 context_type 更新由 OS/runtime 提供；poll 返回后应呈现已保存的 Coroutine 上下文，resched/trap 保存后分别呈现 Thread/Trap。

## 学长调整的评审与本次增补

| 调整 | 结论与本次范围 |
|---|---|
| 线程采用 Waker + park_current | 合理，复用状态锁和既有唤醒路径，不要求 OS 更换全部等待队列；本次补齐 |
| 上下文类型表示最近一次保存方式，协程运行时可以保存为 Thread/Trap | 合理；不新增永久“任务类型”字段 |
| 协程栈经调度模块、当前任务、保存的上下文交接 | 合理；正在执行或被上下文引用的栈不能回收，栈池修改留给 C4 |
| thread_entry 单核复用保存的线程栈 | 目标合理，但须与栈回收和循环的栈状态位一起落地；本次保留旧换栈条件，C4/C8 配套修改 |
| complete_trap 区分 K 与普通内核任务 | 合理；本次只补 handle 参数，完成发布接口仍属 C7 |

Waker 等待须遵守同一周期的顺序：

1. 调用 `current_task_waker()`：在状态锁内把 action 准备为 JustBlock，再把 Waker 交给外部。
2. 外部等待机制同步完成“登记 Waker + 重查等待条件”；条件满足就注销，不必停车。登记后到停车前不能再重置 action。
3. 释放外部队列锁后调用 `park_current()`。它只保存 IRQ、调用 resched，不改 action；提前通知留下的 Yield 会使任务重新就绪，不会被覆盖。
4. 返回后重查条件；注销旧 Waker 后才准备下一等待周期。协程可以在第 2 步后返回 Pending，而非调用 park_current。

该接口不是计数信号量：一次通知不等于等待条件已经成立，连续通知可以合并。外部机制负责条件同步、取消和非拥有型 Waker 的注销；任务退出前还须保证没有在途唤醒。Waker 不能直接传到其它地址空间使用，跨域通知仍应使用通信接口。

## 状态锁与发布点

- 内核短 API：先 IrqGuard，再 TaskStateGuard；先释放任务锁，再恢复 IRQ。用户 IRQ 为 no-op，后续仍需 K 协议保护用户调度过程。
- 主动交接：上下文保存完毕 → 状态锁内消费并重置 action → 确定最终状态 → 需要时入队 → 释放状态锁。JustBlock 发布 Blocked 与提前 Waker 通知互斥；Block(id) 的任务锁覆盖通知检测、阻塞队列入队和最终状态。
- 锁序：任务状态锁 → 阻塞队列锁/就绪队列发布；唤醒方先在队列锁内出队，释放队列锁后才取得任务状态锁。不存在“持队列锁等待任务锁”的反向嵌套。
- 同步 trap 的旧适配路径在同一状态锁内发布 Blocked、构造请求快照并入 trap 队列，再解锁；处理方不在此锁内执行 handle。OS 的 from_task 不能在内部重复获取当前任务状态锁。
- 就绪发布期间可以已有另一核从队列领取任务；领取方在恢复/修改状态前等待状态锁。发布者解锁后不再读写该 TCB，以免任务已在另一核运行或退出。
- notify_all 在队列锁内截取任务快照并调整计数，锁外逐项唤醒；本次快照之后的新等待者不被误取。快照使用与队列容量相同的栈内 Deque，不引入堆分配。
- 不持任务锁跨 poll、resched、上下文恢复、地址空间切换或 dealloc；不能用“它是当前任务”绕开状态锁。Waker 对 Ready/Exited 的幂等处理只适用于仍有效的任务引用，不解决悬空指针。

## 中间态与 OS 交接

保留旧 sources、new_handler、Context::into_user_context 和进程选择逻辑，分别在后续切片替换。本片只是 C2 接口与状态锁基线，不是可重入/K/跨进程端到端版本。

- from_task 只允许保存了 Trap 上下文的内核任务；旧用户 trap 直访 TCB 的路径不能当作支持，C6 接入 K 前会明确报错。privilege=1 的用户态中断仍未支持，不能先改状态再报错。
- 旧 handler 暂只支持 handle=0；返回 1、-1 或非法值明确 panic。返回 1 后的请求所有权未定，不通过“忽略返回值”假装支持子服务任务；C7 再接入。
- OS 的 state/set_state/set_action 必须是不自行加锁的访问器；其自己访问状态/action 时也要遵守同一把锁。只替换库不改 OS 实现，不能运行新接口。
- OS 接入前重新生成 .so/wrapper，核对 ContextType 映射、20 项 Task 注册和 handle 的 is_shadow 参数/返回值；Task 恢复实现继续负责其寄存器/IRQ 恢复约定。IRQ 的最终恢复时刻须与线程返回 yield/block/park 的路径共同联调，不在 C2 提前开中断。

## 验证入口

```bash
python3 scripts/code-check/run-checks.py c2
```

默认只运行现有主机测试和一次 RISC-V 四核 vdso_only 编译，输出到 /tmp/vsched2-code-check，离线执行。需要时再加 --full（旧构建矩阵与静态审计）或 --vdso（生成验证）；不默认运行。C1 生成器与测试继续复用，不新增测试框架。

## 首轮验证（2026-12-12，增补前）

| 检查 | 实际结果与限制 |
|---|---|
| 主机 mock | 8 passed（C1 1 项、C2 7 项）；包括全量接口、action 交接、重复/提前唤醒、队列满/定向唤醒、批量快照；两组并发竞态各 128 次 |
| 状态锁断言 | mock 的每次 state/action 访问检查本线程确实持锁；可检测递归加锁和未配对释放；panic 提前退出也释放 guard |
| 构建矩阵 | RISC-V vdso_only 的 CPU_NUM=1、4 以及 x86_64 不启用 vdso_only 的接口编译通过 |
| vDSO 生成 | 四核 release 编译、链接和 wrapper 生成通过；Task 20 项顺序及 IRQ/Task/TrapInfo ELF 偏移核对通过 |
| 静态审计 | check-c2-state-access.py 0 问题；只是回归检查，不是完整 Rust 锁序证明 |
| 格式与链接 | 定点 rustfmt --check、git diff --check 通过；C1/C2/问题记录与脚本 README 共 9 个链接无错误；旧脚本转发可用 |

2026-12-12 最终运行 `run-checks.py c2 --vdso` 退出码 0。编译仍有旧实现的 unused/unreachable/FFI 等警告；全仓文档检查仍为原有 35 处断链，本次新增记录无断链，未为此修改其它文档。

## 本次验证与状态（2026-12-14）

| 检查 | 结果 |
|---|---|
| 复用主机测试 | 9 passed；C1 1 项、C2 8 项。新增一次外部等待测试覆盖线程/协程的提前通知、先阻塞后通知和新周期准备；原接口 mock 增加 is_shadow 的 true/false 传递检查 |
| RISC-V 四核编译 | CPU_NUM=4、vdso_only、离线编译通过；基本入口 run-checks.py c2 退出码 0 |
| 改动范围 | 未修改既有 design、正式计划/问题台账、OS 仓、TCB/共享区布局；代码保留 C2-xx 审核注释 |

新增 Waker 导出有 FFI 布局警告：Rust Waker 不是稳定 C ABI 类型，须使用同一工具链和配套生成的 wrapper；这是现有使用限制，不把稳定跨工具链 C ABI 列为本轮待实现功能。本次不重跑完整矩阵、vDSO 生成或文档全仓检查，不能沿用首轮生成验证来证明新增接口。

库侧 C2 接口补齐，待用户审核与 OS 适配验证；不更新正式计划/问题台账，不关闭 Q-076，不提交或打 tag。测试没有执行真实寄存器恢复、OS/QEMU、用户 trap 或跨进程通信，不宣称 S0 已通过。complete_trap、K、接收队列和单核栈复用仍按后续切片实施。
