---
status: decided
applies_to:
  - src/interface.rs
  - src/main_loop.rs
  - src/current.rs
  - src/schedule
  - src/stack
---
# 内核影子任务

> 目标设计，不是已实现代码。核心选择由 [D-004](../decisions/0004-kernel-shadow-task.md)（accepted）确定；D-001 已被 D-004 取代。Q-049 已选择直接恢复 per-CPU K；Q-051/Q-052 不实现内核影子任务和内核态可重入；Q-050 已关闭：循环外 API 已审计，K 槽由 handler 参数传递，休眠 CPU 由时钟中断唤醒，handler 的 trap 队列 cpuid 固定。

## 问题/目标/非目标

**问题**：过往设计中，用户态任务被中断的处理方式是将中断上下文保存在用户态任务的TCB（[D-001](../decisions/0001-user-task-interrupt-ownership.md)），但这导致了以下问题：

- **用户态-内核态同步问题**：扩大了内核态访问用户态数据的范围，在用户态可重入设计中产生更多的同步问题：
  - **任务状态与上下文覆盖**：用户调度器正在保存的状态/上下文被trap处理时保存的状态/上下文覆盖（[Q-010](../questions.md)、[Q-009](../questions.md)，均已关闭）。
  - **任务重复唤醒**：若用户调度器在已经将上一任务放回队列（就绪队列/阻塞队列）、将`CURRENT_TASK`设为下一任务前被trap，则任务又会因为trap的处理而再次放入就绪队列，从而导致任务的重复唤醒（[Q-011](../questions.md)）。
- **高开销路径**：储存中断上下文的用户任务需从用户态调度器中获得，却只能在内核态恢复，可能导致“先从内核态进入用户态取任务，再返回内核态恢复”的高开销路径（[Q-040](../questions.md)；相关 [Q-014](../questions.md)，均已关闭）。
- **内核`Task`多态性**：内核调度循环需处理内核态任务与用户态任务两种不同的`Task`实现（[Q-048](../questions.md)，已关闭）。

**目标**：

- 用一个独立的内核任务（**影子任务**）保存被中断用户任务的上下文，使内核不直接操作该用户任务的 TCB。
- 明确影子任务的调度归属、地址空间、恢复方式和 `CURRENT_TASK` 切换。
- 分析用户任务在调度器外/调度器内被中断时的状态和唤醒影响。

**非目标**：不设计调度器数据结构的无锁化（Q-053 暂不实现）；不实现抢占；不实现内核态可重入（Q-052）；不写实现步骤。

## 设计

### 总体设计

被中断的用户任务 U 不再把上下文保存在自己的 TCB，而是交给内核影子任务 K；K 由内核调度器管理，trap 处理完成（handler 直接处理或子服务任务完成）后直接恢复 U。

- K 是内核任务，per-CPU 存储，TCB 在多轮 trap 中复用，不进入用户调度器或就绪队列。
- U 的中断上下文保存在 K；K 使用 U 的 pid/地址空间；恢复时 `CURRENT_TASK = U`，调用 `run_shadow_task`。
- 该路径只用于用户任务；内核任务沿用原路径。

```text
U 被中断 → K 保存上下文 → trap_handler → 直接恢复 K → U 继续运行
```

具体状态迁移、存储形式、调度分支和完整路径见后续小节。

### 详细设计

#### K 存储形式

- K 存放在**内核的私有数据**中，不使用 VVAR 等跨特权级共享数据。
- K 的 TCB 在**多轮 trap 中复用**；逻辑生命周期结束后，槽位保留给下一次中断使用。
- K 采用 **per-CPU 形式**：每个核心一份 K 槽，K 不进入就绪队列。
  - 目标 K 槽通过 `trap_handler` 传给子服务任务，任务持有 K 指针，不依赖完成时的 `cpu_id()` 猜测。
  - 跨 CPU 完成/唤醒由时钟中断唤醒。
  - handler 在创建时确定其处理队列的 cpuid；运行中即使迁移到其它 CPU，这个队列归属保持固定。
