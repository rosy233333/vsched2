# 代码验证入口

代码测试、构建校验和文档检查的实际脚本统一放在这里。根 scripts 下两个 check-*.py 仅兼容旧命令，export-drawio.py 是生成工具，不是测试脚本。

| 文件 | 用途 |
|---|---|
| run-checks.py | C1～C10 共用入口；默认仅主机测试和 RISC-V 四核编译；--full 增加旧矩阵/审计，--vdso 增加完整生成验证；C8～C10 的 --kernel-smoke 复用最小 QEMU 内核 |
| c1-irq-tests.rs | C1 IRQ mock；由 src/irq.rs 的 cfg(test) 加载 |
| c2-task-tests.rs | C2 接口/状态锁/通知竞态测试；由 src/lib.rs 的 cfg(test) 加载 |
| c3-queue-tests.rs | 复用 C2 mock，检查就绪队列优先级/FIFO/容量/并发领取与 trap 队列隔离 |
| c4-stack-tests.rs | 复用库内测试入口和 vtable 机制，检查两核/两域独立锁与栈槽、预保存栈交接、池满释放与复用；不切换真实 sp |
| c5-receive-tests.rs | 接收队列 FIFO/容量/序号复用、不透明任务投递、单消费者交接、多生产者及摘要竞争；C2 mock 中另有提前/延后唤醒交接走查 |
| c5-shared-tests.rs | 共享等待/消息计数、提前通知与并发登记、满接收队列重试、在途禁止回收、共享锁忙时不等待；由 shared_queue 的 cfg(test) 加载 |
| c6-shadow-tests.rs | 复用 C2 mock，检查 K 私有登记/去重、用户身份不透明交接、trap 状态与条目、跨线程完成/一次恢复及待回收栈槽；不执行真实 trap/sret |
| c7-trap-tests.rs | 复用 C2 mock，检查固定 handler 登记/队列绑定、提前和并发唤醒、pid 规则、0/1/-1 消费责任、K 不入队和普通完成一次入队 |
| c8-loop-tests.rs | 复用 C2 mock，直接调用 main_loop 的交接/搬运/K 范围函数及进程摘要选择：让权/退出、接收数据/提前唤醒、共享计数分流；C4 测试补入口标量交接和延迟回收 |
| c9-idle-tests.rs | 复用同一 mock，检查 per-CPU 唯一登记/非法对象、idle 让权留槽/中断不入队、K 范围和睡眠前最终复查 |
| c10-lifecycle-tests.rs | 复用 C2 mock，6 项检查隐藏预留/发布/注销/复用、并发分配、主次核顺序、重复构造及活跃引用残留；不模拟 OS 强制取消 |
| c8-kernel-smoke/ | 独立静态链接测试内核，执行实际 S 态、调度循环、RV64 线程保存/恢复和栈上数据检查；不修改 OS 仓，不验证用户映射、动态 vDSO 加载或真实多核 |
| check-c2-state-access.py | C2 原始状态访问与旧接口回归审计；不是 Rust 语义证明 |
| c1-vdso-check/ | 独立 vDSO 生成器，供各阶段共用；与主仓 helper 一起固定到原上游 rosy233333 的 dca791d（已合并 PR #16） |
| check-c2-vdso.py | 复核 Task 注册顺序与动态 ELF/wrapper 偏移；--c5 检查两个 unsafe 接口；--c6 检查 K API 和内部恢复符号；--c7 检查固定 handler/完成 API 及三项 TrapInfo vtable |
| check-doc-links.py、check-drawio-png.py | 文档链接与 staged 图同步校验 |

运行：

```bash
python3 scripts/code-check/run-checks.py c10
```

默认复用原有测试和编译目录。主机测试覆盖状态交接、提前/重复唤醒、接口参数、队列、栈池、K 槽、handler、C8 循环核心、C9 idle 和 C10 生命周期；RISC-V 编译检查共享代码及导出函数。不默认运行 vDSO 链接、QEMU 或全仓文档扫描。c2～c10 均运行当前所有库内测试，名称不表示回退到历史代码。完整用户/trap 仍须 OS 按新入口和独立现场契约联调。

需要扩大检查范围时再加 `--full`（静态审计、单核 RISC-V、x86 接口）或 `--vdso`（链接和生成 wrapper）；两者可组合。c5～c8 的 `--vdso` 还编译生成 API；C8 额外核对 Context 两项/Stack 四项及用户调度入口。新增 `--kernel-smoke` 可与上述组合：分别按 CPU_NUM=1/4 编译，QEMU 均只启动一个 hart，检查 PASS 文本；前者覆盖借栈、后者覆盖多核配置的先离栈分支，不宣称多 hart 并发正确。

C9 同样复用 --vdso 检查新 idle 导出和生成 API。`c9 --kernel-smoke` 给 c8-kernel-smoke 启用 c9-idle 功能：首次 Thread、最终复查撤销睡眠、idle 主动让权/恢复、两次真实定时 trap/handler/sret 及工作选择。默认不启用该功能，原 C8 路径仍可回归；不另建测试 OS 仓。

C10 的 --vdso 继续检查五个生命周期 API 的原签名及偏移；`c10 --kernel-smoke` 启用 c10-lifecycle，先以测试 UserData 别名执行 process_init → user_init 两次 → process_drop，核对无用户栈提前分配、当前任务不变、VSpace 登记引用只释放一次，再继续 C9 idle 场景。该别名不是实际用户页表，副核启动顺序只由主机辅助结构测试覆盖。

默认输出到 /tmp/vsched2-code-check；需要已安装工具链和缓存依赖。--vdso 的 PATH 需包含 riscv64-linux-musl-ld。默认测试只证明列出的库内行为；可选内核冒烟额外验证一条真实内核切换路径，仍不代替 OS 适配、用户/内核双映射和多核并发验收。c1 子命令在当前代码上筛选 IRQ 测试，不回退到历史 C1 代码。文档检查脚本仍可单独运行。
