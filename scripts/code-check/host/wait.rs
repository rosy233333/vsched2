//! RF-10：等待/请求生命周期的多源与取消竞争；不模拟设备已取消或执行用户上下文。
use super::*;
use std::{
    sync::{Arc, Barrier},
    task::Wake,
    thread,
};

struct Counter(AtomicUsize);
impl Wake for Counter {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::AcqRel);
    }
}

#[test]
fn rf02_one_winner_late_result_and_closed_generation() {
    let count = Arc::new(Counter(AtomicUsize::new(0)));
    let wait = WaitRegistration::new(Waker::from(count.clone()));
    let key = wait.key().unwrap();
    let barrier = Barrier::new(3);
    thread::scope(|scope| {
        for source in [1, 2] {
            let wait = &wait;
            let barrier = &barrier;
            scope.spawn(move || {
                barrier.wait();
                loop {
                    match wait.complete(
                        key,
                        WaitOutcome {
                            source,
                            value: source as isize,
                        },
                    ) {
                        Err(WaitError::Busy) => thread::yield_now(),
                        _ => break,
                    }
                }
            });
        }
        barrier.wait();
    });
    assert_eq!(count.0.load(Ordering::Acquire), 1);
    assert!(wait.outcome(key).unwrap().is_some());
    wait.close(key).unwrap();
    assert_eq!(
        wait.complete(
            key,
            WaitOutcome {
                source: 3,
                value: 0
            }
        ),
        Err(WaitError::Closed)
    );
    let next = WaitRegistration::new(Waker::from(count));
    assert_ne!(next.key().unwrap(), key);
    assert_eq!(
        next.complete(
            key,
            WaitOutcome {
                source: 3,
                value: 0
            }
        ),
        Err(WaitError::Closed)
    );
}

#[test]
fn rf02_close_waits_for_approved_wake_without_holding_lock() {
    struct Slow {
        entered: Barrier,
        leave: Barrier,
    }
    impl Wake for Slow {
        fn wake(self: Arc<Self>) {
            self.entered.wait();
            self.leave.wait();
        }
    }
    let slow = Arc::new(Slow {
        entered: Barrier::new(2),
        leave: Barrier::new(2),
    });
    let wait = WaitRegistration::new(Waker::from(slow.clone()));
    let key = wait.key().unwrap();
    thread::scope(|scope| {
        scope.spawn(|| {
            wait.complete(
                key,
                WaitOutcome {
                    source: 1,
                    value: 2,
                },
            )
            .unwrap()
        });
        slow.entered.wait();
        assert_eq!(wait.close(key), Err(WaitError::Busy));
        assert_eq!(
            wait.complete(
                key,
                WaitOutcome {
                    source: 2,
                    value: 3
                }
            ),
            Err(WaitError::Closed)
        );
        slow.leave.wait();
    });
    wait.close(key).unwrap();
}

#[test]
fn rf02_request_cancel_does_not_drop_accounting_or_active_operation() {
    let early = RequestRecord::new();
    assert_eq!(early.cancel(), CancelResult::CancelledBeforeClaim);
    assert!(!early.publish());
    assert!(early.settle());
    let published = RequestRecord::new();
    assert!(published.publish());
    assert_eq!(published.cancel(), CancelResult::CancelledBeforeClaim);
    assert!(!published.claim());
    assert!(!published.settle());
    published.accounting_done();
    assert!(published.settle());
    let active = RequestRecord::new();
    assert!(active.publish() && active.claim());
    assert_eq!(active.cancel(), CancelResult::ServiceMustFinish);
    assert!(!active.accounting_done());
    assert!(!active.settle());
    assert!(active.finish() && active.accounting_done() && active.settle());
    assert!(!active.finish() && !active.settle());
}

#[test]
fn rf02_request_identity_and_association_are_independent_of_trap() {
    let target = TaskId { pid: 3, tid: 7 };
    let a = RequestRecord::with_association(Some((target, 4, Some(TrapId(9)))));
    let b = RequestRecord::with_association(a.association());
    let ordinary = RequestRecord::new();
    assert_ne!(a.id(), b.id());
    assert_eq!(a.association(), Some((target, 4, Some(TrapId(9)))));
    assert_eq!(ordinary.association(), None);
    assert!(a.publish());
    a.cancel();
    assert_eq!(a.association(), b.association());
}

#[test]
fn rf02_cancel_and_service_claim_share_one_execution_decision() {
    let request = RequestRecord::new();
    assert!(request.publish());
    let barrier = Barrier::new(2);
    let (claimed, cancelled) = thread::scope(|scope| {
        let claim = scope.spawn(|| {
            barrier.wait();
            request.claim()
        });
        barrier.wait();
        let cancel = request.cancel();
        (claim.join().unwrap(), cancel)
    });
    if claimed {
        assert_eq!(cancelled, CancelResult::ServiceMustFinish);
        assert!(!request.settle());
        assert!(request.finish());
    } else {
        assert_eq!(cancelled, CancelResult::CancelledBeforeClaim);
        assert!(!request.finish());
    }
    assert!(request.accounting_done() && request.settle());
}
