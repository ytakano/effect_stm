//! Software transactional memory for fixed-capacity and growable stores.
//!
//! Start with the default features for a fixed-capacity store. It uses
//! SS-STM with 32-bit cells, without an allocator.
//! Share the store across threads and reuse one worker per thread.
//!
//! ```
//! # #[cfg(feature = "ss-stm")]
//! # fn main() -> Result<(), effect_stm::containers::Failure> {
//! use effect_stm::prelude::*;
//!
//! stm_module! {
//!     pub mod counter {
//!         pub shared { count: u32 = 0 }
//!         pub transaction increment() -> u32 {
//!             let n = read(count) + 1;
//!             write(count, n);
//!             n
//!         }
//!     }
//! }
//!
//! let db = counter::new()?;
//! let mut worker = db.worker();
//! assert_eq!(worker.increment()?, 1);
//! # Ok(())
//! # }
//! # #[cfg(not(feature = "ss-stm"))]
//! # fn main() {}
//! ```
//!
//! Each method on this fixed-capacity worker returns its value or a
//! [failure](containers::Failure). Only conflicts are retried, up to three
//! attempts including the first. Each attempt gets the transaction's
//! verified instruction bound. Use `db.worker_with(policy)` to set both
//! limits with a [`Policy`]. For attempt counts and conflict diagnostics,
//! use the transaction's `bind` and `run` with an explicit `Context`.
//!
//! The module-level constructors use SS-STM when enabled. To choose a
//! different [backend](backends), construct `counter::Stm::<B>::new()?`.
//!
//! With SS-STM and `alloc`, mark a container `#[growable]` and use the
//! same `new()` constructor. With `std`, use `builder().waiters(n).build()`
//! to enable `worker.wait().take()` and `worker.wait_async().take().await`.
//! Add `.delegation(n)` before building to share work on contention.
//! Growth and delegation make `db.worker()` fallible. The `client` module
//! describes setup errors and execution errors for these services.
//!
//! The `delegation` feature includes `alloc` and supports
//! synchronous and asynchronous delegation without `std`. Supply a
//! `yield_hook` for synchronous handoff or a reply port for async handoff.
//! The `std` feature includes delegation and host waiting. Direct calls
//! never construct a runtime.

#![no_std]
#![forbid(unsafe_code)]

#[cfg(feature = "std")]
extern crate std;

#[cfg(all(feature = "alloc", feature = "ss-stm"))]
pub mod client;

pub use stm::*;
#[cfg(feature = "alloc")]
pub use stm_alloc as alloc;
#[cfg(feature = "delegation")]
pub use stm_delegation as delegation;
#[cfg(feature = "std")]
pub use stm_host as host;

// Resolve the feature set here, even when a consumer renames this crate
// or enables a different set of features on its own package.
#[cfg(feature = "ss-stm")]
#[doc(hidden)]
pub use backends::SsStm as __DefaultBackend;

#[doc(hidden)]
pub const __WORKER_ATTEMPTS: u32 = 3;
#[doc(hidden)]
pub const __WORKER_POLICY: Policy = match Policy::max_attempts(__WORKER_ATTEMPTS) {
    Ok(policy) => policy,
    Err(_) => unreachable!(),
};

/// Compile a module using the [shared-state DSL](stm::stm_module!).
///
/// Use `new()` with declared defaults or `with_initial(...)` with runtime
/// values. Call `db.worker()` once per thread and run transactions by name.
#[cfg(all(feature = "ss-stm", not(feature = "alloc")))]
#[macro_export]
macro_rules! stm_module {
    ($($input:tt)*) => {
        $crate::__stm_module! { $crate __effect_default $($input)* }
    };
}

/// Compile a [shared-state DSL](stm::stm_module!) module. With SS-STM,
/// `new()` selects storage from the declarations. For `#[growable]`,
/// `builder().memory_budget(bytes).build()` limits the store's byte budget.
#[cfg(all(feature = "ss-stm", feature = "alloc", not(feature = "std")))]
#[macro_export]
macro_rules! stm_module {
    ($($input:tt)*) => {
        $crate::__stm_module! { $crate __effect_default __alloc $($input)* }
    };
}

/// Compile a [shared-state DSL](stm::stm_module!) module. Use `new()` for
/// direct execution or `builder()` to configure SS-STM storage, condition
/// waiting and delegation. See the [client API](crate::client).
#[cfg(all(feature = "ss-stm", feature = "std"))]
#[macro_export]
macro_rules! stm_module {
    ($($input:tt)*) => {
        $crate::__stm_module! { $crate __effect_default __std $($input)* }
    };
}

/// Compile a module using the [shared-state DSL](stm::stm_module!).
///
/// For fixed-capacity `pub shared`, choose a backend with `Stm::<B>::new()`
/// or `Stm::<B>::with_initial(...)` and call `db.worker()` once per thread.
/// For a store with waiters or growable containers, use `bind` and `run`.
#[cfg(not(feature = "ss-stm"))]
#[macro_export]
macro_rules! stm_module {
    ($($input:tt)*) => {
        $crate::__stm_module! { $crate __effect_worker $($input)* }
    };
}

/// Backend types selected by the application's features.
pub mod backends {
    #[cfg(feature = "global")]
    pub use stm_backends::GlobalLock;

    macro_rules! backend {
        ($feature:literal, $normal:ident, $variant:ident, $wide:ident, $wide_variant:ident) => {
            #[cfg(feature = $feature)]
            pub use stm_backends::{$normal, $variant};
            #[cfg(all(feature = $feature, feature = "version64"))]
            pub use stm_backends::{$wide, $wide_variant};
        };
    }

    #[cfg(all(feature = "ss-stm", feature = "version64"))]
    pub use stm_backends::SsStmWideWithCounters;
    #[cfg(feature = "ss-stm")]
    pub use stm_backends::SsStmWithCounters;
    backend!("ss-stm", SsStm, SsStmBase, SsStmWide, SsStmBaseWide);
    backend!("tl2", Tl2, Tl2WithCounters, Tl2Wide, Tl2WideWithCounters);
    backend!(
        "norec",
        Norec,
        NorecWithCounters,
        NorecWide,
        NorecWideWithCounters
    );
    backend!(
        "dctl",
        Dctl,
        DctlWithCounters,
        DctlWide,
        DctlWideWithCounters
    );
    backend!(
        "dcotl",
        Dcotl,
        DcotlWithCounters,
        DcotlWide,
        DcotlWideWithCounters
    );
    backend!(
        "2plsf",
        TwoPlsf,
        TwoPlsfWithCounters,
        TwoPlsfWide,
        TwoPlsfWideWithCounters
    );
    backend!(
        "multiverse",
        Multiverse,
        MultiverseWithCounters,
        MultiverseWide,
        MultiverseWideWithCounters
    );
}

/// The shared-state DSL, common types and selected standard backend types.
pub mod prelude {
    pub use crate::{Backend, Fault, Policy, containers::Failure, stm_module};

    #[cfg(feature = "dcotl")]
    pub use crate::backends::Dcotl;
    #[cfg(feature = "dctl")]
    pub use crate::backends::Dctl;
    #[cfg(feature = "global")]
    pub use crate::backends::GlobalLock;
    #[cfg(feature = "multiverse")]
    pub use crate::backends::Multiverse;
    #[cfg(feature = "norec")]
    pub use crate::backends::Norec;
    #[cfg(feature = "ss-stm")]
    pub use crate::backends::SsStm;
    #[cfg(feature = "tl2")]
    pub use crate::backends::Tl2;
    #[cfg(feature = "2plsf")]
    pub use crate::backends::TwoPlsf;
}
