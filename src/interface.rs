// 启用了 #![deny(missing_docs)]，但这里缺少注释，先允许missing_docs，后续再补充注释。
#![allow(missing_docs)]

use core::task::Poll;
// C1 审核：接口层不再引入 kernel_guard 的类型，避免共享 ABI 依赖内核实现。
// 依据：doc/design/irq-interface.md「接口影响」。
use vdso_helper::{trait_interface, use_mut_cfg};

use_mut_cfg!();

// RF-05/09：K 的平台适配独立于任务操作；注册本接口后才可启用池化 K。
trait_interface! {
    /// 池化 K 的 OS 适配：库管理池和恢复权，OS 提供具体内核对象及 CPU/TLS 交接。
    ///
    /// RF-09：以下五个回调均在内核关中断时执行，不得阻塞、重入调度或等待暂停的用户锁。
    /// 用户对象地址只是不透明身份；不能调用用户 Task/Stack vtable 或在内核析构用户对象。
    /// 完整寄存器保存仍由 OS trap 入口完成，真正返回仍走 Task::restore_trap_context。
    pub trait ShadowRuntime {
        /// 创建一个尚未持有用户现场的 K，供库安装到本核槽或替代槽。
        ///
        /// # 调用时机与 OS 操作
        /// 初次启用或需要替代 K 时，库先查空闲缓存；没有可复用对象才调用本函数。
        /// OS 分配内核任务、独立且稳定的完整 trap 保存区，并构造 ShadowRecord。
        /// K 的身份属于内核域，tid 非零且唯一；用户恢复目标另由库记录。
        /// 不执行业务入口、不加入就绪队列，也不为用户分配栈；库负责登记和状态初始化。
        ///
        /// # 参数与返回值
        /// 无参数。返回新 ShadowRecord 的稳定地址，其 task 指向新建的内核 K。
        /// 记录、K 和保存区交付后须一直保活，直到库通过 release 归还释放责任。
        /// 分配失败先清理未交付的部分资源，可以返回空；当前库会报错终止，不重试或退回绑定等待。
        ///
        /// # 约束与示例
        /// 库不持池登记锁调用本函数；实现不能等待被暂停用户任务或用户栈池释放资源。
        /// 例如 CPU0 的 K_A 脱离前需要替代容器，缓存空时创建 K_B，接收下一次用户 trap。
        fn allocate() -> *mut crate::ShadowRecord;

        /// 真正销毁库不再保留的空闲 K，而不是仅把 K 归还缓存。
        ///
        /// # 调用时机与 OS 操作
        /// 库确认恢复尾部已不再读取 K 后先允许复用；空闲缓存过多时才移除记录并调用本函数。
        /// OS 释放 allocate 所创建的 K、独立保存区及 ShadowRecord，不处理用户任务的析构。
        /// 正常恢复路径在下一次真正 trap 后才回收；handler 完成不代表此刻就能释放 K。
        ///
        /// # 参数与返回值
        /// record 是已从登记链移除的有效记录地址，可通过 record.task() 找到对应内核 K。
        /// 释放责任在本次调用交还 OS；返回 () 后，库不会再次使用这个记录或 K。
        /// 服务方必须已结清旧引用；完成后只传递 TrapId，不能保留旧 K 指针等待复用。
        ///
        /// # 约束
        /// 库释放池登记锁后调用本函数。不释放用户栈、不调用用户 Task/Stack 方法。
        fn release(record: *mut crate::ShadowRecord);

        /// 在业务现场脱离原核前，交出 OS 自己维护的本核执行关联。
        ///
        /// # 调用时机与 OS 操作
        /// 完整 trap 现场已存入 K、替代 K 已准备好，且确认处于用户调度区间外时调用。
        /// OS 将恢复仍需的 CPU/TLS 关联留在自己的稳定记录中，并解除原核独占关联，
        /// 使原核能运行其它用户任务。若平台没有额外关联需要交接，校验后返回 true 即可。
        /// 用户栈描述符和 K 绑定关系随后由库交接，不能在这里重复操作用户栈池或发布 U。
        ///
        /// # 参数与返回值
        /// saved 描述暂停的用户执行流，含域/实例、目标 TaskId、原指针值、栈及区间信息；
        /// 它不是完整寄存器现场。user/stack 只是不透明用户地址，不能在内核解引用。
        /// true 表示 OS 侧交接完成；false 表示不能安全交出。当前库会报错终止，不异步等待。
        ///
        /// # 示例
        /// A 从 CPU0 暂停后将来可能在 CPU1 恢复；OS 不能继续把 CPU0 的私有记录独占绑定给 A。
        /// 不能为了清关联丢弃 A 恢复所需的信息，也不能修改 A 的用户 TCB 为 Ready/Blocked。
        fn prepare_suspend(saved: crate::UserContinuation) -> bool;

        /// 在 K 真正返回用户态前，准备恢复核的平台记录和最终恢复现场。
        ///
        /// # 调用时机与 OS 操作
        /// 库已取得唯一恢复权并准备下一次 trap 容器，在实际恢复前调用；Discard 不走这里。
        /// OS 准备目标核的用户执行关联、TLS 及尚需补齐的 trap 现场；区间内原核恢复也会调用，
        /// 不要求前面一定调用过 prepare_suspend。结果通常已由完成方写回，不再次处理原请求。
        ///
        /// # 参数
        /// task 是持有本次完整 trap 现场的内核 K，不是用户 U，可以用内核自己的类型访问。
        /// saved 是原用户执行流的标量记录；其中的用户对象地址不允许在内核直接解引用。
        /// disposition 指明去向：Resume 继续原现场；Cancel 观察取消结果并协作退出；
        /// UserCleanup 使用调用方已准备的安全清理入口、独立合法栈和实际清理身份。
        /// UserCleanup 仍须满足安全废弃前提，不能仅改 PC 来跳过活跃 Rust 帧或持锁区间。
        ///
        /// # 返回值与职责边界
        /// 返回与最终现场一致的执行身份、栈描述符和区间信息；pid/epoch 必须保持原运行时。
        /// 普通恢复还必须保留原 user；清理恢复返回清理执行流的身份，不能继续声称是旧 U。
        /// 失败返回 pid=0；库拒绝继续恢复并报错，不存在以旧现场兜底的返回路径。
        /// 库随后恢复自己的栈/身份记录并调用 Task::restore_trap_context；本函数不执行 sret，
        /// 不重复修改库的 CURRENT_TASK/栈池，也不回滚其它执行流已更新的共享队列。
        ///
        /// # 示例
        /// A 原在 CPU0 运行，K_A 在 CPU1 被选中；此处准备 CPU1 的 OS 关联及 A 的用户 TLS。
        fn prepare_restore(task: *mut (), saved: crate::UserContinuation, disposition: crate::ShadowDisposition) -> crate::UserContinuation;

        /// 承接不再恢复的旧用户现场的资源责任，不进入 prepare_restore 或用户返回。
        ///
        /// # 调用时机与 OS 操作
        /// Discard 被选中后调用，例如旧域整体终止或 exec 废弃旧运行时。
        /// 调用侧须已停止该域执行及新增发布，结清或保活仍在途的服务/设备写入。
        /// OS 根据自己的资源记录解除执行关联，把栈、映射等交给合法的所属域/进程回收机制；
        /// 仍被使用的资源继续保活，不能仅因 K 不恢复就立即释放。
        ///
        /// # 参数与返回值
        /// saved 是废弃现场的域、实例和资源关联线索，不授予访问用户 TCB/栈对象的权限。
        /// 返回 () 表示 OS 已接过旧现场的资源责任，并保证该现场不会再次运行；
        /// 不表示所有 I/O 已自动取消或所有内存已经释放，也不替代完整的进程退出/exec 协议。
        /// K 容器自身仍由库回收，必要时另调 release，不能在这里销毁 K 或重复归还它的资源。
        ///
        /// # 约束
        /// 调度区间内可能存在半完成栈槽，不能按区间外正常脱离的假设强行清空；
        /// 不执行用户 vtable，不把释放栈内存当成栈上局部变量已经完成 Drop。
        fn discard(saved: crate::UserContinuation);
    }
}

