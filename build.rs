#[allow(non_snake_case)]

fn main() {
    vdso_helper::mut_cfg! {
        /// CPU核心数量
        const CPU_NUM: usize = 1;
        // C3-06 审核：sources 已删除，不再导出无用途的 EVENT_SORCE_NUM 配置（B2 E-01）。
        /// 就绪队列大小
        const READY_QUEUE_SIZE: usize = 256;
        /// trap等待队列大小
        const TRAP_WAIT_QUEUE_SIZE: usize = 256;
        // C5-01 审核：Q-065；有界序列槽队列要求容量至少 2 且为 2 的幂。
        /// 每进程接收队列容量
        const RECEIVE_QUEUE_SIZE: usize = 16;
        // C5-08 审核：独立配置 VVAR 批处理等待端点数，不改变本地队列容量。
        /// 全局共享批处理阻塞队列数量
        const SHARED_BLOCK_QUEUE_NUM: usize = 16;
        /// 单个调度器内的阻塞队列数量
        ///
        /// 上限为64，因为阻塞队列号的分配使用一个`AtomicU64`位图。
        const BLOCK_QUEUE_NUM: usize = 16;
        /// 单条阻塞队列中阻塞任务的数量上限
        const BLOCK_QUEUE_SIZE: usize = 64;
        /// 任务最低优先级
        const LOWEST_PRIORITY: isize = 15;
        /// 任务最高优先级
        const HIGHEST_PRIORITY: isize = 0;
        /// 进程数量上限（全局进程表的大小）
        const PROCESS_NUM: usize = 256;
        /// 栈池大小
        ///
        /// TODO: 后续需要讨论调整
        const STACK_POOL_SIZE: usize = 16;
    }
}
