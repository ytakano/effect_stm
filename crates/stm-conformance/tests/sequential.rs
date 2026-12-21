//! C09. This oracle knows only the workload definitions and plain arrays.
#![forbid(unsafe_code)]
// Private copies for physical-image and fault-injection checks.
mod images {
    use stm_fixtures as stm;
    include!("../../stm-workloads/src/nodes.rs");
    include!("../../stm-workloads/src/layout.rs");
    include!("../../stm-workloads/src/pools.rs");
    include!("../../stm-workloads/src/words.rs");
    include!("../../stm-workloads/src/structures.rs");
    include!("../../stm-workloads/src/chains.rs");
    include!("../../stm-workloads/src/samples.rs");
    include!("../../stm-workloads/src/readings.rs");
}

#[path = "support/backends.rs"]
mod backends;

use stm::{Backend, Error, Policy, Report};
use stm_workloads::bank::{Context, Layout, Stm, increment, read_one, read8, transfer};

// Hot and private counters, eight accounts, then maximum and empty balances.
const INITIAL: [u32; 12] = [0, 0, 100, 101, 102, 103, 104, 105, 106, 107, u32::MAX, 0];
const N: usize = INITIAL.len();

#[derive(Debug, Clone, Copy)]
enum Request {
    Inc(usize),
    Sum([usize; 8]),
    Move(usize, usize, u32),
}

fn requests(mut seed: u64) -> impl Iterator<Item = Request> {
    use Request::*;
    let mut sample = move |n| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed as usize % n
    };
    (0..1000).map(move |_| {
        let mut accounts = [2, 3, 4, 5, 6, 7, 8, 9];
        for i in (1..8).rev() {
            accounts.swap(i, sample(i + 1));
        }
        let [a, b, ..] = accounts;
        match sample(7) {
            0 => Inc(0),
            1 => Inc(1),
            2 => Sum(accounts),
            3 => Move(a, b, 1),
            4 if sample(10) == 0 => Move(a, b, 1),
            4 => Sum(accounts),
            5 => Move(a, b, sample(200) as u32),
            _ => match sample(5) {
                0 => Move(a, a, 1),
                1 => Move(11, b, 1),
                2 => Move(a, 10, 1),
                3 => Inc(10),
                _ => Sum([10, 2, 3, 4, 5, 6, 7, 8]),
            },
        }
    })
}

fn model(cells: &mut [u32; N], request: Request) -> Result<u32, Error> {
    let mut next = *cells;
    let result = match request {
        Request::Inc(i) => {
            next[i] = next[i].checked_add(1).ok_or(Error::Arithmetic)?;
            next[i]
        }
        Request::Sum(slots) => {
            let sum = slots.into_iter().map(|i| u64::from(next[i])).sum::<u64>();
            u32::try_from(sum).map_err(|_| Error::Arithmetic)?
        }
        Request::Move(a, b, amount) => {
            if a == b {
                return Err(Error::Aborted(1));
            }
            next[a] = next[a].checked_sub(amount).ok_or(Error::Aborted(2))?;
            next[b] = next[b].checked_add(amount).ok_or(Error::Arithmetic)?;
            next[a]
        }
    };
    *cells = next;
    Ok(result)
}

fn sequential<B: Backend>() -> Result<(), Error> {
    let policy = Policy::max_attempts(3)?;
    for seed in 1..=100 {
        let mut cells = INITIAL;
        let store = Stm::<B>::with_layout(Layout::fixed::<u32, N>(INITIAL)).unwrap();
        let mut cx = Context::<B, 8, 2>::new();
        for (index, request) in requests(seed).enumerate() {
            let report = match request {
                Request::Inc(i) => {
                    increment::bind(&store, store.values().at(i)?)?.run(&mut cx, policy)
                }
                Request::Sum(slots) => {
                    let [a, b, c, d, e, f, g, h] = slots.map(|i| store.values().at(i).unwrap());
                    read8::bind(&store, a, b, c, d, e, f, g, h)?.run(&mut cx, policy)
                }
                Request::Move(a, b, amount) => {
                    transfer::bind(&store, store.values().at(a)?, store.values().at(b)?, amount)?
                        .run(&mut cx, policy)
                }
            };
            let expected = Report {
                result: model(&mut cells, request),
                attempts: 1,
                conflicts: 0,
            };
            assert_eq!(
                report,
                expected,
                "{} seed={seed} index={index} {request:?}",
                B::ID
            );
            for (slot, &value) in cells.iter().enumerate() {
                let read = read_one::bind(&store, store.values().at(slot)?)?.run(&mut cx, policy);
                assert_eq!(
                    read,
                    Report {
                        result: Ok(value),
                        attempts: 1,
                        conflicts: 0
                    },
                    "{} seed={seed} index={index} {request:?} slot={slot}",
                    B::ID
                );
            }
        }
        assert_eq!(store.into_values(), cells);
    }
    Ok(())
}

#[test]
fn c09_all_requests_and_full_snapshots_match_the_array_model() -> Result<(), Error> {
    backends::for_backends!(B => sequential::<B>()?);
    Ok(())
}

#[path = "sequential/extensions.rs"]
mod extensions;
#[path = "sequential/inspect.rs"]
mod inspect;

#[path = "oracle/pool.rs"]
pub mod pool_oracle;
#[path = "oracle/structures.rs"]
pub mod structure_oracle;

#[path = "support/structure_calls.rs"]
mod structure_calls;

#[path = "support/catalog_calls.rs"]
mod catalog_calls;
#[path = "oracle/catalog.rs"]
pub mod catalog_oracle;

#[path = "oracle/samples.rs"]
mod sample_oracle;
