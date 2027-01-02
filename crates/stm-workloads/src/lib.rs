//! Shared transaction definitions for tests and benchmarks.
#![no_std]
#![forbid(unsafe_code)]

mod shared;
mod shared_containers;
pub use shared::{bank, bits, loops, measured, nodes, ring};
pub use shared_containers::{dictionary, dispatch};
pub mod bench_containers;

#[cfg(feature = "explicit-layout")]
pub mod explicit;
#[path = "telemetry.rs"]
mod sensor_transactions;
pub use sensor_transactions::telemetry;
#[path = "priority.rs"]
mod priority_transactions;
pub use priority_transactions::priority;
#[path = "calibration.rs"]
mod calibration_transactions;
pub use calibration_transactions::calibration;

#[path = "search.rs"]
mod search_transactions;
pub use search_transactions::{search, wide_search};

mod shared_graph;
pub use shared_graph::graph;
