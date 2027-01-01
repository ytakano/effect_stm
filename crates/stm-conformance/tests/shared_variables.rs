//! Exercise value locals in generated transactions and the independent model.
#![forbid(unsafe_code)]

use stm::{Fault, Policy, containers::Failure};
use stm_backends::SsStm;
use stm_reference::containers::{Failure as ModelFailure, Model, Observer, Value, Value::U32};

macro_rules! fixture {
    ($($dsl:tt)*) => {
        stm::stm_module! { $($dsl)* }
        const SOURCE: &str = stringify!($($dsl)*);
    };
}

fixture! {
    pub mod integers {
        pub shared { cell: u32 = 0 }
        pub transaction total(n: u32, input: u32, cancel: bool) -> u64 {
            local { sum: u64 = 0u64, seen: bool = false, count: u32 = 0 }
            write(cell, input);
            for i in 0..bounded(n, 4) {
                if i == 1 { seen = true; }
                let old = count;
                count = count + 1;
                sum = sum + cast::<u64>(input) + cast::<u64>(old);
            }
            if cancel { abort(12); }
            if seen { write(cell, count); }
            sum
        }
        pub transaction narrow(x: u32) -> u8 {
            local { v: u8 = 1u8 }
            write(cell, x);
            v = v + cast::<u8>(x);
            v
        }
        pub transaction get() -> u32 { read(cell) }
    }
}

fn policy(n: u32) -> Policy {
    Policy::max_attempts(1).unwrap().with_instruction_budget(n)
}

#[derive(Default)]
struct Meter(u32);

impl Observer for Meter {
    fn tick(&mut self) -> Result<(), ModelFailure> {
        self.0 += 1;
        Ok(())
    }
    fn operation(
        &mut self,
        _: &stm_ir::containers::Store,
        _: stm_ir::containers::Operation,
        _: &[&Value],
        _: &Result<Value, ModelFailure>,
    ) -> Result<(), ModelFailure> {
        // Only single-word shared accesses in this fixture.
        self.tick()
    }
}

#[test]
fn multiple_values_snapshot_and_charge_only_executed_transfers() {
    use integers::*;
    let module = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
    let tx = &module.transactions[0];
    let get = &module.transactions[2];
    assert_eq!(
        (tx.local_words, tx.bounds.reads, tx.bounds.writes),
        (0, 0, 1)
    );
    let mut cx = Context::<SsStm>::new();
    for n in 0..=5 {
        for cancel in [false, true] {
            let x = u32::MAX;
            let expected = if n > 4 {
                Err(Fault::OutOfBounds)
            } else if cancel {
                Err(Fault::Aborted(12))
            } else {
                Ok((0..n).map(|i| u64::from(i) + u64::from(x)).sum::<u64>())
            };
            let cell = if expected.is_err() {
                0
            } else if n >= 2 {
                n
            } else {
                x
            };
            let mut model = Model::new(&module.store)
                .with_initial(vec![vec![U32(0)]])
                .unwrap();
            let mut meter = Meter::default();
            let args = [U32(n), U32(x), Value::Bool(cancel)];
            assert_eq!(
                model.run_observed(&tx.args, &tx.code, &args, &mut meter),
                expected.map(Value::U64).map_err(ModelFailure::Stm)
            );
            assert_eq!(model.run(&get.args, &get.code, &[]), Ok(U32(cell)));
            let k = meter.0;
            assert!(k <= total::K);
            for budget in [0, k - 1, k, k + 1, total::K - 1, total::K, total::K + 1] {
                for metered in [true, false] {
                    let db = Stm::<SsStm>::new().unwrap();
                    let call = total::bind(&db, n, x, cancel).unwrap();
                    let result = if metered {
                        call.run_metered(&mut cx, policy(budget))
                    } else {
                        call.run(&mut cx, policy(budget))
                    };
                    let want = if budget < k {
                        Err(Fault::Budget)
                    } else {
                        expected
                    };
                    assert_eq!(
                        result.result,
                        want.map_err(Failure::Stm),
                        "n={n} k={k} budget={budget}"
                    );
                    assert_eq!(db.into_values().cell, if budget < k { 0 } else { cell });
                }
            }
        }
    }
}

