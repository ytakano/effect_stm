//! Sequential semantics for the internal pool instructions. Use wide integer
//! arithmetic for layout, generation and reference encoding.
use crate::{Input, Store};
use stm_ir::{Expression, Instruction, PoolOperation, PoolStep::*, Value};
use stm_spi::Fault;

pub(super) struct Frame<'a> {
    pub base: usize,
    pub len: u32,
    pub links: u32,
    pub registers: &'a mut [u32],
    pub slots: &'a mut [usize],
    pub inputs: &'a [Input],
}

impl Frame<'_> {
    fn operand(&self, v: Value) -> u32 {
        match v {
            Value::Constant(n) => n,
            Value::Register(i) => self.registers[i],
            Value::Scalar(i) => match self.inputs[i] {
                Input::Scalar(n) => n,
                _ => unreachable!(),
            },
        }
    }

    pub fn execute(
        &mut self,
        op: Instruction,
        block: &PoolOperation,
        store: &mut impl Store,
        budget: &mut u32,
    ) -> Result<(), Fault> {
        let stride = 2 + u128::from(self.links);
        let first = self.base as u128 + 2;
        let management = first + stride * u128::from(self.len);
        let at = |n: u128| usize::try_from(n).map_err(|_| Fault::OutOfBounds);
        let field = |id: u32, offset: u32| {
            let index = id.checked_sub(1).ok_or(Fault::InvalidRef)?;
            at(first + stride * u128::from(index) + u128::from(offset))
        };
        let radix = (self.len + 1).next_power_of_two();
        let mut head = 0;
        let mut status = 0;
        let mut next = 0;
        let mut code = 0;
        for &step in &block.steps {
            if matches!(step, ReadLiveState | RequireLive) && code == 0 {
                continue;
            }
            *budget = budget.checked_sub(1).ok_or(Fault::Budget)?;
            store.instruction();
            match step {
                ReadHead => head = store.read(at(management)?)?,
                RequireCandidate => {
                    if head == 0 {
                        return Err(Fault::WouldBlock);
                    }
                    if head > self.len {
                        return Err(Fault::InvalidRef);
                    }
                }
                ReadState => status = store.read(field(head, 0)?)?,
                ReadLiveState => status = store.read(field(code % radix, 0)?)?,
                RequireFree => {
                    if status % 2 == 1 || status / 2 > u32::MAX / radix {
                        return Err(Fault::InvalidRef);
                    }
                }
                ReadNext => next = store.read(field(head, 2)?)?,
                CheckNext => {
                    if next == head || next > self.len {
                        return Err(Fault::InvalidRef);
                    }
                }
                PopHead => store.write(at(management)?, next)?,
                AdvanceGeneration => {
                    let Instruction::Let(dst, Expression::Alloc(_)) = op else {
                        unreachable!()
                    };
                    let generation = u64::from(status / 2) + 1;
                    code = u32::try_from(generation * u64::from(radix) + u64::from(head))
                        .map_err(|_| Fault::GenerationExhausted)?;
                    self.registers[dst] = code;
                }
                MarkUsed => store.write(field(head, 0)?, (code / radix) * 2 + 1)?,
                Clear(j) => store.write(field(head, 1 + j)?, 0)?,
                Decode {
                    reference,
                    nullable,
                } => {
                    code = self.operand(reference);
                    let id = code % radix;
                    if !(nullable && code == 0) && (id == 0 || id > self.len || code < radix) {
                        return Err(Fault::InvalidRef);
                    }
                }
                RequireLive => {
                    if status % 2 == 0 || status / 2 != code / radix {
                        return Err(Fault::InvalidRef);
                    }
                }
                MarkFree => store.write(field(code % radix, 0)?, status - 1)?,
                CheckHead => {
                    if head == code % radix || head > self.len {
                        return Err(Fault::InvalidRef);
                    }
                }
                PushLink => store.write(field(code % radix, 2)?, head)?,
                PushHead => store.write(at(management)?, code % radix)?,
                ResolveField => {
                    let Instruction::Let(dst, Expression::Field(_, _, link)) = op else {
                        unreachable!()
                    };
                    self.slots[dst] = field(code % radix, link.map_or(1, |j| j + 2))?;
                }
                ReadField => {
                    let Instruction::Let(dst, Expression::ReadAt(r)) = op else {
                        unreachable!()
                    };
                    self.registers[dst] = store.read(self.slots[r])?;
                }
                WriteField => {
                    let Instruction::WriteAt(r, v) = op else {
                        unreachable!()
                    };
                    store.write(self.slots[r], self.operand(v))?;
                }
            }
        }
        Ok(())
    }
}
