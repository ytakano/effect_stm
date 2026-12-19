//! Handwritten model of one generated module, shared with the compile checks.

use ::stm::{Backend, Counters, Error, Fault};

pub struct Stm<B: Backend, const N: usize> {
    store: B::Store<N>,
}

pub struct TVar<'s, B: Backend, const N: usize> {
    owner: &'s Stm<B, N>,
    slot: usize,
}

pub struct Context<B: Backend, const R: usize, const W: usize> {
    scratch: B::Scratch<R, W>,
}

impl<B: Backend, const N: usize> Stm<B, N> {
    pub fn new(initial: [u32; N]) -> Self {
        Self {
            store: B::init(initial),
        }
    }

    pub fn tvar(&self, slot: usize) -> Result<TVar<'_, B, N>, Error> {
        if slot >= N {
            return Err(Error::OutOfBounds);
        }
        Ok(TVar { owner: self, slot })
    }

    pub fn into_values(self) -> [u32; N] {
        B::into_values(self.store)
    }

    fn begin<'a, const R: usize, const W: usize>(
        &'a self,
        cx: &'a mut Context<B, R, W>,
    ) -> Result<B::Tx<'a, N, R, W>, Fault> {
        B::begin(&self.store, &mut cx.scratch)
    }
}

impl<B: Backend, const R: usize, const W: usize> Context<B, R, W> {
    pub fn new() -> Self {
        Self {
            scratch: B::scratch(),
        }
    }

    pub fn take_counters(&mut self) -> Option<Counters> {
        B::take_counters(&mut self.scratch)
    }
}

pub mod add {
    use super::{Context, Stm, TVar};
    use ::core::ops::ControlFlow;
    use ::stm::{Attempt, AttemptState, Backend, Error, Fault, Policy, Report};

    pub struct Call<'s, B: Backend, const N: usize> {
        db: &'s Stm<B, N>,
        slot: usize,
        delta: u32,
    }

    pub fn bind<'s, B: Backend, const N: usize>(
        db: &'s Stm<B, N>,
        var: TVar<'s, B, N>,
        delta: u32,
    ) -> Result<Call<'s, B, N>, Error> {
        if !::core::ptr::eq(db, var.owner) {
            return Err(Error::ForeignStore);
        }
        Ok(Call {
            db,
            slot: var.slot,
            delta,
        })
    }

    impl<B: Backend, const N: usize> Call<'_, B, N> {
        pub fn run<const R: usize, const W: usize>(
            self,
            cx: &mut Context<B, R, W>,
            policy: Policy,
        ) -> Report<u32> {
            // Read, compare, branch, checked addition, write and return.
            if policy.instruction_budget() >= 6 {
                self.run_inner::<false, R, W>(cx, policy)
            } else {
                self.run_inner::<true, R, W>(cx, policy)
            }
        }

        fn run_inner<const METERED: bool, const R: usize, const W: usize>(
            self,
            cx: &mut Context<B, R, W>,
            policy: Policy,
        ) -> Report<u32> {
            let mut state = policy.start();
            loop {
                let outcome = match self.db.begin(cx) {
                    Err(fault) => Err(fault),
                    Ok(mut tx) => match self.body::<METERED>(&mut tx, &mut state) {
                        Ok(value) => tx.commit().map(|()| value),
                        Err(fault) => {
                            tx.abort();
                            Err(fault)
                        }
                    },
                };
                match state.finish(outcome) {
                    ControlFlow::Break(report) => return report,
                    ControlFlow::Continue(next) => state = next,
                }
            }
        }

        fn body<const METERED: bool>(
            &self,
            tx: &mut impl Attempt,
            state: &mut AttemptState,
        ) -> Result<u32, Fault> {
            if METERED {
                state.charge()?;
            }
            let current = tx.read(self.slot)?;
            if METERED {
                state.charge()?;
            }
            let unchanged = self.delta == 0;
            if METERED {
                state.charge()?;
            }
            if unchanged {
                if METERED {
                    state.charge()?;
                }
                return Ok(current);
            }
            if METERED {
                state.charge()?;
            }
            let next = u32::checked_add(current, self.delta).ok_or(Fault::Arithmetic)?;
            if METERED {
                state.charge()?;
            }
            tx.write(self.slot, next)?;
            if METERED {
                state.charge()?;
            }
            Ok(next)
        }
    }
}
