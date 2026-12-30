//! RF-10：最小内核的正常生命周期与入口检查；私有区用测试别名，不创建用户页表。
use super::*;

// RF-03：增加通知登记表的私有别名；一次只测一个已停止的新进程，不建立真实用户映射。
// 这里模拟映射/存活期，不改变库代码；LazyInit/本地 BlockQueues 的初始状态按现有契约为零。
static PRIVATE: [Buffer<262144>; 4] = [const { Buffer(UnsafeCell::new([0; 262144])) }; 4];
static KEYS: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
static LENGTHS: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
static RELEASES: AtomicUsize = AtomicUsize::new(0);
struct TestVspace;
static VSPACE: TestVspace = TestVspace;
struct Mapping;

impl UserData for Mapping {
    fn get_user_data(pos: usize, len: usize, vspace: Option<*mut ()>) -> *mut () {
        assert_eq!(vspace, Some(&VSPACE as *const _ as *mut ()));
        assert!(len <= 262144);
        for i in 0..KEYS.len() {
            let key = KEYS[i].load(Ordering::Relaxed);
            if key == pos {
                assert_eq!(LENGTHS[i].load(Ordering::Relaxed), len);
                return PRIVATE[i].0.get().cast();
            }
            if key == 0 {
                KEYS[i].store(pos, Ordering::Relaxed);
                LENGTHS[i].store(len, Ordering::Relaxed);
                return PRIVATE[i].0.get().cast();
            }
        }
        panic!("unexpected private symbol");
    }
    fn get_user_addr(_: usize, _: usize, _: Option<*mut ()>) -> *mut () {
        panic!("no user code in lifecycle test");
    }
}
impl VSpace for TestVspace {
    fn into_vspace(&self) {
        panic!("lifecycle test must not switch into synthetic user space");
    }
    fn dealloc(&self) {
        assert_eq!(self as *const _, &VSPACE as *const _);
        assert_eq!(RELEASES.fetch_add(1, Ordering::Relaxed), 0);
    }
}

pub(super) fn check() {
    // RF-06：在旧回归前实跑同一套入口汇编，不建立假用户页表或模拟跨核恢复。
    vsched2::code_check::user_entry();
    line("RF user scheduler entry assembly PASS");
    init_vtable_UserData(
        Mapping::get_user_data as *const () as usize,
        Mapping::get_user_addr as *const () as usize,
    );
    init_vtable_VSpace(
        TestVspace::into_vspace as *const () as usize,
        TestVspace::dealloc as *const () as usize,
    );
    let before = NEXT_STACK.load(Ordering::Relaxed);
    let current = current_task_ptr();
    let vspace = &VSPACE as *const _ as *mut ();
    let pid = process_init(vspace);
    assert!(pid > 0 && pid < PROCESS_NUM);
    user_init(vspace);
    user_init(vspace); // 只读核验可重复，不应覆盖调度器/栈池/CPU 状态。
    assert_eq!(current_task_ptr(), current);
    assert_eq!(
        NEXT_STACK.load(Ordering::Relaxed),
        before,
        "kernel allocated user stacks eagerly"
    );
    process_drop(pid);
    assert_eq!(RELEASES.load(Ordering::Relaxed), 1);
    assert_eq!(current_task_ptr(), current);
    line("C10 process_init -> user_init twice -> process_drop; one VSpace release, no user stack allocation");
}
