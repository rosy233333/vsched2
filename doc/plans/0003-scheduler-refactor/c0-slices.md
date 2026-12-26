---
status: active
applies_to:
  - src/interface.rs
  - src/api.rs
  - src/main_loop.rs
  - src/current.rs
  - src/arch
  - src/schedule
  - src/stack
  - src/block_and_wake
---

# C0：实施切片清单

> C0 是 C 阶段的入口工作：从 B3 的改动清单和依赖生成实施切片并评审。本文不是实施记录，本阶段不改代码；C1+ 才是实施切片。C0 已完成评审，[0003 计划](README.md) 已从 `draft` 改为 `active`。

## 切片总表

| 切片 | 覆盖 B3 | 目标 | 前置 | 可并行 | OS 同步 |
|---|---|---|---|---|---|
| C1 | G1 | `Irq` interface 与共享代码替换 | C0 | C4 | S0 |
| C2 | G2 | `Task`/`TrapInfo` 接口基线（`new_handler` 保留到 C7） | C1 | C3 | S0/S1 |
| C3 | G3 | 删除事件源，保留 `TrapWaitQueue` | C1 | C2、C4 | — |
| C4 | G4 | per-CPU 栈池（用户 + 内核），删除跨 CPU 检查 | C0 | C1、C2、C3 | — |
| C5 | G5 | 接收队列与跨进程唤醒 | C2、C3 | C6 | S4 |
| C6 | G6 | 影子任务 K 与 trap 入口 | C1、C2、C3 | C5 | S2 |
| C7 | G7 | handler 与子服务任务 | C3、C6 | C5 | S2 |
| C8 | G8 | `kschedule`/`uschedule`、优先级、`Context`/汇编 | C2–C7 | 无 | S5 |
| C9 | G9 | idle 登记与选择 | C8 | 无 | S3 |
| C10 | G10 | 初始化与进程生命周期收尾 | C1–C9 | 无 | S6 |

依赖只指向更小序号；C4 可以在 C1 前开始，C1 合入后重做 IRQ 替换。C8 不拆分，避免“`kschedule` 已进入 `into_user`、`into_user` 仍进入 `run_task`”的中间态。

> C3–C6 是中间态：不依赖 OS handler 测例，`new_handler` 允许空实现/占位，`trap_handler(scheduler)` 不是有效路径；这些切片只保证编译和指定走查，trap 端到端处理由 C7 恢复（Q-073）。

## C1：`Irq` interface 与共享代码替换

- **覆盖**：B3 G1；B2 I-01–I-04、T-01。
- **目标**：新增 `pub trait Irq { fn disable() -> usize; fn restore(state: usize); }`，共享代码不再直接使用 `kernel_guard::IrqSave`；内核态架构实现，用户态 no-op；用户/内核各自初始化 vtable。
- **不涉及**：调度循环重写、`Task` 其他接口、trap/K。
- **接口影响**：
  - 旧：`Task::set_irq_state(<IrqSave as BaseGuard>::State)` / `get_irq_state()`；
  - 新：`usize`；
  - 理由：共享代码不能按编译目标依赖 `kernel_guard`；用户态/内核态需要不同实现。
- **代码锚点**：`src/interface.rs`（`Irq`）、`src/api.rs`、`src/main_loop.rs`、`src/schedule/trap_wait_queue.rs`、`src/current.rs`。
- **文档更新**：`design/irq-interface.md`、B2 I-01–I-04、OS 契约的 Irq 节。
- **验证**：`cd ../vdso_builder && CPU_NUM=4 cargo run`；用户态 no-op；内核态嵌套 `disable/restore` 走查；vtable 初始化非空。
- **完成标准**：共享代码无 `IrqSave`；`Task` IRQ state 为 `usize`；用户/内核 vtable 各初始化一次。
- **回滚/降级**：回退本切片；不保留半套 `Irq`/`IrqSave` 混用。

## C2：`Task`/`TrapInfo` 接口基线

