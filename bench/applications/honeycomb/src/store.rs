//! One authoritative store per method. Only quiescent callers may take snapshots.
use crate::mesh::{Candidate, Dart, Outcome};
use honeycomb_core::stm::{TVar, abort, atomically_with_err};
use serde_json::{Value, json};
use std::{cell::Cell, sync::Mutex};

pub struct Response {
    pub result: Outcome,
    pub attempts: u32,
    pub conflicts: u32,
}

impl Response {
    pub fn once(result: Outcome) -> Self {
        Self {
            result,
            attempts: 1,
            conflicts: 0,
        }
    }
    pub fn fast(result: Outcome, attempts: u32) -> Self {
        Self {
            result,
            attempts,
            conflicts: attempts - 1,
        }
    }
}

pub trait Store: Sync {
    fn worker(&self) -> impl FnMut(Candidate, u32) -> Response + '_;
    fn snapshot(&self) -> Vec<Dart>;
    fn details(&self) -> Value {
        json!({})
    }
}

impl Store for Mutex<Vec<Dart>> {
    fn worker(&self) -> impl FnMut(Candidate, u32) -> Response + '_ {
        |c, _| Response::once(c.apply(&mut self.lock().unwrap()))
    }
    fn snapshot(&self) -> Vec<Dart> {
        self.lock().unwrap().clone()
    }
}

pub struct Fast(pub Vec<TVar<Dart>>);
impl Fast {
    pub fn new(input: &[Dart]) -> Self {
        Self(input.iter().copied().map(TVar::new).collect())
    }
}
impl Store for Fast {
    fn worker(&self) -> impl FnMut(Candidate, u32) -> Response + '_ {
        |c, stop| {
            let count = Cell::new(0);
            let result = atomically_with_err(|t| {
                count.set(count.get() + 1);
                let mut rows = [Dart::default(); 6];
                for (row, id) in rows.iter_mut().zip(c.ids) {
                    *row = self.0[id as usize].read(t)?;
                }
                if !c.current(&rows) {
                    return Ok(Outcome::Stale);
                }
                if !c.valid {
                    return Ok(Outcome::Geometry);
                }
                for (i, row) in rows.iter().enumerate().take(2) {
                    self.0[c.ids[i] as usize].write(t, Dart { surface: 0, ..*row })?;
                }
                if stop == 1 {
                    return abort(Outcome::Injected);
                }
                let output = match c.replaced(rows) {
                    Ok(rows) => rows,
                    Err(reason) => return abort(reason),
                };
                for (i, row) in rows.iter().enumerate().take(2) {
                    self.0[c.ids[i] as usize].write(
                        t,
                        Dart {
                            prev: 0,
                            next: 0,
                            surface: 0,
                            ..*row
                        },
                    )?;
                }
                if stop == 2 {
                    return abort(Outcome::Injected);
                }
                for i in [0, 5, 2, 1, 4, 3] {
                    self.0[c.ids[i] as usize].write(t, output[i])?;
                    if stop == 3 && i == 2 {
                        return abort(Outcome::Injected);
                    }
                }
                if stop == 4 {
                    return abort(Outcome::Injected);
                }
                Ok(Outcome::Changed)
            })
            .unwrap_or_else(|r| r);
            Response::fast(result, count.get())
        }
    }
    fn snapshot(&self) -> Vec<Dart> {
        self.0.iter().map(TVar::read_atomic).collect()
    }
}
