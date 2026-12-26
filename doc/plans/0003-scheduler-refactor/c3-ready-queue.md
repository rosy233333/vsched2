---
status: active
applies_to:
  - src/schedule
  - src/current.rs
  - src/api.rs
  - src/main_loop.rs
  - build.rs
  - scripts/code-check
---

# C3：删除事件源，保留 trap 队列

## 范围与依据

基线 `8a93765`。依据 [C0·C3](c0-slices.md#c3删除事件源保留-trapwaitqueue)、[通信设计](../../design/communication.md) I-01、[B2](../../analysis/scheduler-refactor/b2-interface-changes.md) E-01～E-05 和 [trap 设计](../../design/trap.md) Q-071/Q-073。

本片不实施接收队列、K、handler 登记或新调度循环。按 Q-073，C3～C6 不支持 trap 端到端执行；旧 handler 入口明确拒绝，不能在删除事件源后让请求无消费者地等待。正式设计及 C0 计划不改；问题与计划覆盖检查集中到 [实现过程问题记录](实现过程问题记录.md)。

## 接口变更与审核编号

| 编号 | 原内容 | C3 后 | 原因 |
|---|---|---|---|
| C3-01 | sources、EventSourceEntry、EventSource/Vtable | 删除；Scheduler 直接维护 ReadyQueue | 通信移出调度器，任务选择只消费就绪队列 |
| C3-02 | ReadyQueue 经 trait 返回裸指针；队列、位图分步加锁 | 直接 push_task/pop_task/hightest_priority；Scheduler 一把短锁覆盖队列、位图和摘要发布 | 不再需要函数地址翻译；避免旧位图/摘要与实际队列不一致 |
| C3-03 | Scheduler 内含 per-CPU trap 队列及 handler 池 | 内核映射的私有静态 TRAP_WAIT_QUEUES 数组；每项一把锁、一条 FIFO | Q-071；队列不贡献优先级，不产生可运行 handler |
| C3-04 | Pin、自引用和分两次填 sources | Scheduler::init 直接初始化；user_init 保留签名，只确认 process_init 已完成 | 没有自引用；不因兼容空入口再创建 handler |
| C3-05 | trap 入口/旧 handler 依赖事件源取任务 | 普通 trap 在修改状态、栈或发布请求前明确拒绝；旧 handler API 不解引用参数 | Q-073 中间态；C6/C7 再启用完整路径 |
| C3-06 | 配置含 EVENT_SORCE_NUM；验证仅到 C2 | 删除无用配置；复用 C1/C2 mock 和验证入口，增加就绪/trap 队列测试 | 不留半套注册机制，不新增验证框架 |

以上除删除原公开的 EventSource 模块/trait 外，不改变 OS 函数签名；该 trait 的删除本身是预期的不兼容改动，外部若曾实现它也要移除注册代码。内部方法随表调整，不新增 OS 回调。

普通 `run_coroutine`/`run_thread` 的恢复前置条件也改为 Ready：没有事件源后，不能直接领取 Blocked 任务；K 的直接恢复不使用这条路径，仍由 C6/C8 接入。旧事件源专用的内部地址翻译助手已删除，OS 的 UserData trait 签名保留。

## 数据结构与同步

| 结构 | 字段及位置 | 访问与生命周期 |
|---|---|---|
| Scheduler | global_index、Mutex<ReadyQueue>；仍在本域 vDSO 私有数据 | 每域一份；无自引用，不再要求 Pin；入队/出队/摘要发布共用短锁 |
| ReadyQueue | 各优先级 FIFO 数组、u64 位图；空摘要为 LOWEST_PRIORITY + 1 | 由 Scheduler 锁保护；每级容量仍为 READY_QUEUE_SIZE；返回任务的执行权只被领取一次 |
| TrapWaitQueue | Mutex<Deque<TrapItem, TRAP_WAIT_QUEUE_SIZE>> | 私有数组按 cpuid 索引；push/pop 不调用 Task，不更改调度优先级；全 CPU 生命周期 |
| TrapItem | 暂保留 (TrapInfo 引用, 可选内核 Task 引用) | 队列只保存/转交引用，不自动调用 dealloc；is_shadow 与固定 handler 在 C6/C7 补齐 |

锁序为 IRQ 保护 → 任务状态锁（需要时）→ Scheduler 队列锁。取出就绪任务后先释放队列锁，再由恢复路径取得任务状态锁，不能反向嵌套。不会持队列锁跨 poll、resched 或恢复。

本片把原 sources 读锁和各级队列锁简化成一把 Scheduler 短锁，牺牲不同优先级的并行入队，换取队列/位图/摘要的一致交接；不做无锁化。旧每 CPU 进程摘要布局暂保留并在锁内发布；合并成新优先级模型仍是 C8，不能把本片当作接收队列优先级协议已完成。

TRAP_WAIT_QUEUES 是普通静态量，不进入 VVAR；同一二进制在用户映射中可能也有静态副本，但用户路径不访问、不初始化内核队列，不包含内核队列地址。它不意味着内核私有静态量只有一个物理映像。

## 验证与状态

复用 `python3 scripts/code-check/run-checks.py c3`：现有主机测试 + 一次 RISC-V 四核 vdso_only 编译。只补基本 FIFO、优先级、满队列返回、并发领取及 per-CPU trap 存取检查，不运行 OS/QEMU 或完整 vDSO 生成。

2026-12-14 实际结果：

| 检查 | 结果与范围 |
|---|---|
| 复用主机测试 | 13 passed：C1 1 项、C2 8 项、C3 4 项；C3 检查优先级/FIFO/出队后摘要、容量与非法优先级返回、并发领取不重复、两条 trap 队列的独立存取 |
| RISC-V 四核 | CPU_NUM=4，vdso_only，离线 cargo check 通过；run-checks.py c3 退出码 0 |
| C1/C2 复核补充 | check-c2-state-access.py 为 0 problem(s)；只属原始状态访问回归审计，不是 Rust 锁序证明 |
| 差异检查 | git diff --check 通过；变更文件已用固定工具链 rustfmt 格式化 |

编译仍有 unused、旧路径 unreachable 和 Waker/Poll 的 FFI 布局警告，不通过扩大修改范围来清除。未重跑完整构建矩阵、vDSO 生成或 OS/QEMU；普通 trap 的拒绝入口只做代码走查，没有执行中断测试。

本片完成只表示 C3 库内变更完成，不能证明 trap/K/跨进程唤醒或新调度循环已实现。保留 active 等待用户审核；不更新正式 C0/Q 台账，不提交或打 tag。跨阶段问题和计划覆盖缺口以统一问题记录为准。
