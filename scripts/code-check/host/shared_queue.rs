//! RF-10：共享等待测试复用生产接收队列，不引入业务通信模拟框架。

use super::*;
use crate::schedule::{
    process_info::ProcessInfoTable,
    receive_queue::{ReceiveEntry, ReceiveQueues, SendError},
};
use core::sync::atomic::Ordering;
use std::{sync::Barrier, thread};

fn waiter() -> SharedWaiter {
    // 不可解引用的目标指针，验证共享等待/发送过程不调用目标 Task。
    SharedWaiter::new(
        1,
        core::ptr::without_provenance_mut(0x1230),
        HIGHEST_PRIORITY,
    )
    .unwrap()
}

// 测试侧模拟通信调用方重试；生产接口本身不等待被中断的持锁者。
fn notify(queues: &SharedBlockQueues, id: u32, data: u64) -> Option<PendingSharedWake> {
    loop {
        match queues.notify(id, data) {
            Err(SharedError::Busy) => thread::yield_now(),
            result => return result.unwrap(),
        }
    }
}

#[test]
fn allocation_reuse_and_message_accounting() {
    let queues = SharedBlockQueues::new();
    let id = queues.alloc().unwrap();
    assert!(is_shared(id));
    assert_eq!(queues.message_count(0), Err(SharedError::InvalidQueue));
    assert!(!queues.consume_message(id));
    // 先通知后等待，不会丢通知，也不能因 park 再减一次消息数。
    assert!(queues.notify(id, 10).unwrap().is_none());
    assert!(queues.notify(id, 11).unwrap().is_none());
    assert!(!queues.park(id, waiter()).unwrap());
    assert_eq!(queues.message_count(id), Ok(2));
    assert!(!queues.free(id));
    assert!(queues.consume_message(id));
    assert!(queues.consume_message(id));
    assert!(!queues.consume_message(id));
    assert!(queues.free(id));
    assert!(!queues.free(id));
    assert_eq!(queues.alloc(), Some(id));
    assert_eq!(queues.message_count(id), Ok(0));
    for _ in 1..SHARED_BLOCK_QUEUE_NUM {
        assert!(queues.alloc().is_some());
    }
    assert!(queues.alloc().is_none());
}

#[test]
fn waiting_first_message_and_opaque_delivery() {
    let queues = SharedBlockQueues::new();
    let receives = ReceiveQueues::new();
    let processes = ProcessInfoTable::default();
    processes.table[1].valid.store(true, Ordering::Release);
    let id = queues.alloc().unwrap();
    assert!(queues.park(id, waiter()).unwrap());
    assert_eq!(queues.message_count(id), Ok(-1));
    let mut pending = queues.notify(id, 77).unwrap().unwrap();
    assert_eq!(queues.message_count(id), Ok(1));
    assert!(!queues.free(id));
    queues
        .retry(&mut pending, |pid, task, data, priority| {
            receives
                .send(&processes, pid, ReceiveEntry::direct(task, data), priority)
                .map_err(|(e, _)| e)
        })
        .unwrap();
    assert!(!pending.is_pending());
    let mut receiver = receives.get(1).unwrap().try_consumer().unwrap();
    assert_eq!(
        receiver.try_pop(),
        Some(ReceiveEntry {
            task: waiter().task,
            data: 77,
            epoch: 0,
        })
    );
    assert!(receiver.is_drained());
    assert!(queues.consume_message(id));
    assert!(queues.park(id, waiter()).unwrap());
    assert_eq!(queues.message_count(id), Ok(-1));
}

#[test]
fn full_receive_retry_retains_exactly_one_notification() {
    let queues = SharedBlockQueues::new();
    let receives = ReceiveQueues::new();
    let processes = ProcessInfoTable::default();
    processes.table[1].valid.store(true, Ordering::Release);
    let target = receives.get(1).unwrap();
    for data in 0..crate::RECEIVE_QUEUE_SIZE {
        target
            .try_push(
                ReceiveEntry {
                    task: waiter().task,
                    data: data as u64,
                    epoch: 0,
                },
                HIGHEST_PRIORITY,
            )
            .unwrap();
    }
    let id = queues.alloc().unwrap();
    assert!(queues.park(id, waiter()).unwrap());
    let mut pending = queues.notify(id, 99).unwrap().unwrap();
    let send = |pid, task, data, priority| {
        receives
            .send(&processes, pid, ReceiveEntry::direct(task, data), priority)
            .map_err(|(e, _)| e)
    };
    for _ in 0..2 {
        assert_eq!(queues.retry(&mut pending, send), Err(SendError::Full));
        assert!(pending.is_pending());
        assert_eq!(queues.message_count(id), Ok(1));
    }
    // 更多请求只增加消息数，不重复取出/投递同一等待者。
    assert!(queues.notify(id, 100).unwrap().is_none());
    assert_eq!(queues.message_count(id), Ok(2));
    assert_eq!(queues.park(id, waiter()), Err(SharedError::Busy));
    let mut receiver = target.try_consumer().unwrap();
    assert!(receiver.try_pop().is_some());
    queues.retry(&mut pending, send).unwrap();
    assert_eq!(queues.message_count(id), Ok(2));
    // 空凭据再调用是空操作，不能再次发同一唤醒。
    queues
        .retry(&mut pending, |_, _, _, _| -> Result<(), ()> {
            panic!("duplicate send")
        })
        .unwrap();
    for _ in 1..crate::RECEIVE_QUEUE_SIZE {
        assert!(receiver.try_pop().is_some());
    }
    assert_eq!(receiver.try_pop().unwrap().data, 99);
    assert!(receiver.is_drained());
}

