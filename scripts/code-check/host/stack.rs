//! RF-10：栈池交接测试归入最终主机测试集，不切换真实 sp/sscratch 或模拟完整 OS。

use crate::{init_vtable_Stack, stack::StackHandler, Stack, StackVirtImpl, STACK_POOL_SIZE};
use core::sync::atomic::{AtomicUsize, Ordering};
use lazyinit::LazyInit;
use spin::mutex::SpinMutex;
use std::{
    boxed::Box,
    sync::{Arc, Once},
    vec::Vec,
};

static INIT: Once = Once::new();
static NEXT_BASE: AtomicUsize = AtomicUsize::new(0x1000);

struct MockStack {
    base: usize,
    freed: Arc<AtomicUsize>,
}

impl Stack for MockStack {
    fn alloc() -> *mut () {
        Box::into_raw(Box::new(Self {
            base: NEXT_BASE.fetch_add(0x1000, Ordering::Relaxed),
            freed: Arc::new(AtomicUsize::new(0)),
        })) as *mut ()
    }

    fn dealloc(&mut self) {
        assert_eq!(self.freed.fetch_add(1, Ordering::Relaxed), 0);
        unsafe { drop(Box::from_raw(self as *mut Self)) };
    }

    fn base(&self) -> *mut () {
        self.base as *mut ()
    }
    // C8-07 审核：mock 不建立用户映射，未供应明确失败，不拿普通 alloc 冒充用户分配。
    fn alloc_user() -> crate::UserStack {
        crate::UserStack::empty()
    }
}

fn init() {
    // C4-07 审核：复用已有 trait vtable 机制，Stack 注册与 C2 的 Task/TrapInfo mock 独立。
    INIT.call_once(|| {
        init_vtable_Stack(
            MockStack::alloc as *const () as usize,
            MockStack::dealloc as *const () as usize,
            MockStack::base as *const () as usize,
            MockStack::alloc_user as *const () as usize,
        );
    });
}

fn new_stack() -> (&'static mut StackVirtImpl, Arc<AtomicUsize>) {
    let ptr = MockStack::alloc();
    let freed = unsafe { &*(ptr as *const MockStack) }.freed.clone();
    (unsafe { StackVirtImpl::from_mut(ptr) }, freed)
}

// 与生产结构同样先选 CPU 再加锁；固定两槽使默认单核主机测试也能检查两把独立锁。
fn new_pools() -> [LazyInit<SpinMutex<StackHandler>>; 2] {
    let slots: [LazyInit<SpinMutex<StackHandler>>; 2] = [const { LazyInit::new() }; 2];
    for slot in &slots {
        slot.init_once(SpinMutex::new(StackHandler::new()));
    }
    slots
}

fn release(pool: &mut StackHandler) {
    // 测试没有活动硬件栈，结束时显式释放 mock，不能把这种清理当成生产回收时序。
    pool.reap_retired();
    if let Some(entry) = pool.entry_stack.take() {
        unsafe { StackVirtImpl::from_mut(entry.object as *mut ()) }.dealloc();
    }
    if let Some(stack) = pool.current_stack.take() {
        stack.dealloc();
    }
    if let Some(stack) = pool.trap_stack.take() {
        stack.dealloc();
    }
    while let Some((&addr, _)) = pool.free_stacks.iter().next() {
        pool.free_stacks.remove(&addr).unwrap().dealloc();
    }
}

#[test]
fn rf05_shadow_stack_handoff_does_not_retire_paused_stack() {
    init();
    let mut source = StackHandler::new();
    let mut target = StackHandler::new();
    let (active, freed) = new_stack();
    let object = active as *mut _ as usize;
    source.current_stack = Some(active);
    source.suspend_shadow(object);
    assert!(source.current_stack.is_none() && source.free_stacks.is_empty());
    source.reap_retired();
    assert_eq!(freed.load(Ordering::Acquire), 0);
    let (unused, unused_freed) = new_stack();
    target.entry_stack = Some(crate::UserStack {object: unused as *mut _ as usize, sp: unused.base() as usize});
    target.restore_shadow(object);
    // 恢复后立即再次 trap，本域还没有执行 reap，必须保留同一个入口空栈。
    target.suspend_shadow(object);
    target.restore_shadow(object);
    assert_eq!(freed.load(Ordering::Acquire), 0);
    target.reap_retired();
    assert_eq!(target.free_stacks.len(), 1);
    assert_eq!(unused_freed.load(Ordering::Acquire), 0);
    assert_eq!(target.current_stack.as_ref().unwrap().base() as usize,
        unsafe {StackVirtImpl::from_ptr(object as *const ())}.base() as usize);
    release(&mut source);
    release(&mut target);
    assert_eq!(freed.load(Ordering::Acquire), 1);
    assert_eq!(unused_freed.load(Ordering::Acquire), 1);
}

