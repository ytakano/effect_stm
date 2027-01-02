//! Software transactional memory for fixed-capacity and growable stores.
//!
//! Start with the default features for a fixed-capacity store. It uses
//! SS-STM with 64-bit version words and 32-bit cells, without an allocator.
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
//! By default, `new()`, `with_initial(...)` and `builder()` use inferred
//! version groups for 64-bit SS-STM. The compiler checks all transactions
//! for words that are always written together, including words in growable
//! nodes. If none qualify, the module uses ordinary SS-STM. Use
//! `effect_stm::DefaultStm<counter::Initial>` in a type signature.
//!
//! To keep a separate version per word, use `counter::new_ungrouped()?`,
//! `counter::with_initial_ungrouped(initial)?`, or
//! `counter::builder().without_version_groups()`. To opt out in Cargo,
//! disable default features and enable `ss-pair-ro` and `version64`.
//! The default `ss-pair-ro` feature optimizes repeated reads, single-word
//! updates and read-only commits on fixed and growable SS-STM stores.
//! It works with version groups, condition waits and delegation.
//! For the original log search, enable `ss-stm`
//! instead. Other dependencies can enable these features transitively.
//! With the `version-groups` feature, `Stm::new_grouped()`,
//! `Stm::with_initial_grouped(...)` and `.version_groups()` explicitly
//! select inference with 64-bit versions. The last builder selection wins.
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
pub use stm_backends::{Controlled, LocalControl, NoControl};

#[cfg(all(feature = "alloc", feature = "ss-stm", feature = "version64"))]
pub mod logs;
#[cfg(all(feature = "alloc", feature = "ss-stm", feature = "version64"))]
pub use logs::{
    GrowingGroupedSsStm, GrowingSsStm, LogDelegation, LogGrowthError, LogLimits, LogReport,
    LogSide, LogStats, LogUsage,
};

#[cfg(all(feature = "alloc", feature = "ss-stm", feature = "version64"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __with_growing_logs {
    ($($item:item)*) => {$($item)*};
}
#[cfg(not(all(feature = "alloc", feature = "ss-stm", feature = "version64")))]
#[doc(hidden)]
#[macro_export]
macro_rules! __with_growing_logs {
    ($($item:tt)*) => {};
}

#[cfg(feature = "alloc")]
pub use stm_alloc as alloc;
#[cfg(feature = "delegation")]
pub use stm_delegation as delegation;
#[cfg(feature = "std")]
pub use stm_host as host;

// Resolve the feature set here, even when a consumer renames this crate
// or enables a different set of features on its own package.
#[cfg(all(
    feature = "ss-stm",
    any(feature = "version64", not(feature = "version32"))
))]
#[doc(hidden)]
pub use backends::SsStm as __DefaultBackend;
#[cfg(all(feature = "ss-stm", feature = "version32", not(feature = "version64")))]
#[doc(hidden)]
pub use backends::SsStm32 as __DefaultBackend;

#[cfg(feature = "ss-stm")]
#[doc(hidden)]
pub trait __DefaultLayout {
    type Store;
}

/// Store returned by a shared module's `new()` and `with_initial(...)`.
///
/// Use the generated `Initial` type, for example
/// `effect_stm::DefaultStm<bank::Initial>`. This name stays the same across
/// Cargo feature choices and changes to the inferred groups.
#[cfg(feature = "ss-stm")]
pub type DefaultStm<I> = <I as __DefaultLayout>::Store;

// Resolve the target's version width and feature set before referring to
// the backend suggested by the host compiler. A 32-bit default stays 32-bit.
#[cfg(all(
    feature = "version-groups",
    any(feature = "version64", not(feature = "version32"))
))]
#[doc(hidden)]
#[macro_export]
macro_rules! __select_default_backend {
    ($inferred:ty) => {
        $inferred
    };
}

#[cfg(all(
    feature = "ss-stm",
    any(
        not(feature = "version-groups"),
        all(feature = "version32", not(feature = "version64"))
    )
))]
#[doc(hidden)]
#[macro_export]
macro_rules! __select_default_backend {
    ($inferred:ty) => {
        $crate::__DefaultBackend
    };
}

// A workspace can enable grouping on the compiler without enabling it
// on this facade. Resolve the constructor gate in this crate.
#[cfg(feature = "version-groups")]
#[doc(hidden)]
pub use stm_backends::{GroupedSsStm as __GroupedBackend, SsStm as __UngroupedBackend};

