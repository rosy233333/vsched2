---
status: active
applies_to:
  - src/block_and_wake/lifecycle.rs
  - src/block_and_wake/notification.rs
  - src/shadow
  - src/schedule/user.rs
  - src/main_loop.rs
  - src/api.rs
---

# 实现问题补修：等待、通知与 K

## 范围与依据

按[实现过程问题记录](实现过程问题记录.md)中已确认的 R-010/R-011/R-013/R-015/R-022/R-023 实施；代码使用 `RF-xx` 审核注释。本记录只承接实现与接口，不改写已有正式设计或删除旧实现。库侧工作位于 vsched2；OS 具体对象、页表、清理入口与设备取消不移入调度器。

用户确认 R-024 为容量局限：维持固定就绪队列及满时 panic，以 `TODO(Q-087)` 标记，不作为停止条件。受控运行时、无主动调度 IPI、区间内不得依赖阻塞 syscall/缺页的范围不变。

## 实施顺序

本次继续补齐 RF-06～RF-08，接口和逐路径检查见[用户调度边界补修](user-scheduler-boundaries.md)。新增代码按原模块归位：影子任务放在 `shadow/`，等待/通知放在 `block_and_wake/`，用户执行标量与区间放在 `schedule/user.rs`；公开类型尽量保留原导出路径。

| 编号 | 内容 | 验证 |
|---|---|---|
| RF-01 | 队列容量/队头发布/受信调用的编号 TODO | 复用 C3/C5 边界测试 |
| RF-02 | 等待登记、独立请求责任、取消与回调结清 | 多源竞争、关闭、迟到结果、责任交接 |
| RF-03 | 本域稳定通知登记，解引用前验证 | 旧周期/地址重用/关闭竞争、不调用失效 Task |
| RF-04 | K 记录、公共缓存、唯一完成和合格选择 | 池空创建、完成/脱离竞争、跨核选择 |
| RF-05 | 已确认的 K 接口与恢复接线、生命周期边界 | 旧路径回归、新接口编译/导出；OS 特有路径另验 |
| RF-06 | 所有用户调度边界、短入口窗口、业务身份与优先级发布 | 嵌套/窗口/跨核快照、实际入口与 poll 返回汇编 |
| RF-07 | 本域安全 Coroutine 清理与一次性确认 | 移除队列、拒绝活动帧、陈旧实例与重复凭据 |
| RF-08 | 保留原结构的模块归位、命名及注释 | 成套编译/导出与旧绑定路径回归 |
| RF-09 | 按用户要求将 tid 合入 Task，补全 ShadowRuntime 适配说明 | 21 项 Task 注册、旧独立入口消失、真实内核注册回归 |
| RF-10 | 将阶段测试整理为按功能分组的完整测试集，只保留最终统一入口 | 整理前六类旧 QEMU 场景全部通过；整理后比较 97 个用例清单，重跑完整矩阵 |

RF-10 只移动测试、更新 cfg(test) 路径和测试工具，不改调度实现或 OS 接口。旧 c1～c10 参数与逐阶段开关移除，`run-checks.py` 无参数运行最终全部检查；主机用例不删减，六类内核场景各覆盖 CPU_NUM=1/4。文档链接/绘图检查独立保留，不混入运行时验收。旧阶段记录中的命令是历史证据，当前用法以 [测试入口说明](../../../scripts/code-check/README.md)为准。

整理前已通过旧入口的完整检查、C8 协作、C9 两种 idle、C10 Coroutine idle 与退休栈专项，日志为 `/tmp/vsched2-before-test-cleanup-*.log`。整理后对照测试清单，原 97 个测试函数无增删；最终入口通过 34 项检查，包括两种配置各 97 项主机测试、目标编译、so/ABI/调用侧检查，以及六类场景 × 两配置的 12 次单 hart QEMU。汇总在 `/tmp/vsched2-code-check/summary.json`，逐项日志在同目录 `logs/`，总日志 `/tmp/vsched2-comprehensive-check.log`。

## 接口变更表