#[test]
fn rf05_unused_entry_is_reused_without_calling_stack_methods_in_handoff() {
    init();
    let mut pool = StackHandler::new();
    let (unused, freed) = new_stack();
    let object = unused as *mut _ as usize;
    pool.entry_stack = Some(crate::UserStack {object, sp: unused.base() as usize});
    pool.restore_shadow(0); // 借用任务栈，不占用调度器 current_stack。
    pool.suspend_shadow(0);
    pool.reuse_spare_entry();
    assert_eq!(pool.entry_stack.as_ref().unwrap().object, object);
    pool.adopt_entry();
    release(&mut pool);
    assert_eq!(freed.load(Ordering::Acquire), 1);
}

#[test]
fn c4_cpu_and_domain_pools_have_independent_locks_and_slots() {
    init();
    let users = new_pools();
    let kernels = new_pools();
    let mut user0 = users[0].lock();
    let mut user1 = users[1].try_lock().expect("CPU 0 must not lock CPU 1");
    let mut kernel0 = kernels[0]
        .try_lock()
        .expect("user pool must not lock kernel pool");
    let mut kernel1 = kernels[1].try_lock().unwrap();
    let mut bases = Vec::new();
    for pool in [&mut *user0, &mut *user1, &mut *kernel0, &mut *kernel1] {
        assert!(pool.current_stack.is_none());
        assert!(pool.trap_stack.is_none());
        bases.push(pool.get_empty_stack(0));
    }
    for (index, base) in bases.iter().enumerate() {
        assert!(!bases[..index].contains(base));
    }
    let saved = user0.take_current_stack();
    assert!(user0.current_stack.is_none());
    assert_eq!(
        user1.current_stack.as_ref().unwrap().base() as usize,
        bases[1]
    );
    assert_eq!(
        kernel0.current_stack.as_ref().unwrap().base() as usize,
        bases[2]
    );
    user0.dealloc_stack(saved);
    assert_eq!(user0.free_stacks.len(), 1);
    assert!(user1.free_stacks.is_empty());
    assert!(kernel0.free_stacks.is_empty());
    for pool in [&mut *user0, &mut *user1, &mut *kernel0, &mut *kernel1] {
        release(pool);
    }
}

#[test]
fn c4_trap_presave_and_current_stack_handoff() {
    init();
    let mut pool = StackHandler::new();
    // C10-07 审核：正常注销检查只读栈槽；预保存栈仍存在时不得视为不活动池。
    assert!(pool.is_inactive());
    let old_base = pool.alloc_trap_stack();
    assert!(!pool.is_inactive());
    let next = pool.alloc_stack();
    let next_base = next.base();
    assert_ne!(old_base, next_base);
    let interrupted = pool.set_trap_stack(next).unwrap();
    assert_eq!(interrupted.base(), old_base);
    assert_eq!(pool.trap_stack.as_ref().unwrap().base(), next_base);
    assert!(pool.set_current_stack(interrupted).is_none());
    let saved = pool.take_current_stack();
    assert_eq!(saved.base(), old_base);
    assert!(pool.current_stack.is_none());
    // 已保存的栈仍由调用方持有，新调度空栈不得复用它或预保存栈。
    let scheduler_base = pool.get_empty_stack(1);
    assert_ne!(scheduler_base, old_base as usize);
    assert_ne!(scheduler_base, next_base as usize);
    saved.dealloc();
    release(&mut pool);
}

