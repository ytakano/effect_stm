//! Compare multi-key, first-conflict and static K3 routing on bounded Vacation.
#![forbid(unsafe_code)]
use std::{sync::Barrier, thread, time::Instant};
use stm::{Backend, Error, Policy, Report};
use stm_backends::{Norec, SsStmDouble, SsStmDoubleConflict, SsStmMultiCellDouble};
use stm_k3::{Adapter, K3, Role, Selector};
use stm_workloads::explicit::vacation;

const CUSTOMERS: usize = 4096;
const STOCKS: usize = 1024;
const N: usize = CUSTOMERS + 3 * STOCKS;
const REQUESTS: usize = CUSTOMERS * 17;
const LIMIT: u32 = 16;

#[derive(Clone, Copy)]
enum Operation {
    Reserve,
    Cancel,
    Replenish,
}

#[derive(Clone, Copy)]
struct Request {
    customer: usize,
    car: usize,
    flight: usize,
    hotel: usize,
    op: Operation,
}

fn initial() -> [u32; N] {
    let mut image = [0; N];
    image[CUSTOMERS..].fill(CUSTOMERS as u32);
    image
}

fn generate(mut seed: u64, span: usize) -> (Vec<Request>, [u32; N]) {
    let mut rand = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed as usize % span
    };
    let mut requests = Vec::with_capacity(REQUESTS);
    let mut expected = initial();
    // Each customer belongs to one of 16 input blocks for all worker counts.
    for block in 0..16 {
        let customers = block * CUSTOMERS / 16..(block + 1) * CUSTOMERS / 16;
        for cycle in 0..8 {
            let mut cancels = Vec::new();
            for customer in customers.clone() {
                let r = Request {
                    customer,
                    car: CUSTOMERS + rand(),
                    flight: CUSTOMERS + STOCKS + rand(),
                    hotel: CUSTOMERS + 2 * STOCKS + rand(),
                    op: Operation::Reserve,
                };
                requests.push(r);
                if cycle == 7 {
                    expected[customer] = 1;
                    for i in [r.car, r.flight, r.hotel] {
                        expected[i] -= 1;
                    }
                } else {
                    cancels.push(Request {
                        op: Operation::Cancel,
                        ..r
                    });
                }
            }
            requests.extend(cancels);
            if cycle == 2 || cycle == 5 {
                for customer in customers.clone() {
                    let car = CUSTOMERS + rand();
                    expected[car] += 1;
                    requests.push(Request {
                        customer,
                        car,
                        flight: CUSTOMERS + STOCKS,
                        hotel: CUSTOMERS + 2 * STOCKS,
                        op: Operation::Replenish,
                    });
                }
            }
        }
    }
    assert_eq!(requests.len(), REQUESTS);
    (requests, expected)
}

struct Stats {
    ns: u128,
    conflicts: u64,
    grouped: u64,
    reissues: u64,
}

