---
status: active
---

# 跨仓协作协议（vsched2 侧）

> 本文件是 vsched2 与 async-os 两个仓、两个会话并行开发时的协作规则。目标是让“调度器接口变化”和“OS 适配”分开推进，但不靠记忆对齐。接口契约仍以 [OS 契约](../../analysis/scheduler-refactor/os-contract.md) 为唯一来源；async-os 侧有一份执行副本 [sync-protocol](../../../../async-os/docs/plans/0001-scheduler-adaptation/sync-protocol.md)。两份规则冲突时，以本文件为准，并在下一个同步点修正另一份。

## 1. 角色与所有权

| 角色 | 负责 | 不负责 |
|---|---|---|
| vsched2 会话 | `src/`、`design/`、B1–B4、C0/C1+ 切片、`os-contract.md`、vsched2 的 tag | async-os 的计划、A/B 设计、OS 代码 |
| async-os 会话 | `docs/plans/0001`、`docs/design/os-adaptation/`、`docs/analysis/os-adaptation/`、async-os 代码、async-os 的 tag | vsched2 的接口契约、C 切片、vsched2 代码 |
| 用户 | 两个会话之间转达变更、确认同步点、决定跨仓争议 | — |

两个会话不能直接互相发消息；**git commit/tag + 文档 + 用户转达**是唯一交接通道。

## 2. 文档边界

- `vsched2/doc/analysis/scheduler-refactor/os-contract.md`：唯一接口/ABI 契约。
- `vsched2/doc/analysis/scheduler-refactor/b1–b4`：调度器侧证据和验证设计。
- `vsched2/doc/plans/0003-scheduler-refactor/`：C0/C1+ 计划和切片。
- `async-os/docs/plans/0001-scheduler-adaptation/`：OS 适配计划、A/B 设计、同步记录。
- `async-os/docs/analysis/os-adaptation/`：OS 现状和初步分析，**不是**当前契约。

规则：

1. 不直接修改对方仓的文档；需要变更时在本文档或 OS 计划中记录提案，由对应 owner 决定。
2. OS 侧引用契约时必须给出 **tag 或 commit**，不能只写“最新版本”。
3. 旧分析文档与契约冲突时，以契约为准；旧分析只能作为历史证据。

## 3. 版本与 tag

| 仓 | tag 示例 | 含义 |
|---|---|---|
| vsched2 | `sched-api-v0`、`sched-api-v0.1` | 对外接口/ABI 快照；每个同步点或破坏性接口变化后打 |
| async-os | `os-adapt-v0`、`os-adapt-v0.1` | OS 侧适配快照；与 vsched2 tag 配对 |
| vsched2 | `stage-c0-complete` | 计划阶段标记，不是接口冻结（可选） |

规则：

- C0 只是计划入口，不等于接口冻结；`sched-api-v0` 应在 C1/C2 的接口代码合入后打。
- 接口变化必须 bump 版本；不允许在同一个 tag 上静默改签名。
- 每次 tag 必须记录：tag、commit、契约链接、对应 OS commit、验证结果。
- OS 只跟 tag/commit，不跟 `main` 浮动。

## 4. 同步点

同步点与 async-os 计划的 S0–S6 对齐；编号变化时必须同时更新两边。

| 同步点 | vsched2 侧 | async-os 侧 | 通过标准 |
|---|---|---|---|
| S0 契约/骨架 | C1 `Irq` + C2 `Task`/`TrapInfo` 基线；打 `sched-api-v0` | O0 重新生成 wrapper；O1 Task/状态/action 骨架 | OS 编译并启动到第一个任务；vtable 非空 |
| S1 内核任务路径 | C2/C3；打 `sched-api-v0.1` | O1 完成 | `coroutine_test`/`thread_test` 通过 |
| S2 trap 与 K | C6 K/trap 入口 + C7 handler；打 `sched-api-v0.2` | O2/O3 | 用户 trap、内核 trap、跨 vspace 通过 |
| S3 idle | C9；打 `sched-api-v0.3` | O4 | 无任务、时钟唤醒、K 优先通过 |
| S4 接收队列/IPC | C5 + C8 的 `uschedule` 搬运；打 `sched-api-v0.4` | O6 | 同进程回归、跨进程、满队列、无在线任务通过 |
| S5 用户调度器 | C8；打 `sched-api-v0.5` | O5 | 用户 spawn/yield/block/trap、SMP 通过 |
| S6 回归 | C10；打 `sched-api-v1` | O7 全量 OS 测试 | 两边全量通过，打适配版本 tag |

审核提示（基准 06242f3）：S2 的用户 trap/K 恢复端到端验收依赖 C8 的最终选择/恢复路径，不能仅由 C6/C7 的接口、入口和 handler 编译通过替代；S1 也受 C3 中间态普通 trap 禁用的限制。上表与切片依赖的具体对齐尚待双方审核，见 [问题记录](实现过程问题记录.md) R-019。S 编号/tag 约定暂不调整；建议区分库内必要依赖的继续实施与跨仓版本通过验收，避免以下“未通过不进入下一切片”造成依赖循环。具体同步时序待双方确认，未经验证的版本仍不能作为已通过同步点交付。

