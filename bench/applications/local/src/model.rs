//! Contracts shared by the two experiments. Each batch is ordered relative
//! to the next one. All jobs within a batch must commute, including replies.
use effect_stm::{
    containers::{Failure, Report},
    spi::VersionGroups,
};
use serde_json::{Value, json};

#[cfg(feature = "counts")]
mod metrics;
#[cfg(feature = "counts")]
pub use metrics::{record, with_counts};

#[cfg(not(feature = "counts"))]
pub use stm_backends::GroupedSsStmFor as Grouped;
#[cfg(feature = "counts")]
pub use stm_backends::GroupedSsStmWithCountersFor as Grouped;

pub fn variant() -> &'static str {
    match (stm_backends::SS_REREAD, stm_backends::SS_INDEX) {
        (false, "none") => "baseline",
        (true, "none") => "reread",
        (false, "hints") => "index",
        (true, "hints") => "combined",
        (false, "slot") => "index-slot",
        (false, "group") => "index-group",
        (false, "both") => "index-both",
        (true, "slot") => "combined-slot",
        (true, "group") => "combined-group",
        (true, "both") => "combined-both",
        _ => unreachable!(),
    }
}

pub struct Identity;
impl VersionGroups for Identity {}

/// Both stores use fixed arrays, and all writes have dynamic indices.
/// Check those assumptions before counting regular groups by row.
pub fn groups<G: VersionGroups>(method: &str) -> Value {
    assert!(G::FIXED.is_empty() && G::NODE_HEADS.is_empty());
    let groups: usize = G::FAMILIES.iter().map(|f| f.rows).sum();
    let words: usize = G::FAMILIES.iter().map(|f| f.rows * f.columns.len()).sum();
    let auto = method == "ss-auto";
    let mode = match method {
        "ss-auto" if groups > 0 => "auto",
        "ss-cell" | "ss-identity" | "ss-auto" => "cell",
        _ => "NA",
    };
    json!({"backend_id":method,"version_mode":mode, "identity":method=="ss-identity",
           "fallback":(auto && groups==0).then_some("no_shared_groups"),
           "groups":if auto {groups} else {0}, "group_words":if auto {words} else {0}})
}

#[derive(Debug, Clone)]
pub struct Config {
    pub case: String,
    pub size: usize,
    pub width: usize,
    pub choices: usize,
    pub rounds: usize,
    pub shape: String,
    pub method: String,
    pub cpus: Vec<usize>,
    pub seed: u64,
    pub initial_seed: u64,
    pub verify: bool,
    pub diagnostic: bool,
}

pub struct Rng(pub u64);
impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut x = self.0;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
        x ^ (x >> 31)
    }
    pub fn below(&mut self, bound: usize) -> usize {
        let n = bound as u64;
        loop {
            let x = self.next();
            if x >= n.wrapping_neg() % n {
                return (x % n) as usize;
            }
        }
    }
    pub fn shuffle<T>(&mut self, values: &mut [T]) {
        for i in (1..values.len()).rev() {
            values.swap(i, self.below(i + 1));
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Job {
    pub a: u32,
    pub b: u32,
    pub x: u32,
    pub y: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    /// The integer decrease in the global cost. Zero means rejected.
    pub gain: Result<u32, Failure>,
    pub attempts: u32,
    pub conflicts: u32,
}
impl From<Report<u32>> for Outcome {
    fn from(r: Report<u32>) -> Self {
        Self {
            gain: r.result,
            attempts: r.attempts,
            conflicts: r.conflicts,
        }
    }
}
impl Outcome {
    pub fn done(gain: u32) -> Self {
        Self {
            gain: Ok(gain),
            attempts: 1,
            conflicts: 0,
        }
    }
}

pub type Worker<'a> = Box<dyn FnMut(Job) -> Outcome + 'a>;

pub trait Machine: Sync {
    fn worker(&self) -> Worker<'_>;
    fn recover(self: Box<Self>) -> Vec<u32>;
    fn metadata(&self) -> Value;
}

pub trait Serial {
    fn step(&mut self, job: Job) -> u32;
    fn recover(self: Box<Self>) -> Vec<u32>;
}

pub trait Problem {
    /// The initial state in the same format as recover().
    fn initial(&self) -> Vec<u32>;
    /// Validate a full state, including invariants, then return its cost.
    fn cost(&self, state: &[u32]) -> u64;
    /// Build all ordered batches of a single round.
    fn batches(&self, rng: &mut Rng) -> Vec<Vec<Job>>;
    /// Independent check of job bounds and freedom from read/write overlap.
    fn check_batch(&self, jobs: &[Job]);
    /// The fast sequential baseline or an independent reference for verification.
    fn serial(&self, reference: bool) -> Box<dyn Serial + '_>;
    fn machine(&self, method: &str) -> Box<dyn Machine + '_>;
}
