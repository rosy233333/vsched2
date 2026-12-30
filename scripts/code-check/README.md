# 最终完整测试集

在仓库根目录运行：

```bash
python3 scripts/code-check/run-checks.py
```

这是唯一的完整代码验证入口，不再保留 c1～c10 阶段参数或 --full/--vdso/--kernel-smoke 等组合。失败立即停止并返回非零；缺少工具也算失败，不跳过后宣布通过。阶段编号只在原审核注释和历史记录中保留。

## 一次运行包含什么

| 顺序 | 检查 | 范围 |
|---|---|---|
| 1 | 状态访问静态审计 | 原始 state/action/锁操作及旧接口残留；只是文本回归检查，不是锁序证明 |
| 2 | 主机测试 | CPU_NUM=1、4 各跑全部 97 项；两次用例清单必须一致、无忽略或过滤 |
| 3 | 目标编译 | RV64 vdso_only 的 CPU_NUM=1/4；x86_64-unknown-none 普通接口与 vdso_only |
| 4 | vDSO 生成 | RV64 CPU_NUM=4 构建真实 so、wrapper 和调用侧 API |
| 5 | ABI 与调用侧 | Task 21 槽、其余 vtable、所有现行导出/偏移、unsafe 签名、入口窗口；再编译生成 API |
| 6 | QEMU 内核 | 下表六类场景各跑 CPU_NUM=1/4；每次只启动一个 hart |

| QEMU 场景 | 验证内容 |
|---|---|
| cooperative | Coroutine → Thread 让权 → 另一任务 → Thread 恢复 → Coroutine 返回/退出，检查栈上数据 |
| idle-thread | Thread 初始 idle、睡眠前最终复查、让权恢复、真实 timer/handler/sret、sleeping 提前清零 |
| idle-coroutine | 同一路径使用初始 Coroutine，检查仅 poll 一次，之后恢复原 Thread/Trap 调用栈 |
| lifecycle-thread | 先验证生命周期 API、无用户栈提前分配、单次 VSpace 引用释放和 RV64 受控入口，再走 Thread idle |
| lifecycle-coroutine | 上述初始化之后走 Coroutine idle，保留初始化前后两组测试，不假定前者可被后者替代 |
| retired-stack | timer → handler → sret → poll 返回四分支，再恢复另一 Thread，检查无遗漏退休栈；不在测试侧代做 reap |

共 12 次 QEMU 启动，每次 20 秒超时；退出码、场景 PASS 和专项标记都必须正确，出现 FAIL 即失败。CPU_NUM=4 只是编译配置，不等于四个 hart 同时运行。

## 测试怎样工作

主机用例调用生产数据结构和状态机，以 mock 实现 Task/IRQ/Stack 等 OS 接口；部分竞争使用 std::thread、原子变量和屏障。mock 上下文恢复通常只检查调用，不模拟 CPU 寄存器。x86_64 受控入口与 poll 返回汇编例外，会真实执行。

QEMU 运行静态链接 vsched2 的独立最小 RV64 内核，提供真实 S 态切栈、timer trap 和 sret。生命周期的 UserData 使用测试别名，不创建真实用户页表。vDSO 检查另行链接真实 so，但不在这个测试内核中动态加载它。

因此，本测试集覆盖已有库内用例和最小硬件路径，不能替代 StarryOS 的用户映射、动态加载、新池化 K 的完整用户恢复、真实 SMP、进程退出/exec 和设备取消验收。

## 文件组织

```text
scripts/code-check/
├── run-checks.py             唯一完整入口
├── check-state-access.py     状态访问审计
├── check-vdso.py             最终全部导出和 vtable 检查
├── host/                    97 项主机用例，按功能划分
├── vdso-check/              共用真实 vDSO 构建器
├── kernel-smoke/            六类场景共用的最小内核
├── user-entry-smoke.rs       仅 code-check feature 下的真实入口自检
├── check-doc-links.py        文档链接检查，独立于代码运行验证
└── check-drawio-png.py       提交时绘图同步检查
```

host 内 irq/task/ready_queue/stack/receive_queue/shared_queue/shadow/trap/scheduling_loop/idle/process 对应原 C1～C10 用例；wait/runtime_task/user_scheduler 对应等待、稳定通知、池化 K、清理和用户区间补修。它们都是最终测试集的组成部分，不是十套独立阶段测试。

Task/TrapInfo mock 仍集中在 host/task.rs，相关用例复用同一组 vtable，避免重复初始化导致测试相互覆盖；生产代码只调整 cfg(test) 路径，不改调度行为。旧测试文件是移动归类，并非删除原回归断言。

## 环境与产物

需要 Python 3、nightly-2025-12-12 工具链、已安装的 x86_64/RV64 目标与离线依赖、readelf、riscv64-linux-musl-ld、qemu-system-riscv64。测试包不升级或更换依赖，不修改任何 OS 仓。

默认复用 /tmp/vsched2-code-check 下的 Cargo 缓存。每个检查的输出保存在 logs/，summary.json 记录本轮命令、结果、日志位置及主机测试数；每轮启动先标记 running，不能把上轮 passed 当作本轮结果。需要隔离输出时：

```bash
python3 scripts/code-check/run-checks.py --output-root /tmp/vsched2-final-check
```

旧阶段文档中的命令和日志仅为当时的验证证据，已被本入口取代。文档链接/PNG 检查仍独立保留，scripts 下原兼容入口不属于调度阶段测试，不因这次整理删除。

## 整理验证

整理前已实跑全部旧主机用例和六类 QEMU 组合；整理后核对原 97 个测试函数完整保留，并通过最终入口重跑全部检查。结果及迁移范围见[实现问题补修记录](../../doc/plans/0003-scheduler-refactor/runtime-followups.md)。
