use super::*;
use crate::pool_oracle::{Strategy, for_managers};
#[path = "../support/typed_edge.rs"]
mod edge;
use super::fixture::{Fixture, from_snapshot};
use edge::typed_words::{Context, Reading, Stm, visit};
use edge::{L, N};

fn check<B: Backend>(seed: u64, rounds: usize) {
    let hole = [30, 31, 32, 1022, 1023, 1024][(seed as usize - 1) % 6];
    let policy = Policy::max_attempts(2).unwrap();
    for_managers!(1025, |M| {
        let mut rng = Samples(seed);
        let mut expected = edge::initial(M::SCHEME, hole);
        let db = from_snapshot(expected, || {
            Stm::<Fixture<Inspect<B>>, N>::with_typed_pool::<1025, edge::typed_words::Node, M>(1)
                .unwrap()
        });
        let mut cx = Context::<_, 48, 15>::new();
        for _ in 0..rounds {
            let pool = db.pool_for_worker(rng.next() as usize).unwrap();
            let x = Reading {
                id: rng.next(),
                value: rng.next(),
            };
            let call = visit::bind(&db, pool, x).unwrap();
            assert_eq!(call.run(&mut cx, policy), single(Ok(x)));
            edge::advance(&mut expected, hole, x);
            assert_eq!(Inspect::<B>::snapshot::<N>(), expected, "L={L} seed={seed}");
        }
        assert_eq!(db.into_values(), expected);
    });
}

#[test]
fn typed_word_edges_reuse_the_same_hole() {
    for seed in 1..=6 {
        check::<GlobalLock>(seed, 2);
        check::<Tl2>(seed, 2);
        check::<Norec>(seed, 2);
    }
}

#[cfg(feature = "wide")]
#[test]
fn c09_typed_words() {
    for seed in 1..=100 {
        check::<GlobalLock>(seed, 1000);
        check::<Tl2>(seed, 1000);
        check::<Norec>(seed, 1000);
    }
}
