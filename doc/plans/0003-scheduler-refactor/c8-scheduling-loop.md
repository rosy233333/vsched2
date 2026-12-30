---
status: active
applies_to:
  - src/main_loop.rs
  - src/arch
  - src/stack
  - src/interface.rs
  - scripts/code-check
---

# C8：调度循环、栈交接与进程选择

## 范围与依据

按 [C0 C8](c0-slices.md)、[调度循环](../../design/scheduling-loop/design.md)、[任务模型](../../design/task-model/design.md)及本次确认的 R-001/R-002/R-008/R-014 约定实施。不重写正式设计，不修改 OS 仓，不提前实现 C9 idle 或 C10 强制退出协议。旧大段实现移入 src/legacy，仅供对照，不参与编译。

先提供同地址空间纯内核协作式闭环，再接 K 和用户选择。C8 对外接口成套交付；局部测试、真实内核冒烟与完整用户/多核联调分开报告。

## 接口与结构变更表（编码前登记）

| 编号 | 原 | 本次修改、理由与依据 |
|---|---|---|
| C8-01 | 内核可从用户就绪队列取任务，用户预写 CURRENT_VSPACE | 内核只选进程和内核任务，用户只选本域任务；CURRENT_VSPACE 在实际页表切换后维护。循环 I-02/Q-013 |
| C8-02 | ProcessInfo.highest_prio 为 CPU 数组 | 改为每进程一个就绪摘要；综合优先级即时取就绪/接收摘要的较高者，不用旧快照覆盖并发发布。Q-067 |
| C8-03 | uschedule 未消费接收队列 | 有界领取、写本域 TCB、状态/action 交接、发布；消费权不跨 poll/切换，队头未发布不自旋。通信 I-05/R-011 |
| C8-04 | 管理字段变化被当成切栈，提前回收 | 实际切到安全栈后才发布/释放；恢复前的活动空栈暂存本域 per-CPU retired 槽，进入新栈后回收。单核允许借用已保存线程栈，但退出先离栈。Q-016 |
| C8-05 | 跳板从编译器栈帧猜 ra/fp | 新非返回汇编切栈入口只接收 sp 和续行函数，不依赖 Rust 序言布局；旧实现保留，不再接线 |
| C8-06 | into_user 进入 run_task；保留 into_user_context | into_user(ustack) 签名不变，进入新增 raw_uschedule 第 1 步；删除 Context::into_user_context，停用旧 utok_schedule/krun_utask。Q-064 |
| C8-07 | 用户池空时在内核调用普通 Stack::alloc | 保留用户栈池与懒分配；新增 Stack::alloc_user() -> UserStack，仅内核在目标地址空间调用，OS 最少供应一条用户栈。既有 alloc 无目标域且返回私有对象指针，不能安全复用。其余用户栈由用户 alloc 扩充 |
| C8-08 | 内核解引用用户池内 Stack 指针 | StackHandler 新增内联 entry_stack（UserStack { object: usize, sp: usize }）；它是同一栈池的入口交接槽。内核只读写标量，用户到达后接管本域对象；离开时可归还已不需保存的空调度栈，不跨域执行用户 vtable |
| C8-09 | K 必须拥有独立于调度栈的 thread_stack | trap 入口将完整现场独立存入 K，清除临时帧依赖；当前内核栈仅作恢复载体，不要求 K.thread_stack 或异栈。K Running=无活跃 trap，保存后才 Blocked；未保存的 K 不被执行。R-002 |
| C8-10 | Thread 的 IRQ 恢复点不完整 | 保留 yield/block/park 返回包装，新增 resume_current_thread() 供首次线程启动包装调用，先回收已离栈资源再按保存值恢复 IRQ；OS restore_thread_context 保持关闭。Trap 仍由最终返回指令恢复 |
| C8-11 | 普通许可与共享消息计数混用 | 沿用 C5 分流：本地 block 消费许可，共享 park 不扣消息、处理后 consume；首通知 -1→1。R-014，不改变共享 API |
| C8-12 | 只有 mock/编译检查 | 复用统一脚本，增加实际选择/搬运/交接测试及可选 RISC-V QEMU 内核冒烟；不新增 OS 依赖 |

Stack vtable 新增一项，Context 删除一项，VvarData 布局随摘要改变；必须重建 so、wrapper 和 OS 注册表，不能混用旧生成物。新增 alloc_user 回调返回的 object 是目标用户域中的 Stack 对象地址，sp 是目标用户栈顶；失败返回双零。OS 负责映射和正确分配域，不调用用户代码，不持用户栈池锁等待分配。内核不释放该用户对象；池满回收在用户侧完成。

## 关键约定

