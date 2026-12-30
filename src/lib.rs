//! 可移植的统一任务调度模块

#![no_std]
#![warn(missing_docs)]
#![feature(naked_functions)]

pub mod api;
#[cfg(feature = "vdso_only")]
mod arch;
pub(crate) mod block_and_wake;
#[allow(non_snake_case)]
#[allow(missing_docs)]
pub mod current;
#[allow(non_camel_case_types)]
#[allow(missing_docs)]
pub mod interface;
// RF-02：本域通信可复用的等待/责任对象，不进入 VVAR，不改原始 Waker ABI。
pub use block_and_wake::lifecycle;
// RF-03：公开标量标识，登记表仅存在于各合法调用域的私有数据。
use block_and_wake::notification;
pub use notification::NotifyToken;
// RF-04：仅公开 OS 供应/恢复所需类型，不暴露内部注册链。
pub use shadow::cleanup::TaskCleanup;
pub use shadow::pool::{
    RequestId, ShadowDisposition, ShadowRecord, TaskId, TrapId, UserContinuation,
};
// C1 审核：局部 IRQ guard 只供 vDSO 实现和 mock 测试使用，不扩展公开 ABI。
// 依据：doc/design/irq-interface.md；具体保护范围见 C1 实施记录。
#[cfg(any(feature = "vdso_only", test))]
mod irq;
// C8-12 审核：状态/队列交接统一放回调度循环；测试编译同一实现，架构入口按 feature 隔离。
#[cfg(any(feature = "vdso_only", test))]
mod main_loop;
pub mod schedule;
mod stack;
// C6-03 审核：K 的私有状态交接也供主机测试调用，不引入共享区或新 OS trait。
mod shadow;
// C9-01 审核：idle 登记和睡眠复查供实际循环/同一套主机测试使用，不进入 VVAR。
#[cfg(any(feature = "vdso_only", test))]
mod idle;
#[cfg(any(feature = "vdso_only", test))]
mod task_state;
// C7-01 审核：固定 handler/完成交接供实现和同一套主机测试使用，不扩展 OS trait。
#[cfg(any(feature = "vdso_only", test))]
mod trap_handler;

// RF-06：不扩展正常 C ABI，测试内核直接调用相同入口汇编的检查。
#[cfg(all(feature = "code-check", feature = "vdso_only"))]
#[path = "../scripts/code-check/user-entry-smoke.rs"]
pub mod code_check;

pub use api::*;
pub use current::VvarData;
pub use interface::*;

// C2-11/RF-10：主机用例按功能归入 scripts/code-check/host，不进入 vDSO 生成物。
#[cfg(test)]
extern crate std;
#[cfg(test)]
#[path = "../scripts/code-check/host/task.rs"]
mod task_tests;

// C4-07 审核：栈测试仍放在统一目录，只在主机测试中注册 Stack mock，不进入 vDSO。
#[cfg(test)]
#[path = "../scripts/code-check/host/stack.rs"]
mod stack_tests;

// /// 获得ra寄存器的值，测试用
// #[macro_export]
// macro_rules! get_ra {
//     () => {
//         unsafe {
//             let ra: usize;
//             core::arch::asm!("
//                 mv {}, ra
//             ", out(reg) ra, options(nostack));
//             ra
//         }
//     };
// }