#[test]
fn failed_conversion_and_addition_discard_writes_and_reset_values() {
    use integers::*;
    let db = Stm::<SsStm>::new().unwrap();
    let mut cx = Context::<SsStm>::new();
    for (x, want) in [
        (256, Err(Fault::Arithmetic)),
        (255, Err(Fault::Arithmetic)),
        (7, Ok(8)),
    ] {
        let result = narrow::bind(&db, x)
            .unwrap()
            .run(&mut cx, policy(narrow::K));
        assert_eq!(result.result, want.map_err(Failure::Stm));
        assert_eq!(
            get::bind(&db).unwrap().run(&mut cx, policy(get::K)).result,
            Ok(if want.is_ok() { x } else { 0 })
        );
    }
}

fn cases() -> impl Iterator<Item = (u32, u32, bool)> {
    [0, 1, 4, 5].into_iter().flat_map(|n| {
        [0, 2, 3, 4]
            .into_iter()
            .flat_map(move |stop| [false, true].into_iter().map(move |early| (n, stop, early)))
    })
}

macro_rules! check_integer {
    ($name:ident, $ty:ident, $variant:ident) => {
        mod $name {
            use super::*;
            fixture! {
                pub mod sample {
                    pub shared { marker: u32 = 0 }
                    pub transaction add(n:u32, x:$ty, step:$ty, stop:u32, early:bool) -> $ty {
                        local { current:$ty=x }
                        for i in 0..bounded(n, 4) {
                            for j in 0..bounded(1,1) {
                                if i == stop { current = x; break; }
                                current = current + step;
                            }
                            if i == stop { if early { return current; } break; }
                        }
                        current
                    }
                }
            }
            #[test]
            fn typed_iteration() {
                use sample::*;
                let module = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
                let tx = &module.transactions[0];
                let db = Stm::<SsStm>::new().unwrap();
                let mut cx = Context::<SsStm>::new();
                let mut model = Model::new(&module.store)
                    .with_initial(vec![vec![U32(0)]])
                    .unwrap();
                for (n, stop, early) in cases() {
                    let expected = if n > 4 {
                        Err(Fault::OutOfBounds)
                    } else {
                        Ok(if n > stop { 3 } else { 3 + n as $ty })
                    };
                    let call = add::bind(&db, n, 3, 1, stop, early).unwrap();
                    assert_eq!(
                        call.run(&mut cx, policy(add::K)).result,
                        expected.map_err(Failure::Stm)
                    );
                    let args = [
                        U32(n),
                        Value::$variant(3),
                        Value::$variant(1),
                        U32(stop),
                        Value::Bool(early),
                    ];
                    assert_eq!(
                        model.run(&tx.args, &tx.code, &args),
                        expected.map(Value::$variant).map_err(ModelFailure::Stm)
                    );
                }
            }
        }
    };
}

check_integer!(unsigned8, u8, U8);
check_integer!(unsigned16, u16, U16);
check_integer!(unsigned32, u32, U32);
check_integer!(unsigned64, u64, U64);
check_integer!(signed8, i8, I8);
check_integer!(signed16, i16, I16);
check_integer!(signed32, i32, I32);
check_integer!(signed64, i64, I64);

