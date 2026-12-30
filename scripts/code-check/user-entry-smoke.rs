//! RF-06：S 态最小内核中实跑 RV64 入口；不冒充 U 态地址翻译和 K 迁移验收。

/// 在独立状态记录上检查当前平台的受控入口、嵌套深度与最终 ELF 窗口。
pub fn user_entry() {
    extern "C" fn cpu_zero() -> usize {
        0
    }
    let state = crate::schedule::user::UserScheduler::new();
    for expected in [1, 2] {
        let cpu = unsafe {
            crate::arch::enter_user_region(cpu_zero as *const () as usize, state.cpu_records())
        };
        assert_eq!(cpu, 0);
        assert_eq!(state.depth(0), expected);
    }
    for (begin, end) in crate::arch::entry_windows() {
        assert!(begin != 0 && begin < end);
    }
    state.end(0);
    state.end(0);
}
