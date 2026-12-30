---
status: active
applies_to:
  - src/main_loop.rs
  - src/arch/riscv.rs
  - src/arch/x86.rs
  - src/interface.rs
  - src/current.rs
  - src/schedule
  - src/stack
---

# 调度模块重构计划

> 当前处于阶段 C：A/B 和 C0 评审已完成；C1～C10 已提供库内代码供审核，初始化/正常注销也已接入最小内核测试。正式设计/契约同步及 OS 端到端验收仍未完成，计划保持 active。各切片的验证范围见实施记录，历史阶段描述不能代替当前问题记录。

## 背景与目标

- A 阶段已把 `design/scheduling-loop/design.md` 从旧 D-001 重写为影子任务路径，并与其他设计一起标为 `decided`；B 阶段已完成新设计与现行代码的差异分析。
- A1 已设计 `Irq` 接口替代共享代码中的编译时 `kernel_guard`，库侧已在 C1 实施；OS 注册及硬件联调见 C1 实施记录。
- trap/通信、可重入和栈的 A/B 设计已收束；idle/时钟中断唤醒由 Q-017 覆盖；Q-019 已在本次范围关闭（删除 VVAR 中的 `KERNEL_SCHEDULER`/`KERNEL_STACKS`，改为内核私有数据）；Q-028/Q-047 延期。
- 非目标：本文档不在计划阶段改代码；不重复 design/reference 的完整论证；不把未定设计写成可执行步骤。

## 计划制定方式

```text
阶段 A：设计收束
  → 阶段 B：新设计 vs 旧实现的差异分析
  → 阶段 C：按差异生成实施切片
```

- **A** 只做设计和决定，不写实施步骤。
- **B** 把新设计映射到当前代码，产出接口变更表和改动清单。
- **C** 根据 B 的依赖和可验证边界切片，不预先规定“先改调度循环、再 trap、再可重入”。
- 在 A/B 完成前，本计划保持 `draft`，不写占位步骤。

## 阶段 A：设计收束

### A1：IRQ 接口

- 决策：Q-055（新增 `Irq` interface，中断状态直接用 `usize`；用户态 no-op，内核态架构实现；vtable 沿用特权级 + 地址空间机制）。
- 设计：[irq-interface.md](../../design/irq-interface.md)。
- 需要产出：
  - `Irq` 的精确接口（`disable() -> usize` / `restore(usize)`）；
  - `Task::set_irq_state/get_irq_state` 改用 `usize` 的签名；
  - 用户态/内核态 vtable 的初始化时机和初始化者；
  - 共享代码中 `kernel_guard::IrqSave` 的替换范围。
- 不做：改代码；接口细节未定时不写实施切片。

### A2：调度循环设计重写

- 把 `design/scheduling-loop/design.md` 从 D-001 的文字路径改为 D-004/Q-049 的影子任务路径。
- 对齐最新图：全局简化图、trap 入口、`trap_entry`、`trap_handler`、`kschedule`、`uschedule`、`run_shadow_task`、`run_task`。
- 重写路径表，标记“目标设计/待修改”，不再保留“用户任务 TCB 保存中断上下文”的旧结论。
- 更新 `design/README.md` 和图片索引中的状态。

### A3：任务接口与优先级

- Q-003 已关闭（dropped）：不需要收窄/改名 `Task` 接口。
- Q-038 已关闭（decided）：优先级更新时机和进程选择细节已在新版调度循环中考虑。
- 本阶段不产生额外接口变更；后续由 B 的差异分析确认。

### A4：trap 与通信

- 设计：[trap.md](../../design/trap.md)。
- Q-024 已关闭：handler 不内部切换 vspace；唤醒前设置未运行 handler 的 vspace，运行中不改；TrapItem 携带 `is_shadow` 标志，影子任务按 pid 判断，跨 vspace 时创建属于目标 vspace 的子服务任务。
- Q-056 已关闭：TrapInfo 中的任务和所属进程表项在 trap 完成前保持有效。
- Q-017 已关闭：不主动 IPI；休眠核心由时钟中断唤醒。
- Q-022 已关闭：当前不实现异步系统调用模块。
- Q-035 已关闭：接口不变；用户态栈池由调度模块管理，按 per-CPU 获取栈后传给 `Context::into_user`。
- Q-057 已关闭：`TrapWaitQueue` 满时 panic。
- Q-032 已关闭：`Task::dealloc` 只在任务到达 `Exited` 后调用；OS 按状态机维护时任务不在队列/不持锁。
- 通信设计剩余项：接收队列容量/生命周期/安全边界、TCB 数据接口与所有权、接收队列优先级更新协议、无在线任务搬运与抢占。
- trap handler 阻塞/返回路径；被 trap 任务在 handler 处理期间被唤醒后的处理。
- 产出 `design/trap`（待建）或等价设计章节，并更新 `design/communication.md`、`design/cross-process-wake.md`。

