//! Transaction definitions and fixed inputs shared by tests and benchmarks.

#![no_std]
#![forbid(unsafe_code)]

mod transactions;
pub use transactions::bank;
