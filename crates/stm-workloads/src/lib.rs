//! Transaction definitions and fixed inputs shared by tests and benchmarks.

#![no_std]
#![forbid(unsafe_code)]

mod transactions;
pub use transactions::bank;

#[path = "bits.rs"]
mod bit_transactions;
pub use bit_transactions::bits;

#[path = "ring.rs"]
mod ring_transactions;
pub use ring_transactions::ring;

#[path = "loops.rs"]
mod loop_transactions;
pub use loop_transactions::loops;

#[path = "nodes.rs"]
mod node_transactions;
pub use node_transactions::nodes;