- OS 为每个 CPU 创建 K，并在任何用户 trap 发生前调用 `register_shadow_task(cpu_id, task) -> bool` 登记；调度器校验每 CPU 唯一并保存内核私有指针，重复/非法登记返回 `false`；K 的生命周期到 CPU 下线（Q-072）。
- OS 实现的 trap 入口在保存上下文前，通过**只读接口** `current_shadow_task() -> *mut ()` 取得当前 CPU 已登记的 K 指针，再把 trap 上下文保存到 K；该接口只返回内核私有数据中的指针，不把 K 放入 VVAR，也不对用户态开放（Q-058）。

#### 影子任务状态机

K 的 `TaskState` 同时表示 trap 处理状态和 K 的生命周期：

| `TaskState` | 含义                                    | 进入条件                      | 调度行为                       |
| ------------- | --------------------------------------- | ----------------------------- | ------------------------------ |
| `Blocked`   | K 已产生，trap 尚未处理完成             | U 被中断，K 创建/复用后       | 只选择内核态任务，不返回用户态 |
| `Ready`     | trap 处理已完成，K 可恢复 U             | handler 或子服务任务完成      | 优先恢复 K，返回用户态         |
| `Running`   | U 正在运行 / K 已释放，逻辑上“没有 K” | `run_shadow_task` 恢复 U 时 | 正常调度                       |

- **状态迁移**：`Blocked → Ready → Running（无 K）`；下一次 trap 复用同一个 per-CPU K 时，重新从 `Blocked` 开始。
- **U 的暂停状态**：由 K 的 `TaskState` 表示；U 不在任何核心上运行，也不在就绪/阻塞队列中。
  - trap过程不影响 U 的`TaskState`。
- **生命周期**：逻辑上从 U 被中断开始，到 K 恢复 U 的上下文结束；K 的 TCB 是 per-CPU 数据，在多轮中断中复用。
- **状态机职责**：同时承担创建、完成、恢复和复用判断，防止重复完成、重复恢复，以及新 trap 覆盖旧 K。

#### 内核调度方式（per-CPU K 方案）

`trap_handler` 不允许阻塞；所有阻塞式操作都交给子服务任务完成。因此 handler 返回调度循环时，trap 不一定已经处理完成。

内核调度循环选择任务时：

- 有 K 且处理完成（`TaskState == Ready`）：优先恢复 K，返回用户态；
- 有 K 但未处理完成（`TaskState == Blocked`）：只选择内核态任务，不返回用户态，避免用户态再次中断又创建新的 K；
- 没有 K（`TaskState == Running`）：正常调度。

详细调度流程见 [kschedule 图](scheduling-loop/任务切换模型-kschedule（0003新版）.drawio)。

#### 路径/时序

1. 用户任务 U 在用户任务中或用户调度器内被中断。
2. 内核通过 `current_shadow_task()` 从 per-CPU 内核私有数据取得已登记的 K，在 K 的 TCB 中保存 U 的中断上下文，而不是在 U 的 TCB 中保存。
3. 调度循环的 `trap_entry` 中 ，K 的 pid/地址空间设为 U 所在进程，K 状态设为 `Blocked`。
4. 以 K 为 `CURRENT_TASK` 进入内核调度器，可能选择 `trap_handler`，也可能选择优先级更高的内核任务。
5. `trap_handler` 处理 trap；handler 不允许阻塞，阻塞式操作新建子服务任务。
6. 未委派时 handler 完成后把 K 置为 `Ready`；委派给子服务任务时，由子服务任务在完成后调用 `complete_trap(task, is_shadow)`，把 K 置为 `Ready`。
7. 内核调度循环优先直接恢复 K（Q-049）：在`run_shadow_task`中，`CURRENT_TASK = U`，K 变为 `Running`（无 K），调用 `K.restore_trap_context()` 恢复 U 的上下文；地址空间已在 `kschedule` 的 K `Ready` 分支切换。
8. U 继续运行。

