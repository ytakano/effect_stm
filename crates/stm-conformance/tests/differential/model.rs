//! Reference-only mock. The logical sets themselves hold the tentative state.
use super::{Action, Event, History, N, Script, Trace};
use std::num::NonZeroU32;
use stm_ir::VerifiedProgram;
use stm_reference::{Input, Outcome, Output, Store};
use stm_spi::{ConflictReason, Fault};

struct Model<'a, const S: usize> {
    cells: [u32; S],
    steps: Vec<u32>,
    read_cap: usize,
    table_generation: Option<usize>,
    write_cap: usize,
    script: &'a Script,
    attempts: Vec<History>,
}

impl<const S: usize> Model<'_, S> {
    fn action(&self) -> Option<Action> {
        self.script
            .get(&(
                self.attempts.len(),
                self.attempts.last().unwrap().events.len(),
            ))
            .copied()
    }

    fn current(&mut self) -> &mut History {
        self.attempts.last_mut().unwrap()
    }

    fn observe(&mut self, slot: usize) -> Result<u32, Fault> {
        let action = self.action();
        if let Some(Action::Conflict(reason)) = action {
            return Err(Fault::Conflict(reason));
        }
        let shared = *self.cells.get(slot).ok_or(Fault::OutOfBounds)?;
        if let Some(&pending) = self.current().writes.get(&slot) {
            return Ok(pending);
        }
        let value = match action {
            Some(Action::Read(v)) => v,
            _ => shared,
        };
        if let Some(&previous) = self.current().reads.get(&slot) {
            if previous != value {
                return Err(Fault::Conflict(ConflictReason::Read));
            }
        } else if self.current().reads.len() >= self.read_cap {
            return Err(Fault::ReadFull);
        }
        self.current().reads.insert(slot, value);
        Ok(value)
    }
}

#[test]
fn scripted_read_respects_store_bounds_and_aborts_without_recording_a_slot() {
    let script = Script::from([((1, 1), Action::Read(42))]);
    let mut model = Model {
        cells: super::INITIAL,
        read_cap: 1,
        table_generation: None,
        write_cap: 1,
        script: &script,
        steps: Vec::new(),
        attempts: Vec::new(),
    };
    model.begin().unwrap();
    assert_eq!(model.read(N), Err(Fault::OutOfBounds));
    model.abort(Fault::OutOfBounds);
    assert!(model.current().reads.is_empty());
    assert_eq!(model.cells, super::INITIAL);
    model.begin().unwrap();
    assert_eq!(model.read(0), Ok(super::INITIAL[0]));
    model.commit().unwrap();
}

impl<const S: usize> Store for Model<'_, S> {
    fn instruction(&mut self) {
        *self.steps.last_mut().unwrap() += 1;
    }

    fn begin(&mut self) -> Result<(), Fault> {
        self.attempts.push(History::default());
        self.steps.push(0);
        let result = match self.action() {
            Some(Action::Conflict(reason)) => Err(Fault::Conflict(reason)),
            _ => Ok(()),
        };
        self.current().events.push(Event::Begin(result));
        result?;
        if let Some(slot) = self.table_generation
            && let Err(fault) = self.read(slot)
        {
            self.abort(fault);
            return Err(fault);
        }
        Ok(())
    }

    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        let result = self.observe(slot);
        self.current().events.push(Event::Read(slot, result));
        result
    }

    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        let result = if let Some(Action::Conflict(reason)) = self.action() {
            Err(Fault::Conflict(reason))
        } else if slot >= S {
            Err(Fault::OutOfBounds)
        } else if self.current().writes.len() == self.write_cap
            && !self.current().writes.contains_key(&slot)
        {
            Err(Fault::WriteFull)
        } else {
            self.current().writes.insert(slot, value);
            Ok(())
        };
        self.current()
            .events
            .push(Event::Write(slot, value, result));
        result
    }

    fn abort(&mut self, fault: Fault) {
        self.current().events.push(Event::Abort(Some(fault)));
    }

    fn commit(&mut self) -> Result<(), Fault> {
        let result = match self.action() {
            Some(Action::Conflict(reason)) => Err(Fault::Conflict(reason)),
            _ => {
                for (&i, &v) in &self.attempts.last().unwrap().writes {
                    self.cells[i] = v;
                }
                Ok(())
            }
        };
        self.current().events.push(Event::Commit(result));
        result
    }
}

pub(super) fn execute<const R: usize, const W: usize>(
    program: &VerifiedProgram,
    inputs: &[Input],
    case: &super::Case,
) -> Trace {
    counted::<R, W, N, u32>(program, inputs, case).0
}

pub(super) trait Evaluate: Sized + std::fmt::Debug + Eq + Clone {
    fn run(
        program: &VerifiedProgram,
        inputs: &[Input],
        store: &mut impl Store,
        limit: NonZeroU32,
        budget: u32,
    ) -> Outcome<Self>;
}

impl Evaluate for u32 {
    fn run(
        program: &VerifiedProgram,
        inputs: &[Input],
        store: &mut impl Store,
        limit: NonZeroU32,
        budget: u32,
    ) -> Outcome<Self> {
        stm_reference::run(program, inputs, store, limit, budget)
    }
}

impl Evaluate for Output {
    fn run(
        program: &VerifiedProgram,
        inputs: &[Input],
        store: &mut impl Store,
        limit: NonZeroU32,
        budget: u32,
    ) -> Outcome<Self> {
        stm_reference::run_typed(program, inputs, store, limit, budget).unwrap()
    }
}

pub(super) fn counted<const R: usize, const W: usize, const S: usize, T: Evaluate>(
    program: &VerifiedProgram,
    inputs: &[Input],
    case: &super::Case<S, impl std::fmt::Debug>,
) -> (Trace<S, T>, Vec<u32>) {
    let mut model = Model {
        cells: case.initial,
        read_cap: R,
        table_generation: None,
        write_cap: W,
        script: &case.script,
        steps: Vec::new(),
        attempts: Vec::new(),
    };
    let outcome = T::run(
        program,
        inputs,
        &mut model,
        case.limit.try_into().unwrap(),
        case.budget,
    );
    (
        Trace {
            attempts: model.attempts,
            cells: model.cells,
            outcome,
        },
        model.steps,
    )
}

pub(super) fn segmented<const R: usize, const W: usize, const S: usize>(
    program: &VerifiedProgram,
    inputs: &[Input],
    worker: usize,
    case: &super::Case<S, impl std::fmt::Debug>,
) -> (
    Vec<History>,
    stm_reference::SegmentedOutcome,
    [u32; S],
    Vec<u32>,
) {
    let mut model = Model {
        cells: case.initial,
        read_cap: R,
        table_generation: None,
        write_cap: W,
        script: &case.script,
        steps: Vec::new(),
        attempts: Vec::new(),
    };
    let Input::SegmentedPool { base, .. } = inputs[0] else {
        unreachable!()
    };
    model.table_generation = Some(base + 13);
    let outcome = stm_reference::run_segmented_for_worker(
        program,
        inputs,
        &mut model,
        case.limit.try_into().unwrap(),
        case.budget,
        worker,
    )
    .unwrap();
    (model.attempts, outcome, model.cells, model.steps)
}

#[path = "float_shared.rs"]
mod float_shared;