#[test]
fn pending_token_prevents_reuse_even_if_count_is_zero() {
    let queues = SharedBlockQueues::new();
    let id = queues.alloc().unwrap();
    queues.park(id, waiter()).unwrap();
    let mut pending = queues.notify(id, 1).unwrap().unwrap();
    // 模拟端点关闭核查：不能只看计数而丢掉尚未交付的任务。
    assert!(queues.consume_message(id));
    assert!(!queues.free(id));
    queues
        .retry(&mut pending, |_, _, _, _| Ok::<_, ()>(()))
        .unwrap();
    assert!(queues.free(id));
}

#[test]
fn no_waiter_replacement_or_counter_overflow() {
    let queues = SharedBlockQueues::new();
    let id = queues.alloc().unwrap();
    queues.park(id, waiter()).unwrap();
    assert_eq!(queues.park(id, waiter()), Err(SharedError::Busy));
    assert_eq!(queues.message_count(id), Ok(-1));
    assert!(!queues.free(id));
    let mut pending = queues.notify(id, 1).unwrap().unwrap();
    queues
        .retry(&mut pending, |_, _, _, _| Ok::<_, ()>(()))
        .unwrap();
    queues.slot(id).unwrap().state.lock().messages = isize::MAX;
    assert!(matches!(queues.notify(id, 2), Err(SharedError::Overflow)));
    assert_eq!(queues.message_count(id), Ok(isize::MAX));
    assert!(SharedWaiter::new(0, waiter().task, 0).is_none());
    assert!(SharedWaiter::new(1, core::ptr::null_mut(), 0).is_none());
}

#[test]
fn concurrent_registration_and_notification_do_not_lose_wake() {
    let queues = SharedBlockQueues::new();
    let id = queues.alloc().unwrap();
    for _ in 0..32 {
        let start = Barrier::new(2);
        thread::scope(|scope| {
            let producer = scope.spawn(|| {
                start.wait();
                notify(&queues, id, 1)
            });
            start.wait();
            let parked = queues.park(id, waiter()).unwrap_or(false);
            let pending = producer.join().unwrap();
            assert_eq!(parked, pending.is_some());
            if let Some(mut pending) = pending {
                queues
                    .retry(&mut pending, |_, _, _, _| Ok::<_, ()>(()))
                    .unwrap();
            }
        });
        assert_eq!(queues.message_count(id), Ok(1));
        assert!(queues.consume_message(id));
    }
    assert!(queues.free(id));
}

#[test]
fn multiple_senders_count_every_message_once() {
    let queues = SharedBlockQueues::new();
    let id = queues.alloc().unwrap();
    thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for _ in 0..64 {
                    assert!(notify(&queues, id, 0).is_none());
                }
            });
        }
    });
    assert_eq!(queues.message_count(id), Ok(256));
    for _ in 0..256 {
        assert!(queues.consume_message(id));
    }
    assert!(queues.free(id));
}

#[test]
fn paused_holder_returns_busy_without_spinning_or_losing_count() {
    let queues = SharedBlockQueues::new();
    let id = queues.alloc().unwrap();
    let held = queues.slot(id).unwrap().state.lock();
    assert!(matches!(queues.notify(id, 1), Err(SharedError::Busy)));
    assert_eq!(queues.park(id, waiter()), Err(SharedError::Busy));
    assert_eq!(queues.message_count(id), Err(SharedError::Busy));
    assert!(!queues.consume_message(id));
    assert!(!queues.free(id));
    drop(held);
    assert_eq!(queues.message_count(id), Ok(0));
    assert!(queues.notify(id, 1).unwrap().is_none());
    assert_eq!(queues.message_count(id), Ok(1));
    assert!(queues.consume_message(id));
    assert!(queues.park(id, waiter()).unwrap());
    let mut pending = queues.notify(id, 2).unwrap().unwrap();
    let held = queues.slot(id).unwrap().state.lock();
    // 发送成功后清在途标记也不能重新等待共享锁，否则仍可能与暂停用户自锁。
    queues
        .retry(&mut pending, |_, _, _, _| Ok::<_, ()>(()))
        .unwrap();
    assert!(!pending.is_pending());
    drop(held);
}