- **覆盖**：B3 G2；B2 T-02–T-10、R-01/R-04/R-05。
- **目标**：把 `Task`/`TrapInfo` 接口改成目标签名：新增 `current_task_waker`/`park_current`（Q-077）；删除 `TaskState::Blocking`；`context_type` 取代 `is_coroutine`；`restore_thread_context`/`restore_trap_context` 拆分；`set_wake_data(u64)`；`from_task(K)` 不特殊；`state`/`set_state`/`set_action` 统一状态锁契约（Q-076）。`new_handler` 暂时保留，保证 C2 到 C7 之间仍可运行；其删除与 `register_trap_handler` 在 C7 完成。
- **不涉及**：handler 队列重写、删除 `new_handler`（C7）；调度循环（C8）；K 的创建（C6）。
- **接口影响**：
  - `restore_context` → `restore_thread_context`/`restore_trap_context`；理由：避免 OS 按 TCB 类型猜语义；
  - `is_coroutine` → `context_type`（`Thread`/`Coroutine`/`Trap`）；理由：`bool` 无法表达 trap；
  - 增加 `set_wake_data`；理由：接收方搬运时写 TCB；
  - 删除 `Blocking`；理由：目标状态机不再需要过渡态；
  - `state`/`set_state`/`set_action` 统一持有 `state_lock`；理由：访问器不负责同步，避免跨核竞态（Q-076）。
- **代码锚点**：`src/interface.rs`、`src/block_and_wake/block_queue.rs`、`src/main_loop.rs`。
- **文档更新**：B2、`design/scheduling-loop`、`design/trap`、OS 契约的 Task/TrapInfo 节。
- **验证**：库可编译；OS 适配桩编译（S0）；接口签名对照 B2；旧 `new_handler` 仍可用，不能只靠本切片运行调度。
- **完成标准**：除 `new_handler` 外的 Task/TrapInfo 目标签名齐全；`new_handler` 仍可用；OS 侧接口变更表可对照。
- **回滚/降级**：回退接口；不与旧 `Blocking`/`is_coroutine` 混用。

## C3：删除事件源，保留 `TrapWaitQueue`

- **覆盖**：B3 G3；B2 E-01–E-05（`push_trap` 的 `is_shadow` 行为可随 C6/C7 落地）。
- **目标**：删除 `Scheduler.sources` 和 `schedule::event_source`；`ReadyQueue` 直接作为 `Scheduler` 字段/内部接口，去掉 vtable；`TrapWaitQueue` 从 `Scheduler` 移入内核私有 per-CPU 状态。
- **不涉及**：接收队列（C5）；K/trap 入口（C6）；handler 重写（C7）。
- **接口影响**：无 OS 签名变化；`user_init` 的事件源初始化受影响（后续 C10 收尾）。
- **代码锚点**：`src/schedule/scheduler.rs`、`src/schedule/event_source.rs`、`src/schedule/ready_queue.rs`。
- **文档更新**：B2 E-01–E-05、`design/scheduling-loop`、`design/communication`。
- **验证**：编译；基本就绪队列 push/pop/优先级；trap 队列仍可用。
- **完成标准**：`sources`/`event_source` 删除；`ReadyQueue` 无 vtable；`TrapWaitQueue` 未被误删。
- **回滚/降级**：回退事件源删除；不保留“半删除”的 vtable 分支。

## C4：per-CPU 栈池

