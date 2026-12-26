---
status: active
applies_to:
  - src/schedule/receive_queue.rs
  - src/current.rs
  - src/api.rs
  - src/block_and_wake/block_queue.rs
  - src/block_and_wake/shared_queue.rs
  - src/main_loop.rs
  - build.rs
  - scripts/code-check
---

# C5：接收队列与跨进程唤醒

## 本轮范围

依据 [C0·C5](c0-slices.md#c5接收队列与跨进程唤醒)、[跨进程唤醒设计](../../design/cross-process-wake.md) Q-065、[通信设计](../../design/communication.md) I-05/I-09 和 [B2](../../analysis/scheduler-refactor/b2-interface-changes.md) E-06～E-08。本轮已实施 C5 基础结构：接收队列、发送入口、旧 API 本域限制，以及 VVAR 共享等待、批处理计数和失败重投。协议一致性、适用范围和完整接口契约仍待审核，不将基础代码已提供等同于全部符合最终设计或通信端到端可运行。

uschedule 搬运、进程选择合并仍留 C8。栈地址、UserData 参数和旧循环残留问题保留记录；只修复共享等待实际用到的主动交接路由，不重写循环。本轮未修改 design/decisions；新增结构、接口细节和审核编号在本文记录。

## 接口变更与审核编号

| 编号 | 原接口/结构 | 本轮修改 | 理由 |
|---|---|---|---|
| C5-01 | 没有 ReceiveQueue | 固定容量序列槽环形队列，head/tail、原子摘要、单消费者领取标记；默认 16 项 | Q-065；不用私有堆缓冲区，条目指针只作不透明值 |
| C5-02 | 搬空后直接重置优先级的目标约定 | 摘要原子字同时编码在途条目数和本批最高优先级，最后一次消费才原子重置 | 落实既定不丢并发通知要求，不单独 store 清新摘要 |
| C5-03 | VVAR 没有接收数组 | ReceiveQueues 内联数组按 pid 定位；默认构造空队列，进程初始化/销毁检查已排空 | E-08；不能混用旧 VVAR/vDSO 生成物 |
| C5-04 | 没有跨进程发送 API | 新增 wake_task_into_process(pid, task, data, priority) -> isize；只向目标接收队列投递 | 不调用目标 Task、不改变目标状态、不直接操作目标 Scheduler |
| C5-05 | push_task / push_task_into_process 可路由到其它进程 Scheduler | push_task/push_task_into_current 只接受调用域任务；旧 into_process 保留符号但仅允许内核 pid=0 | E-06；旧跨域实现注释保留，不能经内核别名直接入用户队列 |
| C5-06 | wake/wake_all/wake_task 未明确本域约束 | 保留私有 BlockQueues 和签名，明确只登记/唤醒本域任务，拒绝空定向指针 | E-07；跨域必须使用新发送入口 |
| C5-07 | 验证入口到 C4 | 复用 C2 mock 和 run-checks.py c5；只增加基本接收/竞争测试 | 默认仍为一次主机测试和一次四核 RISC-V 编译 |

新增公开函数参数：pid: usize、task: *mut ()、data: u64、priority: isize。返回 0 表示交付成功；-1 队列暂满，-2 目标 pid 无效/未登记或为内核 pid=0，-3 空任务指针，-4 优先级越界。失败不接管任务/数据；原参数和重试/取消责任仍归调用方。成功只表示队列接管通知，不保证已搬运、已唤醒或已运行。

当前入口面向用户任务；不通过它唤醒内核 Task，避免用户态直接操作内核任务的权限问题。pid 与任务归属/存活由受信通信协议保证；接口只检查 pid 范围/有效位、非空和优先级范围，不能解引用异域 Task 来验证归属，也不能识别任意悬空指针。进程关闭须先停止新投递并等待在途调用结束。

### C5 后半部分接口（实施前登记）

沿用通信 I-09/Q-045/Q-046 的多对一模型：一个批处理端点对应一个服务任务。下面是实现这一既定方案的接口，不新增通用通信层。

审核说明：下列接口和使用条件记录现实现，不表示其细节均已由正式设计批准。自查后，提前通知、失败重投和锁忙行为有相应测试；仍需确认用户服务任务适用范围、请求/计数外部协议，以及共享 park 与通用阻塞的计数区别。问题见 [实现过程问题记录](实现过程问题记录.md) R-014～R-016；本轮不据此改正式设计或扩展到内核服务任务。

| 编号 | 原接口/结构 | 本轮补齐 | 理由 |
|---|---|---|---|
| C5-08 | 只有私有 BlockQueues | VVAR 内联 SharedBlockQueues；每槽锁保护分配状态、消息数和一个不透明等待条目，另有原子在途标记；alloc_shared_block_queue/free_shared_block_queue | 不把本域 Task 引用和私有堆移进共享区；空闲且无在途使用才可回收 |
| C5-09 | Block(u32)、block/block_async 仅接受本地号 | 共享号使用 u32 最高位，其余为槽索引；原签名不变；本域保存上下文后按号登记共享等待 | 复用已有线程/协程交接；发送方不获取任务状态锁 |
| C5-10 | 没有批处理消费入口 | shared_message_count(id) -> isize、shared_consume_message(id) -> bool | 消息已发布后通知；处理一条后递减；等待不再额外消耗消息数 |
| C5-11 | 出队后发送失败没有显式交接物 | PendingSharedWake（repr(C)，不透明、不可复制）；shared_notify(id,data,out) -> isize、retry_shared_wake(pending) -> isize | 失败保留待投递凭据；重试只投递，不再增加业务计数；回收时检查在途凭据 |
| C5-12 | push_prev_task_locked 仍可能解引用用户 Scheduler 的内核别名 | 主动让权/等待后回就绪队列统一用本域 USER_SCHEDULER；旧路由注释保留 | 共享等待提前收到消息时必须能够安全返回本域就绪队列；不是重写 C8 的进程选择 |
| C5-13 | 缺少共享等待验证 | 复用同一测试入口，覆盖计数、提前通知、失败重试和并发发送 | 不增加验证框架 |
| C5-14 | 内核可能碰到暂停用户代码持有的共享锁 | 所有共享槽操作只 try_lock；在途标记单独用 AtomicBool，投递成功不再获取共享锁 | 落实 concurrency-and-idle I-01，不在内核自旋等待用户锁 |

共享号不适用于本地 wake/wake_all/wake_task。批处理使用 shared_notify，不以 Waker 或本地 wake 重复唤醒。共享等待暂面向用户服务任务；内核本地等待仍用原接口，异步系统调用模块不在本轮。

调用顺序：发布业务请求成功 → shared_notify → 服务任务按正消息数读取并处理请求 → shared_consume_message → 数量为零时 block/block_async。请求发布与通知是外部协议的两步，服务任务只有在计数为正时才取下一条请求，不能绕过计数消费；data 只是唤醒提示，请求数据仍在业务队列。等待计数 -1 被新消息唤醒时归一化为 1（撤销等待记账、计入一条消息），不是直接 -1+1 后丢失首条消息。

shared_notify 的 0 表示唤醒已投递，1 表示无等待任务、消息数已增加；-1～-4 沿用发送错误，-5 无效共享号，-6 计数溢出，-7 输出指针为空或输出凭据非空。投递失败时消息数已经增加，out 持有唯一的待投递凭据，调用方必须保留并调用 retry_shared_wake，不能重新通知同一条消息。计数溢出或无效号发生在记账前，业务请求仍归通信侧处置。shared_message_count 无效号返回 isize::MIN；-1 是有效的等待状态。

凭据只保存共享号、pid、不透明 task、priority 和 data，无目标引用计数/函数指针。它不自动取消或释放异域任务；不能按字节复制、重复投递或丢弃待投递凭据。端点回收须先停止生产者/等待者并等待调用完成，free 只核对计数、等待者和在途标记，不能代替关闭协议。

共享锁暂忙时 notify 返回 -8 且未增加计数，调用方保留已发布请求、稍后重试 notify，不能与“计数已增加、凭据待投递”混用。count 暂忙同样返回 MIN，alloc 可能跳过忙槽，free/consume 暂忙返回 false。处理完消息后若 consume 暂忙，应保留待记账状态重试 consume，不能重新处理消息。park 暂忙则把本任务放回 Ready，不登记等待者。所有重试都由调用方择机完成，库接口不自旋等暂停用户锁；K 的业务反向依赖限制不因此消失。

### 本地构建工具兼容修复

本轮只修构建生成器，不改变 C5 接口签名、通信语义或正式设计。`shared_notify` / `retry_shared_wake` 保留 `unsafe` 及原安全前提。

| 编号 | 原行为 | 本轮调整 | 验证 |
|---|---|---|---|
| VD-01 | 导出名单与 wrapper 分别扫描，均漏掉 `pub unsafe extern "C" fn` | 共用函数声明扫描，识别安全/unsafe 函数，并保持两侧名单一致 | 生成器单元测试 |
| VD-02 | 调用表统一生成普通 Rust `fn`，wrapper 不保留 unsafe | 函数指针保留 C ABI 和 unsafe；unsafe wrapper 要求调用者承担原接口安全前提 | 编译生成 API、核对符号及签名 |
| VD-03/VD-04 | 本机 template 路径仅供临时验证 | 修复经 PR #16 合并后，helper/build_vdso 统一固定原上游 dca791d9f56ff5af3186a98d84e1ac0960b6f9d1，锁文件配套；见 [C1～C5 已定问题修正](c1-c5-followups.md) | 复用现有阶段的 --vdso |

template 同步前的日志、panic 和重定位修改保留在已固定的提交中；固定版本不代表这些历史改动已全部完成跨映射运行验证。先前的路径依赖仅用于本机验证，现在不再作为交付依赖。

## 数据结构与同步

| 对象 | 字段/位置 | 边界 |
|---|---|---|
| ReceiveEntry | task 裸指针 + u64 data，repr(C) | 指针属于目标用户域；发送方不调用 Task、不释放它；不保存 Waker 或绝对函数地址 |
| ReceiveSlot | 序列原子 + UnsafeCell<MaybeUninit<ReceiveEntry>> | 数组内联存储，CAS 领取后唯一生产者写，Release 发布，消费者 Acquire 读取后释放槽 |
| ReceiveQueue | head/tail、priority_state、consumer_claimed、固定槽数组 | 每进程一份；原子摘要编码“已计入但未消费的数量 + 本批最高优先级”，不是业务消息/信号量计数 |
| ReceiveConsumer | 本地的队列借用 + 不跨线程标记 | try_consumer 成功才可消费，同进程多 CPU 不能同时搬运；忙时返回 None，不自旋等被中断消费者 |
| ReceiveQueues | [ReceiveQueue; PROCESS_NUM]，位于 VVAR 的独立字段 | 不塞入 ProcessInfo；内核/其它用户投递，所属进程消费；全局可写仍是受信模型 |
| SharedBlockQueues | [SharedSlot; SHARED_BLOCK_QUEUE_NUM]，VVAR 独立字段，默认 16 个端点 | 每个端点一个服务任务；不注册到 Scheduler，不存业务请求 |
| SharedSlot / SharedQueue | 内联 Mutex 包含 allocated/messages/Option<SharedWaiter>，另有 AtomicBool in_flight | 同一短临界区完成消息计数与等待登记；只 try_lock，忙则交回调用方；不持共享锁投递或改 Task |
| SharedWaiter | pid、task 不透明指针、priority，repr(C) | 由本域任务在已保存上下文且持任务状态锁时构造；异域发送方只转交 |
| PendingSharedWake | 共享号、SharedWaiter、data，repr(C)，不实现 Copy/Clone | 本地输出凭据；失败保留唯一投递责任，成功清空；共享槽在凭据交付前不能回收 |

摘要先计数再发布槽；消费后在同一个 CAS 更新中递减计数/必要时清空摘要。并发生产者增加计数和消费者清零不能相互覆盖。同一批尚未搬空时保留其最高优先级，可能暂时高估剩余条目的优先级，符合搬空才重置的设计；C8 不应再直接清摘要。

该算法无队列自旋锁，但生产者在预留槽后暂停会形成队头空洞；消费者返回“暂未取得”，不等价于逻辑排空。后续生产者和消费者的进展仍受暂停者影响，不声称具有严格 lock-free 进展证明。消费者应按排空检查决定能否结束，且不能持领取权跨 poll、resched、into_kernel；真实 K 路径在 C6～C8 接入。

## 验证与后续

最小入口：python3 scripts/code-check/run-checks.py c5。2026-12-15 实际结果：

| 检查 | 结果与范围 |
|---|---|
| 主机测试 | 31 passed；原 C1～C4 的 16 项、C5 接收/手工交接 7 项及共享等待 8 项。覆盖容量/序号复用、不透明指针、消费者交接、摘要竞争，以及提前通知、-1→1 首消息、处理递减、通知并发登记、多发送者、满队列重试不重复计数、在途禁止回收和共享锁忙时返回 |
| 四核 RISC-V | CPU_NUM=4、vdso_only、riscv64gc-unknown-none-elf，nightly-2025-12-12、offline/locked 的 cargo check 通过 |

本地 template 修复后的补充验证：复用 `run-checks.py c5 --vdso`，31 项主机测试、四核 RISC-V 编译、vDSO 链接和生成 API 编译均通过。检查 `.dynsym` 中两个 C5 接口为 GLOBAL，wrapper 偏移与符号一致，函数表为 `unsafe extern "C" fn`、调用入口为 `pub unsafe fn`。生成器另有 3 项单元测试通过；首次 API 解析沿用源码锁定依赖，再补齐生成库依赖，不升级原有业务依赖。

本域 API 限制做了代码走查和编译检查，未在真实 VVAR 映射中运行导出的 C ABI。仍有原有 unused/unreachable、Waker/Poll FFI 布局警告，以及尚待 C8 使用的消费方法 dead_code 警告；不为清警告扩大修改范围。没有性能或严格进展证明，不把合成生产/消费测试视为 OS 端到端完成。

问题统一放在 [实现过程问题记录](实现过程问题记录.md)，不写另一套问题清单。本轮未进行 OS/QEMU、真实映射运行或正式设计改写；旧实现可能还会用到的部分保留注释。后续 C6/C7 接入 K/handler，C8 接入本域搬运与优先级合并，C10 联调关闭/回收；通信侧仍须实现业务请求队列、重试和服务任务循环。若回退，整组移除新数组/接口并重建生成物；不能回退成跨域直接访问目标 TCB。
