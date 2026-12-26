---
status: active
applies_to:
  - src/shadow.rs
  - src/current.rs
  - src/api.rs
  - src/main_loop.rs
  - src/schedule/trap_wait_queue.rs
  - src/arch/riscv.rs
  - scripts/code-check
---

# C6：影子任务 K 与 trap 入口

## 范围与依据

实现 [C0 C6](c0-slices.md#c6影子任务-k-与-trap-入口)、[影子任务 I-01～I-07](../../design/kernel-shadow-task.md)、[循环 trap_entry/run_shadow_task](../../design/scheduling-loop/design.md)和 [OS 契约第 7 节](../../analysis/scheduler-refactor/os-contract.md)。不修改正式设计，不修改 OS，不提前实现 C7 handler 或 C8 选择循环。

问题清单中的用户栈供应、IRQ 出口及通信契约不阻止本切片实现内核私有 K；但限制端到端验收。Q-073 明确 C3～C6 没有有效 handler，普通 trap 仍在入口无副作用地拒绝；本切片提供其内部处理路径供 C7 接通，不能把局部验证写成 trap 已可运行。

## 接口变更表（编码前登记）

| 编号 | 旧 | 新 | 理由/依据 |
|---|---|---|---|
| C6-01 | 无 K 登记 API | register_shadow_task(cpu_id: usize, task: *mut ()) -> bool | OS 创建，模块校验并登记；Q-072/B2 R-05。只调用内核映射，调用方提供有效且未入队的内核 Trap 容器，存活到 CPU 下线 |
| C6-02 | 无 K 查询 API | current_shadow_task() -> *mut () | OS 关中断并保存最小寄存器后取得已登记 K，未登记返回空；Q-058。用户映射不提供内核指针 |
| C6-03 | 无 K 与 U 的对应存储 | 私有 ShadowTasks/ShadowSlot，保存 K、U 的不透明指针 | U 即被打断瞬间的 CURRENT_TASK，不要求其 TCB 状态为 Running；可能正处于用户调度器中，不能解引用 U |
| C6-04 | TrapItem 二元组 | TrapItem { trap_info, task, is_shadow } | Q-071/B2 E-04；handler 具体消费在 C7，不改变 TrapInfo trait |
| C6-05 | 旧入口先覆盖 IN_KERNEL | 保留 trap 前域，按类型分支后置 true；用户 trap 转交 K，普通内核 trap 不使用 K | OS 必须在调用入口前保存正确上下文；C6 不实现 OS trap vector，不新增 from_user 参数 |
| C6-06 | 旧普通 trap 调 push_prev_task | 新路径直接发布 TrapItem/内核就绪任务，旧函数暂禁用保留 | Q-059；普通 trap 的 C7 入口保护保留；参数 2 不创建 K，直接返回 kschedule 路由，选择主体仍在 C8 |
| C6-07 | 无独立 K 恢复 | run_shadow_task(stack_status) 及 RISC-V raw_run_shadow_task 内部入口 | 先切 K 的 vspace，安装栈，K Ready→Running，CURRENT_TASK=原 U，最后 restore_trap_context；不使用普通 run_task，不提前开 IRQ |
| C6-08 | 活动空栈可能立即进回收池 | K 槽附带一条待回收内核栈指针，下一次 trap 已离栈后归还池；上一轮 K 的内核栈亦在从用户再入后回收 | 只落实 task-model“不活动空栈才回收”，不改变栈分配接口；其它入口的统一换栈仍在 C8/R-002 |

## 主要数据结构与约束

| 对象 | 内容 | 位置/所有权 |
|---|---|---|
| ShadowTasks | 固定 per-CPU 槽数组、仅登记时使用的注册锁 | 内核映射私有静态数据，不进 VVAR，不含堆容器 |
| ShadowSlot | 原子 K 指针、原 U 指针、待回收栈指针 | K 由 OS 保活；U 只是跨域不透明值，按原值恢复；待回收栈由模块持有，到下一次离栈后回收 |
| K 的状态 | Running=空闲；Blocked=处理未完；Ready=可恢复 | 沿用 TaskStateGuard，同一 K 状态锁发布。K 永不进入普通就绪/阻塞队列 |
| TrapItem | TrapInfo、本次完成目标、is_shadow | 内核 per-CPU TrapWaitQueue；普通内核外部中断 task=None，用户外部中断仍携带 K |

登记拒绝越界、空、重复槽、同一 K 重复用于不同 CPU、用户任务、非 Trap 容器及已退出任务；首次登记初始化为 Running。登记前 OS 保证该容器不在任何队列，也没有并发使用。注册锁不进入 trap/恢复路径。上下文保存先于 K Blocked/请求发布；先完成环境和 CURRENT_TASK 更新，解锁后再恢复，不持状态锁跨 restore。

trap 前的域由 OS 根据 sstatus.SPP 等保存现场判断；若使用 IN_KERNEL，必须保留原值到分支。进入用户调度器的参数 2 不创建 K，也不能覆盖 U 的状态。内核 trap 入口须先将被中断的内核栈交给其上下文，再交接预保存栈。恢复接口不得自己切 vspace，也不得重新读 CURRENT_TASK 来猜 K。

K.thread_stack 必须表示其已保存现场使用的内核栈描述，不是用户 sp。恢复返回用户后，该轮恢复用内核栈不再持有待续执行流，下一次从用户进入 trap 时才把它归还池；当前仍执行的调度空栈另挂 retired_stack，同样在确认离栈后归还。这里不证明 OS 的真实保存/栈描述交接已正确，仍需在 C8/OS 连续多轮 trap 中核对（R-002）。

## 实施与验证

代码注释统一 C6-xx；旧 trap 函数暂禁用保留供审核，不大段删除。沿用 scripts/code-check 的 Task/Stack mock 与 run-checks.py，最小验证为一次主机测试和四核 RISC-V 编译；新增导出后再执行 --vdso。测试不执行 CSR/sret，不证明 OS 寄存器保存和真实双映射。

代码已提供，等待用户审核；不提交、不打 tag。最小验证结果：39 项主机测试通过（原 34 项、新增 C6 的 5 项）；CPU_NUM=4 RISC-V 编译通过；vDSO 链接、两条公开 K API 的动态符号/wrapper、内部 K 恢复符号检查及生成 API 编译通过。另复用状态/action 静态检查，0 problem(s)。保留原有编译警告，不扩大到 OS/QEMU 或真实 sret 验证。

新增测试在 scripts/code-check/c6-shadow-tests.rs：登记校验/映射私有副本、用户异常及中断均停在 K 且不改 U、跨线程完成后一次身份交还及复用、普通内核 trap 直接状态交接、每 CPU 待回收栈不被覆盖。Task/TrapInfo vtable 复用 C2 夹具；两条公开 API 的非内核映射前置检查目前由代码审查和生成物检查覆盖，不把局部槽测试等同于真实映射隔离。

C7 接通 handler 是解除普通 trap 保护的必要条件，不是充分条件；用户 trap 还要满足 C8 的 K Ready/Blocked/Running 选择及本文复核指出的栈交接前提。C9 完成 idle，C10/OS 收尾初始化与硬件联调。C8 将把 K 地址空间切换放入 kschedule Ready 分支，当前独立恢复入口按 pid 再核对/切换一次。未解决问题仍统一在 [实现过程问题记录](实现过程问题记录.md)。

`git diff --check` 和改动 Rust 文件格式检查通过；0003 文档目录检查仍为 6 条既有 async-os 跨仓链接缺失，本轮新文档/链接无新增错误。未改动正式 design，也未改动 OS 工作区已有修改。

依赖验证补充：template PR #16 已合并原上游，主库 helper 与独立构建器已同时固定到 rosy233333/vdso_crate_template 的 dca791d9f56ff5af3186a98d84e1ac0960b6f9d1。与原 fork 的 d316b35 比较 Git tree 完全相同，锁文件除这两项来源外未升级依赖。复用 run-checks.py c6 --vdso，39 项测试、四核 RISC-V 编译、C5/C6 动态导出与内部符号、生成 API 编译全部通过；这不补足下面所列真实栈路径的验证缺口。

## 代码与流程图复核

本次按 trap入口、trap_entry、kschedule、run_shadow_task 四张 drawio 的节点和连线检查，而不只看 C0。结论：K 的核心归属/身份/状态交接符合设计，但当前不是完整可运行路径；栈部分还不能判定通过。39 项主机测试只覆盖 shadow/队列等内部函数，不执行 main_loop 的真实入口、栈切换或 sret，不能用它们给完整路径背书。

| 部分 | 结论 | 代码/依据 |
|---|---|---|
| OS 创建登记、per-CPU 唯一、内核私有 | 符合；用户映射没有已登记的内核 K | api.rs 的两个 K API、current.rs 的 SHADOW_TASKS、shadow.rs 的 register；影子任务 I-07 |
| 保存用户调度中断前的身份，不跨域改 U | 符合；只保存/交还 CURRENT_TASK 原始值，不要求 U 此刻为 Running | shadow.rs 的 begin/resume；trap_entry 图的用户分支 |
| 用户异常/中断统一等待 K；普通内核同步/中断区别 | 内部交接符合，生产入口仍拒绝普通 trap；idle 特例尚属 C9 | trap_wait_queue.rs 的 submit_saved；trap_entry 图、Q-073 |
| Blocked/Ready/Running 决定本核后续执行 | 未接入，不是已实现保证 | main_loop.rs 的 kschedule 仍是旧选择循环；C8 工作 |
| handler 唤醒/委派完成 | 未实现，不应当作 C6 代码错误，也不能视为完整机制已具备 | api::trap_handler 仍占位；C7 工作 |
| K Ready→Running、CURRENT_TASK=U、trap 恢复 | 状态/身份交接符合，恢复的真实栈及地址环境待核对 | shadow.rs::resume、main_loop.rs::run_shadow_task；恢复图 |
| 地址空间切换位置 | 临时落在 run_shadow_task 内，未完全按最终分工 | 最终文字/OS 契约要求 kschedule 的 K Ready 分支切换；kschedule 图该分支未显式画切换节点，按 Q-064 最终文字理解，C8 对齐 |

### 栈部分不能直接通过的原因（R-002）

本条是 C6 时的审核结论；C8 已修正库内交接，剩余完整 trap/跨核验证统一记录在 [实现过程问题记录 R-002](实现过程问题记录.md#r-002-栈交接的完整-trap跨核运行验证)，实现与验证见 [C8 记录](c8-scheduling-loop.md)。以下保留当时的问题说明，不能将局部修正理解为完整 OS 路径已验收。

`prepare_trap_stack` 把原预保存栈登记为 current_stack；`run_shadow_task` 却又要求 K.thread_stack 非空、与当前栈不同。设计没有要求“恢复 K 时必须是另一条内核栈”，当前也没有说明 K.thread_stack 在预保存栈轮换、handler 复用调度栈后如何持续保持独立有效。

具体例子：U trap 后在栈 S 进入调度循环，K 的保存现场关联 S，handler 作为协程在 S 上处理并返回；直接恢复 K 时，current_stack 与 K.thread_stack 都指 S，现有不同栈断言就会失败。如果改为单独栈，又要证明保存现场确实属于它，不能为了绕断言给 K 填一条无关栈。这是实现/交接契约需要核对，不是据此否定影子任务方案。

此外，设置 current_stack 并不会改变 CPU 的真实 sp。retired_stack 只是延后归还旧栈，不能替代保存现场所属栈与真实恢复过程的证明。`prepare_trap_stack` 在下一次从用户进入时回收上次记录的内核栈，还需证明 K/TrapInfo 不再持有可访问现场。建议先走通“进入 S→形成 K 现场→handler→恢复→下一次 trap”的完整所有权链，再决定是否保留延后回收槽；不能只把断言删掉。

### 运行门禁与审核范围（R-006）

保留普通 trap 门禁符合 Q-073；但将来不能仅因 C7 有 handler 就无条件放开用户 trap：还须接入 C8 的 K Blocked 禁止同核返用户、Ready 优先恢复。否则可能在原 U 暂停时运行另一个用户任务，下一次 trap 覆盖同核 K。

审核 main_loop 时，先看新的 trap_entry、prepare_trap_stack、run_shadow_task 三个函数。文件前部的 legacy_trap_entry 由 cfg(any()) 禁用，仅作历史备查，不是另一条运行路径；后面的 kschedule、krun_utask 等旧选择流程仍属 C8 待替换。此次复核没有修改调度代码或重排文件。

C8 可以在同一切片内部先验收一条纯内核闭环：初始化→kschedule→run_task/poll→主动让权→状态/就绪交接→kschedule。随后验证线程恢复和普通内核 trap，再接用户路径；这不等于拆分交付 C8 或保留新旧用户 ABI 混用。C9 之前的最小用例保留可运行测试任务，不宣称 idle 已完成；实际“可运行”须由 OS 对齐生成物及接口后运行验证，不能只凭库编译。
