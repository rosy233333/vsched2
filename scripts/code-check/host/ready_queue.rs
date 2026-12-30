//! RF-10：就绪队列测试复用 task.rs 的 Task/TrapInfo mock，原用例完整保留。

use super::{init, MockTask, MockTrap};
use crate::{
    schedule::{scheduler::Scheduler, trap_wait_queue::TrapWaitQueue},
    ContextType, TaskVirtImpl, TrapInfoVirtImpl, HIGHEST_PRIORITY, LOWEST_PRIORITY,
    READY_QUEUE_SIZE, TRAP_WAIT_QUEUE_SIZE,
};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::{boxed::Box, thread, vec::Vec};

#[test]
fn c3_ready_priority_fifo_and_post_pop_summary() {
    init();
    let scheduler = Scheduler::new(7);
    assert_eq!(scheduler.global_index(), 7);
    assert_eq!(scheduler.hightest_priority(), LOWEST_PRIORITY + 1);
    assert!(scheduler.pop_task().0.is_none());
    let low = MockTask::with_priority(ContextType::Thread, LOWEST_PRIORITY).task();
    let first = MockTask::new(ContextType::Thread).task();
    let second = MockTask::new(ContextType::Thread).task();
    for task in [low, first, second] {
        scheduler.push_task(task).unwrap();
    }
    for (expected, summary) in [
        (first, HIGHEST_PRIORITY),
        (second, LOWEST_PRIORITY),
        (low, LOWEST_PRIORITY + 1),
    ] {
        let (task, priority) = scheduler.pop_task();
        assert!(core::ptr::eq(task.unwrap(), expected));
        assert_eq!(priority, summary);
        assert_eq!(scheduler.hightest_priority(), summary);
    }
    assert!(scheduler.pop_task().0.is_none());
}

#[test]
fn c3_ready_full_and_invalid_priority_return_task() {
    init();
    let scheduler = Scheduler::new(0);
    for _ in 0..READY_QUEUE_SIZE {
        scheduler
            .push_task(MockTask::new(ContextType::Thread).task())
            .unwrap();
    }
    let extra = MockTask::new(ContextType::Thread).task();
    assert!(core::ptr::eq(
        scheduler.push_task(extra).unwrap_err(),
        extra
    ));
    for _ in 0..READY_QUEUE_SIZE {
        assert!(scheduler.pop_task().0.is_some());
    }
    let invalid = MockTask::with_priority(ContextType::Thread, LOWEST_PRIORITY + 1).task();
    assert!(core::ptr::eq(
        scheduler.push_task(invalid).unwrap_err(),
        invalid
    ));
    assert_eq!(scheduler.hightest_priority(), LOWEST_PRIORITY + 1);
}

#[test]
fn c3_concurrent_queue_operations_claim_each_task_once() {
    init();
    let scheduler = Scheduler::new(0);
    const COUNT: usize = 32;
    assert!(COUNT <= READY_QUEUE_SIZE);
    let tasks: Vec<&'static TaskVirtImpl> = (0..COUNT)
        .map(|_| MockTask::new(ContextType::Thread).task())
        .collect();
    let seen: Vec<AtomicUsize> = (0..COUNT).map(|_| AtomicUsize::new(0)).collect();
    thread::scope(|scope| {
        for batch in tasks.chunks(COUNT / 2) {
            let scheduler = &scheduler;
            scope.spawn(move || {
                for task in batch {
                    scheduler.push_task(task).unwrap();
                }
            });
        }
    });
    thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                for _ in 0..COUNT / 2 {
                    let task = scheduler.pop_task().0.unwrap();
                    let index = tasks
                        .iter()
                        .position(|other| core::ptr::eq(*other, task))
                        .unwrap();
                    assert_eq!(seen[index].fetch_add(1, Ordering::Relaxed), 0);
                }
            });
        }
    });
    assert!(seen.iter().all(|count| count.load(Ordering::Relaxed) == 1));
    assert_eq!(scheduler.hightest_priority(), LOWEST_PRIORITY + 1);
    assert!(scheduler.pop_task().0.is_none());
}

fn trap_info() -> &'static TrapInfoVirtImpl {
    let mock = Box::leak(Box::new(MockTrap {
        status: 0,
        last_shadow: AtomicBool::new(false),
        deallocated: AtomicBool::new(false),
    }));
    unsafe { TrapInfoVirtImpl::from_ptr(mock as *const MockTrap as *const ()) }
}

#[test]
fn c3_trap_storage_isolated_fifo_and_full() {
    init();
    // 两个槽独立存储；只验证存储，不执行 handler 或重复消费 TrapInfo。
    let queues = [TrapWaitQueue::new(), TrapWaitQueue::new()];
    let task = MockTask::new(ContextType::Trap).task();
    let first = trap_info();
    let second = trap_info();
    // C6-04 审核：原存储测试显式传普通内核标志，并检查具名条目，测试含义不变。
    queues[0].push_trap(first, Some(task), false).unwrap();
    queues[0].push_trap(second, None, false).unwrap();
    assert!(queues[1].pop_trap().is_none());
    let item = queues[0].pop_trap().unwrap();
    assert!(core::ptr::eq(item.trap_info, first));
    assert!(core::ptr::eq(item.task.unwrap(), task));
    assert!(!item.is_shadow);
    let item = queues[0].pop_trap().unwrap();
    assert!(core::ptr::eq(item.trap_info, second));
    assert!(item.task.is_none());
    assert!(!item.is_shadow);
    assert!(queues[0].pop_trap().is_none());
    for _ in 0..TRAP_WAIT_QUEUE_SIZE {
        queues[1].push_trap(trap_info(), None, false).unwrap();
    }
    let extra = trap_info();
    assert!(core::ptr::eq(
        queues[1]
            .push_trap(extra, None, false)
            .unwrap_err()
            .trap_info,
        extra
    ));
    for _ in 0..TRAP_WAIT_QUEUE_SIZE {
        assert!(queues[1].pop_trap().is_some());
    }
    assert!(queues[1].pop_trap().is_none());
    // trap 存储不改变普通 Scheduler 的候选集合和优先级。
    assert_eq!(Scheduler::new(0).hightest_priority(), LOWEST_PRIORITY + 1);
}