mod records {
    use super::*;
    fixture! {
        pub mod walk {
            pub struct Cursor { prev: u32, current: u32, distance: u64 }
            pub enum Status { Waiting, Done { code: u64 } }
            pub shared { cell: u32 = 0 }
            pub transaction swap(n:u32, start:u64) -> Cursor {
                local { c: Cursor = Cursor {prev:1, current:2, distance:start} }
                write(cell, 5);
                for i in 0..bounded(n, 4) {
                    if i == 3 { break; }
                    c = Cursor { prev:c.current, current:c.prev, distance:c.distance + 1u64 };
                    c.distance = c.distance + 1u64;
                }
                c
            }
            pub transaction status(n:u32) -> Status {
                local { s: Status = Status::Waiting }
                for i in 0..bounded(n,4) {
                    let code = cast::<u64>(i);
                    s = Status::Done { code };
                }
                s
            }
            pub transaction control(n:u32, stop:u32, early:bool) -> Status {
                local {
                    c:Cursor=Cursor {prev:0,current:1,distance:0u64},
                    s:Status=Status::Waiting,
                    done:bool=false, a:f64=0.0f64, b:f32=0.0f32,
                }
                for i in 0..bounded(n,4) {
                    for j in 0..1 {
                        c.distance = c.distance + 1u64;
                        a = a + 1.0f64;
                        b = b + 1.0f32;
                        s = Status::Done { code:c.distance };
                    }
                    if i == stop { done = true; if early { return s; } break; }
                }
                if done { if a == 0.0f64 { abort(3); } }
                if b == 0.0f32 { return Status::Waiting; }
                s
            }
            pub transaction float(n:u32, start:f64, step:f32) -> f64 {
                local { a:f64=start, b:f32=step }
                for i in 0..bounded(n,4) {
                    if b == 0.0f32 { break; }
                    a = a + 0.5f64;
                    b = b - 1.0f32;
                }
                a
            }
        }
    }

    #[test]
    fn wide_updates_are_simultaneous_and_fail_without_publishing() {
        use walk::*;
        let m = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
        let tx = &m.transactions[0];
        let mut cx = Context::<SsStm>::new();
        for (n, start) in [
            (0, 0),
            (1, 0),
            (2, 1),
            (4, 1),
            (5, 0),
            (1, u64::MAX),
            (1, u64::MAX - 1),
        ] {
            let mut model = Model::new(&m.store)
                .with_initial(vec![vec![U32(0)]])
                .unwrap();
            let mut meter = Meter::default();
            let result =
                model.run_observed(&tx.args, &tx.code, &[U32(n), Value::U64(start)], &mut meter);
            let steps = n.min(3);
            let (a, b) = if steps % 2 == 0 { (1, 2) } else { (2, 1) };
            let expected = if n > 4 {
                Err(Fault::OutOfBounds)
            } else {
                start
                    .checked_add(2 * u64::from(steps))
                    .ok_or(Fault::Arithmetic)
            };
            assert_eq!(
                result,
                expected
                    .map(|d| Value::Struct {
                        id: 0,
                        fields: vec![U32(a), U32(b), Value::U64(d)]
                    })
                    .map_err(ModelFailure::Stm)
            );
            for budget in [meter.0 - 1, meter.0, swap::K] {
                let db = Stm::<SsStm>::new().unwrap();
                let result = swap::bind(&db, n, start)
                    .unwrap()
                    .run(&mut cx, policy(budget))
                    .result;
                let want = if budget < meter.0 {
                    Err(Fault::Budget)
                } else {
                    expected
                };
                assert_eq!(
                    result.map(|c| (c.prev, c.current, c.distance)),
                    want.map(|d| (a, b, d)).map_err(Failure::Stm)
                );
                assert_eq!(db.into_values().cell, if want.is_ok() { 5 } else { 0 });
            }
        }
    }

