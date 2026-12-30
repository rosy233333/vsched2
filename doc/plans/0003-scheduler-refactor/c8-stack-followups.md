---
status: active
applies_to:
  - src/main_loop.rs
  - src/stack/handler.rs
  - scripts/code-check
---

# C8 补修：trap 恢复后的延迟栈回收

## 目标与范围

按用户确认的方向补齐确定的回收点：保留 per-CPU、本域私有的单槽 `retired_stack`，不扫描 CPU 或任务引用，不在槽非空时自动释放。继续遵守 [C8 栈交接约定](c8-scheduling-loop.md#关键约定)；不修改正式设计、公开接口、VVAR 布局或 K 的绑定规则。

## 修改表

| 编号 | 原行为 | 本次修改及理由 |
|---|---|---|
| C8-13 | `poll` 开始前回收，但在途 poll 经 trap 恢复后直接返回时没有回收 | 在 `poll` 返回且关 IRQ 后、状态发布/TCB 销毁前回收上一轮 retired；统一覆盖 Ready、Pending/Yield、Pending/JustBlock、Pending/Block |
| C8-14 | 无调用的旧 `get_thread_stack` 只改记录就立即归还旧栈 | 停用保留，避免后续误接回活动路径；实际恢复继续使用 `run_task` 的延迟交接 |
| C8-15 | 测试只覆盖普通线程包装和 idle trap | 复用最小内核的保存/恢复与定时向量，新增“协程中断→sret→poll 返回→恢复另一 Thread”的四分支回归；主机测试补单槽消费和池满实际释放 |

公开签名、StackHandler 字段和所有权不变。回收的是已经离开的旧调度栈，不是此次 poll 正在使用的栈；`retire_current` 的非空断言保留。

## 路径检查

| 路径 | 回收责任 |
|---|---|
| Thread 首次或 yield/block/park 返回 | 已恢复的任务栈上 `resume_current_thread` |
| handler 自定义 resched 返回 | handler 的显式回收，IRQ 保持关闭 |
| 普通 trap 恢复后 poll 返回 | 本次新增的公共出口；不依赖业务主动让权或再次 trap |
| Thread 再进入调度器 | `thread_entry_phase2`，多核配置先离开任务栈 |
| idle trap 返回 | idle 循环下一轮 |
| 新 Coroutine 或用户调度入口 | 切栈后的 `run_coroutine` / `uschedule` |
| K/into_user 后的内核载体 | 下一次用户 trap 已切入预保存栈后；不得从用户域回收内核池 |
| 正常退出/关闭 | 先离栈；用户空闲池和 entry_stack 仍由 OS 按 C10 清理，不当作自动析构 |

## 活动路径复核

本次按“产生 retired → 实际恢复 → 下一次可能产生 retired”检查当前编译的入口和所有分支；不把 `legacy`、`cfg(any())` 和只供历史测试使用的 `ShadowTasks::retire_stack` 当成活动路径。活动产生点只有 `run_task` 中 Thread/Trap 目标栈不同于当前栈时的 `retire_current`。当前栈为空或与目标相同时不产生新 retired；选 Coroutine 也不产生。

| 恢复后的下一步 | 下一次退役前的安全点 | 检查结论 |
|---|---|---|
| 首次 Thread、yield/block/park 返回 | 已换到任务栈上的 resume_current_thread | 已覆盖；OS 自定义首次入口/返回也须调用此包装 |
| handler 自定义 resched 返回 | trap_handler 的显式 reap | 已覆盖，保持 IRQ 关闭 |
| 普通 Trap 恢复到任意任务指令，继续计算 | 暂不回收；下一次 trap、主动进入或 poll 返回再消费 | 最多保留一条，不会在纯计算中再次退役；不承诺 sret 后立即释放 |
| Trap 恢复后在途 poll 返回 Ready 或任意 Pending action | run_coroutine 的 poll 公共出口 | 上次补修覆盖，分支处理/销毁前回收 |
| Trap 恢复后直接 yield/block/park/exit，未先结束 poll | thread_entry_phase2；多核配置或退出先切空栈 | 已覆盖，alloc_stack 不会从 retired 槽取栈，故先分配安全栈不复用 retired |
| Trap 恢复后再次被 trap，未先让权或结束 poll | 已切到预保存栈后的 prepare_trap_stack | 已覆盖，不依赖 Thread 返回包装 |
| idle 的 Thread/Trap 恢复 | Thread 包装或 idle 循环下一轮 | 已覆盖；首次 Coroutine 同样由 run_coroutine 入口接管 |
| 切入新 Coroutine 或再次进入用户调度器 | on_empty_stack 后 run_coroutine，或 uschedule | 已覆盖；uschedule 先回收，再可能进入内核 |
| 用户域中断发生在恢复/回收代码之间 | K 保存并恢复原续行，用户 retired 保持在原域/原 CPU | 静态路径成立，绑定 K 不绕过原续行；真实用户映射尚待 R-002 验证 |
| K 恢复或 into_user 离开内核 | 不新增 retired；下次用户 trap 在预保存栈上回收内核载体 | 不与普通内核 Trap 的原执行栈混为一谈，内核不访问用户栈对象 |
| Thread 迁移到另一 CPU 后恢复 | 当前 CPU 的返回包装/安全续行处理当前 CPU 的 retired | 不携带旧 CPU 的 retired；先离栈再发布是前提，真实多核仍待验证 |
| 正常退出/进程关闭 | thread 退出先离栈；Coroutine Ready 先经过 poll 出口；关闭检查活动槽 | 已覆盖库内可见槽，强制取消/局部 Drop 仍是 R-010，不以回收点代替取消协议 |

复核未发现另一处确定的漏回收分支，保留单槽非空断言，也不新增扫描回收。这个结论依赖 OS 保存/恢复、IRQ 和栈所有权契约，不能理解为全路径已经运行验证。直接绕过规定入口调用 raw 调度函数、恢复后仍沿用旧栈描述，或不履行自定义返回包装责任，仍可破坏上述条件；它们不是通过把 panic 改为释放就能安全兼容的路径。

## 验证与边界

先让新增真实 timer/sret 用例在旧代码上复现 `unreaped active stack`，再应用修复。沿用 `run-checks.py c8`，可选 `--stack-smoke` 运行 CPU_NUM=1/4 的相同测试；每次 QEMU 只启动一个 hart，不宣称多核并发或用户/K 已验收。

实际结果：未修复的 CPU_NUM=4 测试在首次“trap 恢复→poll Pending/Yield→Thread”触发 `handler.rs` 的 `unreaped active stack`；修复后四个分支全部完成。68 项主机测试、RV64 四核配置检查、专项 CPU_NUM=1/4 的 QEMU 均通过。另跑 C8 原协作式冒烟和 C10 生命周期/idle 冒烟，两种配置均通过。日志位于 `/tmp/vsched2-code-check/`，其中 `c8-retired-stack-kernel-smoke-cpu1.log`、`cpu4.log` 是专项结果；以上每次均只有一个活动 hart。

StarryOS 另行执行 `make verify-vsched2-sa2`，重建动态 so、wrapper 和内核，导出/镜像一致性、3 项 TaskRecord 测试及单核 SA2 固定用例均通过；它不替代专项的四核配置先离栈路径，也不代表用户/K 已完成。未改 StarryOS 执行代码、依赖来源或磁盘镜像。

其余核实：旧 `get_thread_stack` 的立即回收逻辑确有误用风险，但无活动调用者，本次只停用保留；用户空闲池/入口栈由 OS 清理是 C10 既有责任，不误报为新库缺陷；非局部 exit 不执行局部 Drop 的责任尚未完整定义，合并到 R-010/Q-079。idle 入口类型的放宽是另一个契约事项，本次不夹带修改。

上述结果是本次代码自查，不代表正式设计/跨仓验收全部同步。剩余问题只保留在[实现过程问题记录](实现过程问题记录.md)，不把已修复项逐过程追加。
