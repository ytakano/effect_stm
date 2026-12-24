//! Fixed inputs. The compact JSON representation fixes field order and uses
//! only ASCII identifiers, integer literals, and explicitly ordered arrays.
use crate::{digest, measure::lookup};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, path::PathBuf};
use stm_workloads::{
    bank, bits, loops,
    measured::{nodes, ring},
};

// These names identify algorithms in configurations and comparison groups.
// Backend::ID identifies the concrete width and instrumentation in a run.
pub(crate) mod backend {
    pub const TL2: &str = "tl2-bounded";
    pub const NOREC: &str = "norec-bounded";
    pub const DCTL: &str = "dctl-bounded";
    pub const DCOTL: &str = "dcotl-bounded";
    pub const TWO_PLSF: &str = "2plsf-bounded";
    pub const MULTIVERSE: &str = "multiverse-bounded";
    pub const SS_STM: &str = "ss-stm";
}

const BASELINE: [&str; 3] = ["global-try", backend::TL2, backend::NOREC];
pub const N: usize = 1024;
pub const R: usize = 16;
pub const EXTENDED_R: usize = 17;
pub const W: usize = 8;
pub const STRIDE: usize = N / 32;
pub const BALANCE: u32 = 10_000_000;
pub const RING_LEN: usize = 256;
pub const RING_INITIAL: usize = RING_LEN / 2;
pub const HEAD: usize = RING_LEN;
pub const TAIL: usize = HEAD + 1;
pub const GENERATOR: &str = "splitmix64-v1, initial state = seed xor (worker << 32); mixed: one random update per ten requests; bit-flip: one draw per request, next() % 32, slot 0; ring: one draw per pair, low bit 0 enqueues first; ID = 129 + worker * pairs + pair; array-sum8: one draw per request, base = 8 * (next() % 128); list8: Fisher-Yates [0..9] per ten, swap i=9..1 with next() % (i+1); 9 swaps the front";

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub full: bool,
    pub execution: String,
    pub budget_mode: String,
    pub instruction_budget: u32,
    pub backends: Vec<String>,
    pub workloads: Vec<Workload>,
    #[serde(default)]
    pub workers: Vec<usize>,
    pub requests_per_worker: usize,
    pub max_attempts: Vec<u32>,
    pub seeds: Vec<u64>,
    pub modes: Vec<Mode>,
    pub cells: usize,
    pub read_cap: usize,
    pub write_cap: usize,
    pub version_bits: u32,
    // TOML cannot represent a null width. A missing key in the source
    // becomes explicit null in a resolved manifest for non-writer suites.
    #[serde(default = "crate::writer::missing", deserialize_with = "config_width")]
    pub writer_id_bits: Option<u32>,
    pub ordering: String,
    pub backoff: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Ord, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Workload {
    Read8,
    PrivateInc,
    HotInc,
    Transfer,
    Mixed,
    BitFlip,
    Ring,
    ArraySum8,
    List8,
}

impl Workload {
    pub fn read_cap(self) -> usize {
        match self {
            Self::BitFlip | Self::Ring | Self::ArraySum8 | Self::List8 => EXTENDED_R,
            Self::Read8 | Self::PrivateInc | Self::HotInc | Self::Transfer | Self::Mixed => R,
        }
    }

