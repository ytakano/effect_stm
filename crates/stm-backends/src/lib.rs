//! STM backends selected through Cargo features.

#![no_std]
#![forbid(unsafe_code)]

#[cfg(all(feature = "version64", not(target_has_atomic = "64")))]
compile_error!("version64 requires 64-bit atomic operations");

#[cfg(feature = "global-try")]
mod atomic;
#[cfg(feature = "global-try")]
mod global;
#[cfg(feature = "norec-bounded")]
mod norec;
#[cfg(feature = "tl2-bounded")]
mod tl2;

#[cfg(feature = "global-try")]
pub use global::GlobalLock;

/// Instrumented backend types for deterministic host tests only.
#[cfg(all(feature = "test-hooks", feature = "global-try"))]
pub mod model {
    pub use super::atomic::{Observer, Step};
    pub use super::global::Global;
}