| 旧 | 本次接口 | 理由/调用侧影响 |
|---|---|---|
| 多源直接保存原 Waker | `lifecycle::WaitRegistration`、`WaitKey` | 多源只共用本域代理；关闭成功后不再调用原 Waker，保留非拥有型 Task Waker |
| 发送责任只在业务栈 | `lifecycle::RequestRecord` | 请求公布前建立独立责任；取消不直接回滚已领取操作或丢掉失败凭据；由通信端点持有 |
| 接收只有裸 task | `register_current_notification() -> usize`、`notification_epoch() -> usize`、`close_notification(pid, epoch, serial) -> isize`、`notify_registered(pid, epoch, serial, data, priority) -> isize` | serial=0 表示未登记；关闭 Busy=-8 须保活重试。旧裸接口继续要求交付期间保活，不接受任意伪造指针 |
| K 仅 per-CPU 原槽 | `enable_managed_shadows(cpu_id) -> bool`；`capture_user_continuation(UserContinuation) -> bool` | OS 显式启用；完整现场保存后、进入 raw_trap_entry 前捕获。区间未知不能填零授权脱离 |
| K 完成仅依据指针/bool | `shadow_trap_id(task) -> usize`、`shadow_target_task(trap_id) -> TaskId`；unsafe `finish_shadow_trap` / `dispose_shadow_trap` | 完成接口参数为 `(usize, ShadowDisposition, unsafe extern "C" fn(*mut (), usize), usize) -> bool`。短回调写现场与唯一完成决议同锁；旧周期拒绝，恢复领取后不再改造 |
| 无 OS K 供应接口 | 独立 `ShadowRuntime` trait，五项见下表 | 不混入任务操作；Stack 的四项不变，旧绑定代码保留 |
| 独立 TaskIdentity | `Task::tid(&self) -> usize`，追加为 Task 第 21 项 | RF-09 统一任务属性；所有实现和 init_vtable_Task 须补此项，移除独立身份注册并重建 so/wrapper |

### ShadowRuntime 的 OS 责任

| 方法 | 签名与责任 |
|---|---|
| `allocate` | `() -> *mut ShadowRecord`：创建完整 K、独立 trap 存储和内核任务身份；尚未入队。缓存空调用，失败仍按宿主失败策略 |
| `release` | `(*mut ShadowRecord)`：释放已归空闲且被移出缓存的 K/记录；不执行用户析构 |
| `prepare_suspend` | `(UserContinuation) -> bool`：交出 OS 自有的 CPU/TLS 关联；库负责固定布局用户栈描述符交接，不重复交出栈 |
| `prepare_restore` | `(*mut (), UserContinuation, ShadowDisposition) -> UserContinuation`：准备最终 trap 现场、TLS 和真实恢复身份；失败返回 pid=0。普通恢复不能改变原用户身份，清理入口须返回自己的身份及独立合法栈 |
| `discard` | `(UserContinuation)`：整体废弃旧续体的资源责任转给 OS；先停止旧域执行/发布并结清服务。保护区可能有半完成槽，不按普通业务交接清理 |

这五项只在内核合法环境调用。每项的调用时机、OS 操作、参数和返回值说明集中在 [ShadowRuntime 定义](../../../src/interface.rs)旁，不改变五个签名。OS 创建/释放时不持登记锁；完成写回调持登记锁，不能阻塞、重入调度 API 或保留指针。handler 必须在委派前复制 TrapId，完成发布前结清旧 K 引用；后续回调只用编号，不拿旧地址反查新周期。

## 数据结构与所有权

| 对象 | 位置与主要内容 | 交接规则 |
|---|---|---|
| `WaitRegistration` | 本域私有，唯一 WaitKey、结果、原 Waker、在途调用数 | 多源只引用代理；`close` 先关闭，Busy 时不能释放原任务；最终操作另保活 |
| `RequestRecord` | 通信端点持有的本域对象，RequestId、不可变 TaskId/epoch/可选 TrapId 关联、原子阶段及账目责任 | 公开前独立登记；取消与 claim 仲裁。业务完成且账目结清才 settle；不自动提交队列或丢弃失败凭据 |
| `NotificationRegistry` | 每域私有的固定内联 map：serial→(pid, task)，带实例 epoch | 解析到实际访问全程持表锁；关闭与访问串行。退出路径释放状态锁后自动撤销登记，再析构 Task |
| `ReceiveEntry` | VVAR 内联 `(task, data, epoch)` | epoch=0 沿用保活裸指针；非零时 task 字段只编码 serial。陈旧 token 消费丢弃并告警，Busy 保留队头 |
| `TaskId` / `TrapId` / `RequestId` | 标量身份；TaskId=(身份所属 pid, tid)，另带运行时实例解释 | 不等同访问权限/引用计数。K 记录自己的身份和恢复目标；RequestId 与 trap 不一一对应 |
| `UserContinuation` | pid/epoch、目标 TaskId、原用户指针值、栈描述符、原始 PC、优先级、区间判定快照 | 内核不读用户 TCB；区间外栈描述符由库采样，保护区只保留原核恢复权 |
| `ShadowRecord` / `ShadowPool` | OS 分配、内核私有登记链；每核槽、替代槽、恢复退役槽，公共 Free 缓存 | Free→Slot→Bound→Detached/Selected→Restoring→Free；Bound 不能跨核，Detached 唯一发布；旧 TrapId 不复用 |
| `StackHandler::spare_entry` | 每核用户私有的可选空入口描述符 | K 恢复时保留未使用入口；本域 reap 回池，连续 trap 可复用。暂停业务栈不进 retired，也不执行用户方法 |

VVAR 新增每域 `RUNTIME_EPOCH`，接收条目增加 epoch；私有栈池也有布局变化。因此必须成套重建/构造 so、wrapper 和 VVAR，不能继续用旧镜像偏移。所有新登记链、Waker、业务对象均不放进共享区。