- **覆盖**：B3 G4；B2 S-01–S-05；Q-019。
- **目标**：用户栈池和内核栈池都按 CPU 隔离；删除 `set_current_stack` 的跨 CPU 检查；`take_current_stack`/`into_user` 按当前 CPU 取栈；删除 VVAR 中的 `KERNEL_SCHEDULER`/`KERNEL_STACKS`，改为内核私有数据；保留调度模块对用户态 `StackHandler` 的访问。
- **不涉及**：`Context` 重写（C8）。
- **接口影响**：无 OS 签名；`Context::into_user(ustack)` 签名不变，但 ustack 来源按 per-CPU；`KERNEL_SCHEDULER`/`KERNEL_STACKS` 不再出现在 VVAR。
- **代码锚点**：`src/current.rs`、`src/stack/handler.rs`、`src/api.rs`、`src/main_loop.rs`。
- **文档更新**：B2 S-01–S-05、Q-019、OS 契约的栈约定。
- **验证**：编译；单核/多核线程/协程切换；`SMP=4` 用户/内核栈不跨核复用；VVAR 中无 `KERNEL_SCHEDULER`/`KERNEL_STACKS`。
- **完成标准**：每 CPU 独立锁/栈池（用户 + 内核）；跨 CPU 检查删除有说明；`into_user` 取栈来源正确；内核调度器/内核栈池为私有数据。
- **回滚/降级**：回退 per-CPU 化；保留全局锁作为临时降级。

实施检查补充（Q-015/Q-016/Q-019/Q-035、B2 S-01～S-05，非新增设计）：

- 一个 StackHandler 只保存一个 CPU 的空闲栈、current_stack、trap_stack；用户/内核两组均逐 CPU 独立锁，不在锁内查询或遍历其它 CPU。
- 主/次核只初始化自己的内核栈槽；process_init 初始化目标进程各 CPU 的用户栈槽。take_current_stack、trap/thread/run_task 及内核取用户入口栈的调用点成套迁移，保留公开签名。
- 移除 VVAR 中内核调度器/内核栈池字段，改用内核映射私有实例；必须在首次使用的本片提供初始化，不全部推迟到 C10。
- 池隔离不等于改变任务迁移规则；栈的实际交接仍受 task-model 的所有权约束。C8 一并处理单核复用、跨核离栈后发布、退出释放，不在本片单改换栈判断。
- 最小验证复用已有入口，增加两核独立锁/栈槽、预保存栈交接及池容量回收测试；不把 mock 当作真实 sp 切换验证。可能复用的旧实现先保留、标记或注释，不大段删去。

本轮实施及内部接口变更见 [C4 实施记录](c4-per-cpu-stacks.md)；公开 OS 签名不变，VVAR 布局变化仍需跨仓成套重建。

审核提示：当前只能确认池/锁组织和私有化已实施；上述完成标准中的“into_user 取栈来源正确”不能仅凭 per-CPU 化验收。双侧地址/分配契约和真实交接仍须在 C8/OS 验证，见 [问题记录](实现过程问题记录.md) R-001/R-002；不据此降低最终完成标准。

## C5：接收队列与跨进程唤醒

- **覆盖**：B3 G5；B2 E-06–E-08、T-03。
- **目标**：VVAR 中每进程 `ReceiveQueue`（容量默认 16，满时插入失败）；`Task::set_wake_data(u64)`；新的跨进程唤醒接口；`wake`/`wake_task` 限制为同进程/内核任务；`push_task_into_process` 删除或限制。
- **不涉及**：`uschedule` 搬运（C8）；K/handler（C6/C7）。
- **接口影响**：
  - 新增跨进程唤醒 API；理由：发送方不能直接推目标就绪队列；
  - `wake`/`wake_task` 签名不变、语义收窄；理由：兼容同进程/内核调用；
  - `VvarData` 增加接收队列；理由：跨进程数据/优先级传递。
- **代码锚点**：`src/block_and_wake/block_queue.rs`、`src/current.rs`、`src/api.rs`、`src/interface.rs`。
- **文档更新**：`design/cross-process-wake.md`、B2、OS 契约的接收队列节。
- **验证**：合成生产者/消费者；同进程回归；跨进程一对一/批处理；满队列失败；“无在线任务”场景留到 C8 联调。
- **完成标准**：接收队列布局/容量/失败语义明确；旧 `wake_task` 边界有说明；无目标 TCB 直接写。
- **回滚/降级**：保留旧同进程 `wake`；跨进程新接口可单独关闭，不回退到直接 `push_task`。

实施检查补充（communication I-09、Q-043～Q-046/Q-065/Q-067）：