### A5：可重入与栈

- Q-016 已关闭：暂时沿用临时设计；多核情况下 `thread_entry` 进入调度器时切换到空栈。
- 把影子任务、无锁化、per-CPU 状态更新和栈方案放到同一组不变量下检查。
- 更新 `design/reentrancy.md`、`design/kernel-shadow-task.md`；需要时补 `analysis/reentrancy/`。

### A 的完成门槛

- A1–A5 的 design 达到 `decided`，或明确标为不在本次范围；
- 没有 P0/P1 Q 阻塞当前设计；
- 每个需要改接口的设计项有明确的旧→新→理由；
- `design/scheduling-loop/design.md` 不再包含 D-001 的旧路径；
- 能从设计文档列出“目标 vs 现状”的待分析清单。

## 阶段 B：差异分析

### B1：路径映射

- 把新设计的每条路径映射到 `main_loop.rs`、`trap_entry`、`kschedule`、`uschedule`、`arch/*`、`schedule/*`、`stack/*`。
- 对每个入口/出口记录：当前实现、新设计、差异、受影响接口。

### B2：接口变更表

产出旧 → 新 → 理由 → 受影响 OS 代码的表，至少覆盖：

- `Task`/`Context`/`TrapInfo` 接口；
- IRQ 接口与 IRQ state；
- 就绪队列/阻塞队列/接收队列；
- 优先级与进程选择；
- 栈与 `take_current_stack`。

### B3：改动清单与依赖

- 缺失、多余、顺序不一致的代码点；
- 哪些改动必须先做，哪些可以并行；
- 哪些改动可以独立编译/验证；
- 哪些改动会改变外部接口，需要单独评审。

### B4：验证方案

- 每个差异对应的场景/测试；
- 不能自动测试的部分，写清场景走查；
- 编译目标、feature、`CPU_NUM` 和外部 OS 测例。

### B 的产出

- [B1：路径映射](../../analysis/scheduler-refactor/b1-path-mapping.md)：入口/出口的现行实现、目标设计、差异与代码锚点。
- [B2：接口变更表](../../analysis/scheduler-refactor/b2-interface-changes.md)：`Task`/`Context`/`TrapInfo`/`Irq`/队列/优先级/栈/初始化的旧→新→理由；附 Q-058–Q-067、Q-069–Q-075、Q-077 的关闭结论；Q-066/Q-067 只涉及时序/并发边界，不新增接口。
- [B3：改动清单与依赖](../../analysis/scheduler-refactor/b3-change-inventory.md)：G0–G10 分组、依赖图、并行批次、独立编译/验证边界、需单独评审的接口。
- [B4：验证方案](../../analysis/scheduler-refactor/b4-validation.md)：构建矩阵、分组场景、外部 OS 测例、不能自动验证的部分。

### B 的结论

- 主干路径中 `thread_entry` 和 `run_task` 的协程部分与目标最接近；`kschedule`/`uschedule`/`run_shadow_task`/用户 trap 入口/接收队列基本缺失。
- 两处冲突不能靠改名解决：内核替用户调度器选任务（B1/P-05）、事件源/trap 队列接入（B1/P-14）；同步 trap 的入队顺序已由 Q-059 解决。
- Q-058–Q-067、Q-069–Q-075、Q-077 已关闭：K 由 OS 创建并 `register_shadow_task` 登记，通过 `current_shadow_task()` 获取；`trap_entry` 不再调用 `push_prev_task`；`Task::set_wake_data(u64)`；handler 由 OS 每 CPU 创建并 `register_trap_handler` 登记，`TrapInfo::handle` 用 0/1/-1 表达唤醒责任；`restore_context` 拆为 `restore_thread_context`/`restore_trap_context`，`context_type` 取代 `is_coroutine`；idle 由 OS 使用 `api::idle_entry()` 创建并登记、调度器管理；接收队列按 pid 独立数组。
- `design/` 中 A 阶段设计已标 `decided`；合入的 `task-model/design.md` 是补充材料，不属于 C 前置。

### B 的完成门槛

