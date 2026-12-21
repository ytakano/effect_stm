#[path = "../support/state_values.rs"]
mod vectors;
pub use vectors::{VALUES, WIDE};

use crate::images::states::State::{self, *};
use stm_reference::{
    Input, Output,
    Scalar::{self, Bool, I32, I64, U32, U64},
};

pub const INVALID: [[u32; 5]; 7] = [
    [5, 0, 0, 0, 0],
    [u32::MAX, 0, 0, 0, 0],
    [3, 2, 0, 1, 0],
    [3, 1, 0, u32::MAX, 0],
    [0, 1, 0, 0, 0],
    [1, 1, 1, 0, 0],
    [2, 1, 2, 0, 1],
];

fn parts(x: State) -> (usize, Vec<Scalar>) {
    match x {
        Idle => (0, vec![]),
        Ready { id } => (1, vec![U32(id)]),
        Done { count } => (2, vec![U64(count)]),
        Signed {
            enabled,
            delta,
            active,
        } => (3, vec![Bool(enabled), I32(delta), Bool(active)]),
        Wide { low, high } => (4, vec![U64(low), I64(high)]),
    }
}

pub fn input(x: State) -> Input {
    let (tag, fields) = parts(x);
    Input::Enum { id: 0, tag, fields }
}

pub fn output(x: State) -> Output {
    let (tag, fields) = parts(x);
    Output::Enum { id: 0, tag, fields }
}
