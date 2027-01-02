//! Host-side support for backend conformance and differential testing.

// Keep the public examples executable without adding host dependencies to stm.
#[doc = include_str!("../../../docs/user/getting-started.md")]
#[doc = include_str!("../../../docs/user/shared.md")]
#[doc = include_str!("../../../docs/user/transactions.md")]
#[doc = include_str!("../../../docs/user/containers.md")]
#[doc = include_str!("../../../docs/user/growth.md")]
#[doc = include_str!("../../../docs/user/errors.md")]
#[doc = include_str!("../../../docs/user/resource_limits.md")]
pub mod shared {}

#[doc = include_str!("../../../docs/user/retry.md")]
pub mod retry {}

#[doc = include_str!("../../../docs/user/or_else.md")]
pub mod or_else {}

#[doc = include_str!("../../../docs/user/async_delegation.md")]
pub mod async_delegation {}
