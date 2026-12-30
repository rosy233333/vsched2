---
status: active
applies_to:
  - src/main_loop.rs
  - src/irq.rs
  - src/api.rs
  - src/schedule/user.rs
  - src/shadow
  - src/arch
---

# 用户调度边界补修

按实现问题 R-023/R-010 的已确认方案补齐区间、身份和本域清理接口。正式设计不改写，固定就绪容量满时继续 panic。OS 尚未接入新接口时保留原绑定 K 路径，不自动启用新协议。

## 逐路径检查

| 路径 | 进入保护 | 结束保护/交接 |
|---|---|---|
| 首次用户 bootstrap、raw_uschedule | 内核入用户前预置本核调度深度 1 | 完成初始化和选择后，在业务入口处结束 |
| Coroutine 业务 poll | 调用前公布身份/优先级并清深度 | 返回后的受控汇编入口重新建立深度，不能先执行取 CPU 等 Rust 回调 |
| Thread 首次/让权后恢复 | 恢复器和返回包装保持调度深度 | resume_current_thread 完成回收与 IRQ 处理后清深度 |
| yield/park/block/exit | 先进入，再读取 CPU、任务、IRQ 或栈记录 | 非返回保存/切栈携带调度阶段，不靠 guard 析构；新执行者在业务边界结束 |
| 短 API、Waker | IrqGuard 先建立嵌套用户区间，再调用 IRQ/CPU 回调 | 正常返回时减少一层；不能跨 resched 持有 |
| 本地队列号分配/查询 | 同样保护短 API，补齐原无 IrqGuard 的入口 | 返回配对退出 |
| 用户无任务 into_kernel | 完成用户栈交接后仍保持保护 | 真正进入内核的特殊 trap 才清本核用户标量 |
| 区间内 IRQ/K 返回 | 原深度和半完成状态保持不变 | 原核续行，不让另一用户流复用 |
| 区间外 trap/跨核 K 返回 | 采样已公布身份，交出栈与 CPU | 目标核恢复标量，随后继续原业务；不覆盖共享队列 |

## 接口变更

| 旧 | 新增/补齐 | 原因 |
|---|---|---|
| 独立 `TaskIdentity::tid(&self) -> usize` | 合入 `Task::tid(&self) -> usize`，删除独立 trait/注册表；作为 Task 第 21 项追加 | RF-09：按用户要求统一任务接口；原 20 项相对顺序保留，所有 Task 实现和注册调用须补 tid，并成套重建 so/wrapper |
| OS 自行填写区间和用户身份 | `configure_user_scheduler(pid, cpu_start, cpu_end) -> bool`；capture 从库内本域标量采样 | 内核不读用户 TCB，也不相信临时猜测；配置在首次用户运行前由 OS 完成 |
| 取 CPU 回调前存在无标记窗口 | 库提供受控汇编入口；OS 配置 U-mode CPU getter 的完整叶函数范围 | getter 不允许调用范围外代码；其本身也参与 PC 判定，不假设普通 Rust cpu_id 回调必然是叶函数 |
| 未完成清理仅有处置枚举 | `TaskCleanup` 和 unsafe `cleanup_user_task(*const TaskCleanup) -> isize` | 在所属用户域移除安全 Coroutine、撤销登记并析构；同一凭据完成后重复调用不再访问旧指针 |
| 运行时自定义保存/辅助代码无标记入口 | `enter_user_scheduler()` / `leave_user_scheduler()` | 正常短回调配对；非返回 resched 携带保护到 thread_entry，由恢复包装结束 |

`cpu_start` 同时是无参数、返回逻辑 CPU 号的 C ABI 用户函数地址；`[cpu_start,cpu_end)` 覆盖它的全部代码，禁止外部调用、阻塞和缺页依赖。它必须与用户 `SMP::cpu_id` 返回同一编号。只在内核搬运数值，不把用户函数指针当内核回调执行。原始 PC 由 OS 在修改 syscall PC 前保存；库结合自己的最终符号地址和 getter 范围判定。

RF-09 同步用户身份发布、本域清理、两组测试 Task 实现和 vtable 注册、生成物检查；`Task::tid` 无默认值，OS/用户运行时都须提供本身份域、运行时实例内非零且唯一的稳定任务号。内核仍只读取已发布的用户标量，不调用异域 Task。ShadowRuntime 的五个签名与行为不变，仅在 trait 定义处补齐调用时机、OS 操作、参数/返回和限制，避免用说明补充引入新的状态机。

`Task::poll` 的业务调用体不持有任何库内 per-CPU 引用；返回值落在该执行流自己的栈上，再通过汇编闸门进入调度阶段。OS 的 poll wrapper 如果访问 per-CPU 数据，也必须按表中边界配对保护，不能认为任意外部回调天然安全。首次 Thread 包装仍必须调用 `resume_current_thread`。生成 wrapper 的可选日志以及分配器也须遵守受控运行时约束，不得在保护区内依赖同步 syscall/缺页。

## 本域清理的范围

