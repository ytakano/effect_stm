//! One hole in an otherwise full chain. Initialize all generations to one
//! so a successful allocation must clear a nonzero payload on its first use.
use crate::pool_oracle::{Allocator, Scheme};
include!("typed_words.rs");

pub const L: usize = 1025;
pub const N: usize = 4140; // 2 sentinels + root/tail + 1025*4 + 36 bitmap words.

pub fn initial(scheme: Scheme, hole: usize) -> [u32; N] {
    let mut model = Allocator::<L, 1>::new(scheme);
    let mut head = 0;
    for i in 0..L {
        assert_eq!(model.allocate(i), Ok(i));
        if i != hole {
            model.links[i][0] = head;
            head = model.code(i);
        }
    }
    model.release(hole);
    let mut cells = model.payload_cells(1, head, 0, &[[97, 98]; L]);
    cells[0] = 71;
    cells[N - 1] = 72;
    model.audit_payload::<2>(&cells, 1);
    cells
}

// The final release restores the only free slot in every policy. Only the
// generation and the inactive record at that slot are allowed to change.
pub fn advance(cells: &mut [u32; N], hole: usize, x: typed_words::Reading) {
    let state = 3 + 4 * hole;
    assert_eq!(cells[state] % 2, 0);
    cells[state] += 2;
    cells[state + 1] = x.id;
    cells[state + 2] = x.value;
}