    fn log_bounds(self) -> &'static [(u32, u32)] {
        const READ: (u32, u32) = (bank::read8::READ_BOUND, bank::read8::WRITE_BOUND);
        const TRANSFER: (u32, u32) = (bank::transfer::READ_BOUND, bank::transfer::WRITE_BOUND);
        match self {
            Self::Read8 => &[READ],
            Self::Transfer => &[TRANSFER],
            Self::Mixed => &[READ, TRANSFER],
            Self::PrivateInc | Self::HotInc => {
                &[(bank::increment::READ_BOUND, bank::increment::WRITE_BOUND)]
            }
            Self::List8 => &[
                (nodes::contains8::READ_BOUND, nodes::contains8::WRITE_BOUND),
                (
                    nodes::swap_front::READ_BOUND,
                    nodes::swap_front::WRITE_BOUND,
                ),
            ],
            Self::Ring => &[
                (ring::enqueue::READ_BOUND, ring::enqueue::WRITE_BOUND),
                (ring::dequeue::READ_BOUND, ring::dequeue::WRITE_BOUND),
            ],
            Self::ArraySum8 => &[(loops::sum8::READ_BOUND, loops::sum8::WRITE_BOUND)],
            Self::BitFlip => &[(bits::bit_flip::READ_BOUND, bits::bit_flip::WRITE_BOUND)],
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Read8 => "read8",
            Self::PrivateInc => "private-inc",
            Self::HotInc => "hot-inc",
            Self::Transfer => "transfer",
            Self::Mixed => "mixed",
            Self::BitFlip => "bit-flip",
            Self::Ring => "ring",
            Self::ArraySum8 => "array-sum8",
            Self::List8 => "list8",
        }
    }

    pub fn program(self) -> (u32, String) {
        let read = bank::read8::PROGRAM_HASH;
        let transfer = bank::transfer::PROGRAM_HASH;
        match self {
            Self::BitFlip => (
                bits::bit_flip::K,
                format!("{:016x}", bits::bit_flip::PROGRAM_HASH),
            ),
            Self::ArraySum8 => (
                loops::sum8::K,
                format!("{:016x}", loops::sum8::PROGRAM_HASH),
            ),
            Self::Read8 => (bank::read8::K, format!("{read:016x}")),
            Self::Transfer => (bank::transfer::K, format!("{transfer:016x}")),
            Self::HotInc | Self::PrivateInc => (
                bank::increment::K,
                format!("{:016x}", bank::increment::PROGRAM_HASH),
            ),
            Self::Ring => (
                ring::enqueue::K.max(ring::dequeue::K),
                digest(format!(
                    "enqueue:{:016x};dequeue:{:016x}",
                    ring::enqueue::PROGRAM_HASH,
                    ring::dequeue::PROGRAM_HASH
                )),
            ),
            Self::List8 => (
                nodes::contains8::K.max(nodes::swap_front::K),
                digest(format!(
                    "contains8:{:016x};swap_front:{:016x}",
                    nodes::contains8::PROGRAM_HASH,
                    nodes::swap_front::PROGRAM_HASH
                )),
            ),
            Self::Mixed => (
                bank::read8::K.max(bank::transfer::K),
                digest(format!("read8:{read:016x};transfer:{transfer:016x}")),
            ),
        }
    }
}

fn unique<T: Ord>(items: &[T]) -> bool {
    !items.is_empty() && items.iter().collect::<BTreeSet<_>>().len() == items.len()
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Ord, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Throughput,
    Latency,
    Diagnostic,
}

impl Mode {
    pub fn check_build(self) -> Result<()> {
        ensure!(
            (self == Self::Diagnostic) == cfg!(feature = "diagnostic"),
            "mode {self:?} incompatible with this build"
        );
        Ok(())
    }

    pub fn workers(self, available: usize) -> Result<Vec<usize>> {
        let p = available.min(32);
        ensure!(p > 0, "no measurement cores");
        let mut workers = vec![1];
        if self != Self::Diagnostic {
            workers.extend([2, 4, 8, 16, 32].into_iter().filter(|&n| n < p));
        }
        if p > 1 {
            workers.push(p);
        }
        Ok(workers)
    }
}

// Each trial (including its warmup) starts from a fresh store. A request
// publishes at most once. Failed attempts may still reserve a TL2 version,
// acquire a 2PLSF priority or advance the DCTL clock.
pub(crate) fn check_counter_bound(id: &str, bits: u32, requests: u64, attempts: u64) -> Result<()> {
    let max = match bits {
        32 => u64::from(u32::MAX),
        64 => u64::MAX,
        _ => anyhow::bail!("unsupported version_bits {bits}"),
    };
    let valid = match id {
        "global-try" => true,
        backend::TL2 => attempts <= max >> 1,
        backend::NOREC | backend::SS_STM => requests <= (max - 1) / 2,
        backend::MULTIVERSE => requests <= (max - 3) / 2,
        backend::TWO_PLSF => attempts < max,
        // The initial clock is 1, and MAX is reserved for readers.
        backend::DCTL | backend::DCOTL => attempts <= max - 2,
        _ => anyhow::bail!("unregistered backend"),
    };
    ensure!(valid, "{id} exceeds {bits}-bit counter bound");
    Ok(())
}

