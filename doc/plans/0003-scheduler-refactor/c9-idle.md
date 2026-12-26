---
status: active
applies_to:
  - src/idle.rs
  - src/main_loop.rs
  - src/current.rs
  - src/api.rs
  - src/arch
  - scripts/code-check
---

# C9：per-CPU idle 登记、等待与恢复

## 范围与依据

按 [C0 C9](c0-slices.md)、[D-006](../../decisions/0006-idle-task-ownership.md)、[同步、中断与 idle](../../design/concurrency-and-idle.md) I-03～I-05 实施。保留本轮 per-CPU K 规则，不实现下一轮 K 脱离；不修改 OS 仓和正式设计。

## 接口与结构变更（编码前登记）

| 编号 | 原 | 本次修改与原因 |
|---|---|---|
| C9-01 | 无 idle 登记 | 新增 register_idle_task(cpu_id, task) -> bool；内核私有 per-CPU IdleTasks，只接受 OS 创建的 pid=0、Ready/Thread 内核任务，唯一且不与 K/handler 重叠。保活到 CPU 下线，无注销 |
| C9-02 | 空系统 panic | kschedule 保留 K 优先及 Blocked 仅选内核的规则，无合格工作时选本核 idle；不入普通队列、不贡献优先级 |
| C9-03 | 无 idle 入口 | 新增 pub extern C idle_entry() -> !；首次 Thread 由 OS 启动包装进入，沿用 resume_current_thread。保存现场后主动让权只回本核槽，不进入普通阻塞/就绪队列 |
| C9-04 | idle trap 会按普通任务发布 | 外部中断仍捕获独立 TrapInfo，但 idle Ready 留在本核；内部完成及公开入队/唤醒路径拒绝将 idle 当普通任务发布 |
| C9-05 | 旧等待上下文在 VVAR 中 | 删除 SCHEDULER_WAIT_CONTEXT；idle 指针保留在内核私有数据，VVAR 只保留睡眠标量。必须成套重建映射及生成物 |
| C9-06 | RISC-V 先开中断再 WFI | 最终复查及 WFI 时关闭 SIE，保持定时源使能；WFI 返回后短暂允许派发再关中断复查。x86 使用 sti/ hlt/ cli 的连续序列。无锁等待，不新增 IPI |
| C9-07 | 仅 C8 内核冒烟 | 主机检查登记、特殊交接、复查竞态和选择范围；扩展同一最小内核，以功能开关验证首次 idle、定时 trap、不入队、sret 恢复、再次定时唤醒工作；仍只一个 hart |

## 所有权与 OS 前提

- OS 创建 idle 的 Thread 上下文和合法内核栈，首次启动包装先在实际任务栈上调用 resume_current_thread，再进入 idle_entry。这里不增加 Task/Stack/Irq vtable 项。
- idle 始终属于登记 CPU、pid=0；不允许业务阻塞、退出、销毁或迁移。登记与 K/handler 登记在启动阶段串行完成；不能并发登记同一对象的不同角色。
- 普通内核 trap 保存完整独立现场和原执行栈到 idle TCB；TrapInfo 必须持有独立快照，不能借用随后会被再次保存的 TCB 字段。恢复时由 OS restore_trap_context 执行 sret/iret。
- 睡眠登记后最后复查 K、可运行任务和允许的接收摘要，所有锁释放后才硬件等待。提交方不发送 IPI；最后检查后新发布的工作依赖仍有效的周期时钟再次唤醒。无定时源时不承诺通知可唤醒，不能把重复检查说成通知机制。
- K Blocked 下等待用户任务的循环依赖不因 idle 而解决；下一轮 K 脱离另行设计。

## 主要数据结构与必要前置修正

IdleTasks 内联保存 [AtomicPtr<()>; CPU_NUM] 和仅用于启动登记的锁，位于内核私有映射；运行时只由本核选择自己的 idle。它不在 VVAR 中，不包含动态队列，也不取得 Task 的析构权。Ready 不代表普通入队，Running 表示当前 CPU 正在使用其栈或等待。

本次删除 VVAR 的旧等待槽，新增的只是内核私有登记表；IS_SLEEPING 仍是跨域可见的标量，不承载内核对象。OS 按新的 VvarData 大小和全部偏移重建，不能只替换 so。

C9 接入前一并修正三处已有衔接：RISC-V 等待指令的开中断顺序；固定 handler 自定义 resched 返回后先回收已离栈资源（不打开 IRQ）；公开 push_task 明确拒绝 K/idle，避免仅靠注释防止特殊任务入普通队列。登记接口也互查 K/handler/idle 的身份，启动阶段需串行登记。

## 验证与交付

复用 run-checks.py c9；默认主机测试及一次 RV64 编译，按需 --vdso --kernel-smoke。编号注释沿用 C9-xx。实施问题统一维护在 [实现过程问题记录](实现过程问题记录.md)，正式设计及跨仓契约待审核后同步。

`python3 scripts/code-check/run-checks.py c9 --vdso --kernel-smoke` 已通过：60 项累计主机测试（新增 4 项 C9 测试）、CPU_NUM=4 RV64 编译、完整 vDSO 链接、两个 idle 导出/生成 wrapper 偏移及生成 API 编译。状态访问审计 0 问题，git diff --check 通过。

另行复用 c8 --kernel-smoke，原 C8 协作式路径在 CPU_NUM=1/4 均回归通过。x86_64 的 vdso_only 编译通过，尚无运行验收，预保存栈平台适配仍由 OS 完成。计划目录链接检查仅剩 6 处原有 async-os 跨仓目标缺失，没有新增内部失效链接。

同一最小测试内核启用 c9-idle 开关，CPU_NUM=1/4 两次均只有一个活动 hart，实际顺序为：首次 idle Thread 启动→最终复查前发布 B→撤销睡眠、idle 让权但不入队→B 停车→恢复 idle Thread→WFI→定时 trap 保存到 idle 独立现场→固定 handler→sret 恢复 idle→再次 WFI/定时中断→发布 A→运行 A 并输出 PASS。测试 OS 自己提供预保存、完整整数寄存器和 sepc/sstatus 的保存恢复，不把该布局当作库 ABI。

仍未证明真实多 hart 并发、K 跨核完成、用户映射、所有外部中断平台或动态 .so 运行；平台必须保持时钟唤醒源有效。测试为 idle/handler 分别准备栈，是一种合法适配，不意味着设计要求 idle 必须独占新分配栈。无可运行工作且未登记 idle 仍明确拒绝，不回退旧等待容器。
