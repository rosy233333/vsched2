---
status: active
applies_to:
  - src/api.rs
  - src/interface.rs
  - src/trap_handler.rs
  - src/current.rs
  - src/main_loop.rs
---

# C7：固定 handler 与 trap 完成发布

## 范围与依据

落实 [C0 C7](c0-slices.md#c7handler-与子服务任务)、[trap 设计](../../design/trap.md)和[handler 流程](../../design/scheduling-loop/design.md#trap_handler独立任务非调度循环)。不改正式设计，不修改 OS。C6 栈交接 R-002 和 C8 的 K 选择仍未完成，因此不解除普通 trap 的运行保护，不把本次局部实现写成 S2 通过。

## 接口变更表（编码前登记）

| 编号 | 旧 | 新 | 依据与约束 |
|---|---|---|---|
| C7-01 | 无固定 handler 登记 | register_trap_handler(cpu_id: usize, task: *mut ()) -> bool | Q-070；每 CPU 唯一，内核私有登记。OS 提供有效、未入队、无并发使用的内核任务，保活到 CPU 下线；非法/重复登记返回 false |
| C7-02 | 动态 new_handler | 删除 TrapInfo::new_handler | OS 创建任务；旧等待上下文不再借用该工厂，C9 前不支持旧 WFI 路径 |
| C7-03 | trap_handler(scheduler) 占位 | 保留 trap_handler(_reserved: *const ()) 的 C ABI，参数不使用；以当前任务身份查登记 CPU，始终消费其固定队列 | 不把迁移后的 cpu_id 当作队列归属；不引入新的 OS trait |
| C7-04 | 无完成 API | complete_trap(task: *const (), is_shadow: bool) -> bool | Q-078；K 只置 Ready，普通内核任务置 Ready 并入队；有效指针、一次完成及存活期由 OS 保证 |
| C7-05 | 空队列无等待衔接 | handler 状态锁内检查队列并准备 JustBlock；生产者发布后以同一状态锁通知 | 复用提前唤醒的 Yield 交接；只有 Blocked→Ready 时设置 pid/入队 |
| C7-06 | handle 返回值未接线 | 0：handler 释放 TrapInfo 并完成原任务；1：handler 释放原请求，完成责任交子任务；-1/未知值：释放后 panic | Q-056/Q-075/B2 R-04；所有 handle/释放/恢复调用均不持队列锁或任务状态锁 |
| C7-09 | 登记成功后才在首次唤醒暴露非法优先级 | 登记时拒绝超出 HIGHEST_PRIORITY..=LOWEST_PRIORITY 的任务，失败不改任务/槽位 | 沿用 ReadyQueue 的既有优先级范围和 Q-070 的非法登记返回 false；不改公开签名 |
| C7-10 | 登记只接受初始 Thread | 接受 Thread 或 Coroutine；Coroutine 必须是调用同步 trap_handler 的 Future 包装，初始 Trap 仍拒绝 | task-model“任务上下文”及 1af1c07 的同步函数包装规则；队列空时仍走 resched 保存 Thread，不新增异步 handler ABI |
| C7-11 | push_task/Waker 的调用前提不完整 | 在源码注释中明确单一发布权、Waker 本域调用；跨进程用户通知走接收队列，用户到内核仍经 OS 授权/中介 | task-model I-03/I-04、D-007、cross-process-wake I-01；不新增去重表，不重复取得调用方已持有的任务锁，不放开 pid=0 |

## 数据结构与所有权

新增内核私有 `TrapHandlers<CPU_NUM>`：固定原子任务指针数组及仅登记使用的锁。队列仍为既有 per-CPU `TrapWaitQueue`，不进入 VVAR，也不恢复事件源。登记时将 handler 置 Blocked；接受初始 Thread 或 Coroutine，优先级须在就绪队列合法范围，不接受初始 Trap 或正在运行/退出的任务。首次运行和后续恢复保持关中断（Q-021）。

同步入口直接使用 trap_handler；仅提供 Future 创建入口的 OS 可用 async 块调用该同步函数。第一次 poll 进入 handler 的同步循环，队列空时调用 resched，OS 保存为 Thread；以后恢复的是该函数栈，不重新 poll 同一个在途 Future。这是既有“协程可保存为 Thread”的路径，仍依赖 C8 的栈/恢复和 OS 联调；不是新增一个返回 Pending 的 handler。

等待的锁序为 handler 状态锁→trap 队列锁；生产者先提交并释放原任务/队列锁，再唤醒 handler。Ready 发布沿用状态锁→就绪队列锁；消费者出队后再取状态锁。不持锁跨 handle、resched、上下文恢复或 dealloc。

`TrapItem` 的消费权只有一份。沿用 B2 R-04：handle 返回后，handler 恰好调用一次 TrapInfo::dealloc。返回 0 时先释放 TrapInfo，再发布 Ready，避免原任务恢复/退出后 handler 又访问关联请求。返回 1 时 OS 必须在 handle 内复制/移走子任务所需数据，不能让子任务继续借用即将释放的原 TrapInfo；handler 不再访问原任务。子任务可提前完成，所以原 TrapInfo 的 dealloc 也不能依赖已交出的原任务指针。子服务任务释放不再需要的请求数据、写完结果后调用 complete_trap；调用之后不再使用原任务指针。返回失败时释放请求后暂按设计 panic。

complete_trap 在目标状态锁内只接受 Blocked→Ready，检查 is_shadow 与私有 K 登记一致；结果必须由处理方先写完。重复/Exited 返回 false 只覆盖仍有效对象的当前状态检查，不提供跨请求的旧凭据识别。禁止旧完成在任务下一次 Blocked 后再次调用；不新增请求管理层。

跨 vspace、耗时和阻塞的判断/子任务创建留给 OS 的 TrapInfo::handle。子任务从创建起属于目标 vspace，不切 vspace，不访问 trap 队列；handler 处理期间不得阻塞，不反向等待暂停的用户执行流。

## 验证与审核

注释统一使用 C7-xx。复用 scripts/code-check 的 Task/TrapInfo mock、状态检查和 vDSO 检查，覆盖登记、固定队列绑定、提前/并发唤醒、pid 更新、0/1/-1 责任和完成只入队一次。检查删除 new_handler 后的三项 TrapInfo vtable 及新增导出。测试不执行真实 resched/sret，不替代 C8/OS 运行验收。

初次 C7 验证通过：47 项主机测试（原 39 项，新增 C7 的 8 项）、CPU_NUM=4 RISC-V 编译、完整 vDSO 链接、C5/C6/C7 导出/偏移和生成 API 编译；状态/action 静态审计 0 problem(s)。本轮复核后复用 `run-checks.py c7`：49 项主机测试、CPU_NUM=4 RISC-V 编译通过；状态/action 审计仍为 0 problem(s)，`git diff --check` 通过。没有新增 ABI，本轮未重复完整 vDSO 链接。

新增两项测试分别覆盖非法优先级登记失败无副作用、Future 初态的登记/唤醒/等待衔接；mock 不执行真实的 Coroutine→Thread 保存、切栈或 sret。仍有既有 unused/FFI 警告，未扩大处理范围。文档链接检查仍有 6 项既有 async-os 跨仓目标缺失，本轮未新增断链。未解决问题统一维护在[实现过程问题记录](实现过程问题记录.md)，不逐过程追加。

## 本轮审核结论与运行限制

按 handler 图逐项核对：固定队列→空时等待→handle 分流→K 只置 Ready/普通任务入队→继续取请求，已落实为库内代码；跨 vspace 的判断和子任务创建仍由 OS 实现，不在库中调用 switch_vspace。handler 运行期间只在队列空时 resched，不因普通请求阻塞。handler 的数量由登记数组限制，但 OS 是否真的登记齐全、初始线程栈/入口和硬件中断状态仍须联调验证。

本轮不关闭 R-002/R-006/R-008/R-018：普通 trap 入口在任何任务/队列/栈变更前仍拒绝运行，已接上其内部的固定 handler 唤醒点；只有 C8 选择与栈交接具备后才能开放。旧等待分支不再有动态工厂提供对象，C9 idle 接入前明确拒绝，最小纯内核测试应保留可运行任务。handle 返回 1 的实际复制/移交、子任务提前完成及最终回收由 OS 验证，测试只覆盖库内“不重复完成”的分支，不声称已执行跨 vspace 服务。

接口重建注意：TrapInfo vtable 从四项变成三项，OS 必须连同生成 wrapper/so 重建；不能只更新库源码后沿用旧注册表。register_trap_handler 仅登记，不创建线程；首次 trap 前必须完成全部目标 CPU 的登记。

代码注释索引：C7-01 登记/私有数据，C7-02 删除工厂及旧等待保护，C7-03 线程入口/固定队列/IRQ，C7-04 完成发布，C7-05 等待与提前唤醒，C7-06 请求消费/释放，C7-07 trap 接线与运行门禁，C7-08 复用验证，C7-09 登记优先级校验，C7-10 同步函数的 Future 包装入口，C7-11 就绪发布权与 Waker 调用域。旧 main_loop、栈和等待代码未大段删除。未改 OS、未提交、未打 tag。
