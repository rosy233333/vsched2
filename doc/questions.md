# 问题台账

> 本文件是索引，不是分析文档。详细分析放在 `详见` 指向的文档；地图见 [README.md](README.md)，约定见 [conventions.md](conventions.md)。

## 状态与排序

- `open`：未决，没有倾向。
- `leaning`：有倾向，未拍板。
- `decided`：已决定；`详见` 指向 decision/design。
- `dropped`：考虑过并放弃；保留，记录负结论。
- 当前阶段：C1～C10 已提供库内代码，OS 固定路径有局部运行证据；当前先收束实现问题，再继续扩大 OS 验收。Q-080～Q-086 给既有生命周期、通信和 K 草稿补建索引，不改变已关闭问题的原范围结论。部分处理原则已获用户确认，具体接口及正式设计承接仍待完成，因此暂保留在 Open，不代表方案仍完全未定或代码已经通过验收。
- 优先级：`P0` 不解决就无法写当前切片的 design/plan；`P1` 当前切片可绕过、但下一片前必须解决；`P2` 重构完成前；`P3` 清理/以后。
- 排序：`## Open`（open/leaning）按主题分节，每个主题内先 `P0 → P3`、同优先级按 `Q-ID` 升序；`## Closed`（decided/dropped）是单表，不按主题分节，整表先 `P0 → P3`、再按 `Q-ID` 升序。
- 容量限制：Q-087 已确认保留固定就绪队列、满时 panic，作为后置 TODO，不阻塞本轮实施。

## Open

### 任务模型与状态