fn measure<F: FnMut(Request) -> (u32, u32, bool)>(
    workers: usize,
    requests: &[Request],
    make: impl Fn(usize) -> F + Sync,
) -> Stats {
    assert_eq!(requests.len(), REQUESTS);
    assert!(REQUESTS.is_multiple_of(workers));
    let ready = &Barrier::new(workers + 1);
    let start = &Barrier::new(workers + 1);
    let make = &make;
    let (t, rows) = thread::scope(|s| {
        let threads: Vec<_> = requests
            .chunks_exact(REQUESTS / workers)
            .enumerate()
            .map(|(id, input)| {
                s.spawn(move || {
                    let mut tx = make(id);
                    let (mut done, mut conflicts, mut grouped) = (0u64, 0u64, 0u64);
                    let mut reissues = 0u64;
                    ready.wait();
                    start.wait();
                    for &r in input {
                        let (ok, retries, g) = tx(r);
                        done += u64::from(ok == 1);
                        conflicts += u64::from(retries);
                        grouped += u64::from(g);
                        // Every completed retry-limit batch consumed exactly LIMIT conflicts.
                        reissues += u64::from(retries / LIMIT);
                    }
                    (Instant::now(), done, conflicts, grouped, reissues)
                })
            })
            .collect();
        ready.wait();
        let t = Instant::now();
        start.wait();
        (
            t,
            threads
                .into_iter()
                .map(|h| h.join().unwrap())
                .collect::<Vec<_>>(),
        )
    });
    assert_eq!(rows.iter().map(|r| r.1).sum::<u64>(), REQUESTS as u64);
    Stats {
        ns: rows
            .iter()
            .map(|r| r.0)
            .max()
            .unwrap()
            .duration_since(t)
            .as_nanos(),
        conflicts: rows.iter().map(|r| r.2).sum(),
        grouped: rows.iter().map(|r| r.3).sum(),
        reissues: rows.iter().map(|r| r.4).sum(),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Routing {
    Direct,
    Customer,
    Car,
    Conflict,
    Multi,
}

struct Store<B: Backend>(vacation::Stm<B, N>, Routing);

impl<B: Backend> Adapter for Store<B> {
    type Context = vacation::Context<B, 4, 4>;
    type Request = Request;
    type Output = u32;

    fn key(&self, r: Request) -> Option<usize> {
        Some(
            if self.1 != Routing::Customer || matches!(r.op, Operation::Replenish) {
                r.car
            } else {
                r.customer
            },
        )
    }

    fn conflict_key(&self, cx: &Self::Context, _r: Request) -> Option<usize> {
        if matches!(self.1, Routing::Conflict | Routing::Multi) {
            cx.last_conflict_slot()
        } else {
            None
        }
    }

    fn alternate_keys(&self, r: Request) -> Option<[usize; 3]> {
        // Customers are worker-private. Only the three inventories can overlap.
        match (self.1, r.op) {
            (Routing::Multi, Operation::Reserve | Operation::Cancel) => {
                Some([r.car, r.flight, r.hotel])
            }
            _ => None,
        }
    }

    fn run(&self, cx: &mut Self::Context, r: Request, policy: Policy) -> Report<u32> {
        let db = &self.0;
        let cell = |i| db.values().at(i).unwrap();
        let car = cell(r.car);
        match r.op {
            Operation::Reserve => {
                vacation::reserve::bind(db, cell(r.customer), car, cell(r.flight), cell(r.hotel))
                    .unwrap()
                    .run(cx, policy)
            }
            Operation::Cancel => {
                vacation::cancel::bind(db, cell(r.customer), car, cell(r.flight), cell(r.hotel))
                    .unwrap()
                    .run(cx, policy)
            }
            Operation::Replenish => vacation::replenish::bind(db, car).unwrap().run(cx, policy),
        }
    }
}

fn run<B: Backend>(
    workers: usize,
    routing: Routing,
    requests: &[Request],
    expected: &[u32; N],
) -> Stats {
    let db = vacation::Stm::<B>::with_layout(vacation::Layout::fixed(initial())).unwrap();
    let group = K3::new(Store(db, routing), workers, N, LIMIT).unwrap();
    let stats = measure(workers, requests, |id| {
        let mut worker = group.worker(id).unwrap();
        let mut cx = vacation::Context::<B, 4, 4>::new();
        let mut selector = (routing != Routing::Direct).then(Selector::uniform);
        move |r: Request| {
            let mut conflicts = 0u32;
            let mut grouped = false;
            let bound = match r.op {
                Operation::Reserve => vacation::reserve::WRITE_BOUND,
                Operation::Cancel => vacation::cancel::WRITE_BOUND,
                Operation::Replenish => vacation::replenish::WRITE_BOUND,
            };
            loop {
                let enabled = selector.as_ref().is_some_and(Selector::enabled);
                let (report, role) = worker.run(&mut cx, r, enabled);
                if let Some(s) = &mut selector {
                    s.observe(bound, &report, role);
                }
                conflicts = conflicts.checked_add(report.conflicts).unwrap();
                grouped |= role != Role::Solo;
                match report.result {
                    Ok(v) => return (v, conflicts, grouped),
                    Err(Error::RetryLimit { .. }) => continue,
                    Err(e) => panic!("unexpected transaction failure: {e:?}"),
                }
            }
        }
    });
    let actual = group.into_adapter().0.into_values();
    for (slot, (got, want)) in actual.iter().zip(expected).enumerate() {
        assert_eq!(got, want, "slot {slot}");
    }
    stats
}

// Routing varies at runtime for each backend.
type Runner = fn(usize, Routing, &[Request], &[u32; N]) -> Stats;
fn modes(multi: bool) -> [(&'static str, Routing, Runner); 6] {
    [
        ("direct", Routing::Direct, run::<SsStmDouble>),
        ("customer", Routing::Customer, run::<SsStmDouble>),
        ("car", Routing::Car, run::<SsStmDouble>),
        if multi {
            ("multi", Routing::Multi, run::<SsStmDoubleConflict>)
        } else {
            ("tracked-car", Routing::Car, run::<SsStmDoubleConflict>)
        },
        ("conflict", Routing::Conflict, run::<SsStmDoubleConflict>),
        ("norec-customer", Routing::Customer, run::<Norec>),
    ]
}

// Keep conflict-slot recording identical across the four factorial conditions.
const CELL_MODES: [(&str, Routing, Runner); 6] = [
    (
        "tracked-direct",
        Routing::Direct,
        run::<SsStmDoubleConflict>,
    ),
    ("multi", Routing::Multi, run::<SsStmDoubleConflict>),
    ("cell-direct", Routing::Direct, run::<SsStmMultiCellDouble>),
    ("cell-multi", Routing::Multi, run::<SsStmMultiCellDouble>),
    (
        "cell-conflict",
        Routing::Conflict,
        run::<SsStmMultiCellDouble>,
    ),
    ("norec-customer", Routing::Customer, run::<Norec>),
];

fn order(round: usize, cell: bool) -> [usize; 6] {
    // Balance each ordered pair of consecutive modes over six measured rounds.
    let offsets = if cell {
        [0, 1, 5, 2, 4, 3]
    } else {
        [0, 1, 2, 3, 4, 5]
    };
    offsets.map(|i| (i + round) % 6)
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    let (modes, cell) = match (args.next(), args.next()) {
        (None, None) => (modes(false), false),
        (Some(arg), None) if arg == "--multi-key" => (modes(true), false),
        (Some(arg), None) if arg == "--multi-cell" => (CELL_MODES, true),
        _ => panic!("usage: k3_vacation [--multi-key | --multi-cell]"),
    };
    println!("round,workers,span,name,requests,ns,conflicts,grouped,reissues");
    for round in 0..=2 * modes.len() {
        for span in [922, 10, 1] {
            let (requests, expected) = generate(round as u64 + 19, span);
            for p in [1, 4, 8, 16] {
                for j in order(round, cell) {
                    let (name, routing, run) = modes[j];
                    let a = run(p, routing, &requests, &expected);
                    println!(
                        "{round},{p},{span},{name},{REQUESTS},{},{},{},{}",
                        a.ns, a.conflicts, a.grouped, a.reissues
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserve_reject_cancel_and_reuse() {
        let db =
            vacation::Stm::<SsStmDoubleConflict>::with_layout(vacation::Layout::fixed(initial()))
                .unwrap();
        let mut store = Store(db, Routing::Conflict);
        let mut cx = vacation::Context::new();
        let r = Request {
            customer: 1,
            car: CUSTOMERS,
            flight: CUSTOMERS + STOCKS,
            hotel: CUSTOMERS + 2 * STOCKS,
            op: Operation::Reserve,
        };
        let policy = Policy::max_attempts(1).unwrap();
        assert_eq!(store.key(r), Some(r.car));
        assert_eq!(store.alternate_keys(r), None);
        store.1 = Routing::Multi;
        for op in [Operation::Reserve, Operation::Cancel] {
            assert_eq!(
                store.alternate_keys(Request { op, ..r }),
                Some([r.car, r.flight, r.hotel])
            );
        }
        assert_eq!(
            store.alternate_keys(Request {
                op: Operation::Replenish,
                ..r
            }),
            None
        );
        for (op, expected) in [
            (Operation::Cancel, 0),
            (Operation::Reserve, 1),
            (Operation::Reserve, 0),
            (Operation::Cancel, 1),
        ] {
            let report = store.run(&mut cx, Request { op, ..r }, policy);
            assert_eq!(report.result, Ok(expected));
            assert_eq!(store.conflict_key(&cx, r), None);
        }
        assert_eq!(store.0.into_values(), initial());
    }

    #[test]
    fn cell_order_balances_positions_and_neighbors() {
        let mut positions = [[0; 6]; 6];
        let mut neighbors = [[0; 6]; 6];
        for round in 1..=12 {
            let sequence = order(round, true);
            for (i, &j) in sequence.iter().enumerate() {
                positions[i][j] += 1;
            }
            for pair in sequence.windows(2) {
                neighbors[pair[0]][pair[1]] += 1;
            }
        }
        assert_eq!(positions, [[2; 6]; 6]);
        for (i, row) in neighbors.iter_mut().enumerate() {
            assert_eq!(row[i], 0);
            row[i] = 2;
            assert_eq!(*row, [2; 6]);
        }
    }

    #[test]
    fn contested_inventory_matches_the_model() {
        let (input, expected) = generate(23, 1);
        run::<SsStmDoubleConflict>(4, Routing::Conflict, &input, &expected);
        run::<SsStmDoubleConflict>(4, Routing::Multi, &input, &expected);
        run::<SsStmMultiCellDouble>(4, Routing::Multi, &input, &expected);
    }
}
