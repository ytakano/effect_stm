//! One low-priority owner, one high-priority task and a single wake IRQ.
//! The only STM operations in this file execute in task context.

use super::probes::{Boot, Mask, REQUESTS, masked, trigger_irq};
use core::{
    mem::MaybeUninit,
    ptr::null_mut,
    sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering::SeqCst},
};
use effect_stm::{Attempt, Backend, ConflictReason, Controlled, Fault, backends::GlobalLock};
use stm_baremetal::control::{CpuLocal, DeferAndMask, DeferPreemption};

unsafe extern "C" {
    fn dispatch_high();
}

type Store = <GlobalLock as Backend>::Store<1>;
static ACTIVE: AtomicPtr<Store> = AtomicPtr::new(null_mut());
static RUNS: AtomicU32 = AtomicU32::new(0);
static OUTCOME: AtomicU32 = AtomicU32::new(0);
static IN_HIGH: AtomicBool = AtomicBool::new(false);

/// The exception handler records the request. Its assembly return path
/// dispatches only when the scheduler permits it, on the high task stack.
#[unsafe(no_mangle)]
extern "C" fn on_request() -> u32 {
    REQUESTS.fetch_add(1, SeqCst);
    if ACTIVE.load(SeqCst).is_null() {
        return 0;
    }
    Boot::local().request();
    u32::from(!IN_HIGH.load(SeqCst) && Boot::local().take_ready())
}

fn try_high(store: &Store) -> u32 {
    let mut scratch = GlobalLock::scratch::<1, 1>();
    for _ in 0..3 {
        match GlobalLock::begin(store, &mut scratch) {
            Ok(mut tx) => {
                if tx.read(0) != Ok(1) || tx.write(0, 2).is_err() || tx.commit().is_err() {
                    return 0;
                }
                return 1;
            }
            Err(Fault::Conflict(ConflictReason::Begin)) => {}
            Err(_) => return 0,
        }
    }
    3
}

// SAFETY: This entry point is reached after exception return or explicitly
// from the scheduler. Only the boot CPU can invoke it, once per request.
#[unsafe(no_mangle)]
extern "C" fn high_task() {
    IN_HIGH.store(true, SeqCst);
    let ptr = ACTIVE.load(SeqCst);
    if !ptr.is_null() && !masked() {
        // SAFETY: The only non-null pointer published by run() references an
        // initialized static store that is never moved, overwritten or freed.
        OUTCOME.store(try_high(unsafe { &*ptr }), SeqCst);
    }
    RUNS.fetch_add(1, SeqCst);
    IN_HIGH.store(false, SeqCst);
}

fn scenario<B: Backend<Store<1> = Store>>(store: &Store, immediate: bool, mask: bool) -> bool {
    let mut cx = B::scratch::<1, 1>();
    let mut low = B::begin::<1, 1, 1>(store, &mut cx).unwrap();
    low.write(0, 1).unwrap();
    let before = REQUESTS.load(SeqCst);
    RUNS.store(0, SeqCst);
    OUTCOME.store(0, SeqCst);
    // SAFETY: The high task is idle. This test injects exactly one event.
    unsafe { trigger_irq() };
    let during = masked() == mask
        && REQUESTS.load(SeqCst) == before + u32::from(!mask)
        && RUNS.load(SeqCst) == u32::from(immediate);
    low.commit().unwrap();
    if Boot::local().take_ready() {
        // SAFETY: No other high task can run or be requested at this point.
        unsafe { dispatch_high() };
    }
    let after = !masked()
        && REQUESTS.load(SeqCst) == before + 1
        && RUNS.load(SeqCst) == 1
        && OUTCOME.load(SeqCst) == if immediate { 3 } else { 1 }
        && !Boot::local().take_ready();
    // A separate request can now complete even in the unprotected case.
    let reused = !immediate || try_high(store) == 1;
    let mut check = B::begin::<1, 1, 1>(store, &mut cx).unwrap();
    let value = check.read(0);
    check.write(0, 0).unwrap();
    check.commit().unwrap();
    during && after && reused && value == Ok(2) && !masked()
}

pub(super) fn run() -> bool {
    static mut STORAGE: MaybeUninit<Store> = MaybeUninit::uninit();
    let slot = &raw mut STORAGE;
    // SAFETY: Startup calls this once, before publishing the pointer. All
    // subsequent accesses are shared and use the backend's atomic operations.
    let store: &'static Store = unsafe { (*slot).write(GlobalLock::init([0])) };
    ACTIVE.store(core::ptr::from_ref(store).cast_mut(), SeqCst);
    let ok = scenario::<GlobalLock>(store, true, false)
        && scenario::<Controlled<GlobalLock, DeferPreemption<Boot>>>(store, false, false)
        && scenario::<Controlled<GlobalLock, Mask>>(store, false, true)
        && scenario::<Controlled<GlobalLock, DeferAndMask<Boot>>>(store, false, true);
    ACTIVE.store(null_mut(), SeqCst);
    ok
}