详细路径见[全局调度循环图](scheduling-loop/任务切换模型-全局简化图（0003新版）.drawio)[trap入口图](scheduling-loop/任务切换模型-trap入口（0003新版）.drawio)、[trap_entry 图](scheduling-loop/任务切换模型-trap_entry（0003新版）.drawio)、[kschedule 图](scheduling-loop/任务切换模型-kschedule（0003新版）.drawio)、[trap_handler 图](scheduling-loop/任务切换模型-trap_handler（0003新版）.drawio)、[run_shadow_task 图](scheduling-loop/任务切换模型-run_shadow_task（0003新版）.drawio)

## 规则与不变量

- **I-01 上下文归属**：中断上下文保存在 K 的 TCB，不保存在 U 的 TCB。
- **I-02 任务归属**：K 在内核调度器，U 在用户调度器；不因中断改变 U 的用户任务身份。
- **I-03 地址空间**：K 在保存期间使用 U 所在进程的 pid/地址空间。
- **I-04 恢复方式**：恢复 U 时使用 `run_shadow_task`，不使用普通 `run_task`；恢复前 `CURRENT_TASK` 必须指回 U，然后调用 `K.restore_trap_context()`（不是 `restore_thread_context()`）。
- **I-05 K 状态**：K 的 `TaskState` 按 `Blocked → Ready → Running（无 K）` 维护；K 不进入就绪队列。
- **I-06 直接恢复**：trap 处理完成后直接恢复 K；未委派时由 handler 完成，委派时由子服务任务完成。同一核心不出现多个此类 K；代价是没有抢占语义。
- **I-07 K 登记**：K 由 OS 创建并调用 `register_shadow_task(cpu_id, task) -> bool` 登记；调度器只保存/校验，不自行创建；登记必须早于第一个用户 trap；每 CPU 唯一。

## 分析

### 可重入分析

#### 1. `CURRENT_TASK` 等共享数据

现行设计虽已处理 `CURRENT_TASK` 等共享数据的交接，但 K 未完成时本核只能运行内核任务，K 就绪后又优先恢复原现场。因此，等待 K 完成会阻塞同核其它用户任务（包括同进程任务），并不禁止其它核心执行用户任务。下一轮计划将[在安全位置放宽这一限制](kernel-shadow-task-migration.md)。

#### 2. 用户态任务在调度器外被中断

- U 的暂停状态由 K 的 `TaskState` 表示；
- U 不在就绪/阻塞队列中，不会被唤醒；
- 内核再次调度到 K、恢复上下文后，U 恢复运行。

#### 3. 用户态任务在调度器内被中断

- 内核操作的状态和上下文属于 K，不会影响用户调度器中正在进行的、对 U 的状态/上下文修改。
- 上一任务若已放回队列，可以正常唤醒；否则需在 K 恢复后唤醒。
- 若已取下一任务，下一任务也不会被其它核心唤醒，因此可以解决重复唤醒问题。
- 用户态可能在持有调度器内锁时被中断，从而影响其它核心上该进程的调度；无锁化本次暂不实现（Q-053）。

#### 4. 同核用户-用户同步

本节只讨论单核上“暂停的用户调度器”和“同核其它用户任务”的交错；跨核并发由无锁化和 per-CPU 数据解决。

在 per-CPU K 方案下，K 未完成时同核只运行内核任务，K 完成后优先恢复同一个 U，因此暂停的调度器不会与同核其它用户任务交错，不需要额外的同核用户-用户同步。

条件不成立时为什么会出现同步问题、以及与 per-CPU 多步状态更新的关系，见 [same-core-sync.md](../analysis/reentrancy/same-core-sync.md)。

### trap_handler 完成后的方案选择

#### 当前方案：直接恢复，per-CPU K

- **优点**：
  - 同一核心同一时间不会出现多个此类 K，每核心一个槽即可；
  - 不需要管理多个 K 的创建、销毁、对应关系和生命周期；
  - 恢复路径短，不经过正常调度。
- **代价**：
  - 没有实现抢占语义；
  - handler 未完成时同核只运行内核任务，不能返回用户态；
  - K 槽通过 handler 参数传递，跨 CPU 完成由时钟中断唤醒，handler 的队列 cpuid 在创建时固定。

#### 未选方案：正常走调度

- **优点**：
  - 可以实现抢占语义；
  - K 作为普通内核任务参与调度，调度模型更统一。