- 实现用于跨域批处理的 VVAR 共享阻塞队列及其分配/回收、目标域标识；保留必要的本地等待能力。发送方只操作共享等待信息并投递目标接收队列，不调用目标用户 Task 接口。
- 按已定信号量模型列出“成功发布请求→通知→处理消息递减→无消息等待”的实际调用流程；优先复用 block/wake，不预设必须新增计数。批处理连续处理时不得重复消费或遗留许可。
- 接收队列按既定多生产者/单消费者落实领取/交接机制；C8 多核同时进入 uschedule 时仍须满足单消费者。不因算法选型自行更改设计。
- 满队列返回失败并把未交付的任务/消息及通知责任交还调用方；不静默丢弃，不要求调度模块包办业务重试。发布及摘要重置协议保证并发通知不被清掉，搬运入口在 C8 接入。

本轮已实施 C5 基础结构，待用户审核，详见 [C5 实施记录](c5-receive-queue.md) 的接口/结构表：接收数组、跨域发送、共享等待、消息计数及失败重投。复用 block/block_async 登记共享等待；保留本地阻塞队列。自查仍需统一计数规则、用户服务任务范围与跨仓接口契约，见问题记录 R-014～R-016。uschedule 消费、综合优先级和无在线任务进程选择按原分工在 C8，关闭/回收与 OS 联调在 C10。完成 [已定问题修正](c1-c5-followups.md) 后，34 项主机测试、四核 RISC-V 编译、固定 template fork 的 vDSO 导出与生成 API 编译通过，不代表端到端已完成。

## C6：影子任务 K 与 trap 入口

- **覆盖**：B3 G6；B2 R-05、T-04/T-05；Q-072。
- **目标**：OS 创建 per-CPU K 并调用 `register_shadow_task(cpu_id, task) -> bool` 登记；`current_shadow_task()` 只读接口；用户态发生的内核态 trap 保存到 K；`run_shadow_task`；K 的地址空间切换；OS trap 入口先取得 trap 发生前的特权级（汇编用 `sstatus.SPP` 等上下文位；Rust 可用 `IN_KERNEL` 或等价上下文），再分支、分支后置 true；K 跨核完成由时钟中断唤醒（Q-066）。
- **不涉及**：handler/子服务任务（C7）；`kschedule`/`uschedule` 主体（C8）。
- **接口影响**：
  - 新增 `register_shadow_task(cpu_id, task) -> bool`：OS 创建 K 后登记；调度器校验唯一、保存私有指针；重复/非法登记返回 `false`；
  - 新增 `current_shadow_task() -> *mut ()`；理由：OS trap 入口需要取得已登记 K，不能走 VVAR；
  - OS trap 入口取得 trap 发生前的特权级（汇编用 `sstatus.SPP` 等上下文位；Rust 可用 `IN_KERNEL` 或等价上下文）；理由：区分用户态发生的内核态 trap 与内核态 trap；
  - K 的 pid 使用被中断用户任务 U 的 pid；K 必须是内核任务。
- **代码锚点**：`src/main_loop.rs`、`src/current.rs`、`src/arch/riscv.rs`。
- **文档更新**：`design/kernel-shadow-task.md`、`design/trap.md`、B1 P-01A、OS 契约的 K 节。
- **验证**：K 保存/入口场景走查（不要求 handler 处理，Q-073）；OS trap 入口保存到 K；K 恢复；跨核完成不主动 IPI；trap 前特权级/`IN_KERNEL` 顺序。
- **完成标准**：K 由 OS 创建并登记，per-CPU 唯一；用户态发生的内核态 trap 不保存到 U；K Ready 恢复路径明确；接口非空。
- **回滚/降级**：回退 K 路径；保留旧 trap 入口作为临时降级，不能混用 `is_shadow`。