    #[test]
    fn typed_exit_paths_and_float_special_values() {
        use walk::*;
        let m = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
        let mut model = Model::new(&m.store)
            .with_initial(vec![vec![U32(0)]])
            .unwrap();
        let db = Stm::<SsStm>::new().unwrap();
        let mut cx = Context::<SsStm>::new();
        let tx = &m.transactions[2];
        for (n, stop, early) in cases() {
            let args = [U32(n), U32(stop), Value::Bool(early)];
            let expected = if n > 4 {
                Err(Fault::OutOfBounds)
            } else {
                Ok(u64::from(n.min(stop + 1)))
            };
            assert_eq!(
                model.run(&tx.args, &tx.code, &args),
                expected
                    .map(|k| Value::Enum {
                        id: 1,
                        tag: usize::from(k > 0),
                        fields: if k > 0 { vec![Value::U64(k)] } else { vec![] },
                    })
                    .map_err(ModelFailure::Stm)
            );
            let result = control::bind(&db, n, stop, early)
                .unwrap()
                .run(&mut cx, policy(control::K))
                .result;
            assert_eq!(
                result.map(|s| match s {
                    Status::Waiting => 0,
                    Status::Done { code } => code,
                }),
                expected.map_err(Failure::Stm)
            );
        }
        let tx = &m.transactions[3];
        let nan = 0x7ff8_0000_0000_abcd;
        for (n, bits) in [(0, nan), (1, 0x7ff8_0000_0000_0000)] {
            let args = [U32(n), Value::F64Bits(nan), Value::F32Bits(1f32.to_bits())];
            assert_eq!(
                model.run(&tx.args, &tx.code, &args),
                Ok(Value::F64Bits(bits))
            );
            assert_eq!(
                float::bind(&db, n, f64::from_bits(nan), 1.0)
                    .unwrap()
                    .run(&mut cx, policy(float::K))
                    .result
                    .map(f64::to_bits),
                Ok(bits)
            );
        }
    }

    #[test]
    fn enum_tags_and_float_bits_survive_multiple_iterations() {
        use walk::*;
        let m = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
        let mut model = Model::new(&m.store)
            .with_initial(vec![vec![U32(0)]])
            .unwrap();
        let db = Stm::<SsStm>::new().unwrap();
        let mut cx = Context::<SsStm>::new();
        for n in [0, 1, 4] {
            let tx = &m.transactions[1];
            let code = match status::bind(&db, n)
                .unwrap()
                .run_metered(&mut cx, policy(status::K))
                .result
                .unwrap()
            {
                Status::Done { code } => Some(code),
                Status::Waiting => None,
            };
            assert_eq!(code, n.checked_sub(1).map(u64::from));
            assert_eq!(
                model.run(&tx.args, &tx.code, &[U32(n)]),
                Ok(Value::Enum {
                    id: 1,
                    tag: usize::from(n != 0),
                    fields: code.into_iter().map(Value::U64).collect()
                })
            );
            let tx = &m.transactions[3];
            let expected = (0..n.min(2)).fold(-0.0f64, |a, _| a + 0.5).to_bits();
            let args = [
                U32(n),
                Value::F64Bits((-0.0f64).to_bits()),
                Value::F32Bits(2.0f32.to_bits()),
            ];
            assert_eq!(
                model.run(&tx.args, &tx.code, &args),
                Ok(Value::F64Bits(expected))
            );
            assert_eq!(
                float::bind(&db, n, -0.0, 2.0)
                    .unwrap()
                    .run(&mut cx, policy(float::K))
                    .result
                    .map(f64::to_bits),
                Ok(expected)
            );
        }
    }
}

mod control {
    use super::*;
    fixture! {
        pub mod nested {
            pub shared { cell:u32 = 0 }
            pub transaction visit(n:u32, stop:u32) -> u32 {
                local { left:u32=n, total:u32=0, pos:u32=0 }
                for i in 0..bounded(left,4) {
                    left = 0;
                    pos = i;
                    for j in 0..bounded(i,3) {
                        if j == 1 {
                            pos = pos + 10;
                            write(cell, pos);
                            break;
                        }
                        pos = pos + 1;
                    }
                    total = total + pos;
                    if i == stop {return total;}
                }
                total
            }
        }
    }
    #[test]
    fn count_is_frozen_and_break_keeps_prior_updates() {
        use nested::*;
        let m = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
        let tx = &m.transactions[0];
        let mut cx = Context::<SsStm>::new();
        for (n, stop, total, cell) in [(0, 5, 0, 0), (1, 5, 0, 0), (4, 2, 15, 13), (4, 5, 29, 14)] {
            let mut model = Model::new(&m.store)
                .with_initial(vec![vec![U32(0)]])
                .unwrap();
            assert_eq!(
                model.run(&tx.args, &tx.code, &[U32(n), U32(stop)]),
                Ok(U32(total))
            );
            let db = Stm::<SsStm>::new().unwrap();
            assert_eq!(
                visit::bind(&db, n, stop)
                    .unwrap()
                    .run_metered(&mut cx, policy(visit::K))
                    .result,
                Ok(total)
            );
            assert_eq!(db.into_values().cell, cell);
        }
    }
}

