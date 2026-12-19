//! STM backends selected through Cargo features.

#![no_std]
#![forbid(unsafe_code)]

#[cfg(all(feature = "version64", not(target_has_atomic = "64")))]
compile_error!("version64 requires 64-bit atomic operations");

#[cfg(feature = "global-try")]
mod global;
#[cfg(feature = "norec-bounded")]
mod norec;
#[cfg(feature = "tl2-bounded")]
mod tl2;

#[cfg(feature = "global-try")]
pub use global::GlobalLock;
