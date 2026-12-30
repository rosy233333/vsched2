// 全局进程数组，及每个进程在数组中存储的信息

use crate::{interface::PROCESS_NUM, schedule::scheduler::Scheduler};
use core::sync::atomic::{AtomicBool, AtomicIsize, AtomicPtr, AtomicUsize, Ordering};

/// 以进程号为索引的数组，存储每个进程的信息
///
/// 数组中至少有一个元素（内核）。
pub(crate) struct ProcessInfoTable {
    /// 数组
    pub(crate) table: [ProcessInfo; PROCESS_NUM],
    /// 下一个分配的进程索引
    ///
    /// 分配索引时，先使用该索引分配进程号，然后将其加1。若该值超过数组长度，则对PROCESS_NUM取模。
    ///
    /// C10-02 审核：occupied 预留与 valid 发布分开；每次有界扫描一遍，pid=0 永不分配。
    ///
    /// （在本文件的命名中，用`i`代表未取模的数据，用`index`代表已取模的数据）
    next_i: AtomicUsize,
}

/// 进程信息数据结构，实现了内部可变性。
///
/// 不包含进程号，因为进程号即为全局进程表中的索引。
///
/// C10-02 审核：不内嵌调度器；只保存目标私有调度器的内核别名及共享摘要。
/// 用户态直接访问本域实例，内核不能通过该别名替目标进程选择任务。
pub(crate) struct ProcessInfo {
    // C10-02 审核：预留/注销中仍占槽；固定内联原子值，不含堆指针，VVAR 需成套重建。
    occupied: AtomicBool,
    /// 目标私有资源已构造、可以接收通知和参与选择；不再用来预留槽位。
    pub(crate) valid: AtomicBool,
    /// 进程最高优先级，跨地址空间和特权级共享
    // C8-02 审核：就绪摘要每进程一份；接收摘要另读，避免合并旧快照覆盖新通知。
    pub(crate) highest_prio: AtomicIsize,
    /// 进程的地址空间
    ///
    /// 指针指向的数据结构由OS定义。可以不直接指向页表根节点，而指向内核的某个数据结构，
    /// 这样防止从用户态获得页表根节点。
    ///
    /// 地址空间指针可以为空，这代表该进程可以在所有地址空间下运行，目前应该只有单页表情况下的内核进程符合该条件。
    pub(crate) vspace: AtomicPtr<()>,
    /// C10-02 审核：目标调度器私有数据的内核别名，仅用于登记/核验；不经它选异域任务。
    pub(crate) scheduler: AtomicPtr<Scheduler>,
}

impl Default for ProcessInfoTable {
    /// 初始化时，已经注册了一个进程（内核），其索引为0，且地址空间指针为空。
    fn default() -> Self {
        let default = Self {
            table: [const {
                ProcessInfo {
                    occupied: AtomicBool::new(false),
                    valid: AtomicBool::new(false),
                    highest_prio: AtomicIsize::new(crate::LOWEST_PRIORITY + 1),
                    vspace: AtomicPtr::new(core::ptr::null_mut()),
                    scheduler: AtomicPtr::new(core::ptr::null_mut()),
                }
            }; PROCESS_NUM],
            next_i: AtomicUsize::new(1),
        };
        default.table[0].valid.store(true, Ordering::Release);
        default.table[0].occupied.store(true, Ordering::Release);
        default
    }
}

impl ProcessInfoTable {
    /// C10-02 审核：仅预留一个新 pid，目标尚不可调度，初始化完成后必须 publish_process。
    ///
    /// 若分配成功，则返回Some(索引)；若分配失败（即表中没有空位），则返回None。
    pub(crate) fn register_process(&self) -> Option<usize> {
        let start = self.next_i.fetch_add(1, Ordering::Relaxed) % PROCESS_NUM;
        for offset in 0..PROCESS_NUM {
            let index = (start + offset) % PROCESS_NUM;
            if index != 0
                && self.table[index]
                    .occupied
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
            {
                assert!(!self.table[index].valid.load(Ordering::Acquire));
                return Some(index);
            }
        }
        None
    }

    // C10-02 审核：所有目标私有构造完成后最后发布；发送/选择方 Acquire 读取 valid。
    pub(crate) fn publish_process(&self, index: usize, vspace: *mut (), scheduler: *mut Scheduler) {
        assert!(index > 0 && index < PROCESS_NUM && !vspace.is_null() && !scheduler.is_null());
        let process = &self.table[index];
        assert!(process.occupied.load(Ordering::Acquire) && !process.valid.load(Ordering::Acquire));
        process.vspace.store(vspace, Ordering::Relaxed);
        process.scheduler.store(scheduler, Ordering::Relaxed);
        process.valid.store(true, Ordering::Release);
    }

