//! Expand logical operations on the calibration example into its independent
//! eight-word layout. Reuse the physical history and scripted conflict model.
use super::{Model, Store};
use crate::{Action, Case, ConflictReason, Fault, Outcome, Script, Trace, aot};
use stm::{Error, Report, containers::Failure};
use stm_compiler::containers::Module;
use stm_ir::containers::{Method, Operation};
use stm_reference::containers::{Failure as RefError, Model as Logical, Observer, Value};
use stm_workloads::calibration::{self as api, Reading};

const INITIAL: [u32; 8] = [0, 1 << 31, 1 << 31, 0, 0, 0x3f80_0000, 0, 0x3fe0_0000];
const SIGNAL: u32 = 0xff80_0017;
const TOTAL: u64 = 0x7ff0_0000_0000_0001;

type Request = Case<8, (usize, u32)>;
type History = Trace<8, Value>;

fn value(x: u32, y: u64) -> Value {
    Value::Struct {
        id: 0,
        fields: vec![Value::F32Bits(x), Value::F64Bits(y)],
    }
}

fn bits(r: Reading) -> Value {
    value(r.signal.to_bits(), r.total.to_bits())
}

struct Meter<'a, 'b> {
    physical: &'a mut Model<'b, 8>,
    budget: u32,
}

impl Observer for Meter<'_, '_> {
    fn tick(&mut self) -> Result<(), RefError> {
        self.budget = self
            .budget
            .checked_sub(1)
            .ok_or(RefError::Stm(Fault::Budget))?;
        Ok(())
    }

    fn operation(
        &mut self,
        _: &stm_ir::containers::Store,
        op: Operation,
        args: &[&Value],
        logical: &Result<Value, RefError>,
    ) -> Result<(), RefError> {
        use Method::{Read, ReadField, Write, WriteField};
        let base = match op.field {
            0 => 0,
            1 => {
                let Value::U32(index) = args[0] else { panic!() };
                2 + *index as usize * 3
                    + usize::from(matches!(op.method, ReadField(1) | WriteField(1)))
            }
            _ => unreachable!(),
        };
        let write = matches!(op.method, Write | WriteField(_));
        let data = if write {
            *args.last().unwrap()
        } else {
            assert!(matches!(op.method, Read | ReadField(_)));
            logical.as_ref().unwrap()
        };
        let words = match data {
            Value::F32Bits(x) => vec![*x],
            Value::F64Bits(y) => {
                // The call step pays for one encode or decode. A standalone
                // f64 encode also prepares the upper word before any writes.
                if write {
                    self.tick()?;
                }
                vec![*y as u32, (*y >> 32) as u32]
            }
            Value::Struct { id: 0, fields } => {
                let [Value::F32Bits(x), Value::F64Bits(y)] = fields[..] else {
                    panic!()
                };
                vec![x, y as u32, (y >> 32) as u32]
            }
            _ => unreachable!(),
        };
        for (i, word) in words.into_iter().enumerate() {
            self.tick()?;
            if write {
                self.physical.write(base + i, word).map_err(RefError::Stm)?;
            } else {
                assert_eq!(self.physical.read(base + i).map_err(RefError::Stm)?, word);
            }
        }
        Ok(())
    }
}

fn reference<const R: usize, const W: usize>(m: &Module, case: &Request) -> History {
    let (n, index) = case.request;
    let tx = &m.transactions[n];
    let initial = Logical::new(&m.store)
        .with_initial(vec![
            vec![Value::F64Bits(1 << 63)],
            vec![value(1 << 31, 0), value(0x3f80_0000, 0x3fe0_0000_0000_0000)],
        ])
        .unwrap();
    let input = [
        Value::U32(index),
        Value::F32Bits(SIGNAL),
        Value::F64Bits(TOTAL),
    ];
    let mut db = Model {
        cells: case.initial,
        read_cap: R,
        write_cap: W,
        table_generation: None,
        script: &case.script,
        steps: vec![],
        attempts: vec![],
    };
    let mut conflicts = 0;
    let outcome = loop {
        let result = db.begin().and_then(|()| {
            let r = initial.clone().run_observed(
                &tx.args,
                &tx.code,
                &input,
                &mut Meter {
                    physical: &mut db,
                    budget: case.budget,
                },
            );
            match r {
                Ok(v) => db.commit().map(|()| v),
                Err(RefError::Stm(f)) => {
                    db.abort(f);
                    Err(f)
                }
                Err(e) => panic!("{e:?}"),
            }
        });
        let attempts = db.attempts.len() as u32;
        if matches!(result, Err(Fault::Conflict(_))) {
            conflicts += 1;
            if attempts < case.limit {
                continue;
            }
        }
        break Outcome {
            result,
            attempts,
            conflicts,
        };
    };
    Trace {
        attempts: db.attempts,
        cells: db.cells,
        outcome,
    }
}