C6 库内实现与验证见 [C6 记录](c6-shadow-task.md)：已提供 K 登记/查询、私有身份保存、is_shadow 条目和独立恢复入口。按 Q-073，普通 trap 在 C7 前仍拒绝运行；参数 2 改为直接进入 kschedule。K Ready/Blocked/Running 的最终选择和完整恢复验收仍需 C8/OS，不能因局部测试通过就标 S2 已通过。

## C7：handler 与子服务任务

- **覆盖**：B3 G7；B2 E-04/E-05、R-02/R-03/R-06；Q-073/Q-075。
- **目标**：OS 在初始化时为每个 CPU 创建并登记一个 handler；调度器校验登记唯一并阻塞到对应 trap 队列；handler 循环取 `TrapItem`、不阻塞；调用 `TrapInfo::handle(task, is_shadow)`，按返回值决定是否唤醒（0=handler 唤醒，1=子服务任务调用 `complete_trap(task, is_shadow)`，-1=失败暂时 panic）；耗时/阻塞/跨 vspace 由 `handle` 创建只处理一条 TrapInfo 的子服务任务；子服务任务不访问 `TrapWaitQueue`、可阻塞/中断，但从创建起属于目标 vspace、不在任务内切换 vspace；完成后调用 `complete_trap` 发布；可以在一个 vspace 中创建属于另一个 vspace 的子服务任务；委派后由子服务任务负责把 K 置 `Ready`（普通内核任务入队）并释放自己；试图插入已满队列时 panic。
- **不涉及**：K 创建（C6）；调度循环（C8）。
- **接口影响**：删除 `TrapInfo::new_handler`；新增 `register_trap_handler(cpu_id, task) -> bool`，OS 创建 handler 后登记；调度器校验唯一并阻塞到对应 trap 队列，重复/非法登记返回 `false`；`handle(task, is_shadow) -> isize` 不阻塞：0=未委派/处理成功（handler 唤醒），1=已委派（子服务任务调用 `complete_trap`），-1=失败（暂时 panic）；新增 `complete_trap(task, is_shadow) -> bool`；`TrapItem` 含 `is_shadow`；理由：统一 OS 创建/调度器登记，固定 handler 数量。
- **代码锚点**：`src/schedule/trap_wait_queue.rs`、`src/interface.rs`、`src/main_loop.rs`。
- **文档更新**：`design/trap.md`、B2、OS 契约的 TrapInfo 节。
- **验证**：OS 每 CPU 登记一个 handler；重复登记/缺失登记可检测；handler 队列空/非空；简单 trap 返回 0 且 handler 唤醒；委派返回 1 且 handler 不唤醒；失败返回 -1 暂时 panic；阻塞/跨 vspace 子服务任务；handler 数量 = CPU 数。
- **完成标准**：`new_handler` 删除；每 CPU 唯一登记；`handle` 的 0/1/-1 唤醒责任明确；委派后由子服务任务完成 K `Ready`；handler 不阻塞；子服务任务生命周期明确。
- **回滚/降级**：回退 handler 重写；旧动态 handler 仅作临时降级，不能与 K `is_shadow` 混用。

实施/适配检查补充（Q-056/Q-066/Q-075/Q-078）：

- 库侧落实一次完成发布、K 不入队、结果先于 Ready 可见；具体 TrapInfo 的复制/转移/最终释放由 OS 按契约实现，不新增通用请求管理层。
- 走查 handler/子服务任务不反向等待被暂停用户代码的既有限制，单核及所有核均有 K 的反例用于验证前提，不重新选择 K 恢复方案。
- exit/exec/致命异常等 OS 路径按既有生命周期前提联调；如确有无法用接口表达的具体路径，记录并请求方向，不直接扩展返回码或状态。

C7 库内实现及接口细节见 [C7 记录](c7-trap-handler.md)：固定 handler 登记/等待、0/1/-1 消费及完成发布已提供，new_handler 已删除；47 项主机测试、四核 RISC-V 编译、vDSO/生成 API 和状态访问检查通过。普通 trap 保留 C8/R-002 运行保护，子服务任务的创建/跨 vspace/释放仍须 OS 对齐，S2 尚未通过；不因此提前修改正式 design 或开放完整用户 trap。