    // C10-05 审核：调用方已停用并排空所有使用；先撤销可调度性，最后才允许 pid 复用。
    // release 仅释放登记引用，不执行用户栈对象；该回调同时便于测试恰好一次/不可提前复用。
    pub(crate) fn unregister_process(&self, index: usize, release: impl FnOnce(*mut ())) -> bool {
        let Some(process) = self.table.get(index).filter(|_| index != 0) else {
            return false;
        };
        if !process.valid.swap(false, Ordering::AcqRel) {
            return false;
        }
        process
            .highest_prio
            .store(crate::LOWEST_PRIORITY + 1, Ordering::Release);
        process
            .scheduler
            .store(core::ptr::null_mut(), Ordering::Release);
        let vspace = process.vspace.swap(core::ptr::null_mut(), Ordering::AcqRel);
        if !vspace.is_null() {
            release(vspace);
        }
        process.occupied.store(false, Ordering::Release);
        true
    }

    // C10-03 审核：重复同一地址空间初始化在资源构造前拒绝；同目标初始化由 OS 串行。
    pub(crate) fn has_vspace(&self, vspace: *mut ()) -> bool {
        !vspace.is_null()
            && self.table.iter().skip(1).any(|process| {
                process.valid.load(Ordering::Acquire)
                    && process.vspace.load(Ordering::Acquire) == vspace
            })
    }

    // C10-05 审核：只检查 CPU 的共享地址空间记录，不解引用异域 CURRENT_TASK。
    pub(crate) fn cpu_uses(index: usize, current_vspaces: &[AtomicUsize]) -> bool {
        current_vspaces
            .iter()
            .any(|slot| slot.load(Ordering::Acquire) == index)
    }

    // C10-02 审核：保留旧“一步预留即有效”的算法供审核；活跃路径不再使用。
    #[cfg(any())]
    fn legacy_register_process(&self) -> Option<usize> {
        let start_index = self.next_i.fetch_add(1, Ordering::AcqRel) % PROCESS_NUM;
        let mut index = start_index;
        loop {
            if !self.table[index].valid.swap(true, Ordering::AcqRel) {
                return Some(index);
            }
            index = self.next_i.fetch_add(1, Ordering::AcqRel) % PROCESS_NUM;
            if index == start_index {
                return None;
            }
        }
    }

    /// 获取最高优先级的进程。
    ///
    /// 如果当前进程是最高优先级的进程之一，则返回当前进程。
    ///
    /// 若不是，则暂未规定以什么方式从所有最高优先级的进程中选择一个。
    // C8-02 审核：旧 CPU 数组扫描保留供对照，不参与编译。
    #[cfg(any())]
    pub(crate) fn legacy_highest_prio_process(
        &self,
        current_process: usize,
        cpu_id: usize,
    ) -> usize {
        use heapless::Vec;
        let next_i = self.next_i.load(Ordering::Acquire);
        let start = if next_i >= PROCESS_NUM {
            next_i - PROCESS_NUM
        } else {
            0
        };
        let end = next_i;

        let mut highest_prio: isize = isize::MAX;
        let mut processes: Vec<usize, PROCESS_NUM> = Vec::new();
        for i in start..end {
            let index = i % PROCESS_NUM;
            if !self.table[index].valid.load(Ordering::Acquire) {
                continue;
            }
            let prio = self.table[index].highest_prio[cpu_id].load(Ordering::Acquire);
            if !self.table[index].valid.load(Ordering::Acquire) {
                continue;
            }
            if prio < highest_prio {
                highest_prio = prio;
                processes = Vec::from([index]);
            } else if prio == highest_prio {
                processes.push(index).unwrap();
            }
        }
        if processes.contains(&current_process) {
            current_process
        } else {
            processes[0]
        }
    }

    // C8-02 审核：扫描标量摘要，不读取任何异域 Scheduler/Task；空系统返回 None。
    pub(crate) fn highest_prio_process(
        &self,
        current: usize,
        receives: &super::receive_queue::ReceiveQueues,
    ) -> Option<(usize, isize)> {
        self.highest_prio_with_kernel(current, receives, None)
    }

    // RF-04：池化 K 的资格与 CPU 有关，只替换本轮内核摘要；用户域仍只读共享标量。
    pub(crate) fn highest_prio_with_kernel(
        &self, current: usize, receives: &super::receive_queue::ReceiveQueues,
        kernel_priority: Option<isize>,
    ) -> Option<(usize, isize)> {
        let mut best = None;
        for (pid, process) in self.table.iter().enumerate() {
            if !process.valid.load(Ordering::Acquire) {
                continue;
            }
            let priority = if pid == 0 && kernel_priority.is_some() {
                kernel_priority.unwrap()
            } else { process
                .highest_prio
                .load(Ordering::Acquire)
                .min(receives.get(pid).unwrap().hightest_priority()) };
            if priority > crate::LOWEST_PRIORITY || !process.valid.load(Ordering::Acquire) {
                continue;
            }
            if best.is_none_or(|(old_pid, old_priority)| {
                priority < old_priority
                    || (priority == old_priority && pid == current && old_pid != current)
            }) {
                best = Some((pid, priority));
            }
        }
        best
    }
}