fn config_width<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u32>, D::Error> {
    match Option::<u32>::deserialize(d)? {
        value @ (None | Some(32 | 64)) => Ok(value),
        _ => Err(serde::de::Error::custom("invalid writer_id_bits")),
    }
}

fn check_writer_ids(cfg: &Config) -> Result<()> {
    // The command runs one resolved mode. Resume starts a fresh process
    // and can repeat at most the entire schedule, including every warmup.
    let workers = cfg
        .workers
        .iter()
        .try_fold(0u64, |sum, &n| sum.checked_add(n as u64))
        .context("worker count overflow")?;
    let mut ids = crate::writer::Budget::default();
    let mut selected = false;
    for backend in &cfg.backends {
        if let Some(bits) = crate::writer::bits(backend, cfg.version_bits) {
            selected = true;
            ensure!(
                cfg.writer_id_bits == Some(bits),
                "{backend} requires writer_id_bits = {bits}"
            );
            ids.add(
                bits,
                &[
                    workers,
                    cfg.max_attempts.len() as u64,
                    cfg.workloads.len() as u64,
                    cfg.seeds.len() as u64,
                    2,
                ],
            )?;
        }
    }
    ensure!(
        selected || cfg.writer_id_bits.is_none() || cfg.writer_id_bits == crate::writer::missing(),
        "writer_id_bits without DCTL or DCOTL"
    );
    Ok(())
}

impl Config {
    pub fn resolve(mut self, mode: Mode, available: usize) -> Result<Self> {
        ensure!(
            unique(&self.modes) && self.modes.contains(&mode),
            "mode not configured"
        );
        if self.full {
            ensure!(
                self.workers.is_empty(),
                "full workers are derived from CPU placement"
            );
            self.workers = mode.workers(available)?;
            ensure!(
                self.version_bits == 64
                    && self.modes == [Mode::Throughput, Mode::Latency, Mode::Diagnostic]
                    && self.backends == BASELINE
                    && (self.workloads
                        == [
                            Workload::Read8,
                            Workload::PrivateInc,
                            Workload::HotInc,
                            Workload::Transfer,
                            Workload::Mixed
                        ]
                        || self.workloads
                            == [
                                Workload::BitFlip,
                                Workload::Ring,
                                Workload::ArraySum8,
                                Workload::List8
                            ])
                    && self.seeds.iter().copied().eq(1..=12)
                    && self.max_attempts == [1, 8]
                    && self.instruction_budget == 256
                    && self.requests_per_worker == 100_000,
                "invalid full suite"
            );
        }
        if self.writer_id_bits == crate::writer::missing() {
            self.writer_id_bits = None;
        }
        self.modes = vec![mode];
        self.validate()?;
        ensure!(
            self.workers.iter().all(|&n| n <= available),
            "insufficient distinct physical cores"
        );
        Ok(self)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.execution == "aot" && self.budget_mode == "static" && self.modes.len() == 1,
            "expected single-mode static AOT"
        );
        ensure!(
            (self.cells, self.write_cap) == (N, W)
                && self
                    .workloads
                    .iter()
                    .all(|load| load.read_cap() == self.read_cap)
                && self.ordering == "seq_cst"
                && self.backoff == "none",
            "unsupported storage or execution policy"
        );
        ensure!(
            unique(&self.backends)
                && unique(&self.workloads)
                && unique(&self.seeds)
                && unique(&self.max_attempts)
                && unique(&self.workers),
            "empty or duplicate axis"
        );
        if self.read_cap == EXTENDED_R {
            ensure!(
                self.backends.len() == BASELINE.len()
                    && self
                        .backends
                        .iter()
                        .all(|id| BASELINE.contains(&id.as_str())),
                "extended suite requires the three baseline backends"
            );
        }
        for backend in &self.backends {
            lookup(backend, self.version_bits)?;
            ensure!(
                self.modes[0] != Mode::Diagnostic || BASELINE.contains(&backend.as_str()),
                "unsupported diagnostic backend"
            );
        }
        for &workload in &self.workloads {
            for &(reads, writes) in workload.log_bounds() {
                ensure!(
                    reads as usize <= self.read_cap && writes as usize <= self.write_cap,
                    "static log bound exceeds configured capacity"
                );
            }
            ensure!(
                workload.program().0 <= self.instruction_budget,
                "budget below K for {}",
                workload.name()
            );
        }
        ensure!(
            (1..=100_000).contains(&self.requests_per_worker)
                && self.workers.iter().all(|n| (1..=32).contains(n)),
            "unsupported request count or workers"
        );
        ensure!(
            !(self.workloads.contains(&Workload::Mixed)
                || self.workloads.contains(&Workload::List8))
                || self.requests_per_worker.is_multiple_of(10),
            "mixed or list8 needs a multiple of ten requests"
        );
        ensure!(
            !self.workloads.contains(&Workload::Ring) || self.requests_per_worker.is_multiple_of(2),
            "ring needs an even request count"
        );
        // The most skewed transfer stream can debit a single account on
        // every request. Bound sums and aborted TL2 reservations as well.
        let requests = u64::try_from(self.requests_per_worker)?
            .checked_mul(u64::try_from(*self.workers.iter().max().unwrap())?)
            .context("request bound overflow")?;
        let sum = u64::from(BALANCE)
            .checked_add(requests)
            .and_then(|balance| balance.checked_mul(8))
            .context("balance overflow")?;
        ensure!(
            requests <= u64::from(BALANCE) && sum <= u64::from(u32::MAX),
            "balance bounds"
        );
        ensure!(
            !self.max_attempts.contains(&0),
            "invalid attempt or version bound"
        );
        let attempts = requests
            .checked_mul(u64::from(*self.max_attempts.iter().max().unwrap()))
            .context("attempt bound overflow")?;
        ensure!(
            attempts <= i32::MAX as u64,
            "invalid attempt or version bound"
        );
        for id in &self.backends {
            check_counter_bound(id, self.version_bits, requests, attempts)?;
        }
        let rows = [
            self.backends.len(),
            self.workloads.len(),
            self.seeds.len(),
            self.max_attempts.len(),
            self.workers.len(),
        ]
        .into_iter()
        .try_fold(1usize, usize::checked_mul)
        .context("suite size overflow")?;
        ensure!(rows <= 100_000, "suite too large");
        check_writer_ids(self)?;

