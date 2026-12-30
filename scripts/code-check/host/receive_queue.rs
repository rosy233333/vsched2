//! RF-10：接收队列测试复用库内入口；伪 task 地址只作标识，任何解引用都会是错误。

use super::*;
use std::{sync::Barrier, thread, vec::Vec};

fn entry(id: usize) -> ReceiveEntry {
    ReceiveEntry {
        task: id as *mut (),
        data: id as u64 ^ 0x1234_5678_9abc_def0,
        epoch: 0,
    }
}

#[test]
fn c5_fifo_capacity_priority_and_failure_returns_entry() {
    let queue = ReceiveQueue::new();
    assert_eq!(queue.hightest_priority(), LOWEST_PRIORITY + 1);
    let invalid = ReceiveEntry {
        task: core::ptr::null_mut(),
        data: 42,
        epoch: 0,
    };
    assert_eq!(
        queue.try_push(invalid, HIGHEST_PRIORITY),
        Err((SendError::InvalidTask, invalid))
    );
    assert_eq!(
        queue.try_push(entry(1), LOWEST_PRIORITY + 1),
        Err((SendError::InvalidPriority, entry(1)))
    );
    assert!(queue.is_drained());
    for id in 1..=RECEIVE_QUEUE_SIZE {
        queue
            .try_push(
                entry(id),
                if id == 1 {
                    HIGHEST_PRIORITY
                } else {
                    LOWEST_PRIORITY
                },
            )
            .unwrap();
    }
    assert_eq!(
        queue.try_push(entry(1000), HIGHEST_PRIORITY),
        Err((SendError::Full, entry(1000)))
    );
    let mut consumer = queue.try_consumer().unwrap();
    assert!(queue.try_consumer().is_none());
    for id in 1..=RECEIVE_QUEUE_SIZE {
        assert_eq!(consumer.try_pop(), Some(entry(id)));
        if id < RECEIVE_QUEUE_SIZE {
            // 摘要按设计在搬空才重置，不要求逐项降低本批最高优先级。
            assert_eq!(queue.hightest_priority(), HIGHEST_PRIORITY);
        }
    }
    assert!(consumer.try_pop().is_none());
    assert!(consumer.is_drained());
    assert!(!queue.is_drained()); // 领取权仍在，不能销毁。
    drop(consumer);
    assert!(queue.is_drained());
    assert_eq!(queue.hightest_priority(), LOWEST_PRIORITY + 1);
    // 多轮复用槽序号，不能靠清零重新初始化一个活队列。
    for id in 1..=RECEIVE_QUEUE_SIZE * 3 {
        queue.try_push(entry(id), LOWEST_PRIORITY).unwrap();
        assert_eq!(queue.try_consumer().unwrap().try_pop(), Some(entry(id)));
    }
    assert!(queue.is_drained());
}

#[test]
fn c5_pid_checks_and_opaque_task_transport() {
    let processes = ProcessInfoTable::default();
    let queues = ReceiveQueues::new();
    let pid = processes.register_process().unwrap();
    // C10-02 审核：预留后尚不可投递；测试只发布不透明地址，不借此解引用任何对象。
    assert!(!processes.table[pid].valid.load(Ordering::Acquire));
    processes.publish_process(
        pid,
        core::ptr::without_provenance_mut(1),
        core::ptr::without_provenance_mut(2),
    );
    for invalid_pid in [0, pid + 1, PROCESS_NUM, usize::MAX] {
        assert_eq!(
            queues.send(&processes, invalid_pid, entry(1), HIGHEST_PRIORITY),
            Err((SendError::InvalidProcess, entry(1)))
        );
    }
    assert_eq!(
        queues.send(&processes, pid, entry(1), HIGHEST_PRIORITY),
        Ok(())
    );
    let queue = queues.get(pid).unwrap();
    assert_eq!(queue.try_consumer().unwrap().try_pop(), Some(entry(1)));
    assert!(queue.is_drained());
    assert!(queues.get(PROCESS_NUM).is_none());
    // 不注册任何 Task vtable 也能传递伪地址，发送/消费队列本身没有调用 Task。
}