## 实际路径与锁序

- 区间内 trap：完整存 K，仍绑定原核；必要处理完成后优先原核恢复。其它核不能领取此 K，本核仍可运行普通内核任务。
- 区间外 trap：先准备替代 K，交出 OS CPU 关联及用户栈描述符，再脱离。未完成时 Blocked，完成后按优先级进入内核队列一次；原核可再进入其它用户任务。
- 选择跳过不合格 K，并计算本核合格优先级参与地址空间比较；不篡改其它核使用的全局摘要。资格检查只 try_lock，避免队列锁→登记锁阻塞完成方。
- 普通内部唤醒持状态锁直接发布本域队列，不重进公开 API 取 K 登记锁。通知解析的顺序为登记锁→状态锁→就绪队列；退出先释放状态锁再关闭登记。
- 恢复前取得唯一领取权、验证实例并准备 OS/TLS 与栈描述符；恢复 K 直到下一次真实 trap_entry 才归缓存。`current_shadow_task` 只读，不能把查询当作已经离开恢复汇编的证据。
- `UserCleanup` 不允许覆盖保护区活跃帧；业务区也须 OS 确认原续体可安全废弃。`Discard` 不跳回用户态，但不代替 OS 的全域停止/资源清理协议。

## 验证与交付边界

统一使用 `python3 scripts/code-check/run-checks.py`，新增用例按功能放 `scripts/code-check/host/` 或共用最小内核。完整入口包含主机、目标编译、生成接口和全部内核专项；不得用模型用例冒充真实用户迁移或完整退出/exec 验收。新增接口未被 OS 接入的部分须单独列出。

## 实施结果

RF-01～RF-09 的库侧对象、区间/身份、选择/交接和本域清理已提供，待用户审核；RF-09 按用户要求合并 Task::tid 并完善接口注释。未修改 StarryOS、依赖来源或正式设计正文。最新日志 `/tmp/vsched2-task-tid-check.log`、`/tmp/vsched2-task-tid-cpu4.log`，QEMU 明细在 `/tmp/vsched2-code-check/`。

| 验证 | 结果与范围 |
|---|---|
| 统一主机测试 | 97 项通过；CPU_NUM=4 另跑同一套，包含区间/身份/安全清理、统一 Task::tid 和真实 x86_64 入口/poll 返回汇编检查；Task/Stack 业务接口仍使用 mock |
| 静态审计、RV64 CPU_NUM=1/4 | 通过；原始状态访问仍受 guard 约束 |
| x86_64 无 OS 接口编译 | 通过；不是 x86 切换路径运行验收 |
| vDSO 与生成 wrapper | RF-09 成套重验通过：Task 第 21 项 tid、无独立身份注册、动态符号/偏移、五项 ShadowRuntime、unsafe 清理签名、入口窗口和 RV64 生成 API |
| C10 QEMU 内核冒烟 | CPU_NUM=1/4 均通过；每次一个活动 hart，增加 RV64 入口汇编实跑，保留原生命周期/idle/timer 回归，不冒充用户迁移验证 |
| retired_stack 专项回归 | CPU_NUM=1/4 的四种 timer→sret→poll 返回分支均通过，未改测试侧去代做生产回收；日志 `/tmp/vsched2-user-scheduler-stack.log` |

### 仍需 OS/受控运行时接入，不能宣布关闭的部分

1. **区间/身份已补齐，待 OS 接入**：RF-06 已在库内维护深度、短入口、poll/Thread/短 API 边界及业务快照；capture 结合最终 ELF 标签自动判定，不再使用调用方猜测的深度/tid。OS 仍须配置完整叶函数 CPU getter、准备实际访问页和保存原始 PC；条件未满足不得启用池化 K。详见[边界补修](user-scheduler-boundaries.md)。
2. **具体 K 和用户身份**：OS 分配独立现场、维护稳定 tid、提供 TLS/内核 per-CPU 重建；库不把用户 Task vtable 调用搬入内核。真实单核管道依赖、全核同时等待及跨核恢复尚待验收。
3. **通信端点责任**：库提供等待代理和请求状态机，不自行改造设备取消/业务队列；端点仍须在公开前保活记录，推进 PendingSharedWake/唯一扣账与最终 I/O 完成。
4. **退出/exec**：RF-07 已补 TaskCleanup 与本域安全 Coroutine 的队列移除/析构/一次性确认。OS 的清理执行流、全域停止、映射/设备引用结清、exec 提交还未接入；Thread/Running 仍走协作取消或进程级停止，`process_drop` 只用于静止关闭。
5. **保留限制**：TODO(Q-087) 固定就绪容量满时 panic；TODO(Q-083) 队头发布进展依赖生产者恢复；TODO(Q-085) 恶意进程强隔离后置，无新增调度唤醒 IPI。

以上是实现/接入/验收边界，不是重新否定已确认方案。正式设计承接仍按 R-016/R-017 等待用户审核后进行。
