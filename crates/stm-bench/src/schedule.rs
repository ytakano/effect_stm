//! Preflight and replay use the same group boundaries as actual measurements.
#[cfg(test)]
use crate::input::Mode;
use crate::{
    details::{self, Archive},
    estimate::{Estimate, add},
    input::{
        BALANCE, Config, Group, HEAD, Input, N, Operation, RING_INITIAL, STRIDE, TAIL, Workload,
    },
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    pub rows: Vec<String>,
    pub backends: BTreeMap<String, PlannedBackend>,
    pub inputs: BTreeMap<String, Archive>,
    pub estimates: Vec<Estimate>,
    pub estimated_bytes: u64,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PlannedBackend {
    pub measured_id: String,
    pub backend_version_bits: Option<u32>,
    #[serde(default = "crate::writer::missing")]
    pub writer_id_bits: Option<u32>,
    pub geometry: crate::measure::Geometry,
}

impl Schedule {
    pub fn new() -> Self {
        Self {
            rows: vec![],
            backends: BTreeMap::new(),
            inputs: BTreeMap::new(),
            estimates: vec![],
            estimated_bytes: 0,
        }
    }

    pub fn generate(cfg: &Config) -> Result<Self> {
        let mut plan = Self::new();
        for group in cfg.groups() {
            let input = group.generate(cfg.requests_per_worker);
            plan.append(cfg, group, &input)?;
        }
        Ok(plan)
    }

    // Reuse the input generated for run verification. Do not keep its
    // bytes or decoded streams beyond this group.
    pub fn append(&mut self, cfg: &Config, group: Group, input: &Input) -> Result<Archive> {
        if self.backends.is_empty() {
            for id in &cfg.backends {
                let backend = crate::measure::lookup(id, cfg.version_bits)?;
                self.backends.insert(
                    id.clone(),
                    PlannedBackend {
                        measured_id: backend.measured_id.into(),
                        backend_version_bits: backend.backend_version_bits,
                        writer_id_bits: backend.writer_id_bits,
                        geometry: backend.geometry(cfg.read_cap),
                    },
                );
            }
        }
        validate_input(group, input, cfg.requests_per_worker)?;
        let archive = details::write(std::io::sink(), input)?;
        self.estimated_bytes = add(
            self.estimated_bytes,
            Estimate::append(
                &mut self.estimates,
                cfg,
                group,
                archive.compression.compressed_bytes,
            )?,
        )?;
        self.inputs
            .insert(group.file().display().to_string(), archive.clone());
        for limit in group.limits(cfg) {
            for (_, backend) in group.order(cfg) {
                self.rows.push(group.id(limit, backend, cfg.version_bits));
            }
        }
        Ok(archive)
    }

    // Missing or repeated IDs have their own failures. Compare the two
    // sequences after dropping those IDs on both sides, so a single gap
    // cannot invalidate the remainder of the suite.
    pub fn misplaced(
        &self,
        actual: &[String],
        inherited: impl Fn(usize) -> bool,
    ) -> Result<BTreeSet<String>> {
        let mut counts = BTreeMap::new();
        for id in actual {
            *counts.entry(id).or_insert(0_usize) += 1;
        }
        // An inherited row has no local journal entry. Treat an extra
        // copy as a duplicate, without shifting the remaining local IDs.
        for (i, id) in self.rows.iter().enumerate() {
            if inherited(i)
                && let Some(count) = counts.get_mut(id)
            {
                *count += 1;
            }
        }
        let once = |id: &&String| counts.get(*id) == Some(&1);
        let planned = self.rows.iter().filter(once);
        let observed = actual.iter().filter(once);
        let mut errors = BTreeSet::new();
        for (expected, found) in planned.zip(observed) {
            if expected != found {
                errors.insert(expected.clone());
                errors.insert(found.clone());
            }
        }
        ensure!(
            self.rows
                .iter()
                .filter(|id| counts.contains_key(id))
                .count()
                == counts.len(),
            "unexpected run IDs"
        );
        Ok(errors)
    }
}

fn validate_input(group: Group, input: &Input, count: usize) -> Result<()> {
    use Workload::*;
    ensure!(
        input.initial.len() == N && input.streams.len() == group.workers,
        "input dimensions"
    );
    let initial = |slot| match group.workload {
        ArraySum8 => slot as u32,
        List8 if slot < 16 => (slot / 2 + 1) as u32,
        List8 => 0,
        Ring if slot < RING_INITIAL => (slot + 1) as u32,
        Ring if slot == TAIL => RING_INITIAL as u32,
        PrivateInc | HotInc | BitFlip | Ring => 0,
        _ => BALANCE,
    };
    ensure!(
        input
            .initial
            .iter()
            .enumerate()
            .all(|(i, &v)| v == initial(i)),
        "invalid initial values"
    );
    for (worker, stream) in input.streams.iter().enumerate() {
        ensure!(
            stream.worker == worker && stream.requests.len() == count,
            "invalid stream"
        );
        let mut updates = 0;
        let mut list_ops = 0u16;
        for (i, op) in stream.requests.iter().enumerate() {
            let valid = match (group.workload, *op) {
                (List8, Operation::Contains8(0, key @ 0..=8)) => {
                    list_ops |= 1 << key;
                    true
                }
                (List8, Operation::SwapFront(0)) => {
                    list_ops |= 1 << 9;
                    true
                }
                (Ring, Operation::Enqueue(0, HEAD, TAIL, id)) => {
                    updates += 1;
                    id as usize == RING_INITIAL + 1 + worker * (count / 2) + i / 2
                }
                (Ring, Operation::Dequeue(0, HEAD, TAIL)) => true,
                (PrivateInc, Operation::Increment(slot)) => slot == worker * STRIDE && slot < N,
                (HotInc, Operation::Increment(slot)) => slot == 0,
                (BitFlip, Operation::BitFlip(0, bit)) => bit < 32,
                (ArraySum8, Operation::Sum8(base)) => base.is_multiple_of(8) && base <= N - 8,
                (Read8 | Mixed, Operation::Read8(slots)) => {
                    slots.iter().enumerate().all(|(j, &slot)| {
                        slot < N
                            && !slots[..j].contains(&slot)
                            && (group.workload != Mixed || slot / 8 == slots[0] / 8)
                    })
                }
                (Transfer | Mixed, Operation::Transfer(a, b, 1)) => {
                    updates += 1;
                    a < N && b < N && a != b && (group.workload != Mixed || a / 8 == b / 8)
                }
                _ => false,
            };
            ensure!(valid, "invalid input for worker {worker} at {i}");
            if group.workload == Ring && i % 2 == 1 {
                ensure!(updates == 1, "invalid ring pair");
                updates = 0;
            }
            if group.workload == List8 && i % 10 == 9 {
                ensure!(list_ops == 0x3ff, "invalid list8 block");
                list_ops = 0;
            }
            if group.workload == Mixed && i % 10 == 9 {
                ensure!(updates == 1, "invalid mixed update frequency");
                updates = 0;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use Mode::*;

    fn full() -> Config {
        toml::from_str(include_str!("../../../bench/full.toml")).unwrap()
    }

    #[test]
    fn all_six_orders_twice_and_opposite_attempt_order_at_each_parallelism() {
        for (cores, parallelism) in [
            (1, vec![1]),
            (7, vec![1, 2, 4, 7]),
            (32, vec![1, 2, 4, 8, 16, 32]),
            (39, vec![1, 2, 4, 8, 16, 32]),
        ] {
            for mode in [Throughput, Latency, Diagnostic] {
                let mut cfg = full().resolve(mode, cores).unwrap();
                let expected = if mode == Diagnostic && cores > 1 {
                    vec![1, cores.min(32)]
                } else {
                    parallelism.clone()
                };
                assert_eq!(cfg.workers, expected);
                assert_eq!(cfg.requests_per_worker, 100_000);
                // Exercise every schedule entry with smaller input buffers.
                cfg.requests_per_worker = 10;
                let plan = Schedule::generate(&cfg).unwrap();
                assert_eq!(plan.rows.len(), 360 * expected.len());
                assert_eq!(plan.inputs.len(), 60 * expected.len());
                assert_eq!(
                    plan.rows.iter().collect::<BTreeSet<_>>().len(),
                    plan.rows.len()
                );
                for block in plan.rows.chunks(72) {
                    let mut orders = BTreeMap::<_, Vec<_>>::new();
                    for (i, pair) in block.chunks(6).enumerate() {
                        let order = |rows: &[String], limit| {
                            rows.iter()
                                .map(|id| {
                                    let (_, backend) =
                                        id.rsplit_once(&format!("-{}-{limit}-", i + 1)).unwrap();
                                    backend.to_owned()
                                })
                                .collect::<Vec<_>>()
                        };
                        let limits = if i < 6 { [1, 8] } else { [8, 1] };
                        let a = order(&pair[..3], limits[0]);
                        let b = order(&pair[3..], limits[1]);
                        assert_eq!(a, b);
                        assert_eq!(
                            a.iter().collect::<BTreeSet<_>>(),
                            cfg.backends.iter().collect()
                        );
                        orders.entry(a).or_default().push(limits);
                    }
                    assert_eq!(orders.len(), 6);
                    assert!(orders.values().all(|v| *v == [[1, 8], [8, 1]]));
                }
            }
        }
    }

    #[test]
    fn invalid_full_axes_and_bad_input_are_rejected() {
        assert!(full().resolve(Throughput, 0).is_err());
        for bad in [
            |c: &mut Config| c.version_bits = 32,
            |c: &mut Config| c.modes.truncate(1),
            |c: &mut Config| c.workers.push(1),
            |c: &mut Config| c.seeds.swap(0, 1),
            |c: &mut Config| c.instruction_budget = 255,
            |c: &mut Config| c.read_cap = 17,
            |c: &mut Config| c.requests_per_worker = 10,
            |c: &mut Config| c.max_attempts = vec![8, 1],
        ] {
            let mut config = full();
            bad(&mut config);
            assert!(config.resolve(Throughput, 1).is_err());
        }
        let group = Group {
            workload: Workload::Mixed,
            workers: 2,
            seed: 9,
            rotation: 0,
        };
        let mut input = group.generate(10);
        input.initial[15] = 0;
        assert!(validate_input(group, &input, 10).is_err());
        input.initial[15] = BALANCE;
        input.streams[1].requests[6] = Operation::Transfer(0, 8, 1);
        assert!(validate_input(group, &input, 10).is_err());
    }
}

#[test]
fn bit_flip_checks_budget_capacity_backend_set_and_word_layout() {
    use Mode::*;
    let suite = || {
        let mut config: Config = toml::from_str(include_str!("../../../bench/smoke.toml")).unwrap();
        config.workloads = vec![Workload::BitFlip];
        config.read_cap = 17;
        config.instruction_budget = Workload::BitFlip.program().0;
        config.modes = vec![Throughput, Latency, Diagnostic];
        config
    };
    for mode in [Throughput, Latency, Diagnostic] {
        let cfg = suite().resolve(mode, 2).unwrap();
        assert_eq!(Schedule::generate(&cfg).unwrap().rows.len(), 24);
        for bad in [
            |c: &mut Config| c.instruction_budget = Workload::BitFlip.program().0 - 1,
            |c: &mut Config| c.read_cap = 16,
            |c: &mut Config| c.write_cap = 1,
            |c: &mut Config| c.cells = 1,
            |c: &mut Config| c.workloads.push(Workload::Read8),
            |c: &mut Config| c.backends[0] = "dctl-bounded".into(),
            |c: &mut Config| c.backends.truncate(2),
        ] {
            let mut cfg = suite();
            bad(&mut cfg);
            assert!(cfg.resolve(mode, 2).is_err());
        }
    }
    let group = suite().groups().next().unwrap();
    let mut input = group.generate(100);
    input.initial[0] = 1;
    assert!(validate_input(group, &input, 100).is_err());
    input.initial[0] = 0;
    for op in [
        Operation::BitFlip(1, 0),
        Operation::BitFlip(0, 32),
        Operation::Increment(0),
    ] {
        input.streams[0].requests[0] = op;
        assert!(validate_input(group, &input, 100).is_err());
    }
    for bit in [0, 31] {
        input.streams[0].requests[0] = Operation::BitFlip(0, bit);
        validate_input(group, &input, 100).unwrap();
    }
}

#[test]
fn ring_validates_budget_pairs_ids_and_cursor_slots() {
    let mut cfg: Config = toml::from_str(include_str!("../../../bench/smoke.toml")).unwrap();
    cfg.workloads = vec![Workload::Ring];
    cfg.read_cap = 17;
    cfg.instruction_budget = Workload::Ring.program().0 - 1;
    assert!(cfg.validate().is_err());
    cfg.instruction_budget = Workload::Ring.program().0;
    cfg.requests_per_worker = 99;
    assert!(cfg.validate().is_err());
    cfg.requests_per_worker = 100;
    cfg.validate().unwrap();
    let group = cfg.groups().find(|g| g.workers == 2).unwrap();
    let mut input = group.generate(100);
    validate_input(group, &input, 100).unwrap();
    for slot in [0, 127, 128, HEAD, TAIL, 1023] {
        input.initial[slot] ^= 1;
        assert!(validate_input(group, &input, 100).is_err());
        input.initial[slot] ^= 1;
    }
    for op in [
        Operation::Enqueue(0, HEAD, TAIL, 129),
        Operation::Enqueue(1, HEAD, TAIL, 179),
        Operation::Enqueue(0, TAIL, HEAD, 179),
        Operation::Dequeue(0, HEAD, TAIL),
    ] {
        input.streams[1].requests[1] = op;
        assert!(validate_input(group, &input, 100).is_err());
    }
}

#[test]
fn array_sum8_checks_static_budget_and_all_aligned_bases() {
    let mut cfg: Config = toml::from_str(include_str!("../../../bench/smoke.toml")).unwrap();
    cfg.workloads = vec![Workload::ArraySum8];
    assert!(cfg.validate().is_err());
    cfg.read_cap = 17;
    cfg.instruction_budget = Workload::ArraySum8.program().0 - 1;
    assert!(cfg.validate().is_err());
    cfg.instruction_budget = Workload::ArraySum8.program().0;
    cfg.validate().unwrap();
    let group = cfg
        .groups()
        .find(|g| g.workers == 2 && g.seed == 11)
        .unwrap();
    let mut input = group.generate(1000);
    validate_input(group, &input, 1000).unwrap();
    for stream in &input.streams {
        let bases = stream
            .requests
            .iter()
            .map(|op| match op {
                Operation::Sum8(base) => *base,
                _ => panic!("unexpected sum8 operation"),
            })
            .collect::<BTreeSet<_>>();
        assert!(bases.into_iter().eq((0..1024).step_by(8)));
    }
    input.initial[1023] = 0;
    assert!(validate_input(group, &input, 1000).is_err());
    input.initial[1023] = 1023;
    for bad in [
        Operation::Sum8(1),
        Operation::Sum8(1017),
        Operation::Sum8(1024),
        Operation::Sum8(usize::MAX - 7),
        Operation::Read8([0, 1, 2, 3, 4, 5, 6, 7]),
    ] {
        input.streams[1].requests[999] = bad;
        assert!(validate_input(group, &input, 1000).is_err());
    }
}

#[test]
fn extended_suites_fix_capacity_schedule_and_list_blocks() {
    use Workload::*;
    let full =
        || toml::from_str::<Config>(include_str!("../../../bench/full-extended.toml")).unwrap();
    for mode in [Mode::Throughput, Mode::Latency, Mode::Diagnostic] {
        for cores in [1, 7, 33] {
            let mut cfg = full().resolve(mode, cores).unwrap();
            assert_eq!(cfg.workloads, [BitFlip, Ring, ArraySum8, List8]);
            assert_eq!(cfg.read_cap, 17);
            assert_eq!(cfg.requests_per_worker, 100_000);
            cfg.requests_per_worker = 10;
            let plan = Schedule::generate(&cfg).unwrap();
            assert_eq!(plan.rows.len(), 288 * mode.workers(cores).unwrap().len());
            assert_eq!(plan.inputs.len(), plan.rows.len() / 6);
        }
    }
    let mut reordered = full();
    reordered.workloads.swap(0, 3);
    assert!(reordered.resolve(Mode::Throughput, 7).is_err());
    let smoke =
        || toml::from_str::<Config>(include_str!("../../../bench/smoke-extended.toml")).unwrap();
    let mut cfg = smoke();
    cfg.validate().unwrap();
    assert_eq!(cfg.workloads, full().workloads);
    assert_eq!(cfg.backends, full().backends);
    assert_eq!(cfg.requests_per_worker, 1000);
    assert_eq!(cfg.workers, [1, 2]);
    assert_eq!(cfg.seeds, [11, 29]);
    assert_eq!(cfg.max_attempts, [1, 8]);
    assert_eq!(cfg.modes, [Mode::Throughput]);
    assert_eq!(Schedule::generate(&cfg).unwrap().rows.len(), 96);
    for bad in [
        |c: &mut Config| c.read_cap = 16,
        |c: &mut Config| c.write_cap = 7,
        |c: &mut Config| c.workloads.push(Mixed),
        |c: &mut Config| c.backends[1] = "dctl-bounded".into(),
        |c: &mut Config| c.instruction_budget = Workload::List8.program().0 - 1,
        |c: &mut Config| c.requests_per_worker = 12,
    ] {
        let mut config = smoke();
        bad(&mut config);
        assert!(config.validate().is_err());
    }
    cfg.instruction_budget = Workload::List8.program().0;
    cfg.validate().unwrap();
    let group = cfg.groups().find(|g| g.workload == List8).unwrap();
    let mut input = group.generate(20);
    validate_input(group, &input, 20).unwrap();
    for bad in [
        Operation::Contains8(0, 8),
        Operation::Contains8(0, 9),
        Operation::SwapFront(1),
        Operation::Contains8(1, 1),
    ] {
        input.streams[0].requests[0] = bad;
        assert!(validate_input(group, &input, 20).is_err());
    }
    for slot in [0, 1, 2, 16, 64, 1023] {
        let mut input = group.generate(20);
        input.initial[slot] ^= 1;
        assert!(validate_input(group, &input, 20).is_err());
    }
}