#[test]
fn c4_free_pool_reuses_stacks_and_releases_overflow() {
    init();
    let mut pool = StackHandler::new();
    let mut freed = Vec::new();
    let mut bases = Vec::new();
    for _ in 0..STACK_POOL_SIZE {
        let (stack, count) = new_stack();
        bases.push(stack.base() as usize);
        freed.push(count);
        pool.dealloc_stack(stack);
    }
    assert_eq!(pool.free_stacks.len(), STACK_POOL_SIZE);
    let (extra, extra_freed) = new_stack();
    pool.dealloc_stack(extra);
    assert_eq!(extra_freed.load(Ordering::Relaxed), 1);
    assert_eq!(pool.free_stacks.len(), STACK_POOL_SIZE);
    assert!(freed.iter().all(|count| count.load(Ordering::Relaxed) == 0));
    for _ in 0..STACK_POOL_SIZE {
        let stack = pool.alloc_stack();
        let index = bases
            .iter()
            .position(|base| *base == stack.base() as usize)
            .unwrap();
        bases.swap_remove(index);
        stack.dealloc();
    }
    assert!(bases.is_empty());
    assert!(pool.free_stacks.is_empty());
    assert!(freed.iter().all(|count| count.load(Ordering::Relaxed) == 1));
}

#[test]
fn c8_entry_stack_scalar_handoff_and_retirement() {
    init();
    let mut pool = StackHandler::new();
    let (stack, freed) = new_stack();
    let object = stack as *mut _ as usize;
    let sp = stack.base() as usize;
    pool.current_stack = Some(stack);
    // C10-07 审核：活动/待回收栈阻止注销；已交出的入口标量和空闲池不承载执行。
    assert!(!pool.is_inactive());
    pool.prepare_user_departure();
    assert!(pool.current_stack.is_none());
    assert!(pool.is_inactive());
    assert_eq!(pool.entry_stack.as_ref().unwrap().object, object);
    assert_eq!(pool.entry_stack.as_ref().unwrap().sp, sp);
    // 内核只需读这两个标量；目标用户域进入后再接管对象。
    pool.adopt_entry();
    assert!(pool.entry_stack.is_none());
    assert!(!pool.is_inactive());
    pool.retire_current();
    assert!(!pool.is_inactive());
    assert!(pool.free_stacks.is_empty());
    assert_eq!(freed.load(Ordering::Relaxed), 0);
    pool.reap_retired(); // 测试只模拟“已经离栈”，真实 sp 由 QEMU 测试覆盖。
    assert_eq!(pool.free_stacks.len(), 1);
    assert!(pool.is_inactive());
    release(&mut pool);
    assert_eq!(freed.load(Ordering::Relaxed), 1);
}

// C8-15：显式模拟离栈安全点，不把“槽非空”变成自动回收的触发条件。
#[test]
fn c8_retired_reap_keeps_current_and_presave_and_allows_next_retirement() {
    init();
    let mut pool = StackHandler::new();
    let (old, old_freed) = new_stack();
    let old_ptr = old as *mut _ as usize;
    pool.current_stack = Some(old);
    pool.retire_current();
    assert!(pool.free_stacks.is_empty());
    let (active, active_freed) = new_stack();
    let active_ptr = active as *mut _ as usize;
    pool.current_stack = Some(active);
    let (presave, presave_freed) = new_stack();
    pool.trap_stack = Some(presave);
    pool.reap_retired(); // 模拟已经在 active 上，不能归还 active 或 presave。
    pool.reap_retired(); // 同一安全点重复清理是无操作。
    assert!(pool.free_stacks.contains_key(&old_ptr));
    assert_eq!(active_freed.load(Ordering::Relaxed), 0);
    assert_eq!(presave_freed.load(Ordering::Relaxed), 0);
    assert!(!pool.free_stacks.contains_key(&active_ptr));
    pool.retire_current(); // 第二次退休前，上一次已由明确安全点消费。
    pool.reap_retired();
    release(&mut pool);
    for freed in [old_freed, active_freed, presave_freed] {
        assert_eq!(freed.load(Ordering::Relaxed), 1);
    }
}

#[test]
fn c8_retired_reap_on_full_pool_deallocates_only_retired() {
    init();
    let mut pool = StackHandler::new();
    for _ in 0..STACK_POOL_SIZE {
        let (stack, _) = new_stack();
        pool.dealloc_stack(stack);
    }
    let (old, old_freed) = new_stack();
    pool.current_stack = Some(old);
    pool.retire_current();
    let (active, active_freed) = new_stack();
    pool.current_stack = Some(active);
    assert_eq!(old_freed.load(Ordering::Relaxed), 0);
    pool.reap_retired();
    assert_eq!(old_freed.load(Ordering::Relaxed), 1);
    assert_eq!(active_freed.load(Ordering::Relaxed), 0);
    assert_eq!(pool.free_stacks.len(), STACK_POOL_SIZE);
    release(&mut pool);
    assert_eq!(active_freed.load(Ordering::Relaxed), 1);
}
