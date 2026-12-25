#![forbid(unsafe_code)]

use effect_stm::prelude::*;

stm_module! {
    pub mod ledger {
        pub shared {
            count: u32 = 0,
            last: u64 = 0,
        }
        pub transaction append(value: u64) -> u32 {
            write(count, read(count) + 1);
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
    let bytes = size_of::<B::Store<{ ledger::FIXED_CELLS }>>() as u64;
    (bytes, 0, bytes, 0)
}

macro_rules! worker {
    ($db:expr) => {
        $db.worker()
    };
}

include!("probe.rs");
