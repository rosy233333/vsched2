// C4-01 审核：StackHandler 只管理一个 CPU；CPU 选择放在外层，锁内不查询/遍历 CPU。
// 依据：doc/design/trap.md I-11、B2 S-01/S-04。
use crate::interface::{Stack, StackVirtImpl, STACK_POOL_SIZE};
use heapless::index_map::FnvIndexMap;
use vdso_helper::log::warn;

// /// 对栈进行封装
// ///
// /// 用来储存栈基址，后续可以加入新的内容。通过调用 alloc 和 dealloc 接口进行栈的分配和回收
// ///
// /// ### 注意
// ///
// /// 这里需要保证之后对 Task 进行封装时，线程的栈使用的是 StackWapper，否则在栈池中的`switch_to_thread_stack`会错误的调用 Drop
// ///
// /// ### TODO
// ///
// /// 考虑使用 manually drop 来解决上述问题
// #[derive(Debug)]
// pub struct StackWapper {
//     /// 栈基址
//     pub base: usize,
//     /// 是否是初始栈（不能被释放）
//     pub is_init: bool,
// }

// impl StackWapper {
//     /// 分配一个新的栈
//     pub fn new() -> Self {
//         let base = StackVirtImpl::alloc() as usize;
//         Self {
//             base,
//             is_init: false,
//         }
//     }

//     /// 从一个已有的栈中获取一个新实例
//     pub fn from_raw(base: usize) -> Self {
//         Self {
//             base,
//             is_init: false,
//         }
//     }

//     /// 根据栈底创建新的初始栈实例
//     pub fn from_raw_init(base: usize) -> Self {
//         Self {
//             base,
//             is_init: true,
//         }
//     }

//     /// 回收栈
//     pub fn dealloc(self) {
//         assert!(!self.is_init);
//         StackVirtImpl::dealloc(self.base as *mut ());
//     }
// }

// // impl Drop for StackWapper {
// //     /// 回收栈
// //     fn drop(&mut self) {
// //         StackVirtImpl::dealloc(self.base as *mut ());
// //     }
// // }

// impl Default for StackWapper {
//     fn default() -> Self {
//         Self {
//             base: 0,
//             is_init: false,
//         }
//     }
// }

// impl From<usize> for StackWapper {
//     fn from(base: usize) -> Self {
//         Self {
//             base,
//             is_init: false,
//         }
//     }
// }

// impl From<StackWapper> for usize {
//     fn from(stack: StackWapper) -> Self {
//         stack.base
//     }
// }

/// 栈池管理器
///
/// 管理栈的分配和回收，提供栈切换的接口
#[derive(Debug)]
pub struct StackHandler {
    /// 空栈的集合
    pub(crate) free_stacks: FnvIndexMap<usize, &'static mut StackVirtImpl, STACK_POOL_SIZE>,
    /// 当前使用的栈
    pub(crate) current_stack: Option<&'static mut StackVirtImpl>,
    /// 放入sscratch等寄存器中，供中断入口使用的栈
    pub(crate) trap_stack: Option<&'static mut StackVirtImpl>,
    // C8-08 审核：内核只访问本槽标量；用户入场后才把 object 转成所属域引用。
    pub(crate) entry_stack: Option<crate::UserStack>,
    // RF-05：恢复暂停现场时保留本核尚未使用的入口空栈；回到用户域后再回池。
    // 内核只移动固定布局值，不执行用户栈方法，也不把暂停业务栈放入 retired。
    spare_entry: Option<crate::UserStack>,
    // C8-04 审核：活动空栈先挂在此处，实际离栈后才回收到 free_stacks。
    retired_stack: Option<&'static mut StackVirtImpl>,
}

impl StackHandler {
    // C10-05 审核：只检查本域私有槽是否仍承载执行；不解引用任何 Stack 指针或调用用户方法。
    pub(crate) fn is_inactive(&self) -> bool {
        self.current_stack.is_none() && self.retired_stack.is_none() && self.trap_stack.is_none()
    }
    // C4-01 审核：空池不分配物理栈；各 CPU/进程在首次使用前独立初始化。
    pub(crate) const fn new() -> Self {
        Self {
            free_stacks: FnvIndexMap::new(),
            current_stack: None,
            trap_stack: None,
            entry_stack: None,
            spare_entry: None,
            retired_stack: None,
        }
    }

    // /// 创建一个新的栈管理器
    // pub(crate) fn new() -> Self {
    //     let mut stacks = Vec::new();
    //     for _ in 0..STACK_POOL_SIZE - CPU_NUM {
    //         stacks
    //             .push(unsafe { StackVirtImpl::from_mut(StackVirtImpl::alloc()) })
    //             .expect("failed to create new stack");
    //     }
    //     Self {
    //         free_stacks: stacks,
    //         current_stack: [Some(unsafe { StackVirtImpl::from_mut(StackVirtImpl::alloc()) });
    //             CPU_NUM],
    //     }
    // }

