//! Run the same physical-store tests and compare logical outcomes across
//! every specialization. Use --show-output to retain a row per combination.
#![forbid(unsafe_code)]
// Private copies for physical-image and fault-injection checks.
mod images {
    use stm_fixtures as stm;
    include!("../../stm-workloads/src/pools.rs");
}

#[path = "sequential/inspect.rs"]
mod inspect;
#[path = "oracle/pool.rs"]
pub mod pool_oracle;

use crate::images::pools;
use inspect::Inspect;
use pool_oracle::{Request::*, Scheme, Stack, Strategy, for_managers};
use stm::{Backend, Error, Policy, Report};
use stm_backends::{GlobalLock, Norec, Tl2};

const ONE: &[(usize, pool_oracle::Request)] = &[
    (0, Take),
    (usize::MAX, Put(37)),
    (0, Put(88)),
    (1, Peek),
    (1, Cycle(1)),
    (1, Cycle(2)),
    (0, Cycle(3)),
    (1, Cycle(4)),
    (0, Cycle(5)),
    (1, Cycle(6)),
    (0, Cycle(7)),
    (0, Cycle(0)),
    (1, Take),
    (0, Put(89)),
    (1, Peek),
    (2, Take),
    (3, Peek),
];

// A four-way worker list starts at list 3, wraps to 0, fills all lists,
// then recovers the node from list 2 after worker 0 returns it.
const FOUR: &[(usize, pool_oracle::Request)] = &[
    (0, Take),
    (usize::MAX, Put(11)),
    (3, Put(22)),
    (0, Put(33)),
    (0, Put(44)),
    (3, Put(55)),
    (0, Take),
    (3, Put(66)),
    (1, Take),
    (3, Take),
    (1, Put(77)),
    (2, Take),
    (1, Take),
    (0, Take),
    (0, Take),
    (1, Put(88)),
    (3, Take),
];

#[derive(PartialEq, Eq, Debug)]
struct Record {
    scheme: Scheme,
    capacity: usize,
    input: u64,
    outcomes: Vec<Result<u32, Error>>,
    // Name, program hash, and K/R/W.
    bounds: Vec<(&'static str, u64, [u32; 3])>,
}

fn run<B: Backend, const L: usize, const N: usize>(
    scheme: Scheme,
    requests: &[(usize, pool_oracle::Request)],
    bounds: Vec<(&'static str, u64, [u32; 3])>,
    mut execute: impl FnMut(usize, pool_oracle::Request) -> Report<u32>,
) -> Record {
    let mut model = Stack::<L>::new(scheme);
    let initial = Inspect::<B>::snapshot::<N>();
    assert_eq!(initial, model.cells(1));
    // FNV-1a over base, shape, initial cells and the ordered worker inputs.
    // Cross-policy comparisons below use actual logical results.
    let mut input = 0xcbf29ce484222325u64;
    let mut mix = |n: u64| {
        for byte in n.to_le_bytes() {
            input = (input ^ u64::from(byte)).wrapping_mul(0x100000001b3);
        }
    };
    for value in [1, L, 1, N, requests.len()] {
        mix(value as u64);
    }
    for cell in initial {
        mix(u64::from(cell));
    }
    let mut outcomes = Vec::new();
    for &(worker, request) in requests {
        let (tag, arg) = match request {
            Put(x) => (1, x),
            Take => (2, 0),
            Peek => (3, 0),
            Cycle(mode) => (4, mode),
        };
        mix(worker as u64);
        mix(tag);
        mix(u64::from(arg));
        let report = execute(worker, request);
        let expected = model.apply_for(worker, request);
        assert_eq!(report.result, expected, "{} {scheme:?} {request:?}", B::ID);
        assert_eq!((report.attempts, report.conflicts), (1, 0));
        let actual = Inspect::<B>::snapshot::<N>();
        assert_eq!(actual, model.cells(1));
        model.check(&actual, 1);
        outcomes.push(report.result);
    }
    let successes = outcomes.iter().filter(|x| x.is_ok()).count();
    assert!(successes > L && successes < requests.len());
    for &(name, hash, [k, r, w]) in &bounds {
        println!(
            "matrix {} {scheme:?} {L} {input:016x} {successes}/{} {name} {hash:016x} {k} {r} {w}",
            B::ID,
            requests.len()
        );
    }
    Record {
        scheme,
        capacity: L,
        input,
        outcomes,
        bounds,
    }
}

macro_rules! bounds {
    ($m:ty, $($tx:ident),+) => {
        vec![$({
            type Entry = pools::$tx::Bounds<$m>;
            (stringify!($tx),Entry::PROGRAM_HASH,[Entry::K,Entry::READ_BOUND,Entry::WRITE_BOUND])
        }),+]
    };
}

fn suite<B: Backend>() -> Vec<Record> {
    let mut records = Vec::new();
    let policy = Policy::max_attempts(3).unwrap();
    for_managers!(1, |M| {
        let db = pools::Image::<Inspect<B>, 8>::pool::<1, pools::Node, M>(1).unwrap();
        let mut cx = pools::Context::<_, 6, 6>::new();
        records.push(run::<B, 1, 8>(
            M::SCHEME,
            ONE,
            bounds!(M, put, take, peek, cycle),
            |worker, request| {
                let p = db.pool_for_worker(worker);
                match request {
                    Put(x) => pools::put::bind(&db, p, x).unwrap().run(&mut cx, policy),
                    Take => pools::take::bind(&db, p).unwrap().run(&mut cx, policy),
                    Peek => pools::peek::bind(&db, p).unwrap().run(&mut cx, policy),
                    Cycle(m) => pools::cycle::bind(&db, p, m).unwrap().run(&mut cx, policy),
                }
            },
        ));
        assert_eq!(Inspect::<B>::snapshot(), db.image());
    });
    for_managers!(4, |M| {
        let db = pools::Image::<Inspect<B>, 20>::pool::<4, pools::Node, M>(1).unwrap();
        let mut cx = pools::Context::<_, 18, 18>::new();
        records.push(run::<B, 4, 20>(
            M::SCHEME,
            FOUR,
            bounds!(M, put4, take4),
            |worker, request| {
                let p = db.pool_for_worker(worker);
                match request {
                    Put(x) => pools::put4::bind(&db, p, x).unwrap().run(&mut cx, policy),
                    Take => pools::take4::bind(&db, p).unwrap().run(&mut cx, policy),
                    _ => unreachable!(),
                }
            },
        ));
        assert_eq!(Inspect::<B>::snapshot(), db.image());
    });
    records
}

#[test]
fn identical_requests_across_backends_widths_and_pool_managers() {
    let first = suite::<GlobalLock>();
    assert_eq!(first, suite::<Tl2>());
    assert_eq!(first, suite::<Norec>());
    #[cfg(feature = "version32")]
    {
        assert_eq!(first, suite::<stm_backends::v32::Tl2>());
        assert_eq!(first, suite::<stm_backends::v32::Norec>());
    }
    assert_eq!(first.len(), 8);
    for group in first.as_chunks::<4>().0 {
        for (i, item) in group.iter().enumerate() {
            assert_eq!(item.outcomes, group[0].outcomes);
            for other in &group[..i] {
                assert_ne!(item.scheme, other.scheme);
                for (a, b) in item.bounds.iter().zip(&other.bounds) {
                    assert_eq!(a.0, b.0);
                    assert_ne!(a.1, b.1, "policy missing from hash of {}", a.0);
                }
            }
        }
    }
}
