//! Public EffectSTM API and backend-independent retry policy.

#![no_std]
#![forbid(unsafe_code)]

use core::ops::ControlFlow;

pub use stm_spi::{self as spi, Attempt, Backend, ConflictReason, Counters, Fault};

/// A rejected input or the terminal failure of a request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    InvalidMaxAttempts,
    ForeignStore,
    OutOfBounds,
    RetryLimit { last: ConflictReason },
    Aborted(u32),
    WouldBlock,
    ReadFull,
    WriteFull,
    Arithmetic,
    Budget,
    VersionExhausted,
}

/// Outcome of a bound request. Only a successful commit yields a value.
#[must_use = "check the report's result to determine whether the transaction committed"]
#[derive(Debug, Eq, PartialEq)]
pub struct Report<T> {
    pub result: Result<T, Error>,
    /// All calls to `begin`, including failed starts.
    pub attempts: u32,
    /// All conflicts, including the one that exhausted the attempt limit.
    pub conflicts: u32,
}

/// Independent limits on calls to `begin` and instructions per attempt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Policy {
    max_attempts: u32,
    instruction_budget: u32,
}

impl Policy {
    /// The limit includes the initial attempt and must be positive.
    /// Each attempt starts with a budget of 256 TIR instructions.
    pub const fn max_attempts(limit: u32) -> Result<Self, Error> {
        if limit == 0 {
            return Err(Error::InvalidMaxAttempts);
        }
        Ok(Self {
            max_attempts: limit,
            instruction_budget: 256,
        })
    }

    /// A zero budget prevents even the first instruction from executing.
    #[must_use]
    pub const fn with_instruction_budget(mut self, budget: u32) -> Self {
        self.instruction_budget = budget;
        self
    }

    /// Generated code can omit charging if this covers its longest TIR path.
    pub const fn instruction_budget(self) -> u32 {
        self.instruction_budget
    }

    /// Starts accounting for a bound request before the first `begin`.
    pub const fn start(self) -> AttemptState {
        AttemptState {
            policy: self,
            conflicts: 0,
            remaining: self.instruction_budget,
        }
    }
}

/// Worker-local accounting for the private loop in a generated module.
#[derive(Debug)]
pub struct AttemptState {
    policy: Policy,
    conflicts: u32,
    remaining: u32,
}

impl AttemptState {
    /// Charge before each TIR instruction, including branches, exits and
    /// fallible operations. On failure abort without executing the instruction.
    #[inline]
    pub fn charge(&mut self) -> Result<(), Fault> {
        self.remaining = self.remaining.checked_sub(1).ok_or(Fault::Budget)?;
        Ok(())
    }

    /// Record one failed start, aborted body or commit outcome after cleanup.
    /// Pass `Ok` only after commit. On `Continue`, reuse the bound input with
    /// fresh locals, logs and the returned state's full instruction budget.
    pub fn finish<T>(mut self, outcome: Result<T, Fault>) -> ControlFlow<Report<T>, Self> {
        // All prior attempts conflicted. Continue requires conflicts < limit,
        // so counting this attempt is safe even for a limit of u32::MAX.
        let attempts = self.conflicts + 1;
        let result = match outcome {
            Ok(value) => Ok(value),
            Err(fault) => Err(match fault {
                Fault::Conflict(last) => {
                    self.conflicts = attempts;
                    if attempts < self.policy.max_attempts {
                        self.remaining = self.policy.instruction_budget;
                        return ControlFlow::Continue(self);
                    }
                    Error::RetryLimit { last }
                }
                Fault::Aborted(code) => Error::Aborted(code),
                Fault::WouldBlock => Error::WouldBlock,
                Fault::ReadFull => Error::ReadFull,
                Fault::WriteFull => Error::WriteFull,
                Fault::Arithmetic => Error::Arithmetic,
                Fault::Budget => Error::Budget,
                Fault::VersionExhausted => Error::VersionExhausted,
                Fault::OutOfBounds => Error::OutOfBounds,
            }),
        };
        ControlFlow::Break(Report {
            result,
            attempts,
            conflicts: self.conflicts,
        })
    }
}

#[cfg(test)]
mod tests;