    pub(crate) fn alloc_stack(&mut self) -> &'static mut StackVirtImpl {
        // 这里因为持有的是可变引用，所以两次获取应该没有问题？
        if let Some((&addr, _)) = self.free_stacks.iter().next() {
            self.free_stacks.remove(&addr).unwrap()
        } else {
            // C8-04 审核：分配失败先拒绝，不能先对空地址构造引用再检查栈顶。
            let ptr = StackVirtImpl::alloc();
            assert!(!ptr.is_null(), "stack allocation failed");
            unsafe { StackVirtImpl::from_mut(ptr) }
        }
    }

    pub(crate) fn dealloc_stack(&mut self, stack: &'static mut StackVirtImpl) {
        let addr = stack as *mut StackVirtImpl as usize;
        self.free_stacks.remove(&addr);
        match self.free_stacks.insert(addr, stack) {
            Err((_, stack)) => stack.dealloc(),
            Ok(_) => {}
        }
    }

    // C8-04 审核：只转交所有权，不立即回收；调用者须在下一次切换后执行 reap。
    pub(crate) fn retire_current(&mut self) {
        if let Some(stack) = self.current_stack.take() {
            assert!(self.retired_stack.is_none(), "unreaped active stack");
            self.retired_stack = Some(stack);
        }
    }

    // C8-04 审核：新栈续行/线程返回/下次内核 trap 调用；不能在 retire 的同一旧栈上调用。
    pub(crate) fn reap_retired(&mut self) {
        if let Some(stack) = self.retired_stack.take() {
            self.dealloc_stack(stack);
        }
        // RF-05：只有本域执行的回收入口调用；这是未运行过的入口空栈，不是当前续体栈。
        if let Some(entry) = self.spare_entry.take() {
            let stack = unsafe { StackVirtImpl::from_mut(entry.object as *mut ()) };
            self.dealloc_stack(stack);
        }
    }

    /// RF-05：受控区间外已暂停，内核只转移描述符值；不解引用用户 Stack 或读写栈内容。
    pub(crate) fn suspend_shadow(&mut self, expected: usize) {
        assert!(self.entry_stack.is_none() && self.retired_stack.is_none());
        let actual = self.current_object();
        assert_eq!(actual, expected, "captured stack differs from active user stack");
        self.current_stack.take();
    }

    // RF-05：只读描述符地址值，不调用用户 Stack vtable；用于原核完整捕获。
    pub(crate) fn current_object(&self) -> usize {
        self.current_stack.as_ref().map_or(0, |s| &**s as *const _ as usize)
    }

    /// RF-05：目标核无其它用户续体运行，恢复用户 current_stack 的所有权记录，不调用其方法。
    pub(crate) fn restore_shadow(&mut self, object: usize) {
        assert!(self.current_stack.is_none() && self.retired_stack.is_none());
        // RF-05：sret 后可能尚未来得及执行本域 reap 就再次 trap；已有空入口仍可保留，
        // 不能把“未执行用户回收”当作另一条活跃业务栈，更不能覆盖而泄漏。
        if self.entry_stack.is_some() {
            assert!(self.spare_entry.is_none());
            self.spare_entry = self.entry_stack.take();
        }
        self.current_stack = (object != 0).then(|| unsafe { StackVirtImpl::from_mut(object as *mut ()) });
    }

    // RF-05：再次普通入场时复用尚未执行的入口空栈，避免连续 trap 累积额外槽位。
    pub(crate) fn reuse_spare_entry(&mut self) {
        if self.entry_stack.is_none() { self.entry_stack = self.spare_entry.take(); }
    }

    // C8-08 审核：只在目标用户域调用，核验内核传来的入口记录后接管对象。
    pub(crate) fn adopt_entry(&mut self) {
        let entry = self.entry_stack.take().expect("missing user entry stack");
        assert!(entry.is_valid());
        assert!(self.current_stack.is_none());
        let stack = unsafe { StackVirtImpl::from_mut(entry.object as *mut ()) };
        assert_eq!(stack.base() as usize, entry.sp, "user entry sp mismatch");
        self.current_stack = Some(stack);
    }

    // C8-08 审核：into_kernel 为非返回入口；K 保护被中断的交接，内核只能在真正离开后复用。
    // 借用线程栈时没有 current_stack，另取一条空栈作下次入口，不交出挂起线程的栈。
    pub(crate) fn prepare_user_departure(&mut self) {
        assert!(self.entry_stack.is_none());
        let stack = self
            .current_stack
            .take()
            .unwrap_or_else(|| self.alloc_stack());
        self.entry_stack = Some(crate::UserStack {
            object: stack as *mut _ as usize,
            sp: stack.base() as usize,
        });
    }

    pub(crate) fn set_current_stack(
        &mut self,
        stack: &'static mut StackVirtImpl,
    ) -> Option<&'static mut StackVirtImpl> {
        let stack_ptr = stack as *mut _ as usize;
        let stack_base = stack.base() as usize;
        // C4-01 审核：按既定方案删除跨 CPU 扫描，不引入另一把全局检查锁。
        // 跨核交接仍须先离开旧栈并完成所有权转移；本地池隔离不能替代 C8 的时序保证。
        let old_stack = self.current_stack.replace(stack);
        if let Some(old_stack) = old_stack {
            let old_stack_ptr = old_stack as *mut _ as usize;
            let old_base = old_stack.base() as usize;
            // warn!(
            //     "set current stack: {:#x}(base {:#x}) -> {:#x}(base {:#x})",
            //     old_stack_ptr, old_base, stack_ptr, stack_base
            // );
            Some(old_stack)
        } else {
            // warn!(
            //     "set current stack: None -> {:#x}(base {:#x})",
            //     stack_ptr, stack_base
            // );
            None
        }
    }

    pub(crate) fn take_current_stack(&mut self) -> &'static mut StackVirtImpl {
        let stack = self
            .current_stack
            .take()
            .expect("Error: Failed to take current stack");
        let stack_ptr = stack as *mut _ as usize;
        let stack_base = stack.base() as usize;
        // warn!(
        //     "set current stack: {:#x}(base {:#x}) -> None)",
        //     stack_ptr, stack_base
        // );
        stack
    }

    /// 为当前核心分配trap栈并写入`trap_stack`变量中。
    ///
    /// 返回分配的栈基址，后续需要将其写入对应寄存器（如`sscratch`）中。
    ///
    /// 如果当前地址空间有处理trap的需求，则需在初始化时调用该函数。
    ///
    /// 否则，无需调用。
    pub(crate) fn alloc_trap_stack(&mut self) -> *mut () {
        // for i in 0..CPU_NUM {
        //     let stack = self.alloc_stack();
        //     let old = self.trap_stack[i].replace(stack);
        //     assert!(old.is_none());
        // }
        let stack = self.alloc_stack();
        let base = stack.base();
        // warn!("alloc trap stack: {:#x}", base as usize);
        let old = self.trap_stack.replace(stack);
        assert!(old.is_none());
        base
    }

    /// 将传入的栈写入`trap_stack`变量中。传入的栈需要已经放入`sscratch`等寄存器中，供中断入口使用。
    ///
    /// 该函数返回`trap_stack`中原有的栈，因为在中断入口中调用，因此返回的栈就是`sscratch`的旧值，也就是当前正在使用的栈。
    ///
    /// 之后，需要将返回的栈写入`current_stack`中，以维护栈状态。
    pub(crate) fn set_trap_stack(
        &mut self,
        stack: &'static mut StackVirtImpl,
    ) -> Option<&'static mut StackVirtImpl> {
        self.trap_stack.replace(stack)
    }

    /// self切换到空栈，返回空栈的栈底。
    ///
    /// 对应黄色框部分
    ///
    /// 参数：
    /// - `stack_status`: 代表当前栈的状态，0为空栈，1为非空栈。
    pub(crate) fn get_empty_stack(&mut self, _stack_type: usize) -> usize {
        // C4-06 审核：保留旧空栈判断和调用约定；真实 sp/栈状态位的一致性在 C8 成套修改。
        if self.current_stack.is_none() {
            // 非空栈，需要切到空栈
            let empty_stack = self.alloc_stack();
            // warn!(
            //     "get_empty_stack: switch to stack {:#x}",
            //     empty_stack as *mut _ as usize
            // );
            let old_stack = self.set_current_stack(empty_stack);
            // info!("get_empty_stack");
            assert!(old_stack.is_none());
        }
        self.current_stack.as_ref().unwrap().base() as usize
    }

    /// 切换到线程栈
    ///
    /// 对应蓝色框部分
    ///
    /// 参数：
    /// - `thread_stack`: 代表线程栈，如果为 None，则不设置当前栈，否则将当前栈设置为 thread_stack。
    /// - `stack_status`: 代表当前栈的状态，0为空栈，1为非空栈。
    // C8-14 审核：没有活动调用者；旧实现仅改 current_stack 就回收旧栈，未证明离栈。
    // 停用保留供审核，新的恢复路径统一由 main_loop::run_task 交接 retired。
    #[cfg(any())]
    pub(crate) fn get_thread_stack(
        &mut self,
        thread_stack: Option<&'static mut StackVirtImpl>,
        _stack_type: usize,
    ) {
        // C4-06 审核：仅将池操作改成本核；旧回收时机仍由调用方负责，留 C8 核对离栈后回收。
        // 本函数不执行 sp 切换，不能因 current_stack 改变就推断旧栈已经不活动。
        let old_stack = {
            if let Some(stack) = thread_stack {
                // warn!(
                //     "get_thread_stack: switch to stack {:#x}",
                //     stack as *mut _ as usize
                // );
                let stack = self.set_current_stack(stack);
                // info!("get_thread_stack, thread_stack = Some");
                stack
            } else {
                let stack = self.current_stack.take();
                // info!("take current_stack: {:#x?}", stack);
                // info!("get_thread_stack, thread_stack = None");
                stack
            }
        };
        if let Some(old_stack) = old_stack {
            self.dealloc_stack(old_stack);
        }
    }
}

impl Default for StackHandler {
    fn default() -> Self {
        // C4-01 审核：Default 与显式初始化使用同一个单 CPU 空池构造器。
        Self::new()
    }
}