mod alternatives {
    use super::*;
    fixture! {
        pub mod choices {
            pub struct State { count:u64, flag:bool }
            pub shared { cell:u32=0 }
            fn bump(input:u64) -> u64 {
                local { state:u64=input }
                state = state + 1u64;
                state
            }
            pub transaction choose(left:bool, right:bool) -> u64 {
                local { state:State=State{count:10u64,flag:false} }
                write(cell,1);
                let value = or_else({
                    state.count = bump(state.count);
                    let n = or_else({
                        state.flag = true;
                        state.count = 80u64;
                        write(cell,80);
                        retry();
                    }, {
                        if state.flag { abort(1); }
                        state.count = bump(state.count);
                        write(cell,2);
                        state.count
                    });
                    check(left);
                    n
                },{
                    if read(cell) != 1 { abort(2); }
                    state.count = bump(state.count);
                    write(cell,3);
                    check(right);
                    state.count
                });
                value + state.count
            }
        }
    }
    #[test]
    fn restore_mutable_values_and_pending_writes_together() {
        use choices::*;
        let m = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
        let tx = &m.transactions[0];
        let mut cx = Context::<SsStm>::new();
        for (left, right, result, cell) in [
            (true, false, Ok(24), 2),
            (false, true, Ok(22), 3),
            (false, false, Err(Fault::WouldBlock), 0),
        ] {
            let mut model = Model::new(&m.store)
                .with_initial(vec![vec![U32(0)]])
                .unwrap();
            let mut meter = Meter::default();
            let args = [Value::Bool(left), Value::Bool(right)];
            assert_eq!(
                model.run_observed(&tx.args, &tx.code, &args, &mut meter),
                result.map(Value::U64).map_err(ModelFailure::Stm)
            );
            assert!(meter.0 <= choose::K);
            for k in [0, meter.0 - 1, meter.0, choose::K] {
                let db = Stm::<SsStm>::new().unwrap();
                let call = choose::bind(&db, left, right).unwrap();
                let want = if k < meter.0 {
                    Err(Fault::Budget)
                } else {
                    result
                };
                assert_eq!(
                    call.run(&mut cx, policy(k)).result,
                    want.map_err(Failure::Stm)
                );
                assert_eq!(db.into_values().cell, if k < meter.0 { 0 } else { cell });
            }
        }
    }
}

mod containers {
    use super::*;
    fixture! {
        pub mod mixed {
            pub struct Entry { id:u32, value:u64 }
            pub enum State { Waiting, Done { code:u64 } }
            pub shared { cell:u32=0 }
            pub transaction rotate(start:u64, mode:u32) -> u64 {
                local {
                    q:Queue<Entry,2>,
                    v:Vec<u64,2>,
                    a:[u64;3]=[start + 1u64;3],
                    s:Stack<State,1>,
                    sum:u64=start,
                }
                write(cell, 1);
                if mode == 1 { s.pop(); }
                q.push_back(Entry { id:1, value:start });
                q.push_back(Entry { id:2, value:a.get(0) });
                if mode == 2 { q.push_back(Entry { id:0, value:start }); }
                if mode == 3 { return start; }
                let first = q.pop_front();
                a.set(first.id, first.value);
                q.push_back(Entry { id:0, value:a.get(1) });
                for i in 0..bounded(2,2) {
                    let next = q.pop_front();
                    v.push(next.value);
                    sum = sum + cast::<u64>(next.id);
                }
                if mode == 4 { v.get(2); }
                v.set(0, v.get(0) + v.pop());
                s.push(State::Done { code:v.get(0) });
                match s.pop() {
                    State::Done {code} => { code + sum },
                    State::Waiting => { 0u64 },
                }
            }
        }
    }

