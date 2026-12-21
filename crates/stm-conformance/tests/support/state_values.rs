// Physical images are independent of the generated encoder.
use crate::images::states::State::{self, *};

pub const WIDE: State = Wide {
    low: 0x0123_4567_89ab_cdef,
    high: i64::MIN + 9,
};
pub const VALUES: [(State, [u32; 5]); 5] = [
    (WIDE, [4, 0x89ab_cdef, 0x0123_4567, 9, 0x8000_0000]),
    (Ready { id: u32::MAX }, [1, u32::MAX, 0, 0, 0]),
    (
        Done {
            count: 0xaaaa_bbbb_cccc_dddd,
        },
        [2, 0xcccc_dddd, 0xaaaa_bbbb, 0, 0],
    ),
    (
        Signed {
            enabled: true,
            delta: i32::MIN,
            active: false,
        },
        [3, 1, 0x8000_0000, 0, 0],
    ),
    (Idle, [0; 5]),
];