## C8：`kschedule`/`uschedule`、优先级与 `Context`

- **覆盖**：B3 G8；B2 C-01–C-03、P-01–P-04。
- **目标**：`kschedule`/`uschedule` 重构；任务只从就绪队列取；从 `kschedule` 进入也走 `uschedule` 第 1 步搬运（Q-067）；`into_user` 进入 `uschedule`；删除 `into_user_context`/`utok_schedule`/`krun_utask`；优先级合并；`Context`/汇编同步改。
- **不涉及**：idle 登记（C9）；初始化收尾（C10）。
- **接口影响**：
  - `into_user` 语义改为进入 `uschedule`，签名不变；理由：内核不替用户调度器选任务；
  - 删除 `into_user_context`；理由：K 恢复改用 `restore_trap_context`；
  - 宏/汇编入口随 `Context` 删除同步更新。
- **代码锚点**：`src/main_loop.rs`、`src/arch/riscv.rs`、`src/interface.rs`、`src/schedule/`。
- **文档更新**：`design/scheduling-loop`、B1 P-05、B2、OS 契约的 Context 节。
- **验证**：单核/多核调度；K 恢复；用户/内核切换；优先级合并；`kschedule` 进入时的接收队列搬运。
- **完成标准**：无 `into_user_context`/`utok_schedule`/`krun_utask`；`kschedule`/`uschedule` 路径唯一；优先级合并不 per-CPU；OS S5 可对齐。
- **回滚/降级**：本切片不拆；回退整组，避免中间态。

实施检查补充（task-model 栈交接、Q-016/Q-064/Q-067）：

- 覆盖 thread_entry、run_task、push_prev_task，不只重写两个选择函数；核对单核复用/多核空栈、poll 返回、协程内部 resched、Thread/Trap 恢复及任务退出。
- 实际 sp、current_stack、栈状态位与保存上下文的所有权一致；原核不再用栈后才允许跨核恢复；活动栈与不活动非空栈不得回收。
- 从 kschedule 进入的 uschedule 也取得合法消费权、从第 1 步搬运；恢复前完成消息写入和状态交接；摘要重置不得覆盖并发通知。
- 删除用户态预写 CURRENT_VSPACE 的旧分支，由内核按实际切换维护；统一 Thread/Trap 的最终 IRQ 恢复点，并在接入用户栈前确认双侧地址/分配契约。依据 Q-013、同步 I-03/Q-035，具体差距见问题记录 R-001/R-003/R-004/R-008；不把它们当作新的调度方向。

C8 实施结果与新增最小 OS 回调见 [C8 实施记录](c8-scheduling-loop.md)。已提供实际内核路径的 QEMU 冒烟，普通用户/K 和真实多核仍待 OS 验证；不因库内接线完成提前宣布 S2/S5 端到端通过。

## C9：idle 登记与选择

- **覆盖**：B3 G9；B2 N-01/N-06；Q-074。
- **目标**：删除 `SCHEDULER_WAIT_CONTEXT`；新增 `api::idle_entry() -> !` 和 `register_idle_task(cpu_id, task) -> bool`；OS 使用 `api::idle_entry` 创建 per-CPU pid=0 内核 idle 后登记；调度器保存并管理选择；就绪/接收队列都空时选 idle；`trap_entry` 对 K/idle 的 Ready 跳过就绪队列；只在内核设置。
- **不涉及**：用户 idle；进程生命周期（C10）。
- **接口影响**：新增 `api::idle_entry() -> !`（内含 `wfi` 循环）与 `register_idle_task(cpu_id, task) -> bool`；理由：OS 创建、调度器选择；idle 不进队列/不贡献优先级。
- **代码锚点**：`src/main_loop.rs`、`src/current.rs`、`src/api.rs`。
- **文档更新**：`design/concurrency-and-idle.md`、B2 N-01/N-06、OS 契约 idle 节。
- **验证**：无任务 WFI；时钟唤醒；K Ready 优先；idle 中断上下文保存自身 TCB；无用户 idle。
- **完成标准**：每 CPU idle 唯一；删除等待上下文后无任务不跑飞；K/idle 不入就绪队列。
- **回滚/降级**：回退 idle 登记；临时保留等待上下文仅作降级，不能作为最终实现。