    #[test]
    fn wrapped_queue_and_mixed_scratch_reset_on_every_path() {
        use mixed::*;
        let m = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
        let tx = &m.transactions[0];
        assert_eq!(LOCAL_WORDS, 8 + 5 + 6 + 4);
        assert_eq!((tx.bounds.reads, tx.bounds.writes), (0, 1));
        let mut cx = Context::<SsStm>::new();
        for (start, mode, expected) in [
            (2, 1, Err(Failure::Empty)),
            (3, 2, Err(Failure::Full)),
            (4, 3, Err(Failure::Limit)),
            (5, 4, Err(Failure::Stm(Fault::OutOfBounds))),
            (u64::MAX, 0, Err(Failure::Stm(Fault::Arithmetic))),
            (1u64 << 40, 0, Ok((3u64 << 40) + 3)),
            (0, 0, Ok(3)),
        ] {
            let mut model = Model::new(&m.store)
                .with_initial(vec![vec![U32(0)]])
                .unwrap();
            let mut meter = Meter::default();
            let args = [Value::U64(start), U32(mode)];
            let model_result = model.run_observed(&tx.args, &tx.code, &args, &mut meter);
            assert_eq!(
                model_result,
                expected.map(Value::U64).map_err(|e| match e {
                    Failure::Empty => ModelFailure::Empty,
                    Failure::Full => ModelFailure::Full,
                    Failure::Limit => ModelFailure::Limit,
                    Failure::Stm(f) => ModelFailure::Stm(f),
                    _ => unreachable!(),
                })
            );
            let k = meter.0;
            assert!(k <= rotate::K);
            for budget in [0, k - 1, k, k + 1, rotate::K - 1, rotate::K, rotate::K + 1] {
                for metered in [false, true] {
                    let db = Stm::<SsStm>::new().unwrap();
                    let call = rotate::bind(&db, start, mode).unwrap();
                    let report = if metered {
                        call.run_metered(&mut cx, policy(budget))
                    } else {
                        call.run(&mut cx, policy(budget))
                    };
                    let want = if budget < k {
                        Err(Failure::Stm(Fault::Budget))
                    } else {
                        expected
                    };
                    assert_eq!(report.result, want, "mode={mode} k={k} budget={budget}");
                    assert_eq!(db.into_values().cell, u32::from(want.is_ok()));
                }
            }
        }
    }
}

mod fixed {
    use super::*;
    fixture! {
        pub mod unrolled {
            pub shared { cell:u32=1 }
            pub transaction wide() -> u64 {
                local { n:u64=0u64 }
                for i in 0..32 { n=n+1u64; }
                n
            }
            pub transaction words() -> u32 {
                local { n:u32=0 }
                for i in 0..32 { n=n+read(cell); }
                n
            }
        }
    }

    #[test]
    fn forwarded_values_retain_wide_transfer_charges() {
        use unrolled::*;
        let m = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
        let tx = &m.transactions[0];
        let mut model = Model::new(&m.store)
            .with_initial(vec![vec![U32(1)]])
            .unwrap();
        let mut meter = Meter::default();
        assert_eq!(
            model.run_observed(&tx.args, &tx.code, &[], &mut meter),
            Ok(Value::U64(32))
        );
        assert_eq!(meter.0, 2 + 32 * 5 + 2);
        assert_eq!(wide::K, meter.0);
        let db = Stm::<SsStm>::new().unwrap();
        let mut cx = Context::<SsStm>::new();
        let call = wide::bind(&db).unwrap();
        assert_eq!(
            call.run(&mut cx, policy(wide::K - 1)).result,
            Err(Failure::Stm(Fault::Budget))
        );
        assert_eq!(call.run_metered(&mut cx, policy(wide::K)).result, Ok(32));
        assert_eq!(call.run(&mut cx, policy(wide::K)).result, Ok(32));
        assert_eq!(
            words::bind(&db)
                .unwrap()
                .run(&mut cx, policy(words::K))
                .result,
            Ok(32)
        );
    }
}
