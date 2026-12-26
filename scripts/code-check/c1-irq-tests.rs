//! C2-11 审核：迁入统一代码测试目录，原 C1 IRQ mock 行为保持不变。
// C1 审核：覆盖 IRQ 设计「验证」的状态配对和用户 no-op；不是 OS 真机测试。
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::*;
use crate::interface::init_vtable_Irq;

const ENABLED: usize = 0x5a;
const USER_STATE: usize = usize::MAX;
static USER_MODE: AtomicBool = AtomicBool::new(false);
static STATE: AtomicUsize = AtomicUsize::new(ENABLED);
static RESTORES: AtomicUsize = AtomicUsize::new(0);

// 同一个 vtable 只初始化一次；mock 分别检查两个域的契约，
// 不把它当作真实 OS 的双映射/双 vtable 测试。
fn disable() -> usize {
    if USER_MODE.load(Ordering::Relaxed) {
        USER_STATE
    } else {
        STATE.swap(0, Ordering::Relaxed)
    }
}

fn restore(state: usize) {
    RESTORES.fetch_add(1, Ordering::Relaxed);
    if USER_MODE.load(Ordering::Relaxed) {
        assert_eq!(state, USER_STATE);
    } else {
        STATE.store(state, Ordering::Relaxed);
    }
}

#[test]
fn irq_vtable_preserves_state_and_scoped_guards() {
    init_vtable_Irq(disable as *const () as usize, restore as *const () as usize);

    // 显式保存路径原样恢复不透明 usize，不能假定只有 SIE 一位。
    let saved = IrqVirtImpl::disable();
    assert_eq!(saved, ENABLED);
    assert_eq!(STATE.load(Ordering::Relaxed), 0);
    IrqVirtImpl::restore(saved);
    assert_eq!(STATE.load(Ordering::Relaxed), ENABLED);

    // 内层恢复仍然关闭，最外层才恢复原状态。
    {
        let _outer = IrqGuard::new();
        {
            let _inner = IrqGuard::new();
            assert_eq!(STATE.load(Ordering::Relaxed), 0);
        }
        assert_eq!(STATE.load(Ordering::Relaxed), 0);
    }
    assert_eq!(STATE.load(Ordering::Relaxed), ENABLED);

    // 原来关中断时退出临界区不能意外开中断。
    STATE.store(0, Ordering::Relaxed);
    drop(IrqGuard::new());
    assert_eq!(STATE.load(Ordering::Relaxed), 0);

    // 普通函数提前返回时也恢复；不涉及任务的非局部跳转。
    fn early_return() -> bool {
        let _guard = IrqGuard::new();
        false
    }
    STATE.store(ENABLED, Ordering::Relaxed);
    assert!(!early_return());
    assert_eq!(STATE.load(Ordering::Relaxed), ENABLED);

    // 用户态 no-op 不读取或更改模拟的内核中断状态。
    USER_MODE.store(true, Ordering::Relaxed);
    let saved = IrqVirtImpl::disable();
    assert_eq!(saved, USER_STATE);
    IrqVirtImpl::restore(saved);
    {
        let _outer = IrqGuard::new();
        let _inner = IrqGuard::new();
    }
    assert_eq!(STATE.load(Ordering::Relaxed), ENABLED);
    assert_eq!(RESTORES.load(Ordering::Relaxed), 8);
}
