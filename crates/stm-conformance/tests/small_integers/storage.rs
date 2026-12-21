use super::{
    after_write::{self, AfterWrite},
    backends::for_backends,
    fixture::{self, Fixture},
    inspect::Inspect,
};
use stm::{Backend, ConflictReason, Fault, Policy, containers::Failure};
use stm_reference::containers::{Failure as RefFailure, Model, Value};
use stm_workloads::telemetry::*;

const BEFORE: [u32; 4] = [100, 0xfffd, 1, 0x7fff];

const UPDATED: Sensor = Sensor {
    battery: 0,
    temperature: 32766,
};

fn policy() -> Policy {
    Policy::max_attempts(3)
        .unwrap()
        .with_instruction_budget(adjust::K)
}

fn failure<B: Backend, const R: usize, const W: usize>(delta: i16, budget: u32, fault: Fault) {
    let db = Stm::<Inspect<B>>::new().unwrap();
    let mut cx = Context::<_, R, W>::new();
    for metered in [false, true] {
        let call = adjust::bind(&db, 1, delta).unwrap();
        let p = policy().with_instruction_budget(budget);
        let report = if metered {
            call.run_metered(&mut cx, p)
        } else {
            call.run(&mut cx, p)
        };
        assert_eq!(
            (report.result, report.attempts, report.conflicts),
            (Err(Failure::Stm(fault)), 1, 0),
            "{}",
            B::ID
        );
        assert_eq!(Inspect::<B>::snapshot(), BEFORE);
        assert_eq!(
            battery::bind(&db, 1).unwrap().run(&mut cx, policy()).result,
            Ok(1)
        );
    }
    if R >= 2 && W >= 2 {
        assert_eq!(
            adjust::bind(&db, 1, -1)
                .unwrap()
                .run(&mut cx, policy())
                .result,
            Ok(UPDATED)
        );
        // A new worker may legitimately conflict on a DCTL handoff.
        // Consume the store to check the published words without a new read.
        assert_eq!(
            db.into_values().sensors,
            [Initial::default().sensors[0], UPDATED]
        );
    }
}

fn retries<B: Backend>() {
    for metered in [false, true] {
        for step in [1, 2] {
            for limit in [1, 2] {
                let db = Stm::<AfterWrite<Inspect<B>>>::new().unwrap();
                let mut cx = Context::<_>::new();
                let p = Policy::max_attempts(limit)
                    .unwrap()
                    .with_instruction_budget(adjust::K);
                let call = adjust::bind(&db, 1, -1).unwrap();
                let reason = ConflictReason::WriteLock;
                after_write::arm(Some((step, Fault::Conflict(reason))));
                let r = if metered {
                    call.run_metered(&mut cx, p)
                } else {
                    call.run(&mut cx, p)
                };
                let mut expected = vec![2, 3];
                expected.truncate(step);
                if limit == 2 {
                    expected.extend([2, 3]);
                }
                assert_eq!(after_write::observed(), expected);
                assert_eq!((r.attempts, r.conflicts), (limit, 1));
                if limit == 1 {
                    assert_eq!(r.result, Err(Failure::RetryLimit { last: reason }));
                    assert_eq!(Inspect::<B>::snapshot(), BEFORE);
                    assert_eq!(call.run(&mut cx, p).result, Ok(UPDATED));
                } else {
                    assert_eq!(r.result, Ok(UPDATED));
                }

                let state = db.into_values();
                assert_eq!(
                    state.sensors,
                    [
                        Sensor {
                            battery: 100,
                            temperature: -3
                        },
                        UPDATED
                    ]
                );
            }
        }
    }
}

#[test]
fn failed_updates_release_all_backends_and_undo_every_buffered_word() {
    assert_eq!((CELLS, adjust::READ_BOUND, adjust::WRITE_BOUND), (4, 2, 2));
    for_backends!(B => {
        failure::<B, 2, 2>(1, adjust::K, Fault::Arithmetic);
        failure::<B, 1, 2>(-1, adjust::K, Fault::ReadFull);
        failure::<B, 2, 1>(-1, adjust::K, Fault::WriteFull);
        for budget in 0..adjust::K { failure::<B, 2, 2>(-1, budget, Fault::Budget); }
        retries::<B>();
    });
}