        Ok(())
    }

    pub fn groups(&self) -> impl Iterator<Item = Group> + '_ {
        self.workloads.iter().flat_map(move |&workload| {
            self.workers.iter().flat_map(move |&workers| {
                self.seeds
                    .iter()
                    .enumerate()
                    .map(move |(rotation, &seed)| Group {
                        workload,
                        workers,
                        seed,
                        rotation,
                    })
            })
        })
    }
}

#[derive(Clone, Copy)]
pub struct Group {
    pub workload: Workload,
    pub workers: usize,
    pub seed: u64,
    pub rotation: usize,
}

impl Group {
    pub fn file(self) -> PathBuf {
        format!(
            "inputs/{}-{}-{}.json.zst",
            self.workload.name(),
            self.workers,
            self.seed
        )
        .into()
    }
    pub fn id(self, limit: u32, backend: &str, bits: u32) -> String {
        format!(
            "{}{}{}-{}-{}-{limit}-{backend}",
            if bits == 64 { "v64-" } else { "" },
            crate::writer::bits(backend, bits).map_or_else(String::new, |bits| format!("w{bits}-")),
            self.workload.name(),
            self.workers,
            self.seed
        )
    }

    pub fn limits(self, config: &Config) -> impl Iterator<Item = u32> + '_ {
        let reverse = config.full && self.rotation >= 6;
        let limits = &config.max_attempts;
        (0..limits.len()).map(move |i| limits[if reverse { limits.len() - 1 - i } else { i }])
    }

    pub fn order(self, config: &Config) -> impl Iterator<Item = (usize, &str)> {
        const PERMS: [[usize; 3]; 6] = [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ];
        let n = config.backends.len();
        (0..n).map(move |i| {
            let index = if config.full {
                PERMS[self.rotation % PERMS.len()][i]
            } else {
                (self.rotation + i) % n
            };
            (i, config.backends[index].as_str())
        })
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub enum Operation {
    Read8([usize; 8]),
    Increment(usize),
    Transfer(usize, usize, u32),
    BitFlip(usize, u32),
    Enqueue(usize, usize, usize, u32),
    Dequeue(usize, usize, usize),
    Sum8(usize),
    Contains8(usize, u32),
    SwapFront(usize),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Ord, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    Read8,
    Increment,
    Transfer,
    BitFlip,
    Enqueue,
    Dequeue,
    Sum8,
    Contains8,
    SwapFront,
}

impl Kind {
    pub fn is_read_only(self) -> bool {
        matches!(self, Self::Read8 | Self::Sum8 | Self::Contains8)
    }
}

impl Operation {
    pub fn kind(self) -> Kind {
        match self {
            Self::Read8(_) => Kind::Read8,
            Self::Increment(_) => Kind::Increment,
            Self::Transfer(..) => Kind::Transfer,
            Self::BitFlip(..) => Kind::BitFlip,
            Self::Enqueue(..) => Kind::Enqueue,
            Self::Dequeue(..) => Kind::Dequeue,
            Self::Sum8(_) => Kind::Sum8,
            Self::Contains8(..) => Kind::Contains8,
            Self::SwapFront(_) => Kind::SwapFront,
        }
    }
}

#[derive(Deserialize, Serialize)]
pub struct Stream {
    pub worker: usize,
    pub requests: Vec<Operation>,
}

#[derive(Deserialize, Serialize)]
pub struct Input {
    pub initial: Vec<u32>,
    pub streams: Vec<Stream>,
}

pub(crate) struct SplitMix64(pub(crate) u64);
impl SplitMix64 {
    pub(crate) fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }

    pub(crate) fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

impl Group {
    pub fn generate(self, count: usize) -> Input {
        use Workload::*;
        let initial = match self.workload {
            Ring => {
                let mut cells = vec![0; N];
                for (i, cell) in cells[..RING_INITIAL].iter_mut().enumerate() {
                    *cell = (i + 1) as u32;
                }
                cells[TAIL] = RING_INITIAL as u32;
                cells
            }
            ArraySum8 => (0..N as u32).collect(),
            List8 => {
                let mut cells = vec![0; N];
                cells[0] = 1;
                for i in 1..=8 {
                    cells[2 * i - 1] = i as u32;
                    cells[2 * i] = if i == 8 { 0 } else { i as u32 + 1 };
                }
                cells
            }
            HotInc | PrivateInc | BitFlip => vec![0; N],
            _ => vec![BALANCE; N],
        };
        let streams = (0..self.workers)
            .map(|worker| {
                let mut rng = SplitMix64(self.seed ^ ((worker as u64) << 32));
                let mut update = 0;
                let mut block = [0; 10];
                let requests = (0..count)
                    .map(|index| match self.workload {
                        List8 => {
                            let pos = index % 10;
                            if pos == 0 {
                                block = std::array::from_fn(|i| i as u32);
                                for i in (1..10).rev() {
                                    block.swap(i, rng.below(i + 1));
                                }
                            }
                            match block[pos] {
                                9 => Operation::SwapFront(0),
                                key => Operation::Contains8(0, key),
                            }
                        }
                        Ring => {
                            if index % 2 == 0 {
                                update = rng.below(2);
                            }
                            if index % 2 == update {
                                // Config bounds all 32 streams together to 1.6M pairs.
                                let id = RING_INITIAL + 1 + worker * (count / 2) + index / 2;
                                Operation::Enqueue(0, HEAD, TAIL, id as u32)
                            } else {
                                Operation::Dequeue(0, HEAD, TAIL)
                            }
                        }
                        ArraySum8 => Operation::Sum8(8 * rng.below(N / 8)),
                        HotInc => Operation::Increment(0),
                        BitFlip => Operation::BitFlip(0, rng.below(32) as u32),
                        PrivateInc => Operation::Increment(worker * STRIDE),
                        Read8 => {
                            let start = rng.below(N);
                            let step = 2 * rng.below(N / 2) + 1;
                            Operation::Read8(std::array::from_fn(|i| (start + step * i) % N))
                        }
                        Transfer => {
                            let from = rng.below(N);
                            Operation::Transfer(from, (from + 1 + rng.below(N - 1)) % N, 1)
                        }
                        Mixed => {
                            if index % 10 == 0 {
                                update = rng.below(10);
                            }
                            let base = 8 * rng.below(N / 8);
                            if index % 10 == update {
                                let i = rng.below(8);
                                Operation::Transfer(base + i, base + (i + 1 + rng.below(7)) % 8, 1)
                            } else {
                                Operation::Read8(std::array::from_fn(|i| base + i))
                            }
                        }
                    })
                    .collect();
                Stream { worker, requests }
            })
            .collect();
        Input { initial, streams }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comparison_suites_change_only_the_word_widths() -> Result<()> {
        for (source, comparison) in [
            (
                include_str!("../../../bench/smoke.toml"),
                include_str!("../../../bench/smoke-32.toml"),
            ),
            (
                include_str!("../../../bench/smoke-seven.toml"),
                include_str!("../../../bench/smoke-seven-32.toml"),
            ),
            (
                include_str!("../../../bench/smoke-extended.toml"),
                include_str!("../../../bench/smoke-extended-32.toml"),
            ),
        ] {
            let wide: Config = toml::from_str(source)?;
            let mut narrow: Config = toml::from_str(comparison)?;
            assert_eq!((wide.version_bits, narrow.version_bits), (64, 32));
            wide.validate()?;
            assert_eq!(narrow.validate().is_ok(), cfg!(feature = "version32"));
            narrow.version_bits = 64;
            if wide.backends.iter().any(|id| id == backend::DCTL) {
                assert_eq!(
                    (wide.writer_id_bits, narrow.writer_id_bits),
                    (Some(64), Some(32))
                );
                narrow.writer_id_bits = Some(64);
            }
            assert_eq!(serde_json::to_value(narrow)?, serde_json::to_value(wide)?);
        }
        Ok(())
    }

    #[test]
    fn smoke_suites_change_only_the_backend_axis_and_replay_identical_inputs() {
        let base = include_str!("../../../bench/smoke.toml");
        let seven = include_str!("../../../bench/smoke-seven.toml");
        let shared = |source: &'static str| {
            source
                .lines()
                .filter(|s| !s.starts_with("backends = ") && !s.starts_with("writer_id_bits = "))
                .collect::<Vec<_>>()
        };
        assert_eq!(shared(base), shared(seven));
        let backends = [
            "global-try",
            backend::TL2,
            backend::NOREC,
            backend::DCTL,
            backend::DCOTL,
            backend::TWO_PLSF,
            backend::MULTIVERSE,
        ];
        let mut inputs = std::collections::BTreeMap::new();
        for (source, count, planned) in [(base, 3, 120), (seven, 7, 280)] {
            let cfg: Config = toml::from_str(source).unwrap();
            cfg.validate().unwrap();
            assert_eq!(cfg.backends, backends[..count]);
            assert_eq!(
                cfg.workloads,
                [
                    Workload::Read8,
                    Workload::PrivateInc,
                    Workload::HotInc,
                    Workload::Transfer,
                    Workload::Mixed,
                ]
            );
            assert_eq!(cfg.workers, [1, 2]);
            assert_eq!(cfg.max_attempts, [1, 8]);
            assert_eq!(cfg.seeds, [11, 29]);
            assert_eq!(
                (cfg.requests_per_worker, cfg.instruction_budget),
                (1000, 256)
            );
            let mut rows = BTreeSet::new();
            for group in cfg.groups() {
                let input = group.generate(cfg.requests_per_worker);
                let identity = (crate::hash(&input).unwrap(), group.workload.program());
                if count == 3 {
                    assert!(inputs.insert(group.file(), identity).is_none());
                } else {
                    assert_eq!(inputs.remove(&group.file()), Some(identity));
                }
                for &limit in &cfg.max_attempts {
                    let shift = usize::from(group.seed == 29);
                    for (order, id) in group.order(&cfg) {
                        assert_eq!(id, backends[(shift + order) % count]);
                        assert_eq!(lookup(id, cfg.version_bits).unwrap().id, id);
                        assert!(rows.insert((
                            group.workload,
                            group.workers,
                            group.seed,
                            limit,
                            id
                        )));
                    }
                }
            }
            assert_eq!(rows.len(), planned);
            let mut group = cfg.groups().next().unwrap();
            for rotation in 0..=2 * count {
                group.rotation = rotation;
                let ids = group.order(&cfg).map(|(_, id)| id).collect::<Vec<_>>();
                let mut expected = backends[..count].to_vec();
                expected.rotate_left(rotation % count);
                assert_eq!(ids, expected);
            }
        }
        assert!(inputs.is_empty());
    }

    #[test]
    fn operations_match_the_workload_and_replay_is_stable() {
        let cfg: Config = toml::from_str(include_str!("../../../bench/smoke.toml")).unwrap();
        cfg.validate().unwrap();
        for group in cfg.groups() {
            let input = group.generate(100);
            let bytes = serde_json::to_vec(&input).unwrap();
            assert_eq!(bytes, serde_json::to_vec(&group.generate(100)).unwrap());
            for stream in input.streams {
                let mut transfers = 0;
                for operation in stream.requests {
                    match operation {
                        Operation::BitFlip(..)
                        | Operation::Enqueue(..)
                        | Operation::Dequeue(..)
                        | Operation::Contains8(..)
                        | Operation::SwapFront(_)
                        | Operation::Sum8(_) => panic!("unexpected extended operation"),
                        Operation::Read8(slots) => {
                            assert!(unique(&slots) && slots.iter().all(|&i| i < N));
                            if group.workload == Workload::Mixed {
                                assert!(slots.iter().all(|i| i / 8 == slots[0] / 8));
                            }
                        }
                        Operation::Increment(slot) => {
                            assert_eq!(
                                slot,
                                if group.workload == Workload::PrivateInc {
                                    stream.worker * STRIDE
                                } else {
                                    0
                                }
                            );
                        }
                        Operation::Transfer(a, b, n) => {
                            assert!(a < N && b < N && a != b && n == 1);
                            transfers += 1;
                            if group.workload == Workload::Mixed {
                                assert_eq!(a / 8, b / 8);
                            }
                        }
                    }
                }
                if group.workload == Workload::Mixed {
                    assert_eq!(transfers, 10);
                }
            }
        }
    }
}

#[test]
fn counter_limits_include_aborts_and_initial_stamps() {
    for (bits, max) in [(32, u64::from(u32::MAX)), (64, u64::MAX)] {
        for (id, bound) in [
            (backend::TL2, max >> 1),
            (backend::TWO_PLSF, max - 1),
            (backend::DCTL, max - 2),
            (backend::DCOTL, max - 2),
        ] {
            assert!(check_counter_bound(id, bits, 1, bound).is_ok());
            assert!(check_counter_bound(id, bits, 1, bound + 1).is_err());
        }
        for (id, bound) in [
            (backend::NOREC, (max - 1) / 2),
            (backend::SS_STM, (max - 1) / 2),
            (backend::MULTIVERSE, (max - 3) / 2),
        ] {
            assert!(check_counter_bound(id, bits, bound, max).is_ok());
            assert!(check_counter_bound(id, bits, bound + 1, max).is_err());
        }
    }
}

#[test]
fn version_selection_preserves_the_attempt_limit_and_shared_id_budget() {
    let mut cfg: Config = toml::from_str(include_str!("../../../bench/smoke.toml")).unwrap();
    cfg.workloads = vec![Workload::HotInc];
    cfg.workers = vec![1];
    cfg.requests_per_worker = 1;
    for bits in [32, 64] {
        cfg.version_bits = bits;
        cfg.max_attempts = vec![i32::MAX as u32];
        assert_eq!(
            cfg.validate().is_ok(),
            bits == 64 || cfg!(feature = "version32")
        );
        cfg.max_attempts[0] += 1;
        assert!(cfg.validate().is_err());
    }
    // Isolate ID accounting from parser limits with synthetic worker counts.
    cfg.backends = vec![backend::DCTL.into(), backend::DCOTL.into()];
    cfg.seeds = vec![1];
    #[cfg(feature = "version32")]
    {
        cfg.version_bits = 32;
        cfg.writer_id_bits = Some(32);
        cfg.workers = vec![1, (u32::MAX as usize / 4) - 1];
        assert!(check_writer_ids(&cfg).is_ok());
        cfg.workers[1] += 1;
        assert!(check_writer_ids(&cfg).is_err());
        cfg.backends.pop();
        assert!(check_writer_ids(&cfg).is_ok());
    }
    cfg.version_bits = 64;
    cfg.writer_id_bits = Some(64);
    cfg.workers = vec![1 << 31];
    assert!(check_writer_ids(&cfg).is_ok());
    cfg.workers = vec![1, usize::MAX];
    assert!(check_writer_ids(&cfg).is_err());
}