- 每个设计差异有代码锚点：已完成（B1）。
- 接口变更表可评审：已完成（B2）；Q-019、Q-058–Q-067、Q-069–Q-075、Q-077–Q-078 已全部关闭；Q-076 open（状态/action 无锁访问收敛）。
- 能按依赖把改动分组，并说明每组如何验证：已完成（B3/B4）。
- B 阶段未留下阻塞实施的设计缺口；C0 已完成评审，当前实施进度见下文“当前状态”。

## 阶段 C：切片生成与实施

切片生成属于 C 阶段的入口工作（C0），与实施切片（C1+）分开；C0 不是独立阶段。

### C0：切片生成与评审（C 的入口）

- 从 B3 的改动清单和依赖生成 C1.. 实施切片；
- 每个切片写清目标、接口影响、前置依赖、文档更新、验证、完成标准和回滚方式；
- C0 已完成评审，计划已从 `draft` 改为 `active`；C1+ 按本文清单实施。
- C0 产出：[C0 实施切片清单](c0-slices.md)；当前状态：已完成评审。

### C1+：实施切片

每个切片至少包含：

- 目标与不涉及范围；
- 接口影响（旧→新→理由）；
- 前置依赖；
- 文档更新；
- 测试/验证；
- 完成标准；
- 回滚或降级方式。

候选切片只用于说明粒度，不是承诺顺序：

- IRQ interface / Task 接口基线；
- 调度循环与 trap 入口；
- 影子任务 K 与恢复路径；
- 优先级/进程选择；
- 接收队列/通信；
- 栈/可重入收尾。

## 当前状态