每个同步点至少要求：

1. vsched2 工作区干净，tag 指向明确 commit；
2. OS 固定到该 tag/commit，记录实际构建结果；
3. 至少一个垂直场景通过，不要求全量测例；
4. 未通过时不进入下一个切片；接口变化重新 bump 版本并重同步。

## 5. 接口变化流程

### vsched2 发起

1. 在 `os-contract.md` 记录旧 → 新 → 理由 → 影响 OS 的代码；
2. 更新设计与 B1–B4（如需要）；
3. 实现并验证（编译/场景走查）；
4. 提交 vsched2，打 `sched-api-vX.Y`；
5. 在本文件“同步记录”或对应计划中记录：
   - tag/commit；
   - 变更接口；
   - OS 需要修改的文件；
   - 期望 OS 执行的构建/测试；
6. 请用户转达 async-os 会话。

### async-os 发起

1. 不直接改 vsched2 契约；
2. 在 OS 计划/分析中记录“契约差异提案”：当前契约、期望、理由、影响；
3. 请用户转达 vsched2 会话；
4. vsched2 决定后更新契约并打新 tag；
5. async-os 重新 pin 新 tag 后再改实现。

### 破坏性变化

删除/重命名接口、改变 vtable 参数、改变 `TrapInfo`/`Task` 语义、改变 VVAR 布局、改变 `raw_*` 入口，都属于破坏性变化：

- 必须新 tag；
- 必须有一次 OS 侧编译或垂直场景验证；
- 不允许只改 vsched2 文档就宣称兼容。

## 6. 构建耦合

async-os 的 `vdso/build.rs` 直接读取 sibling 的 `../../vsched2`，因此：

- 构建前确认 vsched2 工作区干净，并记录 `git rev-parse HEAD`；
- vsched2 有未提交修改时，OS 构建结果不能归因到某个 commit；
- 长期联调建议使用独立 worktree 检出固定 tag，再让 OS 指向该 worktree；
- O0 不是一次性：C6–C9 改变 `Context`/`TrapInfo`/K/idle 入口时，OS 要重新生成并校验 wrapper。

固定命令：

```text
# vsched2 侧
cd ../vdso_builder && CPU_NUM=4 cargo run

# async-os 侧
SMP=4 CPU_NUM=4 make run
```

## 7. 提交与记录

- 两个仓分别提交、分别评审；不把 OS 代码混入 vsched2 的 C 切片。
- 同一逻辑变更尽量一个 commit；跨仓变更用配对 tag/记录关联，不做 cross-repo cherry-pick。
- 每次同步开始时先读：
  - 本文档；
  - `os-contract.md`；
  - 对方 plan 的“当前状态”和最新 tag；
  - `git log --oneline`/`git tag`。
- 工作区有未提交修改时，先提交或说明，不在脏工作区上继续跨仓对齐。

## 8. 同步记录模板

| 日期 | 同步点 | vsched2 tag/commit | async-os commit | 验证 | 已知差异 |
|---|---|---|---|---|---|
| 2026-12-11 | 建立协议 | `5e50625` | `3d432e9` | 文档检查 | 接口未冻结；C1+ 未开始 |

> 上表是模板和建立时快照；每次同步追加一行，不覆盖历史。

## 9. 当前快照（2026-12-11）

> 这是协议建立时的快照，不含本协议自身的提交；之后以实际 tag/commit 和同步记录为准。

- vsched2：`5e50625`，C0 已完成、计划 `active`，C1+ 未开始；`TrapWaitQueue` 已移出 `Scheduler`（Q-071）。
- async-os：`3d432e9`，计划阶段 A；A1–A4 设计初稿，A5–A7 未开始；代码基线 `40ba018`。
- 接口 tag：尚无；`sched-api-v0` 应在 C1/C2 合入后创建。
- 当前允许的工作：vsched2 做 C1；async-os 继续 A/B 设计，不凭未冻结接口做 O0–O7 实施。

## 10. 反模式

- 直接用 `main` 最新代码适配，却声称对齐某个 tag。
- 在 OS 文档里复制一份接口签名，之后只改其中一份。
- 调度器改了 ABI 但不 bump tag，OS 构建结果无法归因。
- 在脏的 vsched2 工作区上让 async-os 构建，然后把结果当成某个 commit 的结论。
- 把 OS 代码改动塞进 vsched2 的 C 切片，或把 C 切片实现塞进 OS 计划。
- 用旧分析文档（`required-changes`/`test-plan`/`b1`）替代契约。

## 相关文档

- [OS 契约](../../analysis/scheduler-refactor/os-contract.md)
- [0003 计划](README.md)
- [C0 切片清单](c0-slices.md)
- [async-os 适配计划](../../../../async-os/docs/plans/0001-scheduler-adaptation/README.md)
- [async-os 协作副本](../../../../async-os/docs/plans/0001-scheduler-adaptation/sync-protocol.md)
