//! The logical interpreter computes operands and chooses branches. For this
//! scalar fixture each operation touches one word and costs one extra tick.
use super::{Image, initial, logged::Event};
use stm::{Fault, containers::Failure};
use stm_compiler::containers::Module;
use stm_ir::containers::{Method, Operation, Store};
use stm_reference::containers::{BranchEvent, Failure as Error, Model, Observer, Value};

type Writes = [Option<u32>; super::choices::CELLS];

struct Meter<'a> {
    remaining: u32,
    capacities: std::slice::Iter<'a, u32>,
    limits: (usize, usize),
    reads: Vec<usize>,
    writes: Writes,
    saved: Vec<Writes>,
    events: Vec<Event>,
}

fn count(writes: &Writes) -> usize {
    writes.iter().flatten().count()
}

impl Observer for Meter<'_> {
    fn tick(&mut self) -> Result<(), Error> {
        self.remaining = self
            .remaining
            .checked_sub(1)
            .ok_or(Error::Stm(Fault::Budget))?;
        Ok(())
    }

    fn branch(&mut self, event: BranchEvent) {
        use BranchEvent::*;
        match event {
            Enter => {
                self.saved.push(self.writes);
                // All nested entries in these fixtures are reached in preorder.
                let capacity = *self.capacities.next().unwrap() as usize;
                self.events.push(Event::Save(capacity, count(&self.writes)));
            }
            RestoreLeft | RestoreRight => {
                self.writes = *self.saved.last().unwrap();
                self.events.push(Event::Restore(count(&self.writes)));
                if event == RestoreRight {
                    self.saved.pop().unwrap();
                }
            }
            SelectLeft | SelectRight | Failure => {
                self.saved.pop().unwrap();
                if event != Failure {
                    self.events.push(Event::Select);
                }
            }
        }
    }

    fn operation(
        &mut self,
        _: &Store,
        op: Operation,
        args: &[&Value],
        result: &Result<Value, Error>,
    ) -> Result<(), Error> {
        self.tick()?;
        let i = op.field;
        match op.method {
            Method::Read => {
                if self.writes[i].is_none() && !self.reads.contains(&i) {
                    if self.reads.len() == self.limits.0 {
                        return Err(Error::Stm(Fault::ReadFull));
                    }
                    self.reads.push(i);
                }
                let value = match result.as_ref().unwrap() {
                    Value::U32(v) => *v,
                    Value::Bool(v) => u32::from(*v),
                    _ => unreachable!(),
                };
                self.events.push(Event::Read(i, value));
            }
            Method::Write => {
                if self.writes[i].is_none() && count(&self.writes) == self.limits.1 {
                    return Err(Error::Stm(Fault::WriteFull));
                }
                let Value::U32(value) = *args[0] else {
                    unreachable!()
                };
                self.writes[i] = Some(value);
                self.events.push(Event::Write(i, value));
            }
            _ => unreachable!(),
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Expected {
    pub result: Result<u32, Failure>,
    pub events: Vec<Event>,
    pub cells: Image,
}

pub fn run(
    module: &Module,
    name: &str,
    a: bool,
    input: &[Value],
    budget: u32,
    limits: (usize, usize),
) -> Expected {
    let tx = module.transactions.iter().find(|t| t.name == name).unwrap();
    let mut cells = initial(a);
    let mut values: Vec<_> = cells.iter().map(|&n| vec![Value::U32(n)]).collect();
    values[0] = vec![Value::Bool(a)];
    let mut model = Model::new(&module.store).with_initial(values).unwrap();
    let mut meter = Meter {
        remaining: budget,
        capacities: tx.branch_writes.iter(),
        limits,
        reads: vec![],
        writes: [None; super::choices::CELLS],
        saved: vec![],
        events: vec![Event::Begin],
    };
    let result = model.run_observed(&tx.args, &tx.code, input, &mut meter);
    assert!(meter.saved.is_empty());
    let n = count(&meter.writes);
    let result = match result {
        Ok(Value::U32(value)) => {
            meter.events.push(Event::Commit(meter.reads, n));
            for (cell, pending) in cells.iter_mut().zip(meter.writes) {
                if let Some(value) = pending {
                    *cell = value;
                }
            }
            Ok(value)
        }
        Err(Error::Stm(f)) => {
            meter.events.push(Event::Abort(meter.reads, n));
            Err(Failure::Stm(f))
        }
        other => panic!("unexpected scalar result {other:?}"),
    };
    Expected {
        result,
        events: meter.events,
        cells,
    }
}
