//! 仅用于正常返回的短临界区，不跨任务切换或非局部跳转持有。
//! C1 审核：为已有短 API 内聚 IRQ 保护，用户态 no-op；不替代锁或用户态可重入协议。
//! 依据：doc/design/irq-interface.md「规则与不变量」、
//! doc/analysis/reentrancy/outside-loop-apis.md「就绪队列入队 API」「当前任务/栈 API」。

use core::marker::PhantomData;

use crate::interface::{Irq, IrqVirtImpl};

/// 按原状态恢复本核中断；原始指针标记阻止跨线程传递或共享。
///
/// 该 guard 不获取任务锁或队列锁，也不能屏蔽用户态调度代码受到的 trap。
/// yield/block/exit 和调度循环必须显式保存状态，不能依赖此 guard 的 Drop。
#[must_use = "IRQ guard 必须持有到临界区结束"]
pub(crate) struct IrqGuard {
    // RF-06：先建立保护才调用 IRQ/CPU vtable；字段最后析构，晚于 restore。
    region: crate::schedule::user::UserRegion,
    // C1 审核：状态只保存并原样返回；标记使 guard 不能跨线程传递，且不增加运行时开销。
    state: usize,
    _local: PhantomData<*mut ()>,
}

impl IrqGuard {
    pub(crate) fn new() -> Self {
        let region = crate::schedule::user::UserRegion::new();
        // C1 审核：注册好的当前域实现负责 disable，不在开中断时读取 IN_KERNEL。
        Self {
            region,
            state: IrqVirtImpl::disable(),
            _local: PhantomData,
        }
    }
}

impl Drop for IrqGuard {
    fn drop(&mut self) {
        // C1 审核：嵌套或原本关闭时也恢复原状态，不能无条件打开中断。
        IrqVirtImpl::restore(self.state);
    }
}

// C2-11 审核：测试实现统一在 scripts/code-check，仍使用私有模块测试能力。
#[cfg(test)]
#[path = "../scripts/code-check/host/irq.rs"]
mod tests;
