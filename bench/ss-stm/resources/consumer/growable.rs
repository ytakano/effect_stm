#![forbid(unsafe_code)]

use effect_stm::prelude::*;

stm_module! {
    pub mod ledger {
        pub shared {
            count: u32 = 0,
            last: u64 = 0,
            #[growable]
            entries: List<u64, 65>,
        }
        pub transaction append(value: u64) -> u32 {
            write(count, read(count) + 1);
            entries.push_back(value);
            write(last, value);
            read(count)
        }
        pub transaction snapshot() -> u64 { read(last) }
        pub transaction available() -> u64 {
            check(read(count) > 0);
            read(last)
        }
    }
}

fn budget<B: effect_stm::spi::SegmentedBackend>() -> (u64, u64, u64, usize) {
    let builder = ledger::Stm::<B>::hosted(effect_stm::alloc::Host);
    let initial = builder.initial_bytes().unwrap();
    let max = builder.maximum_bytes().unwrap();
    assert_eq!(ledger::INITIAL_SEGMENTS, 0);
    let delta = (max - initial) / ledger::SEGMENTS as u64;
    assert_eq!(initial + delta * ledger::SEGMENTS as u64, max);
    (
        initial,
        delta,
        max,
        size_of::<effect_stm::alloc::Manager<B>>(),
    )
}

macro_rules! worker {
    ($db:expr) => {
        $db.worker().unwrap()
    };
}

include!("probe.rs");
