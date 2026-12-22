//! Single-worker comparison. Only the statically selected request loop is timed.
use super::bodies::{bank, bits, loops, nodes, ring};
use crate::{
    input::{EXTENDED_R, HEAD, Input, Kind, N, Operation, R, RING_LEN, TAIL, W, Workload},
    placement::pin,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{thread, time::Instant};
use stm::{Policy, containers::Failure};
use stm_backends::Tl2;

mod model;

const POLICY: Policy = match Policy::max_attempts(1) {
    Ok(policy) => policy.with_instruction_budget(256),
    Err(_) => panic!("invalid comparison policy"),
};

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Details {
    records: Vec<Record>,
    final_state: Vec<u32>,
}

impl Details {
    pub(super) fn commits(&self) -> usize {
        self.records
            .iter()
            .filter(|record| record.result.is_ok())
            .count()
    }

    pub(super) fn len(&self) -> usize {
        self.records.len()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record<E = String> {
    index: usize,
    kind: Kind,
    result: Result<u32, E>,
    attempts: u32,
    conflicts: u32,
}

pub(super) fn validate(input: &Input, workload: Workload, details: &Details) -> Result<()> {
    model::replay(input, workload, Some(details))
}

// The same patterns, arguments and recording logic are expanded on both paths.
// All casts and bind preconditions are checked by replay before the warmup.
macro_rules! entry {
    ($name:ident, $run:ident, $module:ident, $cap:ident, $db:ident, {
        $($pattern:pat => $bind:expr),+ $(,)?
    }) => {
        #[inline(never)]
        fn $name(
            $db: &$module::Stm<Tl2>,
            cx: &mut $module::Context<Tl2, $cap, W>,
            requests: &[Operation],
            records: &mut [Record<Failure>],
        ) {
            for (index, (&request, slot)) in requests.iter().zip(records).enumerate() {
                let report = match request {
                    $($pattern => $bind.expect("validated input").$run(cx, POLICY),)+
                    _ => unreachable!("validated workload"),
                };
                *slot = Record {
                    index,
                    kind: request.kind(),
                    result: report.result,
                    attempts: report.attempts,
                    conflicts: report.conflicts,
                };
            }
        }
    };
}

macro_rules! pair {
    ($generated:ident, $handwritten:ident, $($args:tt)*) => {
        entry!($generated, run, $($args)*);
        entry!($handwritten, run_handwritten, $($args)*);
    };
}

pair!(execute_transfer_generated, execute_transfer_handwritten, bank, R, db, {
    Operation::Transfer(a, b, amount) => bank::transfer::bind(db, a as u32, b as u32, amount),
});
pair!(execute_bit_flip_generated, execute_bit_flip_handwritten, bits, EXTENDED_R, db, {
    Operation::BitFlip(0, bit) => bits::bit_flip::bind(db, 0, bit),
});
pair!(execute_array_sum8_generated, execute_array_sum8_handwritten, loops, EXTENDED_R, db, {
    Operation::Sum8(base) => loops::sum8::bind(db, base as u32),
});
pair!(execute_ring_generated, execute_ring_handwritten, ring, EXTENDED_R, db, {
    Operation::Enqueue(0, HEAD, TAIL, id) => ring::enqueue::bind(db, id),
    Operation::Dequeue(0, HEAD, TAIL) => ring::dequeue::bind(db),
});
pair!(execute_list8_generated, execute_list8_handwritten, nodes, EXTENDED_R, db, {
    Operation::Contains8(0, key) => nodes::contains8::bind(db, key),
    Operation::SwapFront(0) => nodes::swap_front::bind(db),
});

pub(super) fn measure(
    input: &Input,
    workload: Workload,
    cpu: usize,
    handwritten: bool,
) -> Result<(u64, Details)> {
    thread::scope(|scope| {
        thread::Builder::new()
            .spawn_scoped(scope, || {
                pin(cpu)?;
                run_pair_side(input, workload, handwritten)
            })?
            .join()
            .map_err(|_| anyhow::anyhow!("comparison worker panicked"))?
    })
}

fn run_pair_side(input: &Input, workload: Workload, handwritten: bool) -> Result<(u64, Details)> {
    model::replay(input, workload, None)?;
    let (_, warmup) = run_once(input, workload, handwritten)?;
    validate(input, workload, &warmup)?;
    drop(warmup);
    // The caller saves anomalous measurements before validating the pair.
    run_once(input, workload, handwritten)
}

fn run_once(input: &Input, workload: Workload, handwritten: bool) -> Result<(u64, Details)> {
    let values: [u32; N] = input.initial.as_slice().try_into()?;
    let requests = &input.streams[0].requests;
    let mut records = vec![
        Record {
            index: 0,
            kind: Kind::Transfer,
            result: Err(Failure::Invalid),
            attempts: 0,
            conflicts: 0
        };
        requests.len()
    ];

    macro_rules! trial {
        ($module:ident, $generated:ident, $manual:ident, $initial:expr) => {{
            let db = $module::Stm::<Tl2>::with_initial($initial)
                .map_err(|e| anyhow::anyhow!("invalid initial state: {e:?}"))?;
            let mut cx = $module::Context::new();
            macro_rules! timed {
                ($execute:ident) => {{
                    let start = Instant::now();
                    $execute(&db, &mut cx, requests, &mut records);
                    start.elapsed()
                }};
            }
            let elapsed = if handwritten {
                timed!($manual)
            } else {
                timed!($generated)
            };
            (elapsed, db.into_values())
        }};
    }

    let (elapsed, final_state) = match workload {
        Workload::Transfer => {
            let (elapsed, state) = trial!(
                bank,
                execute_transfer_generated,
                execute_transfer_handwritten,
                bank::Initial { values }
            );
            (elapsed, state.values.to_vec())
        }
        Workload::BitFlip => {
            let (elapsed, state) = trial!(
                bits,
                execute_bit_flip_generated,
                execute_bit_flip_handwritten,
                bits::Initial { values }
            );
            (elapsed, state.values.to_vec())
        }
        Workload::ArraySum8 => {
            let (elapsed, state) = trial!(
                loops,
                execute_array_sum8_generated,
                execute_array_sum8_handwritten,
                loops::Initial { values }
            );
            (elapsed, state.values.to_vec())
        }
        Workload::Ring => {
            let (elapsed, state) = trial!(
                ring,
                execute_ring_generated,
                execute_ring_handwritten,
                ring::Initial {
                    queue: values[..RING_LEN].try_into()?,
                    head: values[HEAD],
                    tail: values[TAIL],
                    padding: values[TAIL + 1..].try_into()?,
                }
            );
            let mut image = state.queue.to_vec();
            image.extend([state.head, state.tail]);
            image.extend(state.padding);
            (elapsed, image)
        }
        Workload::List8 => {
            let (elapsed, state) = trial!(
                nodes,
                execute_list8_generated,
                execute_list8_handwritten,
                nodes::Initial {
                    root: values[0],
                    nodes: std::array::from_fn(|i| nodes::ListNode {
                        value: values[2 * i + 1],
                        next: values[2 * i + 2]
                    }),
                    padding: values[65..].try_into()?,
                }
            );
            let mut image = vec![state.root];
            for node in state.nodes {
                image.extend([node.value, node.next]);
            }
            image.extend(state.padding);
            (elapsed, image)
        }
        _ => bail!("unsupported comparison workload"),
    };
    let ns = u64::try_from(elapsed.as_nanos()).context("elapsed time overflow")?;
    ensure!(ns > 0, "zero elapsed time");
    let records = records
        .into_iter()
        .map(|record| Record {
            index: record.index,
            kind: record.kind,
            result: record.result.map_err(|error| format!("{error:?}")),
            attempts: record.attempts,
            conflicts: record.conflicts,
        })
        .collect();
    Ok((
        ns,
        Details {
            records,
            final_state,
        },
    ))
}

#[cfg(test)]
mod tests;