实施检查补充（concurrency-and-idle I-03～I-05、Q-017/Q-063/Q-074）：落实准备睡眠登记、最后复查、无锁等待、醒来撤销/再检查的已有时序；与 OS 确认 IRQ/WFI 顺序及周期时钟保持有效。测试覆盖工作恰在休眠前到达，不擅自恢复主动 IPI。

C9 库内实现与验证见 [C9 实施记录](c9-idle.md)：登记/选择、专属 Thread/Trap 恢复、最终复查和定时中断已接入，旧等待槽删除；最小内核已有实际等待/恢复证据，完整 OS/多核验收仍需适配。

## C10：初始化与进程生命周期收尾

- **覆盖**：B3 G10；B2 N-01–N-06、E-06/E-07。
- **目标**：`kernel_init_main/secondary`、`process_init`、`user_init`、`process_drop` 的初始化/销毁职责收尾：K、handler 初始化调用顺序（C7 已提供创建/登记接口）、栈池、接收队列、idle 登记；`process_drop` 接收队列无残留；API 内部使用 `Irq` guard。
- **不涉及**：新功能；只做初始化/销毁和文档收尾。
- **接口影响**：初始化顺序、`process_drop` 约定、`push_task_*` 语义；理由：前置切片的资源必须有创建/销毁路径。
- **代码锚点**：`src/api.rs`、`src/current.rs`、`src/main_loop.rs`、`src/schedule/`、`src/stack/`。
- **文档更新**：`reference/interfaces.md`、`reference/module-map.md`、OS 契约、B4 收尾。
- **验证**：主/次核初始化；重复初始化报错；进程销毁无残留；API 内关中断；全量构建矩阵。
- **完成标准**：初始化/销毁路径闭合；B4 全场景可走查；无临时降级开关。
- **回滚/降级**：按子项回退；初始化顺序变更需单独评审。

实施检查补充（Q-032/Q-056/Q-065、D-007）：按接口归属核对停止新投递、处理在途引用、排空等待/接收项后再回收；Waker 注销遵守既有单周期前提。各结构首次被使用时必须已初始化；C10 是统一收尾，不是全部初始化工作的首次落点。OS 生命周期实现不混入本库切片。

C10 库内代码及 B4 验证边界见 [C10 实施记录](c10-lifecycle.md)：一次性启动、预留/发布分离、重复调用策略和正常注销已提供审核，未改公开签名；新增 occupied 需重建 VVAR。主机/生成物与最小生命周期通过，OS 正常关闭协议、用户/K、多 hart 及正式文档同步仍待完成，不把库内实现等同于整个计划验收。

## C0 评审清单

- [x] C1–C10 都写清目标、不涉及、接口影响、前置、文档、验证、完成标准、回滚；
- [x] 所有前置只指向更小切片；没有循环依赖；
- [x] 每个外部接口变化都能在 B2 找到对应项；
- [x] C8 不拆分；C6/C7 不先于 C2/C3；C8 不先于 C5/C6/C7；
- [x] 每个切片都有 OS 同步点或明确“无 OS 同步”；
- [x] 没有把 OS 仓代码写进切片；
- [x] C0 产出经评审后，才把 [0003 计划](README.md) 置为 `active`。

## 相关文档

- [0003 计划](README.md)
- [B3 改动清单](../../analysis/scheduler-refactor/b3-change-inventory.md)
- [B4 验证方案](../../analysis/scheduler-refactor/b4-validation.md)
- [OS 契约](../../analysis/scheduler-refactor/os-contract.md)
- [async-os 适配计划](../../../../async-os/docs/plans/0001-scheduler-adaptation/README.md)