- **代价**：
  - 同一核心可能出现多个 K，需要额外管理创建、销毁、对应关系和生命周期；
  - 新 trap 可能覆盖旧 K，需要更复杂的状态机；
  - 当前 Q-049 已选择直接恢复，因此该方案只作为对照。

**结论**：当前采用直接恢复 per-CPU K，以较小实现面换取无抢占语义；如果后续需要抢占，再重新评估该选择。

## 接口影响

| 旧                                                  | 新                                                                                     | 理由                                                                                                  |
| --------------------------------------------------- | -------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------- |
| OS trap 入口只能取得 `CURRENT_TASK`（用户任务 U） | 新增只读 API `current_shadow_task() -> *mut ()`，返回当前 CPU 的 K                   | OS 需要把 trap 上下文保存到 K，而不是 U 的 TCB；K 不放入 VVAR                                         |
| `Task::restore_context()` 通用恢复                | 拆分为 `restore_thread_context()` 和 `restore_trap_context()`                      | K 和内核任务被 trap 均用 trap 接口执行 `sret`；线程上下文用线程接口；避免 OS 按 TCB 猜类型（Q-064） |
| 无上下文类型查询                                    | 新增 `Task::context_type() -> ContextType`，取值为 `Thread`/`Coroutine`/`Trap` | `run_task` 选择恢复接口；K 固定为 `Trap`，使用 `restore_trap_context()`                         |
| `Context::into_user_context(task)`                | 删除                                                                                   | 功能由 `Task::restore_trap_context()` 替代                                                          |

## 未决 Q

暂无。

## 相关决定

- **Q-007**：使用影子任务；K 的 TaskState 按上述维护；所有权在内核态 per-CPU 全局变量。
- **Q-018**：不使用 `SCHEDULER_WAIT_CONTEXT`；核心闲时等待由 OS 创建并登记、调度器管理的 idle 任务承担（Q-063/Q-069）；内核调度器内部仍关中断。
- **Q-048**：使用影子任务及跨进程唤醒后，每个调度器只访问自身任务字段；不需要解决 `TaskVirtImpl` 多态。
- **Q-053/Q-054**：本次不实现完全无锁化，不修改多步状态更新；Q-050 已关闭，前提已收束。
- **Q-051/Q-052**：不使用内核影子任务。内核态任务作为当前任务，上下文直接记录在当前内核任务中；内核调度器仍关中断，不实现内核态可重入。代价是用户态/内核态两条中断路径不同，但避免内核中断覆盖用户态 K，且不增加内核中断开销。
- **Q-050**：
  - **目标 K 槽**：`trap_handler` 把目标 K 指针传给具体处理任务；处理任务使用该指针，不按完成时的 `cpu_id()` 猜。
  - **跨 CPU 唤醒**：由时钟中断唤醒目标 CPU。
  - **handler 的 CPU 归属**：handler 在创建时确定其处理队列的 cpuid；运行中可能迁移到其它 CPU，但队列 cpuid 保持固定，不随迁移改变。
  - **调度循环外 API**：逐项审计见 [outside-loop-apis.md](../analysis/reentrancy/outside-loop-apis.md)；初始化/销毁按约定安全，入队 API 本轮关中断，当前任务/栈由 Q-055 的 `Irq` interface 内聚。

## 验证

- U 在调度器外被中断：K 状态 `Blocked`，U 不在队列；K 恢复后 U 继续运行。
- U 在调度器内被中断：用户调度器状态不被内核覆盖；已入队任务可正常唤醒，未入队任务不被误唤醒。
- `CURRENT_TASK` 在 `run_shadow_task` 前恢复为 U。
- 直接恢复路径下每核心最多一个 K，不发生重复创建。
- K 状态按 `Blocked → Ready → Running（无 K）` 迁移。
- 循环外 API 按 outside-loop-apis 的结论处理；K 槽、时钟中断唤醒和 handler 队列 cpuid 按 Q-050 结论实现。

## 现状与关系

当前代码尚未按本方案实现。D-004 已接受，D-001 已 superseded；[user-interrupt-context.md](user-interrupt-context.md) 是 D-001 的历史过渡稿。
