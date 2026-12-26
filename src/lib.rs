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
#[cfg(any(feature = "vdso_only", test))]
mod shadow;
// C9-01 审核：idle 登记和睡眠复查供实际循环/同一套主机测试使用，不进入 VVAR。
#[cfg(any(feature = "vdso_only", test))]
mod idle;
#[cfg(any(feature = "vdso_only", test))]
mod task_state;
// C7-01 审核：固定 handler/完成交接供实现和同一套主机测试使用，不扩展 OS trait。
#[cfg(any(feature = "vdso_only", test))]
mod trap_handler;

pub use api::*;
pub use current::VvarData;
pub use interface::*;

// C2-11 审核：主机测试夹具与验证脚本集中到 scripts/code-check，不进入 vDSO 生成物。
#[cfg(test)]
extern crate std;
#[cfg(test)]
#[path = "../scripts/code-check/c2-task-tests.rs"]
mod c2_tests;

// C4-07 审核：栈测试仍放在统一目录，只在主机测试中注册 Stack mock，不进入 vDSO。
#[cfg(test)]
#[path = "../scripts/code-check/c4-stack-tests.rs"]
mod c4_tests;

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
