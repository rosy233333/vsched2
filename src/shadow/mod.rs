//! RF-08：用户 trap 的内核现场与恢复权。bound 保留原绑定协议，pool 实现可选池化协议。
//! 选择策略仍由 main_loop 负责；bound/pool 不处理 syscall/异常业务，也不在内核析构用户对象。
//! cleanup 承接恢复到所属用户域之后的安全清理，不能在内核路径执行。

#[cfg(any(feature = "vdso_only", test))]
mod bound;
#[cfg(any(feature = "vdso_only", test))]
pub(crate) use bound::ShadowTasks;
pub(crate) mod cleanup;
pub(crate) mod pool;
