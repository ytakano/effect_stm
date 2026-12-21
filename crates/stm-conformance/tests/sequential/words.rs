//! Check real stores across every word and height boundary. Large C09 runs
//! are separate because inspecting every cell requires billions of reads.
use super::*;
use crate::pool_oracle::{Request, Stack, Strategy, for_managers};
use stm_workloads::words;

fn run<B: Backend, const L: usize, const N: usize>(
    mut model: Stack<L>,
    mut execute: impl FnMut(usize, u32) -> Report<u32>,
    seed: Option<u64>,
) {
    let mut check = |worker, insert, inspect| {
        let request = if insert == 0 {
            Request::Take
        } else {
            Request::Put(0)
        };
        let expected = model.apply_for(worker, request);
        let actual = execute(worker, insert);
        assert_eq!(
            actual,
            single(expected),
            "{} L={L} seed={seed:?} worker={worker}",
            B::ID
        );
        if inspect {
            let cells = Inspect::<B>::snapshot::<N>();
            assert_eq!(cells, model.cells(1), "{} L={L} seed={seed:?}", B::ID);
            model.check(&cells, 1);
        }
    };
    match seed {
        None => {
            check(0, 0, true);
            for _ in 0..=L {
                check(0, 1, true);
            }
            // Reopen and consume the final bit. Then empty the structure,
            // verifying every leaf and ancestor after every update.
            check(1, 0, true);
            check(0, 1, true);
            for _ in 0..=L {
                check(1, 0, true);
            }
        }
        Some(seed) => {
            let mut random = Samples(seed);
            let start = [0, L, 31, 32, 1023, random.next() as usize % L][seed as usize % 6].min(L);
            for i in 0..start {
                check(i, 1, i + 1 == start);
            }
            for _ in 0..1000 {
                let worker = random.next() as usize;
                let insert = if random.next() & 1 == 0 {
                    0
                } else {
                    random.next() | 1
                };
                check(worker, insert, true);
            }
        }
    }
}

macro_rules! lengths {
    ($tx:ident, $len:literal, $n:literal, $mode:meta) => {
        mod $tx {
            use super::*;
            fn check<B: Backend>(seed: Option<u64>) {
                for_managers!($len, |M| {
                    let db =
                        words::Stm::<Inspect<B>, $n>::with_typed_pool::<$len, _, M>(1).unwrap();
                    let model = Stack::<$len>::new(M::SCHEME);
                    assert_eq!(Inspect::<B>::snapshot(), model.cells::<$n>(1));
                    let mut cx = words::Context::<_, 64, 16>::new();
                    let policy = Policy::max_attempts(3).unwrap();
                    run::<B, $len, $n>(
                        model,
                        |worker, insert| {
                            let handle = db.pool_for_worker(worker).unwrap();
                            words::$tx::bind(&db, handle, insert)
                                .unwrap()
                                .run(&mut cx, policy)
                        },
                        seed,
                    );
                    assert_eq!(Inspect::<B>::snapshot(), db.into_values());
                });
            }

            #[test]
            fn exhaust_then_reopen() {
                check::<GlobalLock>(None);
                check::<Tl2>(None);
                check::<Norec>(None);
            }
            #[cfg($mode)]
            fn random<B: Backend>() {
                for seed in 1..=100 {
                    check::<B>(Some(seed));
                }
            }
            #[cfg($mode)]
            #[test]
            fn c09_global() {
                random::<GlobalLock>();
            }
            #[cfg($mode)]
            #[test]
            fn c09_tl2() {
                random::<Tl2>();
            }
            #[cfg($mode)]
            #[test]
            fn c09_norec() {
                random::<Norec>();
            }
        }
    };
}

lengths!(change31, 31, 101, all());
lengths!(change32, 32, 104, all());
lengths!(change33, 33, 107, all());
lengths!(change1023, 1023, 3106, feature = "wide");
lengths!(change1024, 1024, 3109, feature = "wide");
lengths!(change1025, 1025, 3115, feature = "wide");