#[cfg(feature = "version-groups")]
#[doc(hidden)]
pub trait __VersionGroupLayout {
    type Store;
}

/// The store selected by a module's `new_grouped` and
/// `with_initial_grouped` constructors.
///
/// Use the generated `Initial` type as the argument, for example
/// `effect_stm::GroupedStm<bank::Initial>`. This name stays the same
/// when changes to the transactions cause the compiler to select
/// ordinary SS-STM because no words can share a version.
#[cfg(feature = "version-groups")]
pub type GroupedStm<I> = <I as __VersionGroupLayout>::Store;

#[cfg(feature = "version-groups")]
#[doc(hidden)]
#[macro_export]
macro_rules! __with_version_groups {
    ($($items:item)*) => { $($items)* };
}

#[cfg(not(feature = "version-groups"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __with_version_groups {
    ($($tokens:tt)*) => {};
}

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

/// The shared-state DSL, common types and selected standard backend types.
pub mod prelude {
    pub use crate::{
        Backend, Controlled, Fault, LocalControl, NoControl, Policy, containers::Failure,
        stm_module,
    };

    #[cfg(feature = "global")]
    pub use crate::backends::GlobalLock;

    macro_rules! standard {
        ($feature:literal, $normal:ident, $narrow:ident) => {
            #[cfg(all(feature = $feature, feature = "version32"))]
            pub use crate::backends::$narrow;
            #[cfg(all(feature = $feature, any(feature = "version64", not(feature = "version32"))))]
            pub use crate::backends::$normal;
        };
    }

    standard!("ss-stm", SsStm, SsStm32);
    standard!("tl2", Tl2, Tl232);
    standard!("norec", Norec, Norec32);
    standard!("dctl", Dctl, Dctl32);
    standard!("dcotl", Dcotl, Dcotl32);
    standard!("2plsf", TwoPlsf, TwoPlsf32);
    standard!("2plsf", TwoPlsfNoWait, TwoPlsfNoWait32);
    standard!("multiverse", Multiverse, Multiverse32);
}

/// Unsuffixed types and the equivalent `Wide` aliases use 64-bit version
/// words. Enable `version32` to select explicit 32-bit types like `SsStm32`.
/// Global Lock has no version words.
pub mod backends {
    #[cfg(feature = "global")]
    pub use stm_backends::GlobalLock;

    macro_rules! backend {
        ($feature:literal, $($normal:ident, $wide:ident, $narrow:ident);+ $(;)?) => {
            #[cfg(all(feature = $feature, any(feature = "version64", not(feature = "version32"))))]
            pub use stm_backends::{$($normal, $wide),+};
            #[cfg(all(feature = $feature, feature = "version32"))]
            pub use stm_backends::{$($narrow),+};
        };
    }

    backend!("ss-stm",
        SsStm, SsStmWide, SsStm32;
        SsStmBase, SsStmBaseWide, SsStmBase32;
        SsStmWithCounters, SsStmWideWithCounters, SsStm32WithCounters;
    );
    backend!("tl2",
        Tl2, Tl2Wide, Tl232;
        Tl2WithCounters, Tl2WideWithCounters, Tl232WithCounters;
    );
    backend!("norec",
        Norec, NorecWide, Norec32;
        NorecWithCounters, NorecWideWithCounters, Norec32WithCounters;
    );
    backend!("dctl",
        Dctl, DctlWide, Dctl32;
        DctlWithCounters, DctlWideWithCounters, Dctl32WithCounters;
    );
    backend!("dcotl",
        Dcotl, DcotlWide, Dcotl32;
        DcotlWithCounters, DcotlWideWithCounters, Dcotl32WithCounters;
    );
    backend!("2plsf",
        TwoPlsf, TwoPlsfWide, TwoPlsf32;
        TwoPlsfWithCounters, TwoPlsfWideWithCounters, TwoPlsf32WithCounters;
        TwoPlsfNoWait, TwoPlsfNoWaitWide, TwoPlsfNoWait32;
        TwoPlsfNoWaitWithCounters, TwoPlsfNoWaitWideWithCounters, TwoPlsfNoWait32WithCounters;
    );
    backend!("multiverse",
        Multiverse, MultiverseWide, Multiverse32;
        MultiverseWithCounters, MultiverseWideWithCounters, Multiverse32WithCounters;
    );
}
