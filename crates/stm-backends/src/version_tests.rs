use super::version::{self, AtomicVersion, Cas, Load, Store, Version};
use crate::atomic::{Observer, Step};
use core::sync::atomic::{AtomicU32, Ordering::SeqCst};

#[test]
fn hooks_preserve_every_bit_of_version_operations() {
    const MAX: Version = Version::MAX;
    const EXPECTED: [Step; 4] = [Load(MAX), Cas(Err(MAX)), Cas(Ok(MAX)), Store(MAX)];
    static INDEX: AtomicU32 = AtomicU32::new(0);
    static ERRORS: AtomicU32 = AtomicU32::new(0);
    struct Trace;
    impl Observer for Trace {
        fn step(step: Step) {
            let i = INDEX.fetch_add(1, SeqCst);
            if EXPECTED.get(i as usize) != Some(&step) {
                ERRORS.fetch_add(1, SeqCst);
            }
        }
    }

    let word = AtomicVersion::new(MAX);
    assert_eq!(version::load::<Trace>(&word), MAX);
    assert_eq!(
        version::cas::<Trace>(&word, MAX >> (Version::BITS / 2), 0),
        Err(MAX)
    );
    assert_eq!(version::cas::<Trace>(&word, MAX, 0), Ok(MAX));
    version::store::<Trace>(&word, MAX);
    assert_eq!(word.load(SeqCst), MAX);
    assert_eq!(INDEX.load(SeqCst) as usize, EXPECTED.len());
    assert_eq!(ERRORS.load(SeqCst), 0);
}
