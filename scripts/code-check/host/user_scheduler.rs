//! RF-10：用户区间/身份/汇编测试使用生产代码，不把主机原子测试当作用户 sret 验收。
use super::*;

#[test]
fn nested_api_does_not_release_outer_scheduler() {
    let state = UserScheduler::new();
    state.schedule_entry(0);
    state.begin(0);
    assert_eq!(state.depth(0), 2);
    state.end(0);
    assert_eq!(state.depth(0), 1);
    state.start_task(0, 0x1000, 3, 4);
    assert_eq!(state.depth(0), 0);
    let saved = state.snapshot(0, 2, 7, 0x1000, 0x8000, false);
    assert_eq!(saved.target, TaskId { pid: 2, tid: 3 });
    assert_eq!(saved.priority, 4);
    state.begin(0); // poll 返回/主动让权已进入调度阶段。
    let scheduler = state.snapshot(0, 2, 7, 0, 0x8100, false);
    assert_eq!(scheduler.target.tid, 0);
    assert_eq!(scheduler.region_depth, 1);
    state.leave(0);
    assert_eq!(state.depth(0), 0);
}

#[test]
fn getter_entry_window_prevents_zero_depth_from_authorizing_detach() {
    let state = UserScheduler::new();
    assert!(!state.configure(0, 10));
    assert!(state.configure(0x100, 0x120));
    assert!(!state.configure(0x200, 0x220));
    assert!(!state.getter_window(0xff));
    assert!(state.getter_window(0x100) && state.getter_window(0x11f));
    assert!(!state.getter_window(0x120));
    let saved = state.snapshot(0, 2, 7, 0, 0x110, true);
    assert_eq!(saved.region_depth, 0);
    assert_eq!(saved.entry_window, 1);
    assert_eq!(saved.target.tid, 0);
}

#[test]
fn resume_rebuilds_identity_not_queue_state() {
    let source = UserScheduler::new();
    let target = UserScheduler::new();
    source.schedule_entry(0);
    source.start_task(0, 0x1000, 7, 2);
    let saved = source.snapshot(0, 3, 9, 0x1000, 0x4000, false);
    source.leave(0);
    target.restore(0, saved);
    let actual = target.snapshot(0, 3, 9, 0x1000, 0x4000, false);
    assert_eq!(actual.target, saved.target);
    assert_eq!(actual.priority, 2);
    assert_eq!(
        core::mem::size_of::<UserCpu>(),
        4 * core::mem::size_of::<usize>()
    );
    assert_eq!(core::mem::offset_of!(UserCpu, depth), 0);
}

#[test]
fn original_cpu_can_run_another_task_before_cross_cpu_resume() {
    if CPU_NUM < 2 {
        return;
    }
    let state = UserScheduler::new();
    state.schedule_entry(0);
    state.start_task(0, 0x1000, 1, 2);
    let old = state.snapshot(0, 3, 7, 0x1000, 0x4000, false);
    state.leave(0);
    state.schedule_entry(0);
    state.start_task(0, 0x2000, 2, 5);
    state.restore(1, old);
    assert_eq!(state.snapshot(0, 3, 7, 0x2000, 0x5000, false).target.tid, 2);
    assert_eq!(state.snapshot(1, 3, 7, 0x1000, 0x4000, false).target.tid, 1);
}

#[test]
#[should_panic(expected = "user scheduler depth underflow")]
fn unmatched_exit_is_rejected() {
    UserScheduler::new().end(0);
}

#[test]
#[cfg(not(feature = "vdso_only"))]
fn controlled_entry_executes_real_assembly_and_keeps_nested_depth() {
    extern "C" fn cpu() -> usize {
        0
    }
    let state = UserScheduler::new();
    for expected in [1, 2] {
        let actual = unsafe {
            test_asm::enter_user_region(cpu as *const () as usize, state.cpus.as_ptr().cast())
        };
        assert_eq!(actual, 0);
        assert_eq!(state.depth(0), expected);
    }
    for (begin, end) in test_asm::entry_windows() {
        assert!(begin != 0 && begin < end);
    }
    state.end(0);
    state.end(0);
}

#[test]
#[cfg(not(feature = "vdso_only"))]
fn poll_return_gate_reestablishes_protection_before_returning_to_scheduler() {
    use crate::task_tests::{init, MockTask};
    init();
    extern "C" fn cpu() -> usize {
        0
    }
    let state = UserScheduler::new();
    let task = MockTask::new(crate::ContextType::Coroutine).task();
    let waker = core::task::Waker::noop();
    let mut cx = core::task::Context::from_waker(waker);
    let mut result = core::mem::MaybeUninit::uninit();
    unsafe {
        test_asm::poll_user_task(
            task.to_ptr(),
            (&mut cx as *mut core::task::Context<'_>).cast(),
            result.as_mut_ptr(),
            cpu as *const () as usize,
            state.cpus.as_ptr().cast(),
        );
    }
    assert!(unsafe { result.assume_init() }.is_pending());
    assert_eq!(state.depth(0), 1);
    for (begin, end) in test_asm::entry_windows() {
        assert!(begin < end);
    }
}
