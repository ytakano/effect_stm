//! Backend traits, transaction faults, and shared log types.

#![no_std]
#![forbid(unsafe_code)]

#[cfg(not(target_has_atomic = "32"))]
compile_error!("EffectSTM requires 32-bit atomic operations");
