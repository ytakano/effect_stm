//! Software transactional memory for fixed-capacity and growable stores.
//!
//! The default backend is SS-STM. Fixed-capacity applications need no
//! allocator. Import the prelude and choose the backend per store.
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
//! let db = counter::Stm::<SsStm>::new()?;
//! let mut cx = counter::Context::<SsStm>::new();
//! let policy = Policy::max_attempts(3).unwrap();
//! let report = counter::increment::bind(&db)?.run(&mut cx, policy);
//! assert_eq!(report.result?, 1);
//! # Ok(())
//! # }
//! # #[cfg(not(feature = "ss-stm"))]
//! # fn main() {}
//! ```
//!
//! Enable `alloc` with the default SS-STM backend for dynamic
//! capacity. The `delegation` feature includes `alloc` and supports
//! synchronous and asynchronous delegation without `std`. Supply a
//! `yield_hook` for synchronous handoff or a reply port for async handoff.
//! The `std` feature includes delegation and host waiting. Direct calls
//! never construct a runtime.

#![no_std]
#![forbid(unsafe_code)]

pub use stm::*;
#[cfg(feature = "alloc")]
pub use stm_alloc as alloc;
#[cfg(feature = "delegation")]
pub use stm_delegation as delegation;
#[cfg(feature = "std")]
pub use stm_host as host;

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
    pub use stm::{Backend, Fault, Policy, containers::Failure, stm_module};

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