#[test]
fn failed_decode_is_distinct_from_a_short_log() {
    let mut image = BEFORE;
    image[3] = 0x1_ffff;
    let db = fixture::from_snapshot(image, || {
        Stm::<Fixture<Inspect<stm_backends::Tl2>>>::new().unwrap()
    });
    let mut cx = Context::<_>::new();
    let call = adjust::bind(&db, 1, 0).unwrap();
    assert_eq!(
        call.run(&mut Context::<_, 1, 2>::new(), policy()).result,
        Err(Failure::Stm(Fault::ReadFull))
    );
    assert_eq!(call.run(&mut cx, policy()).result, Err(Failure::Invalid));
    assert_eq!(Inspect::<stm_backends::Tl2>::snapshot(), image);
    assert_eq!(
        battery::bind(&db, 1).unwrap().run(&mut cx, policy()).result,
        Ok(1)
    );
}

include!("journal.rs");

#[test]
fn compound_values_and_ordered_keys_survive_container_rollback() {
    use journal::*;
    let db = Stm::<stm_backends::Tl2>::new().unwrap();
    let mut cx = Context::<_>::new();
    let p = Policy::max_attempts(2)
        .unwrap()
        .with_instruction_budget(u32::MAX);
    let source: syn::Macro = syn::parse_str(include_str!("journal.rs")).unwrap();
    let module = stm_compiler::containers::compile(source.tokens).unwrap();
    let mut model = Model::new(&module.store)
        .with_initial(vec![vec![Value::Enum {
            id: 0,
            tag: 0,
            fields: vec![],
        }]])
        .unwrap();
    let mut run = |name: &str, args: &[Value]| {
        let op = module.transactions.iter().find(|t| t.name == name).unwrap();
        model.run(&op.args, &op.code, args)
    };
    let mut add = |d, n| {
        let got = push::bind(&db, d, n).unwrap().run(&mut cx, p).result;
        let want = run("push", &[Value::I8(d), Value::U16(n)]);
        assert_eq!(
            got.map(Value::Bool).map_err(|e| {
                let Failure::Stm(f) = e else { panic!("{e:?}") };
                RefFailure::Stm(f)
            }),
            want
        );
        got
    };
    assert_eq!(add(-1, 65535), Err(Failure::Stm(Fault::Arithmetic)));
    assert_eq!(add(i8::MIN, 65534), Ok(true));
    assert_eq!(add(1, 0), Ok(true));
    // Raw unsigned cell order would pick 1 before 0x80.
    assert_eq!(
        first_key::bind(&db).unwrap().run(&mut cx, p).result,
        Ok(i8::MIN)
    );
    assert_eq!(run("first_key", &[]), Ok(Value::I8(i8::MIN)));
    assert_eq!(run("pop", &[]), Ok(Value::U16(u16::MAX)));
    assert_eq!(
        pop::bind(&db).unwrap().run_metered(&mut cx, p).result,
        Ok(65535)
    );
    let state = db.into_values();
    let last = Event::Update { delta: 1, seq: 0 };
    assert_eq!(state.latest, last);
    assert_eq!(state.records().collect::<Vec<_>>(), [last]);
    assert_eq!(state.index().collect::<Vec<_>>(), [(1, 1)]);
}

#[test]
fn typed_shared_access_matches_logical_interpreter() {
    let source: syn::Macro =
        syn::parse_str(include_str!("../../../stm-workloads/src/telemetry.rs")).unwrap();
    let module = stm_compiler::containers::compile(source.tokens).unwrap();
    let tx = &module.transactions[0];
    assert_eq!(tx.program_hash(&module.store), adjust::PROGRAM_HASH);
    let value = |s: Sensor| Value::Struct {
        id: 0,
        fields: vec![Value::U8(s.battery), Value::I16(s.temperature)],
    };
    let mut model = Model::new(&module.store)
        .with_initial(vec![Initial::default().sensors.map(value).to_vec()])
        .unwrap();
    let db = Stm::<stm_backends::Norec>::new().unwrap();
    let mut cx = Context::<_>::new();
    for (i, d) in [(1, 1), (0, i16::MIN), (0, 10), (1, -1), (1, 0)] {
        let oracle = model.run(&tx.args, &tx.code, &[Value::U32(i), Value::I16(d)]);
        let got = adjust::bind(&db, i, d).unwrap().run(&mut cx, policy());
        let expected = oracle.map_err(|e| {
            let RefFailure::Stm(f) = e else {
                panic!("{e:?}")
            };
            Failure::Stm(f)
        });
        assert_eq!(got.result.map(value), expected);
    }
    assert_eq!(
        db.into_values().sensors,
        [
            Sensor {
                battery: 99,
                temperature: 7
            },
            UPDATED
        ]
    );
}