// C1 审核：新增独立 IRQ vtable，用户/内核各注册自己的实现，不靠 IN_KERNEL 动态选择。
// 依据：doc/design/irq-interface.md「接口」「vtable 初始化」。
trait_interface! {
    /// 当前特权级的中断控制，由 OS 或用户运行时分别初始化 vtable。
    ///
    /// 内核实现负责保存、关闭和恢复本核中断；用户实现必须为 no-op。
    /// 返回的 usize 是不透明状态，只能原样交回同一实现，不能跨特权级使用。
    pub trait Irq {
        /// 保存原中断状态并关闭本核中断；用户实现返回固定值，不执行特权指令。
        fn disable() -> usize;
        /// 恢复 disable 返回的状态；用户实现不做任何操作。
        fn restore(state: usize);
    }
}

trait_interface! {
    /// 任务的描述，以及执行流切换
    pub trait Task {
        /// 任务状态
        /// C2-03 审核：调用方必须持有 state_lock；访问器不自行获取锁（OS 契约「状态/action 同步约定」）。
        fn state(&self) -> TaskState;
        /// 设置任务状态，返回任务的旧状态。
        /// C2-03 审核：同 state，须在完整状态/队列交接的临界区内调用，不能内部重复获取锁。
        fn set_state(&self, state: TaskState) -> TaskState;
        /// 将一个action存储在TCB中，返回旧的action
        /// C2-03 审核：action 与 state 使用同一把状态锁；依据 B2 T-09/Q-076。
        fn set_action(&self, action: SchedAction) -> SchedAction;
        /// 获取任务状态锁
        ///
        /// 返回的指针代表获取的guard，会且仅会传入同一个任务的`state_lock_release()`中。
        ///
        /// 在持有锁期间，会获取和修改任务的`state`和`action`。
        fn state_lock_acquire(&self) -> *const ();
        /// 释放任务状态锁
        fn state_lock_release(&self, lock: *const ());
        /// 任务优先级
        fn priority(&self) -> isize;
        /// C2-01 审核：返回最近保存的上下文形式，区分线程、协程和 trap；依据 Q-064。
        /// OS 在保存完成、发布可运行状态之前更新该类型；运行期间不由其它执行流修改。
        fn context_type(&self) -> ContextType;
        /// 判断任务是否为内核态任务
        ///
        /// ## 两种特权级
        ///
        /// - 若需获取当前所处的特权级，使用`IN_KERNEL`，也可以使用`schedule_loop`中设置的特定寄存器。
        /// - 若需获取`current_task`的特权级，使用`get_current_task().is_kernel()`。
        ///
        /// 两者不一定相同，例如从用户态任务trap到内核的情况，`IN_KERNEL = true`，`get_current_task().is_kernel() = false`。
        fn is_kernel(&self) -> bool;
        /// 获取任务所处的进程id，也就是任务所处地址空间的所属进程的id，
        /// 因此某些内核态任务也可能属于某个进程。
        ///
        /// 此处的进程id即为全局进程表`PROCESS_INFO_TABLE`的索引
        fn pid(&self) -> usize;
        /// 设置任务的pid，也就是任务所处地址空间的所属进程的id，
        /// 此处的进程id即为全局进程表`PROCESS_INFO_TABLE`的索引。
        fn set_pid(&self, pid: usize);
        /// 保存线程上下文，然后进入`api::raw_thread_entry`。
        /// 下次从上下文中恢复后，从该函数中返回。
        ///
        /// 不需修改任务状态，不需开关中断（调用此函数时一定已经关中断）。
        ///
        /// 调用此函数时，`self`一定是当前任务。
        /// RF-06：新用户协议由 yield/park/block/exit 在调用前进入保护；自定义直接调用者
        /// 必须先 enter_user_scheduler，再取得 CPU/栈槽。不能等到 raw_thread_entry 后才补标记。
        fn resched(&self);
        /// C2-01 审核：恢复同特权级线程上下文；不切地址空间或设置当前栈，依据 Q-064。
        /// C8-10 审核：内核恢复时 IRQ 保持关闭，实际恢复后由返回包装/首次启动包装调用
        /// resume_current_thread；不要在仍使用旧调度栈时提前打开 IRQ。
        fn restore_thread_context(&self);
        /// C2-01 审核：通过 sret/iret 恢复 trap 上下文；特权级由保存现场决定，依据 Q-064。
        /// 调用方已设置地址空间、当前任务和栈；调用前释放所有任务/队列锁。
        /// C8-09 审核：用户 K 的完整现场独立存放在 K，不再借用入口临时保存帧；恢复所用
        /// 内核载体是调度循环的当前栈，不要求 K.thread_stack；用户 sp 由现场恢复。
        fn restore_trap_context(&self);
        /// 恢复协程上下文，函数返回时自动保存了协程上下文。
        /// C8-04 审核：内部 resched 暂存的 Thread 已恢复且 poll 正常返回后，OS 适配须清除
        /// 过期 Thread 栈所有权并报告 Coroutine；当前活动栈交还调度循环，不能在 poll 内释放。
        /// RF-06：新用户协议下，callback 包含业务 poll，期间允许迁移；如 wrapper 还会访问
        /// per-CPU 状态，须在业务前完成并结束保护，或在业务返回后显式 enter_user_scheduler。
        /// 正常返回前须配对结束额外保护；只读写本任务字段无需额外标记。
        fn poll(&self, cx: &mut core::task::Context<'_>) -> Poll<isize>;
        /// 获取线程上下文保存的`Stack`指针。
        /// C8-09 审核：普通 Thread/内核 Trap 使用；完整独立保存的用户 K 不要求提供此指针。
        fn thread_stack(&self) -> *mut ();
        /// 设置协程运行返回值
        fn set_return_value(&self, value: isize);
        /// C2-02 审核：接收方将唤醒数据写入本域 TCB，不提供跨域 getter；依据 B2 T-03。
        /// 当前支持 64 位目标，OS 必须保证单次原子 u64 写；不隐含任务唤醒或状态变化。
        fn set_wake_data(&self, data: u64);
        /// 设置中断状态
        ///
        /// 用于在上下文保存时保存任务的中断状态并存储进任务中，在上下文恢复时恢复对应的中断状态。
        ///
        /// 中断状态可以视为上下文的一部分。
        /// C1 审核：使用不透明 usize 替代 IrqSave::State；依据 IRQ 设计「接口影响」。
        fn set_irq_state(&self, state: usize);
        /// 获取中断状态
        ///
        /// 用于在上下文保存时保存任务的中断状态并存储进任务中，在上下文恢复时恢复对应的中断状态。
        ///
        /// 中断状态可以视为上下文的一部分。
        /// C1 审核：与 set_irq_state 一致，不把内核 guard 类型暴露给用户运行时。
        fn get_irq_state(&self) -> usize;
        /// 释放一个已经退出的任务
        ///
        /// 如果要提供对任务join的支持，则该函数中还需实现通知等待该任务退出的任务的机制。
        fn dealloc(&self);
        /// RF-09：稳定的域内任务号，统一放入 Task，不再单独注册 TaskIdentity。
        ///
        /// OS/用户运行时提供本身份域、运行时实例内非零且唯一的 tid，任务存活期间不变。
        /// 只读取稳定字段，不分配、不阻塞、不依赖调度，也不以可变的执行 pid 代替身份。
        /// 用户侧在业务入口发布 tid；内核读取已发布标量，不调用异域 Task vtable。
        /// 追加为第 21 项，保留原 20 项相对顺序；所有实现和 init_vtable_Task 调用须补齐此项。
        fn tid(&self) -> usize;
    }
}

trait_interface! {
    /// 栈的描述
    ///
    /// 只会在栈所在的地址空间中调用。
    pub trait Stack {
        /// 分配栈
        fn alloc() -> *mut ();
        /// 回收栈
        ///
        /// 调用该函数后，不应再使用该栈数据结构
        fn dealloc(&mut self);
        /// 栈底指针
        fn base(&self) -> *mut ();
        /// C8-07 审核：内核在实际目标用户地址空间内按需供应一条入口栈。
        /// 返回目标用户域的对象地址及用户 sp；不得返回内核对象地址或调用用户 vtable。
        /// 仅在用户池无入口栈时调用，失败返回 UserStack::empty()；用户实现不调用它。
        fn alloc_user() -> UserStack;
    }
}

/// C8-08 审核：用户栈池入口交接的固定布局标量；不是可跨域解引用的 Rust 引用。
/// object 的唯一使用权交给目标用户栈池，内核只传递它，不执行其方法或释放。
#[repr(C)]
#[derive(Debug)]
pub struct UserStack {
    /// 目标用户域实现 Stack 的对象地址。
    pub object: usize,
    /// 目标用户虚拟地址空间中、16 字节对齐的初始栈顶。
    pub sp: usize,
}

impl UserStack {
    /// 分配失败/无供应的表示。
    pub const fn empty() -> Self {
        Self { object: 0, sp: 0 }
    }
    /// 只做结构检查，不代替 OS 对映射和存活期的保证。
    pub fn is_valid(&self) -> bool {
        self.object != 0 && self.sp != 0 && self.sp % 16 == 0
    }
}

trait_interface! {
    /// 特权级切换和地址空间切换
    pub trait Context {
        /// C8-06 审核：用户完成本域交接后，以特殊 trap 参数 2 进入内核 kschedule。
        fn into_kernel() -> !;
        /// C8-06 审核：在给定用户栈上进入 raw_uschedule（uschedule 第 1 步）。
        ///
        /// 参数为进入用户态时应该使用的用户栈的栈顶地址，即sp寄存器的值
        ///
        /// C8-06 审核：内核只选中用户进程；进入后由用户调度器选择本域任务。
        fn into_user(ustack: usize);
        // C8-06 审核：Q-064 删除 into_user_context；K 仅通过 restore_trap_context 恢复。
    }
}

trait_interface! {
    /// 同步trap处理接口，同时规定了trap信息数据结构的接口。
    ///
    /// TrapInfo的生命周期在模块内部管理，为了避免直接使用时大小不确定而使用引用形式。
    ///
    /// 外部需在`from_task`中创建`TrapInfo`的`Box`等堆分配实例，并将其转换为引用并返回；
    /// 在`dealloc`中将引用转换回`Box`等堆分配实例并进行释放。
    pub trait TrapInfo {
        /// 从被trap的任务中获取trap信息
        ///
        /// C2-04 审核：传入保存 trap 上下文的内核任务，K 与普通内核任务同类；依据 B2 R-05。
        fn from_task(task: *const ()) -> *const Self;
        /// 处理trap。参数为被trap的任务。
        /// 当被trap的任务与trap处理无关时（例如外部中断），参数为None。
        /// C2-04 审核：0=成功，由 handler 唤醒；1=委派，子服务任务负责；-1=失败。
        /// C7-06 审核：处理不能阻塞 handler；执行路径已按 Q-075 接入。
        /// C2-13 审核：is_shadow 区分 K 与普通内核任务；委派方须保留并传给完成接口。
        /// 依据 OS 契约 Q-075/Q-078；C7-04 已提供 complete_trap 完成发布。
        /// C7-06 审核：返回后模块会释放本 TrapInfo；委派须先移走/复制子任务数据，
        /// 子任务不得继续借用 self。子任务可提前完成，dealloc 不得再访问完成目标。
        fn handle(&self, task: Option<*const ()>, is_shadow: bool) -> isize;
        /// 释放trap信息。
        ///
        /// 在调度模块中，每个由`from_task`创建的`TrapInfo`实例都必须调用一次`dealloc`进行释放。
        fn dealloc(&self);
        // C7-02 审核：Q-070/B2 R-03 删除 new_handler；OS 创建并登记固定 handler。
    }
}

trait_interface! {
    /// 多核接口
    ///
    /// 除了此处以外，还包括编译时通过环境变量修改的核心数`CPU_NUM`。
    pub trait SMP {
        /// 获取当前cpuid
        fn cpu_id() -> usize;
        /// 发送核间中断，用于唤醒正在睡眠的核心
        fn send_ipi(target_cpu: usize);
    }
}

trait_interface! {
    /// 地址空间相关接口
    pub trait VSpace {
        /// 切换地址空间
        ///
        /// 地址空间使用`*mut ()`表示，即为`ProcessInfo`中的`vspace`中的内容。
        fn into_vspace(&self);
        /// 释放表示地址空间的相应数据结构
        ///
        /// 该数据结构在`process_init`中传入vDSO并存储于`PROCESS_INFO_TABLE`中，
        /// 并在`process_drop`函数中释放。
        ///
        /// 不一定要释放页表，例如可能只是降低了引用计数
        fn dealloc(&self);
    }
}

trait_interface! {
    pub trait UserData {
        /// 从内核中访问用户态vDSO私有数据
        ///
        /// 因为即使在一个地址空间中，用户态和内核态的vDSO私有数据也是分开的，因此需要借助这个函数进行地址运算，获得用户态对应数据的引用。
        ///
        /// - `pos` ：为私有数据对象的地址。
        /// - `len` ：为对象的字节长度。
        /// - `vspace` ：为要访问的地址空间，如果为None则访问当前地址空间。
        /// - 返回值：为用户态vDSO私有数据区中对应对象的地址，调用方可以将其转换为对应类型的引用。
        ///
        /// 地址运算的方式如下：
        ///
        /// 以下描述可以参考![此流程图](../doc/archive/1.初版实现/get_user_data流程图.png)。
        ///
        /// 1. 获取内核态中对应变量（`A`）相对于vdso基址（`KBASE`）的虚拟地址偏移量（`offset`）
        /// 2. 获取用户空间中的vdso基址（虚拟地址）（`UBASE`）
        /// 3. 计算得到对应变量在用户空间中的虚拟地址（`B`）
        /// 4. 查询页表将3中的虚拟地址转化为物理地址（`b`）
        /// 5. 通过平移变换将物理地址转化为内核空间中的虚拟地址（`C`）
        ///
        /// 也就是说，`get_user_data(A, vspace) = C`
        ///
        /// # Safety
        ///
        /// - 外界实现的地址翻译必须保证返回的地址在用户态vDSO私有数据区内，且`[addr, addr + size_of::<T>())`完整可访问。
        /// - 因为访问的是用户态子空间的数据，因此不能在切换地址空间前后访问该函数返回的同一份引用。
        fn get_user_data(pos: usize, len: usize, vspace: Option<*mut ()>) -> *mut ();

        /// 获取内核地址在目标用户地址空间中的对应地址。
        ///
        /// 该接口用于在内核态初始化用户调度器中的自引用和函数指针。`pos`可以是
        /// 内核vDSO中的地址A，也可以是内核访问用户共享对象时使用的地址C；返回
        /// 同一物理对象在目标用户地址空间中的地址B。
        ///
        /// 也就是说，该接口支持`A -> B`和`C -> B`两种转换。
        ///
        /// 事件源注册只在初始化或注册路径调用该接口，调度热路径使用已经保存的
        /// 用户态和内核态地址，不会重复执行地址转换。
        ///
        /// 若无法确认整个`[pos, pos + len)`在目标地址空间中存在唯一且连续的对应
        /// 映射，则返回空指针。
        fn get_user_addr(pos: usize, len: usize, vspace: Option<*mut ()>) -> *mut ();
    }
}

/// C2-01 审核：保存形式与任务运行状态独立；用于选择恢复接口，依据 Q-064。
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ContextType {
    /// 同特权级的寄存器和函数栈。
    Thread = 0,
    /// Future 状态机，使用 poll 运行。
    Coroutine = 1,
    /// 硬件 trap 现场，使用 sret/iret 恢复。
    Trap = 2,
}

// C2-01 审核：删除 Blocking，仅保留已定的四态；依据 C0 C2/B2 T-02。
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TaskState {
    /// 就绪状态，可以从就绪队列中取出运行。
    ///
    /// ### 时序
    ///
    /// （被抢占）保存上下文 -> 设置状态为`Ready` -> 放回就绪队列 -> 从`CURRENT_TASK`上清除
    ///
    /// C2-06 审核：（主动让出）设置 action -> 保存上下文 -> 锁内设置 Ready 并入队。
    Ready = 0,
    /// 运行状态。
    ///
    /// ### 时序
    ///
    /// 设置为`CURRENT_TASK` -> 设置状态为`Running` -> 恢复上下文
    Running = 1,
    /// 阻塞状态。
    ///
    /// ### 时序
    ///
    /// 保存上下文后，在状态锁内处理 action/通知并发布 Blocked；不暴露“未保存完成”的过渡态。
    Blocked = 2,
    /// 退出状态。
    ///
    /// ### 时序
    ///
    /// （在任务内设置Exited状态）设置状态为`Exited` -> 保存上下文 -> 从`CURRENT_TASK`上清除
    ///
    /// （协程返回Ready）保存上下文（虽然此时的协程的上下文应该为空） -> 设置状态为`Exited` -> 从`CURRENT_TASK`上清除
    Exited = 3,
}

/// 下一次主动进入调度器时，调度器的行为。
///
/// 暂存在TCB中，在进入调度器后读取。
#[derive(PartialEq, Debug, Clone, Copy)]
pub enum SchedAction {
    /// 阻塞，但不需要放入阻塞队列中（用于处理其它异步函数已经注册了阻塞队列的情况）
    ///
    /// 低32位取值为0。
    ///
    /// JustBlock作为SchedAction的默认值，用于适配协程的poll函数返回Pending时的情况。
    /// C2-12 审核：也用于线程 park_current；不进 block queue，等待外部 Waker（D-007）。
    JustBlock,
    /// 让出
    ///
    /// 低32位取值为1
    Yield,
    /// 阻塞，放入对应id的阻塞队列中
    ///
    /// 低32位取值为2，高32位为阻塞队列id。
    ///
    /// 阻塞队列id由调度器通过`alloc_block_queue`分配，OS不能自行指定；
    /// 进入调度器后，由调度器在同一临界区内完成“检测通知”与“加入阻塞队列”。
    Block(u32),
    /// 退出
    ///
    /// 低32位取值为3
    Exit,
}

impl TryFrom<u64> for SchedAction {
    type Error = u32;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        let upper = (value >> 32) as u32;
        let lower = value as u32;
        match lower {
            0 => Ok(SchedAction::JustBlock),
            1 => Ok(SchedAction::Yield),
            2 => Ok(SchedAction::Block(upper)),
            3 => Ok(SchedAction::Exit),
            _ => Err(lower),
        }
    }
}

impl From<SchedAction> for u64 {
    fn from(action: SchedAction) -> Self {
        match action {
            SchedAction::JustBlock => 0,
            SchedAction::Yield => 1,
            SchedAction::Block(id) => ((id as u64) << 32) | 2,
            SchedAction::Exit => 3,
        }
    }
}