`TaskCleanup` 是独立于受害任务栈的一次性凭据，绑定 TaskId/epoch；先取得一次执行权，成功析构后发布完成。原始 Waker、裸通知、在途服务和设备写入必须由调用侧先结清；稳定通知登记由库在析构前撤销。清理从就绪队列取走尚未被领取的任务，或移除本地/共享阻塞成员，然后置 Exited 并在本域调用 Task::dealloc。

只接受已停止 poll、没有活动 Thread 栈的 Coroutine。Running/Thread 拒绝，竞争领取或短锁忙返回重试；不展开任意 Rust 活跃栈。进程级 fatal/exec 仍由 OS 停止旧域执行与发布、结清映射和业务引用；库不增加另一套进程管理器，也不把清理一个 Coroutine 当作完整 exec 已实现。

## 代码组织

保持原来的 api/interface/current/main_loop/schedule/block_and_wake/stack/arch 分工：

| 位置 | 内容 |
|---|---|
| `api.rs` | 保留导出入口、参数检查和短保护。当前生成器固定读取该文件，暂不拆出导出声明，避免为了整理而修改邻近依赖 |
| `interface.rs` | OS/用户运行时实现的 trait；tid 统一属于 Task，第 21 项追加；ShadowRuntime 的适配说明在各方法旁 |
| `main_loop.rs` | 仍完整呈现 trap、选择、运行和交接路径，没有重新拆成 loop_core 等文件 |
| `current.rs` | 共享标量和本域当前对象；池化登记改用 SHADOW_POOL/USE_SHADOW_POOL |
| `schedule/user.rs` | UserScheduler/UserCpu、嵌套区间、业务身份/优先级快照及恢复 |
| `shadow/bound.rs` | 原 shadow.rs 的绑定 K 完整保留；ShadowSlot 注释说明内核对象和不透明用户身份的区别 |
| `shadow/pool.rs` | ShadowPool/ShadowPoolState 和池化状态机；current_task/prepare_cpu 替代含糊的 get/supply |
| `shadow/cleanup.rs` | 一次性用户清理凭据、队列移除与本域析构；不混进任务选择算法 |
| `block_and_wake/lifecycle.rs`、`notification.rs` | 上轮等待代理、请求责任与稳定通知登记归位；根部 lifecycle/NotifyToken 等公开导出保留兼容 |
| `arch/user_region.rs` | RV64/x86_64 受控入口及 poll 返回汇编，标签来自最终 ELF |
| `scripts/code-check` | 原统一测试入口；新增标记/身份/清理测试和仅测试 feature 下的入口汇编自检 |

原 shadow.rs 是移动而非删除实现；旧绑定协议与 legacy 对照均保留。公开的 enable_managed_shadows 等名称暂保留，避免单纯改名造成已有调用侧 ABI 变化。

## 实现编号与验收

- RF-06：路径标记、受控入口、身份和优先级发布/采样。
- RF-07：本域生命周期接口与 OS 交接，按最终实现明确未完成部分。
- RF-08：命名、模块归位及结构体职责注释，不改旧调度循环的整体分层。
- RF-09：将 tid 合入 Task，统一 21 项注册与生成检查；补全 ShadowRuntime 的 OS 适配注释。

复用 code-check 的主机测试、RV64 编译、生成接口和最小内核回归；新增入口检查最终 ELF 的范围及真实汇编行为。未运行真实用户/SMP 的部分不能报成端到端通过。

## 结果与接入边界

RF-06～RF-08 已提供代码并自查。主机 96 项通过（本次新增 9 项）；CPU_NUM=4 另跑同一套 96 项，检查原核复用后另一核恢复身份不会覆盖新任务。主机实际执行 x86_64 的入口和 poll 返回汇编；C10 最小内核在 CPU_NUM=1/4 配置各一个活动 hart 实跑 RV64 入口，输出 `RF user scheduler entry assembly PASS`。

RF-09 已复跑 `run-checks.py c10 --full --vdso --kernel-smoke`：97 项主机测试通过（新增 Task::tid 稳定性/统一 vtable 调用测试）、静态审计 0 问题、RV64 单核/四核配置与 x86 接口编译通过；Task 21 项顺序、旧独立注册消失、五项 ShadowRuntime、生成 API 及 C10 单 hart 内核回归均通过。CPU_NUM=4 另跑同一套 97 项也通过，日志分别为 `/tmp/vsched2-task-tid-check.log`、`/tmp/vsched2-task-tid-cpu4.log`。没有修改 StarryOS 或其依赖，未运行真实用户新 K/SMP；这些仍由 SA4/后续端点接入验收。

OS 下一步需要落实具体提供者与接线：配置并映射 CPU getter、在 Task 实现及注册中提供 tid、保存原始 trap PC 后调用 capture、提供 ShadowRuntime 及合法清理入口。库内区间维护和身份发布不再留给 OS 猜测。现有 TaskCleanup 只覆盖安全 Coroutine，进程级停止/exec 和 Thread 协作取消继续遵守已确认的 OS 职责。
