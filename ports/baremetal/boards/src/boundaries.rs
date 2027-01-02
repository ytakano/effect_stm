//! Only the privileged single-core M55 boundary image uses these fixtures.
use super::{
    Ss,
    probes::{Mask, masked},
};
use core::sync::atomic::Ordering::SeqCst;
use effect_stm::{Attempt, Backend, Controlled, Fault, LocalControl};
use portable_atomic::AtomicU64;
use stm_backends::model::{FixedFixture, SegmentFixture};

#[inline(never)]
fn carry() -> bool {
    let before = masked();
    static WORD: AtomicU64 = AtomicU64::new(0);
    let word = core::hint::black_box(&WORD);
    word.store(0xffff_ffff, SeqCst);
    masked() == before
        && word.compare_exchange(0x1_ffff_ffff, 1, SeqCst, SeqCst) == Err(0xffff_ffff)
        && masked() == before
        && word.compare_exchange(0xffff_ffff, 0x1_0000_0000, SeqCst, SeqCst) == Ok(0xffff_ffff)
        && masked() == before
        && word.load(SeqCst) == 0x1_0000_0000
        && masked() == before
}

pub(super) fn run() -> bool {
    type B = Controlled<Ss, Mask>;
    let store = Ss::near_boundary([0, 0]);
    let mut cx = B::scratch::<2, 2>();
    let mut ok = !masked() && carry();
    let outer = Mask::enter();
    ok &= masked() && carry();
    for v in 1..=3 {
        let mut tx = B::begin(&store, &mut cx).unwrap();
        tx.write(1, v).unwrap();
        tx.write(0, v).unwrap();
        let result = tx.commit();
        ok &= masked()
            && result
                == if v == 3 {
                    Err(Fault::VersionExhausted)
                } else {
                    Ok(())
                };
    }
    drop(outer);
    let mut tx = B::begin(&store, &mut cx).unwrap();
    ok && !masked()
        && Ss::fixed_image(&store).1 == [(2, u64::MAX - 1); 2]
        && tx.read(0) == Ok(2)
        && tx.read(1) == Ok(2)
        && tx.commit().is_ok()
        && !masked()
}
