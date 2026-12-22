//! The writer ID allocator is process-wide, shared by both algorithms and
//! their instrumented types, but independent for each writer word width.
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;
use stm::Backend;
use stm_backends::*;

// The controlled and pool protocols also dispatch WithCounters, and a
// regular binary can aggregate results from a separate diagnostic build.
const _: () = {
    assert!(Dctl::WRITER_ID_BITS == 32);
    assert!(Dcotl::WRITER_ID_BITS == 32);
    assert!(DctlWithCounters::WRITER_ID_BITS == 32);
    assert!(DcotlWithCounters::WRITER_ID_BITS == 32);
    #[cfg(feature = "version64")]
    {
        let bits = DctlWide::WRITER_ID_BITS;
        assert!(bits == 32 || bits == 64);
        assert!(DcotlWide::WRITER_ID_BITS == bits);
        assert!(DctlWideWithCounters::WRITER_ID_BITS == bits);
        assert!(DcotlWideWithCounters::WRITER_ID_BITS == bits);
    }
};

pub fn bits(backend: &str, version: u32) -> Option<u32> {
    match (backend, version) {
        (Dctl::ID, 32) => Some(Dctl::WRITER_ID_BITS),
        (Dcotl::ID, 32) => Some(Dcotl::WRITER_ID_BITS),
        #[cfg(feature = "version64")]
        (Dctl::ID, 64) => Some(DctlWide::WRITER_ID_BITS),
        #[cfg(feature = "version64")]
        (Dcotl::ID, 64) => Some(DcotlWide::WRITER_ID_BITS),
        _ => None,
    }
}

// Nominal diagnostics only measure the three baseline algorithms.
pub fn inventory() -> BTreeMap<String, u32> {
    if cfg!(all(
        feature = "diagnostic",
        not(feature = "explicit-layout")
    )) {
        return BTreeMap::new();
    }
    BTreeMap::from([
        (Dctl::ID.into(), Dctl::WRITER_ID_BITS),
        (Dcotl::ID.into(), Dcotl::WRITER_ID_BITS),
        #[cfg(feature = "version64")]
        (DctlWide::ID.into(), DctlWide::WRITER_ID_BITS),
        #[cfg(feature = "version64")]
        (DcotlWide::ID.into(), DcotlWide::WRITER_ID_BITS),
    ])
}

// Distinguish a missing field from explicit null even when recovering a
// journal. An incompatible measurement must not be treated as a torn write.
pub fn missing() -> Option<u32> {
    Some(0)
}

#[cfg(all(feature = "explicit-layout", target_os = "linux"))]
#[derive(Debug)]
pub struct Mismatch;

#[cfg(all(feature = "explicit-layout", target_os = "linux"))]
impl std::fmt::Display for Mismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("incompatible writer_id_bits")
    }
}

#[cfg(all(feature = "explicit-layout", target_os = "linux"))]
impl std::error::Error for Mismatch {}

#[derive(Default)]
pub struct Budget {
    narrow: u64,
    wide: u64,
}

impl Budget {
    pub fn add(&mut self, bits: u32, factors: &[u64]) -> Result<()> {
        let (used, max) = match bits {
            32 => (&mut self.narrow, u64::from(u32::MAX)),
            64 => (&mut self.wide, u64::MAX),
            _ => anyhow::bail!("unsupported writer_id_bits {bits}"),
        };
        let count = factors
            .iter()
            .copied()
            .try_fold(1u64, u64::checked_mul)
            .and_then(|n| used.checked_add(n))
            .context("writer ID count overflow")?;
        ensure!(count < max, "process-wide {bits}-bit writer ID exhaustion");
        *used = count;
        Ok(())
    }
}

#[test]
fn checked_independent_writer_budgets() -> Result<()> {
    let mut budget = Budget::default();
    for (bits, max) in [(32, u64::from(u32::MAX)), (64, u64::MAX)] {
        budget.add(bits, &[2, (max - 3) / 2])?;
        budget.add(bits, &[2])?;
        assert!(budget.add(bits, &[1]).is_err());
        assert!(budget.add(bits, &[u64::MAX]).is_err());
    }
    let mut budget = Budget::default();
    assert!(budget.add(64, &[2, 1 << 63, 0]).is_err());
    budget.add(64, &[1 << 32])?;
    assert!(budget.add(32, &[1 << 32]).is_err());
    Ok(())
}