#[test]
fn c5_consumer_ownership_can_handoff_between_cpus() {
    let queue = ReceiveQueue::new();
    queue.try_push(entry(1), HIGHEST_PRIORITY).unwrap();
    let consumer = queue.try_consumer().unwrap();
    thread::scope(|scope| {
        scope
            .spawn(|| assert!(queue.try_consumer().is_none()))
            .join()
            .unwrap();
    });
    drop(consumer);
    thread::scope(|scope| {
        scope
            .spawn(|| {
                let mut consumer = queue.try_consumer().unwrap();
                assert_eq!(consumer.try_pop(), Some(entry(1)));
            })
            .join()
            .unwrap();
    });
    assert!(queue.is_drained());
}

#[test]
fn c5_reserved_head_is_not_drained_and_late_publish_restores_summary() {
    let queue = ReceiveQueue::new();
    let first = queue.reserve().unwrap(); // 模拟生产者预留后被中断。
    queue.try_push(entry(2), LOWEST_PRIORITY).unwrap();
    let mut consumer = queue.try_consumer().unwrap();
    assert!(consumer.try_pop().is_none());
    assert!(!consumer.is_drained());
    queue.publish(first, entry(1), HIGHEST_PRIORITY);
    assert_eq!(consumer.try_pop(), Some(entry(1)));
    assert_eq!(consumer.try_pop(), Some(entry(2)));
    assert!(consumer.is_drained());
    queue.try_push(entry(3), LOWEST_PRIORITY).unwrap();
    let late = queue.reserve().unwrap();
    assert_eq!(consumer.try_pop(), Some(entry(3)));
    assert_eq!(queue.hightest_priority(), LOWEST_PRIORITY + 1);
    assert!(!consumer.is_drained()); // 空摘要不掩盖已预留但未完成的操作。
    queue.publish(late, entry(4), HIGHEST_PRIORITY);
    assert_eq!(queue.hightest_priority(), HIGHEST_PRIORITY);
    assert_eq!(consumer.try_pop(), Some(entry(4)));
    assert!(consumer.is_drained());
}

#[test]
fn c5_last_consume_racing_with_new_notification_keeps_summary() {
    for _ in 0..128 {
        let queue = ReceiveQueue::new();
        queue.try_push(entry(1), LOWEST_PRIORITY).unwrap();
        let barrier = Barrier::new(2);
        let mut consumer = queue.try_consumer().unwrap();
        thread::scope(|scope| {
            scope.spawn(|| {
                barrier.wait();
                queue.try_push(entry(2), HIGHEST_PRIORITY).unwrap();
            });
            barrier.wait();
            assert_eq!(consumer.try_pop(), Some(entry(1)));
        });
        assert_eq!(queue.hightest_priority(), HIGHEST_PRIORITY);
        assert_eq!(consumer.try_pop(), Some(entry(2)));
        assert!(consumer.is_drained());
        assert_eq!(queue.hightest_priority(), LOWEST_PRIORITY + 1);
    }
}

#[test]
fn c5_multiple_producers_single_consumer_deliver_once() {
    const PRODUCERS: usize = 4;
    const PER_PRODUCER: usize = 64;
    let queue = ReceiveQueue::new();
    let mut seen = [false; PRODUCERS * PER_PRODUCER];
    let mut next = [0; PRODUCERS];
    let mut order = Vec::new();
    let mut consumer = queue.try_consumer().unwrap();
    thread::scope(|scope| {
        for producer in 0..PRODUCERS {
            let queue = &queue;
            scope.spawn(move || {
                for sequence in 0..PER_PRODUCER {
                    let notification = entry(producer * PER_PRODUCER + sequence + 1);
                    loop {
                        match queue.try_push(notification, HIGHEST_PRIORITY) {
                            Ok(()) => break,
                            Err((SendError::Full, returned)) => assert_eq!(returned, notification),
                            other => panic!("unexpected enqueue result: {other:?}"),
                        }
                        thread::yield_now();
                    }
                }
            });
        }
        while order.len() < PRODUCERS * PER_PRODUCER {
            let Some(notification) = consumer.try_pop() else {
                thread::yield_now();
                continue;
            };
            let index = notification.task as usize - 1;
            assert_eq!(notification, entry(index + 1));
            assert!(!seen[index]);
            seen[index] = true;
            let producer = index / PER_PRODUCER;
            assert_eq!(index % PER_PRODUCER, next[producer]);
            next[producer] += 1;
            order.push(index);
        }
    });
    assert!(seen.into_iter().all(|value| value));
    assert!(consumer.is_drained());
    assert_eq!(queue.hightest_priority(), LOWEST_PRIORITY + 1);
}
