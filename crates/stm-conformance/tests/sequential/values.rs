use super::*;
use stm_workloads::explicit::values::{
    Context, Layout, Receipt, Stm, Update, advance, enable, scatter,
};

fn run<B: Backend>() {
    let policy = Policy::max_attempts(3).unwrap();
    let mut cx = Context::<Inspect<B>, 1, 1>::new();
    for seed in 1..=100 {
        let mut rng = Samples(seed);
        let mut cell = rng.next();
        let db = Stm::<Inspect<B>>::with_layout(Layout::fixed::<u32, 1>([cell])).unwrap();
        for i in 0..1000 {
            let enabled = rng.next() & 1 != 0;
            let confirm = rng.next() & 1 != 0;
            let expected = if confirm {
                let old = cell;
                cell = u32::from(enabled);
                Ok(old != 0)
            } else {
                Err(Error::WouldBlock)
            };
            let r = enable::bind(&db, db.values().at(0).unwrap(), enabled, confirm)
                .unwrap()
                .run(&mut cx, policy);
            assert_eq!(r, single(expected), "{} seed={seed} index={i}", B::ID);
            assert_eq!(
                Inspect::<B>::snapshot(),
                [cell],
                "{} seed={seed} index={i}",
                B::ID
            );
            let x = Update {
                next: if i % 4 == 0 {
                    u32::MAX - rng.next() % 3
                } else {
                    rng.next()
                },
                enabled: rng.next() & 1 != 0,
            };
            let target = if x.enabled {
                u64::from(x.next) + 2
            } else {
                u64::from(cell)
            };
            let expected = u32::try_from(target)
                .map_err(|_| Error::Arithmetic)
                .map(|current| Receipt {
                    current,
                    previous: std::mem::replace(&mut cell, current),
                    enabled: x.enabled,
                });
            let r = advance::bind(&db, db.values().at(0).unwrap(), x)
                .unwrap()
                .run(&mut cx, policy);
            assert_eq!(r, single(expected), "{} seed={seed} index={i}", B::ID);
            assert_eq!(
                Inspect::<B>::snapshot(),
                [cell],
                "{} seed={seed} index={i}",
                B::ID
            );
        }
        assert_eq!(db.into_values(), [cell]);
    }
}

#[test]
fn c09_typed_arguments_and_return_values() {
    run::<GlobalLock>();
    run::<Tl2>();
    run::<Norec>();
}

fn reuse<B: Backend>() {
    let policy = Policy::max_attempts(3).unwrap();
    let update = Update {
        next: 30,
        enabled: true,
    };
    let db = Stm::<Inspect<B>>::with_layout(Layout::fixed::<u32, 1>([11])).unwrap();
    let call = |x| advance::bind(&db, db.values().at(0).unwrap(), x).unwrap();
    let mut cx = Context::<_, 1, 1>::new();
    for (input, p, failure) in [
        (
            Update {
                next: u32::MAX,
                ..update
            },
            policy,
            Error::Arithmetic,
        ),
        (
            Update {
                next: 90,
                enabled: true,
            },
            policy.with_instruction_budget(advance::K - 1),
            Error::Budget,
        ),
    ] {
        let before = Inspect::<B>::snapshot::<1>();
        assert_eq!(call(input).run(&mut cx, p), single(Err(failure)));
        assert_eq!(Inspect::<B>::snapshot(), before);
        assert_eq!(
            call(update).run(&mut cx, policy),
            single(Ok(Receipt {
                previous: before[0],
                current: 32,
                enabled: true
            }))
        );
    }
    let mut read_only = Context::<_, 1, 0>::new();
    assert_eq!(
        call(update).run(&mut read_only, policy),
        single(Err(Error::WriteFull))
    );
    assert_eq!(
        call(Update {
            enabled: false,
            ..update
        })
        .run(&mut read_only, policy),
        single(Ok(Receipt {
            previous: 32,
            current: 32,
            enabled: false
        }))
    );
    assert_eq!(db.into_values(), [32]);
}

#[test]
fn failed_struct_calls_discard_pending_writes_and_release_resources() {
    reuse::<GlobalLock>();
    reuse::<Tl2>();
    reuse::<Norec>();
}

fn scatter_model<B: Backend, const W: usize>() {
    let policy = Policy::max_attempts(3).unwrap();
    let mut cx = Context::<Inspect<B>, 1, W>::new();
    for seed in 1..=100 {
        let mut rng = Samples(seed);
        let mut cells = [rng.next(), rng.next()];
        let db = Stm::<Inspect<B>>::with_layout(Layout::fixed::<u32, 2>(cells)).unwrap();
        for i in 0..1000 {
            let x = Update {
                next: rng.next() % 3,
                enabled: rng.next() & 1 != 0,
            };
            let previous = cells[0] != 0;
            let expected = match x.next {
                0 => {
                    cells[0] = 2;
                    Ok(previous)
                }
                1 if W == 1 => Err(Error::WriteFull),
                1 => {
                    cells = [u32::from(x.enabled), 2];
                    Ok(previous)
                }
                _ => Err(Error::OutOfBounds),
            };
            let actual = scatter::bind(&db, db.values().slice(0).unwrap(), x)
                .unwrap()
                .run(&mut cx, policy);
            assert_eq!(
                actual,
                single(expected),
                "{} W={W} seed={seed} index={i} {x:?}",
                B::ID
            );
            assert_eq!(
                Inspect::<B>::snapshot(),
                cells,
                "{} W={W} seed={seed} index={i} {x:?}",
                B::ID
            );
        }
        assert_eq!(db.into_values(), cells);
    }
}

#[test]
fn c09_scatter_matches_the_two_cell_model() {
    scatter_model::<GlobalLock, 1>();
    scatter_model::<GlobalLock, 2>();
    scatter_model::<Tl2, 1>();
    scatter_model::<Tl2, 2>();
    scatter_model::<Norec, 1>();
    scatter_model::<Norec, 2>();
}

fn scatter_reuse<B: Backend>() {
    let policy = Policy::max_attempts(3).unwrap();
    for (next, p, fault) in [
        (1, policy, Error::WriteFull),
        (2, policy, Error::OutOfBounds),
        (
            0,
            policy.with_instruction_budget(scatter::K - 1),
            Error::Budget,
        ),
    ] {
        let db = Stm::<Inspect<B>>::with_layout(Layout::fixed::<u32, 2>([0, 9])).unwrap();
        let mut cx = Context::<_, 1, 1>::new();
        let call = |next| {
            scatter::bind(
                &db,
                db.values().slice(0).unwrap(),
                Update {
                    next,
                    enabled: true,
                },
            )
            .unwrap()
        };
        assert_eq!(call(next).run(&mut cx, p), single(Err(fault)));
        assert_eq!(Inspect::<B>::snapshot(), [0, 9]);
        assert_eq!(call(0).run(&mut cx, policy), single(Ok(false)));
        assert_eq!(db.into_values(), [2, 9]);
    }
}

#[test]
fn scatter_discards_the_first_write_and_reuses_the_same_context() {
    scatter_reuse::<GlobalLock>();
    scatter_reuse::<Tl2>();
    scatter_reuse::<Norec>();
}