- C9 补修见 [C9 实施记录](c9-idle.md#本次补修验证)：支持初始 Coroutine、idle 等待循环迁入 idle.rs、trap 入口提前清 sleeping；两种入口和 retired-stack 回归均通过，StarryOS SA2 成套重建回归通过，仍不宣称用户/K 或真实 SMP 已验收。

- C8 延迟栈回收补修见 [C8 补修记录](c8-stack-followups.md)：针对 trap 恢复后 poll 返回遗漏回收，补齐确定安全点，保留单槽断言；新增 timer/sret 四分支回归，不等待 StarryOS 用户路径完成，也不改变 ABI 或 K 绑定策略。

- C10 已提供代码供审核，见 [C10 实施记录](c10-lifecycle.md)：主次核一次性启动、构造后发布进程、只读 user_init、正常 process_drop 的可见残留检查及单次 VSpace 登记引用释放。66 项累计主机测试、RV64 单核/四核配置、x86_64 接口、完整 vDSO/生成 API 和最小内核生命周期通过；CPU_NUM=1/4 的 QEMU 各仅一个 hart。新增 occupied 改变 VVAR 布局，需成套重建；未实现强制退出/外部取消，也未替代 OS 验收。

- C9 已提供代码供审核，见 [C9 实施记录](c9-idle.md)：OS 创建并登记 per-CPU idle，模块选择/等待/恢复，idle 与 K 不入普通队列；旧等待槽已删除，VVAR 需重建。60 项累计主机测试、vDSO/生成接口通过；同一最小内核 CPU_NUM=1/4 均验证最终复查撤销睡眠、idle Thread 恢复、两轮定时 trap/handler/sret 和工作重新被选择，各只运行一个 hart。正式设计和 OS 契约待审核后统一同步，不提前宣告完整 OS 或多核验收通过。

- C8 已提供代码供审核，详见 [C8 实施记录](c8-scheduling-loop.md)：内核/用户选择边界、接收搬运、单一就绪摘要、真实离栈后发布/回收、独立 K 现场及线程返回 IRQ 包装已接线。Stack/Context 注册表和 VVAR 布局变化须成套重建；旧大段代码停用保留在 src/legacy。真实 RISC-V 最小内核在 CPU_NUM=1/4 两种配置均执行通过协程→Thread 让权→另一任务→Thread 恢复→协程返回/退出闭环，两次都只启动一个 hart。不是完整用户、多核、动态 .so 或既有 OS 适配通过；下列旧阶段描述仅表示当时的阶段验证，当前未解决项以问题记录为准。

- 当前所在：阶段 C；C1～C4 已提供库内修改与验证，C5 的接收队列/发送入口、共享等待、批处理计数及失败重投基础代码已实施，协议一致性和适用范围仍待审核。补修 UserData 参数、本地队列复用并固定 template fork 后，34 项主机测试、四核 RISC-V 编译、vDSO 导出及生成 API 编译通过；接收搬运与进程选择仍属 C8。当前未解决项统一见 [问题记录](实现过程问题记录.md)，沿用 R-001～R-020 编号，解决项移除。B 产出见 [B1](../../analysis/scheduler-refactor/b1-path-mapping.md)–[B4](../../analysis/scheduler-refactor/b4-validation.md)。
- C6 已实现并供审核：K 只在内核私有 per-CPU 槽登记，用户 trap 不访问 U 的 TCB，TrapItem 携带 is_shadow；提供独立恢复与离栈后回收交接。39 项主机测试、四核 RISC-V 编译、vDSO 链接/新增导出检查、生成 API 编译通过。普通 trap 的 C7 门禁保留；未改 OS，未通过端到端 S2。详见 [C6 记录](c6-shadow-task.md)。
- C6 逐图复核：核心归属/身份交接符合设计，K 保存栈与调度栈的对应关系尚不能验收；现有测试未执行 main_loop 的真实栈路径。C7 handler 之外还需 C8 选择规则才可开放完整用户 trap，见 [复核](c6-shadow-task.md#代码与流程图复核)。template 已切回合并 PR #16 的原上游固定提交 dca791d，最小验证通过；本轮未改调度代码。
- C7 已提供库内代码供审核：固定 handler 登记、固定队列绑定、空队列等待和提前唤醒、handle 0/1/-1 消费、complete_trap 完成发布；删除 new_handler。47 项主机测试、四核 RISC-V 编译、vDSO 导出/生成 API 及状态访问检查通过。普通 trap 仍未开放；子服务任务和实际恢复待 OS/C8 验证，详见 [C7 记录](c7-trap-handler.md)。
- Q-019、Q-058–Q-067、Q-069–Q-075、Q-077–Q-078 已全部关闭；Q-076 open；A 阶段 design 已标 `decided`，合入的 `task-model/design.md` 是补充材料，不属于 C 前置。
- [C0 清单](c0-slices.md) 本轮补充了已定设计的实施/验收点，保持 C1～C10 编号；不因原计划未逐项展开而重开已关闭 Q。
- 已关闭的相关 Q：Q-007、Q-018、Q-019、Q-048、Q-049、Q-050、Q-051、Q-052、Q-053、Q-054、Q-055、Q-058、Q-059、Q-060、Q-061、Q-062、Q-063、Q-064、Q-065、Q-066、Q-067、Q-069、Q-070、Q-071、Q-072、Q-073、Q-074、Q-075、Q-077、Q-078。
- 延期 Q：Q-028、Q-047；不阻塞 B 或 C，但 Q-047 会影响删除事件源后的初始化合并。
- 实施记录：[C1](c1-irq.md)、[C2](c2-task-interface.md)、[C3](c3-ready-queue.md)、[C4](c4-per-cpu-stacks.md)、[C5](c5-receive-queue.md)、[C1～C5 已定问题修正](c1-c5-followups.md)；跨阶段检查统一见 [实现过程问题记录](实现过程问题记录.md)。实际换栈/所有权时序仍在 C8，C4 只落实池/锁隔离及私有化；C5 队列尚未接入 C8 的搬运/进程选择。
- C6 的接口、数据结构、注释编号和验证边界见 [c6-shadow-task.md](c6-shadow-task.md)；其余调度入口的统一栈交接仍在 C8/R-002。

## OS 适配（独立工作流）

- OS 仓 `../async-os` 的现状和改动清单见 [async-os 适配分析](../../../../async-os/docs/analysis/os-adaptation/README.md)。
- vsched2 对 OS 的 vtable/ABI/接口契约见 [OS 契约](../../analysis/scheduler-refactor/os-contract.md)。
- OS 侧修改（Task/TrapInfo/Context 实现、K/idle、用户态 vtable、接收队列、测试入口）**不进入本计划的 C 切片**；C 切片只处理 vsched2 仓，OS 适配应另立计划并以明确的接口版本为前置。

## 相关文档

- [设计索引](../../design/README.md)
- [调度循环设计](../../design/scheduling-loop/design.md)
- [重入总览](../../design/reentrancy.md)
- [通信设计](../../design/communication.md)
- [问题台账](../../questions.md)
- [文档整理计划](../../文档整理计划.md)
- [C0 切片清单](c0-slices.md)
- [跨仓协作协议](sync-protocol.md)
- [async-os 适配分析](../../../../async-os/docs/analysis/os-adaptation/README.md)
- [OS 契约](../../analysis/scheduler-refactor/os-contract.md)