| ID | 优先级 | 问题 | 类型 | 影响 | 现状/倾向 | 阻塞谁 | 详见 | 状态 |
|---|---|---|---|---|---|---|---|---|
| Q-081 | P1 | 多源等待、取消及迟到 Waker 如何唯一决议并结清回调？ | 生命周期 | Waker/等待周期/跨域通知 | 库侧已提供等待代理、唯一结果、关闭及在途回调结清；保留原始非拥有 Waker，具体端点接入和 OS 取消验收未完成 | 多源/取消和完整生命周期验收 | [实施问题 R-022](plans/0003-scheduler-refactor/实现过程问题记录.md#r-022-多源等待迟到-waker-与取消交接) | leaning |

### 接口与模块边界

| ID | 优先级 | 问题 | 类型 | 影响 | 现状/倾向 | 阻塞谁 | 详见 | 状态 |
|---|---|---|---|---|---|---|---|---|
| Q-085 | P3 | 是否扩大受信调用范围，加入陈旧句柄验证或恶意进程隔离？ | 安全边界 | VVAR/任务标识/接口 | 已确认先解决合法调用的保活/有效登记与解引用前丢弃陈旧通知；强隔离后置并留带编号标记，具体接收接口仍须审核 | 合法陈旧通知实现及后续强隔离扩展 | [实施问题 R-013](plans/0003-scheduler-refactor/实现过程问题记录.md#r-013-任务真实性指针存活期与受信调用范围) | leaning |
| Q-086 | P3 | 用户直接唤醒内核服务时，端点授权和受保护入口怎样定义？ | 权限 | 用户到内核通信 | 本次明确不开放 pid=0，普通同步 syscall 仍走 trap；授权中介仅留后续需求，不暴露内核 Task/vtable | 用户直达内核服务扩展，不阻塞当前合法通信 | [实施问题 R-015](plans/0003-scheduler-refactor/实现过程问题记录.md#r-015-共享等待范围与两步发布协议) | open |


### 可重入与并发

| ID | 优先级 | 问题 | 类型 | 影响 | 现状/倾向 | 阻塞谁 | 详见 | 状态 |
|---|---|---|---|---|---|---|---|---|

### 通信与调度衔接

| ID | 优先级 | 问题 | 类型 | 影响 | 现状/倾向 | 阻塞谁 | 详见 | 状态 |
|---|---|---|---|---|---|---|---|---|
| Q-082 | P1 | 请求发布、计数、唤醒投递的责任如何跨暂停/取消保留？ | 通信协议 | 共享等待/失败凭据/关闭 | 已确认公开前登记责任、提交前直接取消、提交后与服务仲裁并保留结清；保留失败凭据和扣账重试，逐项阶段责任待编码核对 | 通信取消/完整关闭验收 | [实施问题 R-015](plans/0003-scheduler-refactor/实现过程问题记录.md#r-015-共享等待范围与两步发布协议) | leaning |
| Q-083 | P1 | 接收队列生产者预留后暂停时，整体进展靠什么保证？ | 并发 | 队头发布/K/业务依赖 | 已确认保留受限方案和生产者恢复前提；补 TODO(Q-083) 与暂停窗口测试，更强算法后置，不能称任意业务 lock-free | 受限范围的注释/进展验收，不要求本次换算法 | [实施问题 R-011](plans/0003-scheduler-refactor/实现过程问题记录.md#r-011-接收队列的整体进展保证) | leaning |
| Q-087 | P3 | 按需创建 K 后是否扩展内核就绪容量？ | 容量限制 | 同优先级就绪任务超限 | 用户确认暂时维持固定容量，超过后 panic；代码保留 TODO(Q-087)，以后再考虑扩展，不限制公共池按需创建 K | 不阻塞当前实施 | [实施问题 R-024](plans/0003-scheduler-refactor/实现过程问题记录.md#r-024-按需创建-k-与有界内核就绪队列的容量交接) | leaning |

### 栈与切换

| ID | 优先级 | 问题 | 类型 | 影响 | 现状/倾向 | 阻塞谁 | 详见 | 状态 |
|---|---|---|---|---|---|---|---|---|
| Q-079 | P2 | 非局部 exit/取消时，业务栈上的局部资源和在途通知由谁清理？ | 生命周期 | 任务/栈/OS 适配 | 已确认正常返回/Ready、协作取消和整体终止分开；满足安全废弃条件后由 K 进入本域清理，结清引用再回收栈，不保证任意点强杀的局部 Drop；清理接口待细化 | 完整退出/取消验收，不阻塞 C8 回收补修 | [实施问题 R-010](plans/0003-scheduler-refactor/实现过程问题记录.md#r-010-强制退出exec-与在途通知) | leaning |

### trap

| ID | 优先级 | 问题 | 类型 | 影响 | 现状/倾向 | 阻塞谁 | 详见 | 状态 |
|---|---|---|---|---|---|---|---|---|
| Q-076 | P1 | `state`/`set_state`/`set_action` 的无锁调用如何收敛到“必须持有状态锁”的契约？ | 接口 | Task/状态锁/并发 | 新约定要求调用方持有 `state_lock`；当前实现中当前任务、trap 入口等路径仍直接调用，需逐项审计/改造 | C2/C10 | [OS 契约](analysis/scheduler-refactor/os-contract.md)、[设计·任务模型](design/task-model/design.md) | open |
| Q-080 | P1 | 活跃 K 的恢复、替换、废弃如何与完成/取消及多核关闭交接？ | 生命周期 | exit/exec/致命信号/K 复用 | 已确认稳定身份与请求关联、唯一现场处置、本域安全清理及进程级终止/exec 交接原则；具体完成/清理/关闭接口待细化，当前 complete_trap/process_drop 尚无这些能力 | 活跃现场退出/exec/致命信号适配 | [实施问题 R-010](plans/0003-scheduler-refactor/实现过程问题记录.md#r-010-强制退出exec-与在途通知) | leaning |
| Q-084 | P2 | 下一轮 K 脱离如何保证区间交接、按需创建和合格恢复？ | 设计 | 用户依赖/管道/wait/迁移 | 池化 K、区间标记、最终 ELF 窗口和身份/优先级发布已提供；OS 仍须配置 CPU getter、Task::tid（21 项注册）和 TLS/现场回调后才能启用，真实用户迁移未验收 | OS 接入和迁移验收，非基础内核回归 | [实施问题 R-023](plans/0003-scheduler-refactor/实现过程问题记录.md#r-023-绑定-k-的用户依赖与安全脱离) | leaning |

### 共享数据与初始化

| ID | 优先级 | 问题 | 类型 | 影响 | 现状/倾向 | 阻塞谁 | 详见 | 状态 |
|---|---|---|---|---|---|---|---|---|
| Q-028 | P3 | `user_init` 中“用户态不需要初始化 `CURRENT_TASK`/`IN_KERNEL`/`STACK_HANDLER`/`CURRENT_VSPACE`”是否成立？ | 实现 | 初始化 | 存疑 | 延期/后续 | [api.rs:267](../src/api.rs#L267) | open |
| Q-047 | P3 | 删除事件源后，是否可简化进程的初始化过程，合并`process_init`和`user_init`？ | 实现 | 初始化 | 存疑 | 延期/后续 | [api.rs:153](../src/api.rs#L153)、[api.rs:258](../src/api.rs#L258) | open |

### 多核与休眠

| ID | 优先级 | 问题 | 类型 | 影响 | 现状/倾向 | 阻塞谁 | 详见 | 状态 |
|---|---|---|---|---|---|---|---|---|


## Closed

> 排序：先优先级 `P0 → P3`，同优先级按 `Q-ID` 升序。

| ID | 优先级 | 问题 | 类型 | 影响 | 现状/倾向 | 阻塞谁 | 详见 | 状态 |
|---|---|---|---|---|---|---|---|---|
| Q-005 | P0 | 任务进入/离开事件源、就绪队列、阻塞队列的时机？入队/出队与状态修改的先后？ | 设计 | 队列/状态 | 已在最新流程图中确认 | — | [调度循环设计图索引](design/scheduling-loop/README.md)、[设计·调度循环](design/scheduling-loop/design.md) | decided |
| Q-006 | P0 | 调度模块的加锁/释放锁时机、锁序，以及开关中断的时机/范围？哪些锁允许在用户态持有？ | 并发 | 锁/IRQ/可重入 | 以最新流程图为 timing：协程开关中断在调度循环内，线程在调度循环外的任务操作接口；调度器内现有锁均允许用户态持有 | — | [调度循环设计图索引](design/scheduling-loop/README.md)、[<方案2流程图>](<design/task-model/任务及其状态变化流程图（新版，方案2）.drawio>) | decided |
| Q-007 | P0 | 内核恢复无法在用户态恢复的任务（中断上下文）的路径？状态更新与任务所有权如何保证？ | 设计 | 中断上下文/所有权 | 使用影子任务；路径由新版图确定；K 的 TaskState 按 Blocked→Ready→Running 维护；所有权在内核态 per-CPU 全局变量 | — | [设计·内核影子任务](design/kernel-shadow-task.md)、[D-004](decisions/0004-kernel-shadow-task.md)、[kschedule 图](<design/scheduling-loop/任务切换模型-kschedule（0003新版）.drawio>) | decided |
| Q-029 | P0 | `trap_handler` 是否与调度代码合并？ | 设计 | trap/调度循环 | 不合并；handler 独立，简单 trap 内联，复杂才建任务 | — | [0003 计划](plans/0003-scheduler-refactor/README.md) | decided |
| Q-030 | P0 | `TrapInfo` 在 trap 入口还是 `trap_handler` 中入队？ | 设计 | trap 队列/职责 | 在 trap 入口入队 | — | [0003 计划](plans/0003-scheduler-refactor/README.md) | decided |
| Q-058 | P0 | 用户态发生的内核态 trap 入口如何取得 per-CPU K？K 放在哪里、OS 通过什么接口/地址把上下文保存到 K？ | 接口 | trap 入口/OS 适配 | K 存放在内核私有数据中，可被内核调度代码获取；新增只读接口（暂定 `current_shadow_task() -> *mut ()`）供 OS trap 入口取得 K 并保存上下文，不把 K 放入 VVAR | — | [设计·内核影子任务](design/kernel-shadow-task.md)、[设计·trap](design/trap.md) | decided |
| Q-059 | P0 | `trap_entry` 中“入队 `TrapItem`”与 `push_prev_task` 的先后应该是什么？ | 并发 | trap 队列/状态/重复唤醒 | 不再统一进入 `push_prev_task`：内核态中断任务在入队后直接放入就绪队列，参数 2 直接进入 `kschedule`，避免 handler 提前唤醒；设计图已同步 | — | [设计·调度循环](design/scheduling-loop/design.md) | decided |
| Q-062 | P0 | 跨进程发送方如何取得目标任务优先级，以更新接收队列优先级？ | 设计 | 接收队列/进程选择/无在线任务 | 本次调度模块不规定发送方如何取得优先级，也不解析消息内容；由进程自行约定，例如把优先级作为消息的一部分传递 | — | [设计·跨进程唤醒](design/cross-process-wake.md#优先级更新协议) | dropped |
| Q-001 | P1 | `TaskState::Blocking` 能否删除？删除后如何避免“已入阻塞队列但未保存上下文”的竞态？ | 设计 | 状态机/接口 | 已在“清晰调度器边界修改”中删除 Blocking；代码残留由额外步骤清理 | — | [方案2流程图](<design/task-model/任务及其状态变化流程图（新版，方案2）.drawio>) | decided |
| Q-003 | P1 | 任务接口是否按 `数据结构修改` 收窄/改名（`set_state`、`is_coroutine`、`resched`、`restore_context`）？ | 接口 | `Task` trait/OS 适配 | 不按草案整体收窄/改名；Q-064 已将 `restore_context` 拆为 `restore_thread_context`/`restore_trap_context`，并用 `context_type`（`Thread`/`Coroutine`/`Trap`）取代 `is_coroutine`；`set_state`/`resched` 保持不变 | — | [数据结构修改·任务](<draft/新版设计/数据结构修改.md#任务>)、[Q-064](questions.md) | dropped |
| Q-008 | P1 | 可重入判定标准的 P3/P4 是什么？ | 设计 | 可重入评审 | P3/P4 没有内容，删除 | — | [可重入·判定标准](<draft/可重入分析/调度器可重入设计文档.md#状态一致判定标准>) | dropped |
| Q-009 | P1 | 上下文栈的结构、同步、容量、恢复顺序？恢复时的拷贝能否优化掉？ | 设计 | 上下文栈/可重入 | 使用影子任务后不再需要上下文栈 | — | [设计·内核影子任务](design/kernel-shadow-task.md) | dropped |
| Q-010 | P1 | 任务状态是否作为上下文的一部分，随嵌套现场保存/恢复？ | 设计 | 状态覆盖 | 使用影子任务后不再需要嵌套现场 | — | [设计·内核影子任务](design/kernel-shadow-task.md) | dropped |
| Q-011 | P1 | 如何防止重复入队/重复唤醒？上一任务入队、`CURRENT_TASK` 更新、下一任务领取、上下文恢复的交接协议是什么？ | 并发 | 队列/交接 | 影子任务设计已分析，可防止；任务一旦入队，执行不再被中断阻止 | — | [设计·内核影子任务](design/kernel-shadow-task.md) | decided |
| Q-012 | P1 | 用户态持锁被中断、内核取同一把锁的死锁如何消除？哪些锁必须移出跨特权级路径？ | 并发 | 锁/死锁 | 影子任务设计下已消除这类锁 | — | [设计·内核影子任务](design/kernel-shadow-task.md) | dropped |
| Q-013 | P1 | `CURRENT_VSPACE` 在用户调度器提前设置、内核看到错误地址空间，如何修？ | 并发 | 地址空间 | 新调度循环中 `CURRENT_VSPACE` 只由内核修改；用户调度器不再提前设置 | — | [0003 A2](plans/0003-scheduler-refactor/README.md#a2调度循环设计重写)、[设计·调度循环](design/scheduling-loop/design.md) | decided |
| Q-014 | P1 | 是否保留“内核直接运行用户任务”路径？ | 设计 | 锁重入/切换开销 | 不保留 | — | [设计·内核影子任务](design/kernel-shadow-task.md) | dropped |
| Q-015 | P1 | 栈的保留与回收时机？仍被当前执行流/挂起现场引用的栈如何防止提前复用？ | 设计 | 栈生命周期 | 空闲栈池设计为 per-CPU，防止提前复用 | — | [任务切换模型](plans/0003-scheduler-refactor/任务切换模型（0003版）.drawio) | decided |
| Q-016 | P1 | 如何最终解决调度模块与线程共享同一个栈的同步问题（`take_current_stack` 临时设计）？ | 实现 | 栈/调度循环 | 暂时沿用临时设计：多核情况下 `thread_entry` 进入调度器时切换到空栈 | — | [api.rs:409](../src/api.rs#L409)、[设计·调度循环](design/scheduling-loop/design.md) | decided |
| Q-018 | P1 | 实现可重入后，`SCHEDULER_WAIT_CONTEXT` 是否可删除/优化？ | 设计 | 等待上下文 | 不使用 `SCHEDULER_WAIT_CONTEXT`；内核调度器内部仍关中断；核心闲时等待改由 idle 任务实现 | — | [设计·可重入](design/reentrancy.md)、[设计·内核影子任务](design/kernel-shadow-task.md) | decided |
| Q-019 | P1 | `KERNEL_SCHEDULER` / `KERNEL_STACKS` 是否还需要放在 VVAR？能否直接用 `USER_SCHEDULER` / `STACK_HANDLER`？ | 实现 | 共享数据/初始化 | 本次重构删除 VVAR 中的 `KERNEL_SCHEDULER`/`KERNEL_STACKS`；内核调度器和内核栈池改为内核私有数据，用户态不可见 | C4/C10 | [设计·trap](design/trap.md)、[C0](plans/0003-scheduler-refactor/c0-slices.md) | decided |
| Q-027 | P1 | `main_loop` 中栈切换是否影响函数返回？如何验证？ | 实现 | 栈/切换 | 已通过过去的执行验证，不影响 | — | [main_loop.rs:641](../src/main_loop.rs#L641) | decided |
| Q-036 | P1 | 空栈进入调度模块是否必须？多核同步如何解决？非空栈路径也有同一栈被调度器/其它核心线程同时使用的风险。 | 设计 | 多核/栈 | 合并到 Q-016；不再单独跟踪 | — | [Q-016](questions.md) | dropped |
| Q-038 | P1 | VVAR 中进程优先级如何收敛为仅最高优先级？进程选择如何统一到内核？ | 设计 | 优先级/共享数据 | 已在新版调度循环中考虑；优先级更新时机和进程选择细节见设计 | — | [调度循环设计](design/scheduling-loop/design.md)、[0003 A2](plans/0003-scheduler-refactor/README.md#a2调度循环设计重写)、[process_info.rs:32](../src/schedule/process_info.rs#L32) | decided |
| Q-039 | P1 | 阶段 A/B 能否阻止“中断→线程/中断”非法路径？是否必须在 trap 通信设计中让中断处理不再走调度？ | 设计 | trap/阶段 A4 | 新 trap 机制保证中断后一定运行 trap_handler | — | [0003 计划](plans/0003-scheduler-refactor/README.md) | decided |
| Q-041 | P1 | 如何实现跨进程唤醒用户任务，并让唤醒携带数据？ | 设计 | 跨进程唤醒/IPC | 数据随接收队列传递；接收方调度器搬入就绪队列时通过 `Task` 接口写入 TCB；发送方不能调用目标进程的 Task 接口 | — | [D-005](decisions/0005-receive-queue-priority-and-tcb-data.md)、[设计·跨进程唤醒·优先级更新协议](design/cross-process-wake.md#优先级更新协议) | decided |
| Q-042 | P1 | 同步系统调用与异步系统调用是否共用 TrapInfo 发送队列？ | 设计 | trap 队列/优先级 | 不共用；两条独立队列；`trap_handler` 优先同步 trap，再异步系统调用；影子任务恢复前仍需同步 trap 队列 | — | [设计·通信](design/communication.md#同步-trap-与异步系统调用) | decided |
| Q-043 | P1 | 一对一接收方用 `SchedAction::JustBlock` 等待发送方时，如何避免丢失唤醒？ | 并发 | 唤醒/所有权 | 改用 Future 阻塞流程；接收队列任务按唤醒流程，未阻塞只改 action 为 `Yield` | — | [设计·通信·一对一](design/communication.md#接收方无批处理要求一对一)、[方案2流程图](<design/task-model/任务及其状态变化流程图（新版，方案2）.drawio>) | decided |
| Q-044 | P1 | 接收方进程没有在线任务或优先级低时，接收队列如何搬运任务并更新进程优先级？ | 设计 | 优先级/接收队列 | 接收队列自身计算优先级，唤醒方可更新；任务全部搬入就绪队列时接收队列优先级重置为最低；内核同时计入接收队列与就绪队列优先级 | — | [D-005](decisions/0005-receive-queue-priority-and-tcb-data.md)、[设计·跨进程唤醒·优先级更新协议](design/cross-process-wake.md#优先级更新协议) | decided |
| Q-045 | P1 | 批处理接收方任务如何公布自身任务指针？ | 接口 | 指针/所有权 | 不再单独公布；VVAR 共享阻塞队列 + 信号量，发送唤醒后放入接收队列 | — | [设计·通信·批处理](design/communication.md#接收方有批处理要求多对一) | decided |
| Q-046 | P1 | 如何判断批处理接收方任务不在线，并与唤醒同步以避免丢失/重复唤醒？ | 并发 | 离线检测/唤醒 | 由共享阻塞队列信号量同步；发送唤醒、处理递减、0/负阻塞 | — | [设计·通信·批处理](design/communication.md#接收方有批处理要求多对一) | decided |
| Q-048 | P1 | 内核态可能同时操作用户态任务和内核态任务两种 `Task` 实现，但 `TaskVirtImpl` 不支持运行时多态，如何统一/选择？ | 接口 | 任务多态/内核访问 | 使用影子任务及跨进程唤醒后，每个调度器只访问自身任务的字段；跨进程唤醒只拿任务指针，不访问其字段，因此不需要解决多态 | — | [设计·内核影子任务](design/kernel-shadow-task.md)、[设计·可重入](design/reentrancy.md) | decided |
| Q-049 | P1 | `trap_handler` 完成后，是直接恢复对应的内核影子任务（不走调度、无抢占），还是正常走调度（有抢占但需管理多个影子任务）？ | 设计 | trap 恢复/抢占 | 直接恢复对应的内核任务；采用 per-CPU K 停放；详细调度流程见新版 kschedule 图 | — | [kschedule 图](<design/scheduling-loop/任务切换模型-kschedule（0003新版）.drawio>)、[设计·内核影子任务](design/kernel-shadow-task.md) | decided |
| Q-050 | P1 | 用户调度器在操作 per-CPU 变量时被中断，恢复后可能在另一 CPU 运行，如何保证不按旧 `cpuid` 操作原 CPU 的变量？ | 并发 | per-CPU/迁移 | Q-049/Q-051/Q-052 解决循环内；循环外 API 已审计（初始化/销毁按约定、入队 API 本轮关中断、当前任务/栈由 Q-055 的 `Irq` interface 内聚）；目标 K 槽由 trap_handler 传指针，休眠 CPU 由时钟中断唤醒（Q-017），handler 创建时固定 trap 队列 cpuid | — | [分析·循环外API](analysis/reentrancy/outside-loop-apis.md)、[设计·内核影子任务](design/kernel-shadow-task.md)、[Q-017](questions.md) | decided |
| Q-051 | P1 | 确定用户态任务被中断使用影子任务后，内核态任务被中断如何处理？ | 设计 | 中断路径/任务上下文 | 不使用内核影子任务；内核任务沿用原有方案，内核调度器仍关中断 | — | [设计·内核影子任务](design/kernel-shadow-task.md)、[设计·可重入](design/reentrancy.md) | decided |
| Q-052 | P1 | 已确定实现用户态可重入，是否要同时实现内核态可重入？ | 设计 | 内核可重入/同步 | 不实现；内核调度器保持关中断 | — | [分析·Q关联](analysis/reentrancy/q-dependencies.md)、[设计·可重入](design/reentrancy.md) | decided |
| Q-055 | P1 | vDSO 共享代码如何选择用户态/内核态的 IRQ 实现？ | 接口 | IRQ/特权级/共享代码 | 新增 `Irq` interface；中断状态直接使用 `usize`；用户态实现为 no-op，内核态使用架构实现；vtable 选择沿用现有“特权级 + 地址空间”机制，不需要新增选择逻辑 | 阶段 A1/接口 | [interface.rs:72](../src/interface.rs#L72)、[IRQ 接口设计](design/irq-interface.md)、[共享调度器模块代码实现设计](<draft/新版设计/共享调度器模块代码实现设计.md>)、[Q-050](questions.md) | decided |
| Q-056 | P1 | TrapInfo 引用的任务在 trap 处理完成前如何保证生命周期？ | 设计 | trap/生命周期 | TrapInfo 中的任务在该 trap 处理完成前必须有效；其所属进程表项也不能在仍有引用时清理（或由任务持有进程生命周期引用） | A4/trap | [调度循环设计](design/scheduling-loop/design.md)、[Q-024](questions.md) | decided |
| Q-060 | P1 | 接收方通过 `Task` 接口把 `u64` 唤醒数据写入 TCB 的方法名/签名/读写语义/原子性是什么？是否需要 getter？ | 接口 | `Task`/OS 适配/接收队列 | 只需 `Task::set_wake_data(u64)`，不提供 getter；任务从自身 TCB 读取；写入必须是单次原子 `u64` 写 | — | [设计·跨进程唤醒](design/cross-process-wake.md)、[设计·通信](design/communication.md) | decided |
| Q-061 | P1 | handler 如何初始化？跨 vspace trap 的子服务任务由谁创建、是否属于 handler 池？如何避免重复创建和生命周期错误？ | 接口 | `TrapInfo`/初始化/handler 生命周期 | handler 的初始化改由 Q-070 处理（OS 创建并登记）；其余语义保留：每 CPU 一个，循环从 `TrapWaitQueue` 取 TrapInfo，不阻塞；耗时/阻塞/跨 vspace 时由 `TrapInfo::handle` 创建子服务任务，子服务任务不属于 handler 池、不访问队列、可阻塞/中断，但从创建起属于目标 vspace、不在任务内切换 vspace | — | [设计·trap](design/trap.md)、[设计·调度循环](design/scheduling-loop/design.md)、[Q-070](questions.md) | decided |
| Q-063 | P1 | 删除 `SCHEDULER_WAIT_CONTEXT` 后，idle 任务如何创建、优先级/栈如何设置、空闲时如何被 trap/时钟中断唤醒？ | 设计 | 空闲等待/初始化/栈 | OS 使用 `api::idle_entry()` 创建 per-CPU 内核 idle 任务，再通过 `register_idle_task(cpu_id, task)` 登记；调度器管理选择，idle 不进就绪/阻塞队列、不贡献优先级；只有就绪/接收队列都空时才选 idle；idle 被中断时上下文存在自身 TCB | — | [设计·同步中断与 idle](design/concurrency-and-idle.md)、[D-006](decisions/0006-idle-task-ownership.md)、[设计·调度循环](design/scheduling-loop/design.md) | decided |
| Q-064 | P1 | `Context::into_user` 是否确认签名不变、语义改为进入 `uschedule` 第 1 步？K 恢复使用 `Task::restore_context` 还是 `Context::into_user_context`？ | 接口 | `Context`/OS 汇编入口 | `into_user` 签名不变、进入 `uschedule` 第 1 步；`restore_context` 拆为 `restore_thread_context`/`restore_trap_context`，新增 `context_type`（`Thread`/`Coroutine`/`Trap`）取代 `is_coroutine`；删除 `into_user_context`；K 在 `kschedule` 切换地址空间后用 `restore_trap_context` | — | [Q-064 分析](analysis/scheduler-refactor/q-064-context-restore.md)、[B2·C-01/C-02](analysis/scheduler-refactor/b2-interface-changes.md) | decided |
| Q-065 | P1 | 接收队列在 VVAR 中的布局、容量、按 pid 索引方式是什么？安全边界如何落实？ | 设计 | VVAR/接收队列/初始化 | 每进程一条无锁队列 + 一个优先级字段；建议独立 `RECEIVE_QUEUES` 数组按 pid 索引，不塞入 `ProcessInfo`；容量默认 16；满时插入接口返回失败；VVAR 全局可写，安全边界是 API 约定而非硬件隔离 | — | [设计·跨进程唤醒·接收队列布局](design/cross-process-wake.md#接收队列布局q-065) | decided |
| Q-066 | P1 | K 完成发布与入口处置、直接恢复如何交接，并避免等待依赖阻止唯一完成路径？ | 设计 | K/跨核/进展 | K_i 完成：先写结果、状态置 Ready，不进入普通就绪队列；直接恢复；跨核不主动通知，目标核心由时钟中断唤醒后检查；等待依赖只在所有核均有 K 未完成时出现 | — | [跨核同步](design/concurrency-and-idle.md#两个-cpu-同时操作任务时)、[等待依赖](design/concurrency-and-idle.md#避免循环等待) | decided |
| Q-067 | P1 | 接收队列参与进程选择后，如何保证搬运、提前唤醒、摘要重置及空队列重查衔接完整？ | 设计 | 接收队列/CPU 进展 | `uschedule` 从第 1 步逐项搬运接收队列任务；从 `kschedule` 进入也走第 1 步，不再跳过搬运；按任务状态设置 Ready/Yield，再重置接收队列优先级 | — | [idle·空闲判断](design/concurrency-and-idle.md#什么时候可以空闲)、[通信·一对一](design/communication.md#接收方无批处理要求一对一) | decided |
| Q-069 | P1 | idle 任务只在内核设置，还是同时在内核与用户进程中设置？ | 设计 | idle/初始化/开销 | 仅在内核设置：每个 CPU 一个内核 idle 任务；用户态中断处理复杂，且每个进程每 CPU 创建 idle 任务开销过大；用户进程不设 idle | — | [设计·同步中断与 idle](design/concurrency-and-idle.md)、[D-006](decisions/0006-idle-task-ownership.md)、[Q-063](questions.md) | decided |
| Q-070 | P1 | handler 的初始化是否统一为 OS 创建、调度器登记？ | 接口 | trap/初始化/OS 适配 | OS 创建每 CPU 一个 handler，调用 `register_trap_handler(cpu_id, task) -> bool` 登记；删除 `TrapInfo::new_handler`；调度器校验每 CPU 唯一，并把 handler 阻塞到对应 trap 队列；重复/非法登记返回 `false`；登记必须发生在任何 trap 入队前 | — | [设计·trap](design/trap.md)、[B2](analysis/scheduler-refactor/b2-interface-changes.md)、[C0](plans/0003-scheduler-refactor/c0-slices.md) | decided |
| Q-071 | P1 | `TrapWaitQueue` 是否从 `Scheduler` 移出，放到内核私有 per-CPU 状态？ | 结构 | trap/队列/作用域 | 移出：`TrapWaitQueue` 是 per-CPU 内核资源，不属于每进程的 `Scheduler`；`Scheduler` 只保留就绪队列和本域任务选择；trap 入口/handler 从内核私有 per-CPU 状态取得队列 | — | [设计·trap](design/trap.md)、[B2](analysis/scheduler-refactor/b2-interface-changes.md)、[C0](plans/0003-scheduler-refactor/c0-slices.md) | decided |
| Q-072 | P1 | `current_shadow_task()` 只说明 OS 取得 K，没有说明 K 由谁创建/登记。K 如何创建、登记和释放？ | 接口 | K/初始化/OS 适配 | OS 创建每 CPU K，调用 `register_shadow_task(cpu_id, task) -> bool` 登记；调度器校验唯一并保存内核私有指针；`current_shadow_task()` 返回已登记 K；重复/非法登记返回 `false`；登记必须早于任何用户 trap；K 生命周期到 CPU 下线 | C6 | [设计·内核影子任务](design/kernel-shadow-task.md)、[C0](plans/0003-scheduler-refactor/c0-slices.md) | decided |
| Q-073 | P1 | `TrapWaitQueue` 移出 `Scheduler` 后，C3–C6 的 `new_handler` / `trap_handler(scheduler)` 中间态如何处理？ | 实现 | trap/中间态/handler | C3–C6 不依赖 OS handler 测例；`new_handler` 临时为空实现/占位，不创建 handler；`trap_handler(scheduler)` 在中间态不是有效路径；这些切片只保证编译和指定走查；C7 用 `register_trap_handler` 替换并恢复 trap 处理 | C7 | [设计·trap](design/trap.md)、[C0](plans/0003-scheduler-refactor/c0-slices.md) | decided |
| Q-074 | P1 | idle 入口的最终名称/ABI 是什么？应如何像 `api::trap_handler` 一样作为 API 提供？ | 接口 | idle/初始化/OS 适配 | 提供 `pub extern "C" fn idle_entry() -> !`（`api::idle_entry`），内含 `wfi` 循环；OS 用它创建 pid=0 的 idle Task（不要求独立内核栈），再调用 `register_idle_task(cpu_id, task) -> bool` 登记；调度器不自行创建 idle | C9 | [设计·同步中断与 idle](design/concurrency-and-idle.md)、[C0](plans/0003-scheduler-refactor/c0-slices.md) | decided |
| Q-075 | P1 | `TrapInfo::handle` 委派子服务任务后，如何告知 handler 是否还要唤醒原任务？ | 接口 | trap/handler/唤醒 | `handle(&self, task, is_shadow) -> isize`：`0` 未委派、处理成功，handler 负责唤醒原任务；`1` 已委派给子服务任务，handler 不唤醒，由子服务任务调用 `complete_trap(task, is_shadow)` 把 K 置 `Ready`（普通内核任务入队）；`-1` 处理失败，handler 暂时 panic。由于要表达 `-1`，返回类型用 `isize` | C7 | [设计·trap](design/trap.md)、[C0](plans/0003-scheduler-refactor/c0-slices.md) | decided |
| Q-077 | P1 | 外部等待队列如何唤醒线程？是否公开通用唤醒 API？ | 接口 | 阻塞/唤醒/Waker | 采用 Waker：`current_task_waker()` 创建当前线程的 Waker，外部队列保存并调用 `wake`；新增 `park_current()` 让线程以 `JustBlock` 停车；Waker 非拥有、无 Arc，调用方负责注销和生命周期；不公开 `wakeup_task` 裸指针 | — | [OS 契约](analysis/scheduler-refactor/os-contract.md)、[设计·调度循环](design/scheduling-loop/design.md)、[D-007](decisions/0007-thread-external-wake.md)、[Q-076](questions.md) | decided |
| Q-078 | P1 | 子服务任务如何发布 trap 完成？`is_shadow` 如何传递？ | 接口 | trap/完成发布/OS 适配 | `TrapInfo::handle(task, is_shadow)` 增加 `is_shadow` 参数；子服务任务完成后调用 `complete_trap(task, is_shadow) -> bool`；调度器区分 K（置 Ready、不入队）和普通内核任务（置 Ready、入队）；task/参数按所有权转移语义使用，调用后不得重复使用；不新增 TrapCompletion 类型 | C7 | [设计·trap](design/trap.md)、[OS 契约](analysis/scheduler-refactor/os-contract.md)、[C0](plans/0003-scheduler-refactor/c0-slices.md) | decided |
| Q-002 | P2 | “事件源”接口是否改名？改成什么？ | 接口 | 接口/OS 适配 | 事件源已删除；旧问题关闭 | — | [0003 计划](plans/0003-scheduler-refactor/README.md) | dropped |
| Q-004 | P2 | 删除 `TrapInfo::new_handler` / `IdleHandler` 后，trap 处理任务和 `SCHEDULER_WAIT_CONTEXT` 如何创建？ | 接口 | trap/初始化 | `new_handler` 的 handler 创建由 Q-070 取代并删除；`IdleHandler` 的结论保留 | — | [0003 计划](plans/0003-scheduler-refactor/README.md)、[Q-070](questions.md) | decided |
| Q-017 | P2 | 多核唤醒/IPI 策略：恢复主动 IPI，还是只靠时钟中断？ | 实现 | 多核/唤醒 | 不主动 IPI；休眠核心由时钟中断唤醒 | — | [scheduler.rs:373](../src/schedule/scheduler.rs#L373)、[Q-050](questions.md) | decided |
| Q-020 | P2 | 内核任务与用户任务的 TCB 是否统一保存？如何保存？ | 设计 | TCB/接口 | 保存在各自地址空间，不统一保存 | — | [数据结构修改·任务](<draft/新版设计/数据结构修改.md#任务>) | decided |
| Q-022 | P2 | 异步系统调用模块是否独立 vDSO / 归入 IPC 模块？ | 设计 | 模块边界 | 当前暂不实现异步系统调用模块 | — | [代码实现设计·异步系统调用模块](<draft/新版设计/共享调度器模块代码实现设计.md#异步系统调用模块>) | dropped |
| Q-023 | P2 | 内核是否访问调度器的 `sources` 字段？`init_except_sources` 的假设是否成立？ | 实现 | 初始化/共享数据 | `Scheduler.sources` 删除；旧问题关闭 | — | [0003 计划](plans/0003-scheduler-refactor/README.md) | dropped |
| Q-024 | P2 | `trap_wait_queue` 中“用户态任务一定位于当前地址空间”的假设是否成立？ | 实现 | trap/地址空间 | 不再假设：handler 不内部切换 vspace；唤醒未运行 handler 时设置为 K 的 vspace；handler 运行中不修改。中断/普通内核任务可任意 vspace 处理；影子任务 K 的 trap 用 pid 判断，跨 vspace 时创建属于目标 vspace 的子服务任务，该任务不切 vspace；handler 只访问内核数据；TrapItem 携带 `is_shadow` 标志 | — | [trap_wait_queue.rs:160](../src/schedule/trap_wait_queue.rs#L160)、[调度循环设计](design/scheduling-loop/design.md)、[Q-056](questions.md) | decided |
| Q-025 | P2 | `get_stack_type` 用 sp/fp 判断空栈是否正确？如何替换？ | 实现 | 栈/调度循环 | 不再使用 `get_stack_type` 判断栈类型；代码残留由额外步骤清理 | — | [trampoline.rs:11](../src/stack/trampoline.rs#L11)、[0003 额外步骤](plans/0003-scheduler-refactor/README.md) | decided |
| Q-026 | P2 | `wait_for_runnable_task` 的休眠循环 bug 如何解决？ | 实现 | 多核/休眠 | 与 Q-017 是同一问题，已合并跟踪 | — | [Q-017](questions.md)、[main_loop.rs:378](../src/main_loop.rs#L378) | dropped |
| Q-031 | P2 | `Task::register_waker` 的语义和所有权是什么？与 `block_and_wake/waker.rs` 如何统一？ | 接口 | 唤醒/接口 | 不需要该接口；协程 `poll` 会自动注入 waker | — | [数据结构修改·任务](<draft/新版设计/数据结构修改.md#任务>)、[waker.rs](../src/block_and_wake/waker.rs) | decided |
| Q-032 | P2 | `Task::dealloc` 需要补充哪些 action、出队和锁清理？ | 实现 | 生命周期/清理 | 调度器只保证调用时任务已按状态机到达 `Exited`；若 OS 也按状态机维护任务，此时任务不在其它队列，也不持有调度器锁 | — | [数据结构修改·任务](<draft/新版设计/数据结构修改.md#任务>)、[interface.rs:82](../src/interface.rs#L82)、[设计·trap](design/trap.md) | decided |
| Q-033 | P2 | `TrapInfo::handle` 收窄后，处理任务通过什么接口接收通信？ | 接口 | trap 通信 | 不收窄；handle 的语义改为：不耗时、不阻塞时直接在函数中处理 trap，否则创建一个任务处理该 trap | — | [数据结构修改·trap](<draft/新版设计/数据结构修改.md#trap-相关>)、[analysis 修改项](analysis/new-design-planned-changes.md) | decided |
| Q-035 | P2 | `Context::into_user` 的用户栈分配/回收是否进入 `Context` trait？ | 接口 | 用户栈 | 接口保持不变；用户态栈池由调度模块管理；调度模块按 per-CPU 获取栈，再把栈传给 `Context::into_user` | — | [代码实现设计·任务切换](<draft/新版设计/共享调度器模块代码实现设计.md#任务切换模块>)、[设计·trap](design/trap.md)、[interface.rs:112](../src/interface.rs#L112) | decided |
| Q-040 | P2 | “内核态→用户态”的“线程/协程→中断”路径需要先回用户态选任务再陷入内核恢复，两次特权级切换的性能开销是否可接受？ | 设计 | 切换/性能 | 影子任务设计下不再出现此路径 | — | [设计·内核影子任务](design/kernel-shadow-task.md) | dropped |
| Q-053 | P2 | 此次重构是否完全实现调度器无锁化？ | 设计 | 无锁化/修改面 | 在 Q-049/Q-050/Q-051/Q-052 当前选型下，暂不实现而不出现问题 | — | [分析·锁](analysis/reentrancy/locks.md)、[分析·同核](analysis/reentrancy/same-core-sync.md) | decided |
| Q-054 | P2 | 此次重构是否需要修改多步状态更新？ | 设计 | 多步更新/同步 | 在 Q-049/Q-050/Q-051/Q-052 当前选型下，暂不修改而不出现问题 | — | [分析·同核](analysis/reentrancy/same-core-sync.md)、[分析·锁](analysis/reentrancy/locks.md) | decided |
| Q-057 | P2 | `TrapWaitQueue` 满时如何处理？是丢弃、阻塞还是 panic？ | 设计 | trap/队列容量 | 先 panic | — | [设计·trap](design/trap.md)、[trap_wait_queue.rs:105](../src/schedule/trap_wait_queue.rs#L105) | decided |
| Q-021 | P3 | 内核态服务任务（`trap_handler`、异常处理等）是否也关闭中断以优化性能？ | 设计 | 中断/性能 | 服务任务（`trap_handler` 等）关中断；`trap_handler` 创建的子服务任务不属于服务任务，按普通内核任务处理 | — | [设计·通信](design/communication.md)、[术语表](../GLOSSARY.md) | decided |
| Q-034 | P3 | 事件源是否需要动态创建？生命周期由谁管理？ | 设计 | 事件源生命周期 | 事件源删除；动态创建不再需要 | — | [0003 计划](plans/0003-scheduler-refactor/README.md) | dropped |
| Q-037 | P3 | 调度器 `sources` 是否需要活跃标志？ | 设计 | 调度查询/性能 | `sources` 删除；活跃标志不再需要 | — | [0003 计划](plans/0003-scheduler-refactor/README.md) | dropped |

关闭项保留原行；`decided` 是已决定，`dropped` 是考虑过并放弃。超过约 300 行或 100 条时，把较早的关闭项移到 `questions-closed.md`。
