//! C09 for typed lists and trees. Compare all managers against one logical
//! history and independently reconstruct each manager's physical state.
use super::*;
use crate::catalog_calls::{run_list, run_tree};
use crate::catalog_oracle::{CASES, Item, Kind, Model, Op};
use crate::pool_oracle::{Scheme, Strategy, for_managers};
use stm_workloads::chains::{Context, Reading, Stm};

use Kind::*;
use Op::*;

struct Step {
    worker: usize,
    op: Op,
    result: Result<u32, Error>,
    items: Vec<Item>,
}

impl Step {
    fn new(model: &mut Model, worker: usize, op: Op) -> Self {
        let result = model.apply(worker, op);
        Self {
            worker,
            op,
            result,
            items: model.logical(),
        }
    }
}

fn history(kind: Kind, seed: u64) -> Vec<Step> {
    let mut rng = Samples(seed);
    let mut ops = Vec::with_capacity(2000);
    let mut key = || [0, 1, 2, 3, 4, 5, u32::MAX][rng.next() as usize % 7];
    for i in 0..1000 {
        let item = (key(), i);
        let id = key();
        ops.extend(match kind {
            List => [Prepend(item), Erase(id)],
            Tree => [Insert(item), Remove(id)],
        });
    }
    for i in (1..ops.len()).rev() {
        ops.swap(i, rng.next() as usize % (i + 1));
    }

    let mut model = Model::seeded(kind, Scheme::List, &[]);
    let mut added = 0;
    let mut removed = 0;
    let mut cutoff = false;
    let mut duplicate = false;
    let mut full = false;
    let mut absent = false;
    let mut steps = Vec::with_capacity(ops.len());
    for op in ops {
        let worker = rng.next() as usize;
        let step = Step::new(&mut model, worker, op);
        match (op, step.result) {
            (Prepend((id, _)), Ok(1)) => {
                added += 1;
                duplicate |= step.items[1..].iter().any(|x| x.0 == id);
            }
            (Insert(_), Ok(1)) => added += 1,
            (Erase(_) | Remove(_), Ok(1)) => removed += 1,
            (Erase(_) | Remove(_), Ok(0)) => absent = true,
            (Insert(_), Ok(0)) => duplicate = true,
            (Insert(_) | Erase(_), Err(Error::Aborted(3))) => cutoff = true,
            (Prepend(_), Err(Error::WouldBlock)) => full = true,
            other => panic!("unexpected {other:?}"),
        }
        steps.push(step);
    }
    assert!(
        added > 4 && removed > 4 && cutoff && duplicate && absent && (kind == Tree || full),
        "{kind:?} seed={seed} added={added} removed={removed} cutoff={cutoff} duplicate={duplicate} absent={absent} full={full}"
    );
    steps
}

fn compare<B: Backend>(kind: Kind, seed: u64, steps: &[Step]) {
    let policy = Policy::max_attempts(3).unwrap();
    macro_rules! run {
        ($len:literal,$d:literal,$call:ident) => {
            for_managers!($len, |M| {
                let db = Stm::<Inspect<B>, 22>::with_typed_pool::<$len, $d, Reading, M>(0).unwrap();
                let mut cx = Context::<_, 22, 22>::new();
                let mut model = Model::seeded(kind, M::SCHEME, &[]);
                model.check(&Inspect::<B>::snapshot());
                for (i, step) in steps.iter().enumerate() {
                    let Step {
                        worker,
                        op,
                        result,
                        ref items,
                    } = *step;
                    let context =
                        format_args!("{} {:?} seed={seed} i={i} {op:?}", B::ID, M::SCHEME);
                    assert_eq!(model.apply(worker, op), result, "{context}");
                    let actual = $call!(db, worker, op, cx, policy);
                    assert_eq!(actual, single(result), "{context}");
                    let image = Inspect::<B>::snapshot();
                    assert_eq!(&model.checked_items(&image, context), items, "{context}");
                }
                model.check(&db.into_values());
            })
        };
    }
    match kind {
        List => run!(4, 1, run_list),
        Tree => run!(3, 2, run_tree),
    }
}

fn suite<B: Backend>(kind: Kind) {
    for &(case, items, op) in CASES {
        if case != kind {
            continue;
        }
        let mut model = Model::seeded(kind, Scheme::List, &[]);
        let mut steps = Vec::new();
        for (worker, &item) in items.iter().enumerate() {
            let add = match kind {
                List => Prepend(item),
                Tree => Insert(item),
            };
            let step = Step::new(&mut model, worker, add);
            assert_eq!(step.result, Ok(1));
            steps.push(step);
        }
        let before = model.cells();
        let last = Step::new(&mut model, 0, op);
        if last.result != Ok(1) {
            assert_eq!(model.cells(), before);
        }
        steps.push(last);
        compare::<B>(kind, 0, &steps);
    }
    for seed in 1..=100 {
        compare::<B>(kind, seed, &history(kind, seed));
    }
}

macro_rules! backend_tests {
    ($module:ident,$kind:ident) => {
        mod $module {
            use super::*;
            #[test]
            fn c09_global() {
                suite::<GlobalLock>($kind);
            }
            #[test]
            fn c09_tl2() {
                suite::<Tl2>($kind);
            }
            #[test]
            fn c09_norec() {
                suite::<Norec>($kind);
            }
        }
    };
}

backend_tests!(list, List);
backend_tests!(tree, Tree);

#[test]
fn rejects_stale_edges_and_mixed_payloads() {
    let mut model = Model::seeded(List, Scheme::List, &[(1, 10)]);
    let old = model.cells()[0];
    assert_eq!(model.apply(0, Erase(1)), Ok(1));
    assert_eq!(model.apply(0, Prepend((1, 11))), Ok(1));
    assert_ne!(old, model.cells()[0]);
    assert_eq!(model.apply(0, Prepend((2, 20))), Ok(1));
    // Corrupt the physical model too so image equality alone cannot catch it.
    let Model::List { nodes, .. } = &mut model else {
        unreachable!()
    };
    nodes.links[1][0] = old;
    assert!(std::panic::catch_unwind(|| model.check(&model.cells())).is_err());

    let mut model = Model::seeded(Tree, Scheme::List, &[(2, 20), (1, 10), (3, 30)]);
    assert_eq!(model.apply(0, Remove(2)), Ok(1));
    assert_eq!(model.logical(), [(1, 10), (3, 30)]);
    assert_eq!(&model.cells()[3..5], &[3, 30]);
    let Model::Tree { payload, .. } = &mut model else {
        unreachable!()
    };
    payload[0][1] = 20;
    assert!(std::panic::catch_unwind(|| model.check(&model.cells())).is_err());
}