fn actual<const R: usize, const W: usize>(case: &Request, metered: bool) -> History {
    let (n, i) = case.request;
    aot::capture(case, |policy| {
        let db = api::Stm::<aot::Mock>::new().unwrap();
        let mut cx = api::Context::<_, R, W>::new();
        macro_rules! invoke {
            ($name:ident) => {{
                let call = api::$name::bind(&db, i, f32::from_bits(SIGNAL), f64::from_bits(TOTAL))
                    .unwrap();
                if metered {
                    call.run_metered(&mut cx, policy)
                } else {
                    call.run(&mut cx, policy)
                }
            }};
        }
        let r = if n == 0 {
            invoke!(record)
        } else {
            invoke!(correct)
        };
        let report = Report {
            attempts: r.attempts,
            conflicts: r.conflicts,
            result: r.result.map(bits).map_err(|e| match e {
                Failure::RetryLimit { last } => Error::RetryLimit { last },
                Failure::Stm(Fault::Budget) => Error::Budget,
                Failure::Stm(Fault::ReadFull) => Error::ReadFull,
                Failure::Stm(Fault::WriteFull) => Error::WriteFull,
                Failure::Stm(Fault::OutOfBounds) => Error::OutOfBounds,
                _ => panic!("{e:?}"),
            }),
        };
        let values = db.into_values();
        let prev = values.previous.to_bits();
        let mut cells = [0; 8];
        cells[..2].copy_from_slice(&[prev as u32, (prev >> 32) as u32]);
        for (dst, row) in cells[2..]
            .as_chunks_mut::<3>()
            .0
            .iter_mut()
            .zip(values.samples)
        {
            let y = row.total.to_bits();
            dst.copy_from_slice(&[row.signal.to_bits(), y as u32, (y >> 32) as u32]);
        }
        (report, cells)
    })
}

fn sweep<const R: usize, const W: usize>(m: &Module, n: usize, i: u32, want: Result<Value, Fault>) {
    let k = m.transactions[n].bounds.ticks;
    let mut case = Case::new(INITIAL, (n, i));
    case.budget = k;
    let full = reference::<R, W>(m, &case);
    assert_eq!(full.outcome.result, want);
    for (pos, event) in full.attempts[0].events.iter().enumerate() {
        use crate::Event::*;
        let reason = match event {
            Begin(_) => ConflictReason::Begin,
            Read(..) => ConflictReason::Read,
            Write(..) => ConflictReason::WriteLock,
            Commit(_) => ConflictReason::Validation,
            Abort(_) => continue,
        };
        for limit in [0, 1, 2] {
            // Limit zero here selects the baseline with no injected conflict.
            if limit == 0 && pos != 0 {
                continue;
            }
            case.limit = limit.max(1);
            case.script = if limit == 0 {
                Script::new()
            } else {
                Script::from([((1, pos), Action::Conflict(reason))])
            };
            for budget in 0..=k + 1 {
                case.budget = budget;
                let expected = reference::<R, W>(m, &case);
                for metered in [false, true] {
                    assert_eq!(
                        actual::<R, W>(&case, metered),
                        expected,
                        "{case:?} metered={metered}"
                    );
                }
                if expected.outcome.result.is_err() {
                    assert_eq!(expected.cells, INITIAL);
                }
                if limit == 0 && want.is_ok() && budget < k {
                    assert_eq!(expected.outcome.result, Err(Fault::Budget));
                }
                if limit == 2 && budget >= k {
                    assert_eq!(
                        (expected.outcome.attempts, expected.outcome.conflicts),
                        (2, 1)
                    );
                    assert_eq!(expected.attempts[1], full.attempts[0]);
                    assert_eq!(expected.cells, full.cells);
                }
            }
        }
    }
}

#[test]
fn projected_and_complete_shared_values_match_every_word_and_budget() {
    let code: syn::Macro =
        syn::parse_str(include_str!("../../../stm-workloads/src/calibration.rs")).unwrap();
    let m = stm_compiler::containers::compile(code.tokens).unwrap();
    assert_eq!(api::CELLS, INITIAL.len());
    let expected = [
        (
            api::record::PROGRAM_HASH,
            api::record::K,
            api::record::READ_BOUND,
            api::record::WRITE_BOUND,
            api::record::TEMP_WORDS,
        ),
        (
            api::correct::PROGRAM_HASH,
            api::correct::K,
            api::correct::READ_BOUND,
            api::correct::WRITE_BOUND,
            api::correct::TEMP_WORDS,
        ),
    ];
    for (i, (hash, k, r, w, temp)) in expected.into_iter().enumerate() {
        let t = &m.transactions[i];
        assert_eq!(
            (
                t.program_hash(&m.store),
                t.bounds.ticks,
                t.bounds.reads,
                t.bounds.writes,
                t.bounds.temp_words
            ),
            (hash, k, r, w, temp)
        );
        assert_eq!((k, r, w, temp), [(22, 5, 5, 80), (21, 6, 3, 89)][i]);
    }
    sweep::<2, 5>(&m, 0, 1, Ok(value(SIGNAL, TOTAL)));
    sweep::<1, 5>(&m, 0, 1, Err(Fault::ReadFull));
    sweep::<2, 2>(&m, 0, 1, Err(Fault::WriteFull));
    sweep::<2, 4>(&m, 0, 1, Err(Fault::WriteFull));
    sweep::<2, 5>(&m, 0, 2, Err(Fault::OutOfBounds));
    sweep::<3, 3>(&m, 1, 0, Ok(value(0x7fc0_0000, 0x7ff8_0000_0000_0000)));
    sweep::<2, 3>(&m, 1, 0, Err(Fault::ReadFull));
    sweep::<3, 2>(&m, 1, 0, Err(Fault::WriteFull));
}
