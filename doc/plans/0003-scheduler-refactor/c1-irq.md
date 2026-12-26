---
status: active
applies_to:
  - src/interface.rs
  - src/irq.rs
  - src/api.rs
  - src/main_loop.rs
  - src/schedule/trap_wait_queue.rs
  - src/block_and_wake/waker.rs
  - Cargo.toml
---

# C1：IRQ 接口实施记录

> 本文保留 C1 首轮实施与验证经过，不代表当前仅完成 C1。2026-12-14 已复查 C1/C2，阶段进展、剩余问题及复核依据统一见 [实现过程问题记录](实现过程问题记录.md)。

## 基线与范围

基线为 `884115f`。实现依据是 [IRQ 设计](../../design/irq-interface.md) 和 [C0 的 C1](c0-slices.md#c1irq-interface-与共享代码替换)，不是旧代码的行为。只实施 C1，不开始 C2，不修改 OS 仓、不创建发布 tag。

## 本次整理与同步

- 已在补充审核注释、撤回既有文档改动后执行 `git pull --ff-only`，从 `884115f` 快进到 `4c17599`；随后恢复 C1 工作区，没有冲突。上游仅修改文档，未改代码。
- 学长新增正式 Q-076：state/set_state/set_action 自身不加锁，调用方需持有状态锁；无锁路径审计列入 C2/C10。全部保留学长的原文，不在本次修改正式设计或问题台账。
- C1 只提供 IRQ 控制，不能替代跨核状态锁。当前任务的 action 修改、trap/恢复入口等旧路径仍需 C2 审计；不能在本次直接加一把跨 resched 的锁，也不能据 mock 测试宣称并发问题已解决。
- 本地问题使用“候选-xx”，与学长的正式 Q 编号分离；结构说明集中在本文。同步前备份 stash 保留，便于审核追溯。

## 审核约定

代码各改动点使用 `C1 审核：` 注释，说明修改原因或范围，并引用设计章节。Cargo.lock 由 Cargo 自动更新，依赖删除原因写在 Cargo.toml，不向自动生成文件插入人工注释。待确认问题现已统一迁到同级 [实现过程问题记录](实现过程问题记录.md)，不预占正式 Q 编号，也不自动修改设计。

## 修改

- 新增 Irq vtable；Task 的 IRQ state 只使用 usize；移除 vsched2 对 kernel_guard 的直接依赖。
- 调度循环、线程主动让权和 handler 通过 Irq 接口保存/恢复。
- 按既定 Q-050/Q-055 约定，在短入队/per-CPU/唤醒接口中加入局部保护，且在获取任务状态锁前保护 Waker；C10 仍需做整体初始化与审计收尾。
- 用户共用的线程/协程路径不再执行内核 CSR 断言；不增加新的架构查询接口。
- 新增 mock 单元测试和独立 vDSO 验证入口。结构、保护范围及适配前提见下文。

## 数据结构与保护范围

| 结构 | 内容和位置 | 使用约定 |
|---|---|---|
| `Irq_TABLE` | trait_interface 生成的 `LazyInit<[usize; 2]>`；依次为 disable/restore，放在 vDSO 私有数据区 | 各域首次使用前初始化一次；共享同一映射的 CPU 不重复初始化 |
| `IrqGuard` | 局部栈上的 `state: usize` 与零大小 `PhantomData<*mut ()>` | 不可 Send/Sync；创建时 disable，作用域退出时原样 restore；不跨任务切换/await/非局部跳转 |
| TCB IRQ state | OS 提供存储，`Task::set/get_irq_state` 改用 usize | 库不解释状态位；保存值只能交回同一域的实现 |

本片没有改动 TCB、队列、栈池或 VVAR 布局。新增 vtable 会改变生成物入口表，必须成套重建 `.so` 和 wrapper，不能手改旧偏移。

| 路径 | 本次修改与限制 |
|---|---|
| 入队、当前任务/地址空间、取栈、队列查询/释放/唤醒 | 访问 per-CPU 数据或取锁前建立局部 guard；先释放队列/任务锁，再恢复 IRQ |
| yield/exit/block 的 poll | 只保护本次短调用，返回前恢复 IRQ；真正切换由调度循环处理 |
| Waker | guard 在任务状态锁之前；不改唤醒状态机及引用模型 |
| 线程 yield/block/exit | 显式 disable 并保存到任务；yield/block 恢复运行后 restore，exit 不依赖析构 |
| 协程循环 | poll 前 restore，poll 返回后 disable 并保存，再交接状态和队列 |
| handler | 显式 disable，不依赖不返回路径上的 guard 析构；不改 handler 调度逻辑 |
| CSR 断言 | 用户共用路径不直接读取 sstatus；只保留确定为内核的 trap/等待路径检查 |

guard 只保护本核，不能替代跨核锁；用户态实现为 no-op，不能代替后续影子任务与可重入机制。`take_current_stack` 的整个保存/换栈过程、`set_current_task_ptr` 的跨调用身份交接，仍需调用方保护。

## 验证入口

本机没有计划中的 sibling `vdso_builder`。独立入口固定使用与 vsched2 一致的 `vdso_crate_template@5ed6e9c`，输出到 /tmp，不覆盖 OS 生成物。wrapper 复用源码锁文件，避免离线解析拒绝已撤回的 spin 版本；不修改业务依赖版本。构建器会打印子进程环境，因此下面使用最小环境：

```bash
cargo +nightly-2025-12-12 test --offline --locked --lib --target x86_64-unknown-linux-gnu --target-dir /tmp/vsched2-c1-tests
CPU_NUM=1 cargo +nightly-2025-12-12 check --offline --locked --lib --target riscv64gc-unknown-none-elf --features vdso_only --target-dir /tmp/vsched2-c1-check
CPU_NUM=4 cargo +nightly-2025-12-12 check --offline --locked --lib --target riscv64gc-unknown-none-elf --features vdso_only --target-dir /tmp/vsched2-c1-check
env -i HOME="$HOME" PATH="$PATH" CPU_NUM=4 cargo +nightly-2025-12-12 run --offline --locked --manifest-path scripts/code-check/c1-vdso-check/Cargo.toml --target-dir /tmp/vsched2-c1-build-tool -- /tmp/vsched2-c1-vdso-cpu4
```

PATH 需能找到 `riscv64-linux-musl-ld`。本机该链接器在沙箱中被 SIGSYS 终止，获得批准后在沙箱外离线构建成功；这不是业务代码编译错误。

## 实际结果（2026-12-12）

| 检查 | 结果与范围 |
|---|---|
| IRQ mock 单元测试 | 1 passed；覆盖不透明状态原样传递、嵌套、原本关闭、提前返回和用户 no-op |
| RISC-V vdso_only | CPU_NUM=1、4 均通过 cargo check；四核生成配置已核对 |
| x86_64 接口构建 | 不启用 vdso_only 的 no_std cargo check 通过；不代表 x86 调度循环已实现 |
| 完整 vDSO | 四核 release 构建、链接和 wrapper 生成通过；新增 init_vtable_Irq 导出且有两个注册参数 |
| 共享入口复核 | thread_entry/run_coroutine/run_thread 移除直接内核 IRQ 断言；局部反汇编检查无 CSR 指令，IRQ 操作经 vtable 调用 |
| 格式与链接 | touched Rust 文件 rustfmt --check、git diff --check 通过；design/reference 链接 0 错误；全仓 35 处既有断链，无新增 |

编译仍有旧实现的 unused/unreachable/FFI 等警告，本片不将“可编译”解释为旧调度逻辑已正确。未运行 OS/QEMU 或真实双特权级测试。

## 首轮状态（历史记录）

库侧 C1 修改与上述验证已完成，切片仍保持 active，等待用户审核及外部验收；C2+ 未开始。数据结构没有大范围调整，说明集中在本文，不更新正式设计或计划状态。

交接时还需：

- OS/runtime 实现内核 save/disable/restore 与用户 no-op，分别在首次调度 API 前注册；内核共享实例只初始化一次，不在每个 CPU 重复初始化同一张表。
- 升级时一起替换重新生成的 .so 和 wrapper，不能复用旧符号偏移；核对 Task 的 usize IRQ state 与恢复汇编约定。
- 在真实用户/内核映射上验证 no-op、嵌套恢复、线程 resched 和协程 poll 前后的 IRQ 状态。
- 用户审核通过后，再按要求更新正式文档和版本记录；本次未提交、打 tag 或推送，不宣称 S0 已通过。
