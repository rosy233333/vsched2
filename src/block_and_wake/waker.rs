//! 任务的 waker 实现，参考了[AsyncOS的实现](https://github.com/AsyncModules/async-os/blob/main/modules/taskctx/src/waker.rs)
//! C2-12 审核：D-007 将同一唤醒路径用于线程 park；仍为非拥有型，不增加引用计数。
//! C7-11 审核：结合 task-model I-04/cross-process-wake I-01，回调与 Task vtable 必须在合法
//! 所属域执行；用户 Waker 不能由内核或其它进程直接调用。跨进程用户通知走接收队列，
//! 用户到内核仍须经 OS 授权/中介（接收接口不开放 pid=0），不能跨域传递并调用这个回调。
//! 内核任务使用共用内核实现，可在其它 CPU/vspace 中唤醒；用户跨核唤醒仍限本进程用户态。
//!
//! 如果阻塞后任务只可能被一个Waker唤醒，则按照任务的生命周期，会先通过Waker唤醒任务，任务才会继续执行到结束，
//! 因此Waker指向的任务一定是有效的。
//!
//! 但如果阻塞后任务可能被多种方式唤醒，而其中包含一个或多个Waker（例如同时等待多个事件，并在第一个事件到来时唤醒），
//! 则可能出现Waker指向的任务已经结束甚至释放，导致唤醒无效的任务。
//!
//! 因此，该Waker实现暂不支持在一次阻塞中使用多个Waker，或同时使用Waker和其它唤醒方式的情况。

use core::task::{RawWaker, RawWakerVTable, Waker};

// C1 审核：唤醒路径经共享 IRQ 接口保护，不直接引入内核 guard。
use crate::irq::IrqGuard;
use crate::{push_task, TaskVirtImpl};

const VTABLE: RawWakerVTable = RawWakerVTable::new(clone, wake, wake, drop);

/// 直接根据 Task 的指针重新构造 Waker
unsafe fn clone(p: *const ()) -> RawWaker {
    RawWaker::new(p, &VTABLE)
}

/// 根据 Waker 内部的无类型指针，得到 Task 的指针，唤醒任务
unsafe fn wake(p: *const ()) {
    assert!(!p.is_null());
    wakeup_task(unsafe { &*(p as *const TaskVirtImpl) })
}

/// 创建 waker 时没有增加引用计数，因此不需要实现 Drop
unsafe fn drop(_p: *const ()) {}

/// 根据 Task 的引用创建 Waker
pub(crate) fn waker_from_task(task: &TaskVirtImpl) -> Waker {
    unsafe { Waker::from_raw(RawWaker::new(task as *const _ as *const (), &VTABLE)) }
}

pub(crate) fn wakeup_task(task: &TaskVirtImpl) {
    // C1 审核：必须在状态锁之前保护本核；push_task 内部的 guard 不能保护此前的锁。
    // 依据：doc/analysis/reentrancy/outside-loop-apis.md「就绪队列入队 API」；不改唤醒状态机。
    let _irq = IrqGuard::new();
    // C9-04 审核：专属 idle 不能通过普通 Waker 改成 Yield 或发布到共享就绪队列。
    if crate::current::IDLE_TASKS.contains(task as *const _ as *const ()) {
        return;
    }
    // RF-05：K 只经 trap 周期的唯一完成权发布，不允许普通 Waker 绕过结果/取消协议。
    if crate::current::SHADOW_TASKS.contains(task as *const _ as *const ())
        || crate::current::SHADOW_POOL.contains(task as *const _ as *const ()) {
        return;
    }
    // C2-08 审核：Blocked 才领取一次入队权；Running 只留下 Yield，Ready/Exited 不重复发布。
    // 依据：通信一对一流程和 Q-076；状态锁一直持到就绪队列发布完成。
    let guard = crate::task_state::TaskStateGuard::new(task);
    if guard.notify() {
        // RF-05：专属角色已在取状态锁之前检查；锁内直接发布本域队列，
        // 不能重进公开 push_task 再取 K 登记锁，与完成方的登记锁→状态锁形成逆序。
        #[cfg(feature = "vdso_only")]
        assert!(crate::current::publish_ready_owned(unsafe { &*(task as *const TaskVirtImpl) }));
        #[cfg(not(feature = "vdso_only"))]
        assert!(push_task(task as *const _ as *const ()));
    }
}
