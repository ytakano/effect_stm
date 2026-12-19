//! C09 for the eight structure transactions. Keep each seed's input fixed
//! across the twelve specializations, independent of any returned value.
use super::*;
use crate::pool_oracle::{Scheme, Strategy, for_managers};
use crate::structure_calls::{run_chain, run_tree};
use crate::structure_oracle::{Kind, Model, Op};
use stm_workloads::structures;

type Snapshot = (Report<u32>, [Option<u32>; 4]);

fn requests(kind: Kind, seed: u64) -> Vec<(usize, usize, Op)> {
    let mut rng = Samples(seed);
    let mut remaining = [1000, 1000];
    let mut requests = Vec::with_capacity(2000);
    for count in (1..=2000).rev() {
        let operation = usize::from(rng.next() % count >= remaining[0]);
        remaining[operation] -= 1;
        let x = rng.next();
        let value = match kind {
            Kind::List | Kind::Tree => [0, 1, 2, 3, 4, 5, u32::MAX][x as usize % 7],
            _ => x,
        };
        let worker = if count % 11 == 0 {
            usize::MAX
        } else {
            rng.next() as usize
        };
        requests.push((worker, operation, kind.pair(value)[operation]));
    }
    assert_eq!(remaining, [0, 0]);
    requests
}

fn compare<B: Backend>(
    kind: Kind,
    scheme: Scheme,
    seed: u64,
    requests: &[(usize, usize, Op)],
    mut run: impl FnMut(usize, Op) -> Report<u32>,
) -> Vec<Snapshot> {
    let mut model = Model::seeded(kind, scheme, &[]);
    model.check(&Inspect::<B>::snapshot::<20>(), 1);
    let mut changed = [0; 2];
    let mut trace = Vec::with_capacity(requests.len());
    let mut limits = 0;
    for (i, &(worker, op, request)) in requests.iter().enumerate() {
        let expected = model.apply(worker, request);
        let actual = run(worker, request);
        assert_eq!(
            actual,
            single(expected),
            "{} {scheme:?} seed={seed} i={i} {request:?}",
            B::ID
        );
        match expected {
            Ok(0) if matches!(request, Op::Erase(_) | Op::Insert(_) | Op::Remove(_)) => {}
            Ok(_) => changed[op] += 1,
            Err(Error::Aborted(3) | Error::WouldBlock) => limits += 1,
            other => panic!("unexpected model result {other:?}"),
        }
        model.check(&Inspect::<B>::snapshot::<20>(), 1);
        trace.push((actual, model.logical()));
    }
    assert!(
        changed.iter().all(|&n| n > 100) && limits > 0,
        "{kind:?} seed={seed} changes={changed:?} limits={limits}"
    );
    trace
}

fn suite<B: Backend>(kind: Kind) {
    let policy = Policy::max_attempts(3).unwrap();
    for seed in 1..=100 {
        let requests = requests(kind, seed);
        let mut previous = None;
        macro_rules! run {
            ($len:literal, $links:literal, $call:ident) => {
                for_managers!($len, |M| {
                    let db =
                        structures::Stm::<Inspect<B>, 20>::with_pool::<$len, $links, M>(1).unwrap();
                    let mut cx = structures::Context::<_, 18, 18>::new();
                    let trace = compare::<B>(kind, M::SCHEME, seed, &requests, |worker, op| {
                        $call!(db, worker, op, cx, policy)
                    });
                    let final_cells = Inspect::<B>::snapshot::<20>();
                    assert_eq!(db.into_values(), final_cells);
                    if let Some(other) = previous.replace(trace) {
                        for (i, (a, b)) in other.iter().zip(previous.as_ref().unwrap()).enumerate()
                        {
                            assert_eq!(a, b, "{} {kind:?} seed={seed} i={i}", B::ID);
                        }
                    }
                })
            };
        }
        if kind == Kind::Tree {
            run!(3, 2, run_tree);
        } else {
            run!(4, 1, run_chain);
        }
    }
}

macro_rules! per_backend {
    ($case:ident, $kind:ident) => {
        mod $case {
            use super::*;

            #[test]
            fn c09_global() {
                suite::<GlobalLock>(Kind::$kind);
            }
            #[test]
            fn c09_tl2() {
                suite::<Tl2>(Kind::$kind);
            }
            #[test]
            fn c09_norec() {
                suite::<Norec>(Kind::$kind);
            }
        }
    };
}

per_backend!(stack, Stack);
per_backend!(queue, Queue);
per_backend!(list, List);
per_backend!(tree, Tree);
