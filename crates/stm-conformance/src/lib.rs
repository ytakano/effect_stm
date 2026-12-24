//! Host-side support for backend conformance and differential testing.

// Keep the public examples executable without adding host dependencies to stm.
#[doc = include_str!("../../../docs/shared.md")]
pub mod shared {}

#[doc = include_str!("../../../docs/retry.md")]
pub mod retry {}

#[doc = include_str!("../../../docs/or_else.md")]
pub mod or_else {}

#[doc = include_str!("../../../docs/async_delegation.md")]
pub mod async_delegation {}
