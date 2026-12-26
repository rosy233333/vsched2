---
status: active
applies_to:
  - src/current.rs
  - src/stack/handler.rs
  - src/api.rs
  - src/main_loop.rs
  - scripts/code-check
---

# C4：per-CPU 栈池与内核私有数据

## 范围与依据

依据 [C0·C4](c0-slices.md#c4per-cpu-栈池)、[trap 设计](../../design/trap.md) I-11、[B2](../../analysis/scheduler-refactor/b2-interface-changes.md) S-01～S-05，以及 Q-015/Q-016/Q-019/Q-035。用户和内核栈池按 CPU 分离锁、内核私有化都是已定设计，不重新选择方案。

本片只调整结构、初始化和调用点。不实现 K、接收队列、新调度循环或实际换栈时序；C3 对普通 trap 的禁用保持不变。单核复用、跨核离栈后发布、退出释放和活动栈回收在 C8 一并核对。旧逻辑保留并注明边界，不能用本片的池隔离证明它们已经正确。

## 接口变更与审核编号

| 编号 | 原内容 | C4 后 | 依据/原因 |
|---|---|---|---|
| C4-01 | 一个 StackHandler 内含 CPU 数组，由一把锁保护 | 一个 StackHandler 只含一个 CPU 的数据；内部方法不再接收 cpu_id 或查询当前 CPU；删除跨 CPU 扫描 | S-01/S-04；锁内不访问其它 CPU 的栈槽 |
| C4-02 | VVAR 内的 KERNEL_SCHEDULER/KERNEL_STACKS | 内核映射私有静态量；栈池每 CPU 一把锁 | Q-019；用户映射的静态副本不含内核实例/地址 |
| C4-03 | 初始化全局池 | 主/次核分别初始化自己的内核槽；process_init 初始化目标进程所有用户槽 | 首次使用之前完成初始化，不推迟到 C10 |
| C4-04 | take_current_stack 锁全局池，再按 CPU 取栈 | 先按 CPU 选池，再加锁取栈；公开签名不变 | S-02；保留 C1 的 IRQ 约定 |
| C4-05 | trap/thread/run_task/内核返回用户从全局池取栈 | 全部改为当前 CPU 的用户或内核池；into_user 参数来源不变 | S-03；不改特权级切换接口 |
| C4-06 | 旧 get_empty_stack/get_thread_stack 与换栈判断 | 保留现有流程，注明 C8 的时序边界 | 不能只修改某个判断而破坏成套栈交接 |
| C4-07 | C1～C3 验证入口 | 增加 C4 主机测试，仍默认只运行主机测试和一次 RISC-V 编译 | 复用验证代码，不引入另一套框架 |

这些变更不增加 OS 回调，也不修改公开函数签名；VvarData 布局会改变，OS 接入前必须成套重建 vDSO、wrapper 及依赖其布局的适配代码，不能混用旧生成物。

## 数据结构

| 对象 | 字段/位置 | 访问、同步与生命周期 |
|---|---|---|
| StackHandler | free_stacks: FnvIndexMap、current_stack: Option、trap_stack: Option | 一份只管理一个 CPU；在外层锁内使用，不再保存 CPU 数组；方法只交接栈引用，不执行实际 sp 切换 |
| STACK_HANDLER | [LazyInit<SpinMutex<StackHandler>>; CPU_NUM]，每进程用户映射私有数据 | process_init 初始化各槽；用户代码选本核槽，内核通过 get_user_data 定位目标用户数据后选本核槽 |
| KERNEL_STACKS | 同样的 per-CPU 数组，内核映射私有数据 | 各 CPU 启动时初始化本核槽；仅内核路径使用；不再占 VVAR 字段 |
| KERNEL_SCHEDULER | 私有 AtomicPtr<Scheduler> | 主核发布指向内核映射 USER_SCHEDULER 的指针，内核读取；用户映射的对应副本保持空；访问助手拒绝空指针 |

STACK_POOL_SIZE 仍表示每个 CPU 可缓存的空闲栈数量，不包括 current_stack/trap_stack；池满时沿用 Stack::dealloc。任务持有的栈并不因此永久绑定 CPU；合法迁移仍须先完成上下文和栈所有权交接。

内核入口遵守原关中断约定，锁不跨 poll、上下文恢复或实际换栈。用户 IRQ 接口仍为 no-op；用户持锁被中断后的安全恢复依赖 C6～C8 的 K 路径，本片不宣称已解决可重入。

## 验证与状态

最小验证沿用 `python3 scripts/code-check/run-checks.py c4`：现有库内测试、基本栈池测试和一次四核 RISC-V vdso_only 编译。主机测试不执行真实 sp 切换，不验证用户/内核双映射。

2026-12-14 实际结果：

| 检查 | 结果与范围 |
|---|---|
| 主机测试 | 16 passed：原 C1～C3 的 13 项和 C4 新增 3 项；检查两核/两域独立锁与槽、预保存栈到 current_stack/保存方的交接、池满释放和空闲栈复用 |
| 四核 RISC-V | CPU_NUM=4，riscv64gc-unknown-none-elf，vdso_only；固定 nightly-2025-12-12、offline/locked 的 cargo check 通过 |
| 差异检查 | git diff --check 通过；变更 Rust 文件使用固定工具链 rustfmt |
| 计划目录链接检查 | 8 篇文档、77 个链接，报告 6 处原有 async-os 跨仓目标缺失；新增 C4 链接未报错。本轮不改旧跨仓目录约定 |

最初新增测试缺少 LazyInit 数组的显式类型标注，修正后上述共用入口退出码为 0。编译仍有旧路径 unused/unreachable 和 Waker/Poll 的 FFI 布局警告，没有为了清警告扩大修改范围。

未运行完整矩阵、vDSO 链接生成或 OS/QEMU。库内结构调整完成，保留 active 等待用户审核；不提交、不打 tag，不把正式设计标为 implemented。当前未解决的栈与映射问题见 [实现过程问题记录](实现过程问题记录.md) R-001/R-002/R-012，本片不修改 design/decisions 或重开已关闭 Q。