- process_init 只初始化空用户栈池，不批量分配；首次进入某 CPU 用户调度器且无可复用栈时才调用 alloc_user。用户离开前交接空栈以供下一次进入；保存为 Thread 的栈不能用于入口。
- trap 临时保存完成后，K/普通内核 TCB 拥有独立完整现场；本轮用户 K 不借用原预保存帧。普通内核任务原执行栈仍归保存上下文，不能当空栈回收。
- retired 槽是私有数据，不放 VVAR；仅存一条已安排离栈但尚未回收的空栈。进入恢复包装、切栈后的续行或下一次内核 trap 后回收，绝不在旧栈上释放它。
- C9 前空队列明确拒绝旧 WFI 路径；最小用例保留可运行任务。缺失 K/handler 登记时拒绝进入用户态，但不阻止纯内核协作式路径。
- 共享消息计数只表示已通知、尚未消费确认的请求，不等于业务队列瞬时长度。失败投递只重投、不重复记账，通信取消仍属 R-015。

## 主要数据结构与 OS 交接

| 结构 | 本次表示与所有权 |
|---|---|
| ProcessInfo.highest_prio | 一个 AtomicIsize，就绪队列锁内更新；综合优先级临时取该值与接收摘要的 min，扫描所有有效 pid，不读异域 Scheduler |
| UserStack | repr(C) 的 object/sp 两个 usize；不是可复制的所有权凭据。object 是用户域 Stack 实现的地址，内核不解引用；用户入场后核验 base 并接管 |
| StackHandler.entry_stack | 内联 Option<UserStack>；内核只访问本字段，用户退出时交接可复用空栈、下次入场时取走。不是新增共享 VVAR 或独立注册表 |
| StackHandler.retired_stack | 本域私有单槽，保存尚未实际离开的空调度栈；恢复包装、下一次安全切栈续行或内核 trap 后消费。不会在池中同时发布 |
| ShadowTasks | 登记只检查有效内核容器/唯一性并设置 Running；真正保存后 begin 检查 Trap。过渡 CURRENT_TASK 可为空，K 保留并恢复原始身份，不修改用户 TCB |

OS 必须一并适配：Stack 新 alloc_user 返回合法目标用户对象/映射，Context::into_user 返回到 raw_uschedule，Thread 恢复保持关中断并在首次启动包装调用 resume_current_thread，完整 trap 现场独立保存在 K/内核任务。Coroutine 内部调用 resched 后，恢复的是原在途 poll；该 poll 正常返回时，OS 清除临时 Thread 栈所有权并报告 Coroutine，将活动栈交回调度循环，不自行释放。

当前 K 恢复以实际内核调度栈为恢复载体；不再要求独立的 K.thread_stack，避免复制完整现场后还把原临时帧栈当作 K 独占栈。普通内核 Trap 仍保留其原执行栈，恢复后由后续安全点回收其它已离栈资源。

## 验证与交付

后续审查发现的 trap 恢复后 poll 返回回收缺口，已按确定安全点补修；修改、路径检查和专项验证见 [C8 延迟栈回收补修](c8-stack-followups.md)。下文数字是本阶段原验证结果，不包含补修用例。

沿用 scripts/code-check/run-checks.py，代码使用 C8-xx 注释。统一未解决项仍见 [问题记录](实现过程问题记录.md)。正式 design/decisions/OS 契约不随编码改写；新增接口及落地差异以本次审核记录为准，待审核后再同步。

按本轮审核要求，状态交接、接收搬运和 K 选择范围已合回 main_loop.rs，不再保留独立文件；测试直接调用其中的同一实现。仅实际切栈/特权入口按 vdso_only 隔离，调度语义不变。api.rs 补全新入口的参数、前置条件、非返回约定及 IRQ 恢复责任，并说明取消的旧专用寄存器约定。

命令：`python3 scripts/code-check/run-checks.py c8 --vdso --kernel-smoke`。56 项主机测试、CPU_NUM=4 RISC-V 编译、vDSO 完整链接、新导出/Context 两项/Stack 四项校验、生成 API 编译均已通过；新增循环核心测试和空身份 K 恢复测试复用原夹具。

另行执行状态访问检查（0 问题）、x86_64 的 vdso_only 编译和 git diff --check，均通过。x86 的预保存栈仍未实现，编译通过不代表可运行。计划目录的链接检查没有新增内部失效链接；仍有 6 处既有 async-os 跨仓目标在当前目录下不存在，不在本轮改写它们。

QEMU 真实 S 态冒烟在 CPU_NUM=1、CPU_NUM=4 两种编译配置均输出 PASS，只有一个活动 hart。执行顺序：A 的 poll 内 yield，真实保存 Thread→B poll 返回 Pending→A 真实恢复原栈，检查栈上 canary 和 IRQ→A poll 返回 Pending→B Ready/释放→再次选 A。前者走单核借栈，后者走先切空栈分支。测试内核静态链接同一份 vdso_only 代码，并按 VVAR 布局定位；不是动态加载 .so，也不是 StarryOS/async-os 适配验收。

因此，学长的“先保证一条可运行内核路径”已有真实执行证据，但不表示 C8 全场景/用户/K 的硬件路径、首次 Thread bootstrap 或多核并发已验收。C9 前无任务明确 panic，不伪造 idle。旧大段代码与旧汇编已停用保留，未修改 OS、未提交、未打 tag。
