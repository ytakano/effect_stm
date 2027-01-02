//! Invalidate the primary worker's TL2 snapshot from another CPU.
//! Neither CPU waits inside a protected region.
use super::{
    Tl,
    probes::{Mask, masked},
};
use core::{
    mem::MaybeUninit,
    ptr::{from_ref, null_mut},
    sync::atomic::{AtomicPtr, AtomicU32, Ordering::SeqCst},
};
use effect_stm::{Attempt, Backend, ConflictReason, Controlled, Fault};

type Store = <Tl as Backend>::Store<2>;
static SHARED: AtomicPtr<Store> = AtomicPtr::new(null_mut());
static RESULT: AtomicU32 = AtomicU32::new(0);

unsafe extern "C" {
    fn start_secondary() -> u32;
}

// SAFETY: Only the secondary entry point calls this symbol, once on its own stack.
#[unsafe(no_mangle)]
extern "C" fn secondary_main() {
    let ptr = SHARED.load(SeqCst);
    // SAFETY: The boot CPU publishes an initialized static store exactly once.
    let store = unsafe { ptr.as_ref() }.unwrap();
    let mut cx = Tl::scratch::<2, 2>();
    let mut tx = Tl::begin(store, &mut cx).unwrap();
    let ok = tx.read(0) == Ok(60)
        && tx.read(1) == Ok(40)
        && tx.write(0, 50).is_ok()
        && tx.write(1, 50).is_ok()
        && tx.commit().is_ok();
    RESULT.store(if ok { 1 } else { 2 }, SeqCst);
}

pub(super) fn run() -> bool {
    type B = Controlled<Tl, Mask>;
    static mut STORAGE: MaybeUninit<Store> = MaybeUninit::uninit();
    let slot = &raw mut STORAGE;
    // SAFETY: Only the primary initializes the store before starting the
    // secondary. All subsequent references are shared for the entire run.
    let store: &'static Store = unsafe { (*slot).write(B::init([60, 40])) };
    SHARED.store(from_ref(store).cast_mut(), SeqCst);
    let mut cx = B::scratch::<2, 2>();
    let mut stale = B::begin(store, &mut cx).unwrap();
    if stale.read(0) != Ok(60) || stale.read(1) != Ok(40) {
        return false;
    }
    stale.write(0, 55).unwrap();
    stale.write(1, 45).unwrap();
    // SAFETY: Startup mapped both stacks and reserved CPU 1 for this call.
    if masked() || unsafe { start_secondary() } != 0 {
        return false;
    }
    // The host monitor enforces an overall timeout.
    while RESULT.load(SeqCst) == 0 {
        core::hint::spin_loop();
    }
    if RESULT.load(SeqCst) != 1
        || stale.commit() != Err(Fault::Conflict(ConflictReason::Validation))
        || masked()
    {
        return false;
    }
    let ok = {
        let mut retry = B::begin(store, &mut cx).unwrap();
        retry.read(0) == Ok(50)
            && retry.read(1) == Ok(50)
            && retry.write(0, 45).is_ok()
            && retry.write(1, 55).is_ok()
            && retry.commit().is_ok()
    };
    let mut check = B::begin(store, &mut cx).unwrap();
    ok && check.read(0) == Ok(45) && check.read(1) == Ok(55) && check.commit().is_ok() && !masked()
}
