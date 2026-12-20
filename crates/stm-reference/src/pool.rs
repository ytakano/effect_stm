//! Sequential semantics for the internal pool instructions. Use wide integer
//! arithmetic for layout, generation and reference encoding.
use crate::{Input, Scalar, Store};
use stm_ir::{Expression, Instruction, Level, PoolOperation, PoolPolicy, PoolStep::*, Value};
use stm_spi::Fault;

pub(super) struct Frame<'a> {
    pub initial_free: &'a mut Option<u32>,
    pub shortage: &'a mut Option<u32>,
    pub base: usize,
    pub worker: usize,
    pub policy: PoolPolicy,
    pub len: u32,
    pub links: u32,
    pub cells: u32,
    pub program: &'a stm_ir::VerifiedProgram,
    pub registers: &'a mut [Scalar],
    pub slots: &'a mut [usize],
    pub inputs: &'a [Input],
    pub payloads: &'a [Vec<Scalar>],
}

impl Frame<'_> {
    fn operand(&self, v: Value) -> u32 {
        crate::operand(v, self.inputs, self.registers, self.payloads).word()
    }

    pub fn execute(
        &mut self,
        op: Instruction,
        block: &PoolOperation,
        store: &mut impl Store,
        budget: &mut u32,
    ) -> Result<(), Fault> {
        let first_link = 1 + self.cells;
        let stride = u128::from(first_link) + u128::from(self.links);
        let dynamic = match self.program.arguments()[block.argument] {
            stm_ir::Argument::SegmentedPool(_, l, ..) => Some(l),
            _ => None,
        };
        let mut accessible = self.len;
        let mut free = 0;
        let first = self.base as u128 + if dynamic.is_some() { 13 } else { 2 };
        let management = if dynamic.is_some() {
            self.base as u128 + 2
        } else {
            first + stride * u128::from(self.len)
        };
        let at = |n: u128| usize::try_from(n).map_err(|_| Fault::OutOfBounds);
        let field = |id: u32, offset: u32| {
            let index = id.checked_sub(1).ok_or(Fault::InvalidRef)?;
            at(first + stride * u128::from(index) + u128::from(offset))
        };
        let radix = (self.len + 1).next_power_of_two();
        let lists = match self.policy {
            PoolPolicy::WorkerFreeList(s) => s,
            _ => 1,
        };
        let search = |distance: u32| {
            let start = (self.worker as u128 % u128::from(lists)) as u32;
            if distance < lists - start {
                start + distance
            } else {
                distance - (lists - start)
            }
        };
        let list_slot = |node: u32| {
            let index = node.checked_sub(1).ok_or(Fault::InvalidRef)?;
            at(management + u128::from(index % lists))
        };
        let valid_link = |node: u32, link: u32| {
            link == 0
                || (link <= self.len && link != node && link.abs_diff(node).is_multiple_of(lists))
        };
        let allocating = matches!(op, Instruction::Let(_, Expression::Alloc(_)));
        let mut selected = None;
        // The 31-bit maximum node count needs at most seven 5-bit levels.
        let mut words = [0u32; 7];
        let mut head = 0u32;
        let mut status = 0;
        let mut next = 0;
        let mut code = 0;
        // The position within an ancestor level is the leaf ordinal divided
        // by 32 once per level. Recompute it for each update, including free.
        let ordinal = |level: Level, head: u32, code: u32| {
            let number = if allocating { head } else { code % radix };
            (number - 1) / 32u32.pow(level.depth)
        };
        // A descending search starts at the unique top word. Each later
        // descent uses the previous nonzero choice as a one-based word ID.
        let descend = |level: Level, head: u32| {
            if level.bits <= 32 {
                Ok(0)
            } else {
                head.checked_sub(1).ok_or(Fault::InvalidRef)
            }
        };
        let mut steps = block.steps.iter().peekable();
        while let Some(&step) = steps.next() {
            if matches!(step, ReadLiveState | RequireLive) && code == 0 {
                continue;
            }
            *budget = budget.checked_sub(1).ok_or(Fault::Budget)?;
            store.instruction();
            match step {
                ReadValue(_) | WriteValue(_) | CheckBool(_) | Restore(_) | Encode(_)
                | EncodeHigh(_) => {
                    unreachable!("typed accesses follow the declaration in evaluate")
                }
                ListRead(distance) => {
                    head = store.read(at(management + u128::from(search(distance)))?)?;
                }
                ListCheck(distance) => {
                    if head != 0 {
                        if head > self.len || (head - 1) % lists != search(distance) {
                            return Err(Fault::InvalidRef);
                        }
                        while matches!(steps.peek(), Some(ListRead(_) | ListCheck(_))) {
                            steps.next();
                        }
                    } else if distance + 1 == lists {
                        return Err(Fault::WouldBlock);
                    }
                }
                ScanRead(index) => words[0] = store.read(at(management + u128::from(index))?)?,
                ScanCheck(index) => {
                    let left = self.len - index * 32;
                    if words[0].leading_zeros() + left.min(32) < 32 {
                        return Err(Fault::InvalidRef);
                    }
                    if words[0] != 0 {
                        selected = Some(index);
                        while matches!(steps.peek(), Some(ScanRead(_) | ScanCheck(_))) {
                            steps.next();
                        }
                    } else if left <= 32 {
                        return Err(Fault::WouldBlock);
                    }
                }
                ReadWord(level) => {
                    let index = if allocating {
                        descend(level, head)?
                    } else {
                        ordinal(level, head, code) / 32
                    };
                    words[level.depth as usize] = store.read(at(management
                        + u128::from(level.offset)
                        + u128::from(index))?)?;
                }
                CheckWord(level) => {
                    let word = words[level.depth as usize];
                    let index = if allocating {
                        descend(level, head)?
                    } else {
                        ordinal(level, head, code) / 32
                    };
                    let width = u64::from(index) * 32 + u64::from(u32::BITS - word.leading_zeros());
                    if width > u64::from(level.bits) {
                        return Err(Fault::InvalidRef);
                    }
                    if allocating {
                        if word == 0 {
                            return Err(if level.bits <= 32 {
                                Fault::WouldBlock
                            } else {
                                Fault::InvalidRef
                            });
                        }
                    } else if word & (1u32 << (ordinal(level, head, code) % 32)) != 0 {
                        return Err(Fault::InvalidRef);
                    }
                }
                PickBit(level) => {
                    let word = words[level.depth as usize];
                    let index = match selected.take() {
                        Some(index) => index,
                        None => descend(level, head)?,
                    };
                    let bit = (0..32)
                        .find(|&i| word & (1u32 << i) != 0)
                        .ok_or(Fault::InvalidRef)?;
                    head = index * 32 + bit + 1;
                }
                UpdateWord(level) => {
                    let word = words[level.depth as usize];
                    let position = ordinal(level, head, code);
                    let slot =
                        at(management + u128::from(level.offset) + u128::from(position / 32))?;
                    // CheckWord and PickBit establish the bit's previous value.
                    store.write(slot, word ^ (1u32 << (position % 32)))?;
                }
                Propagate(level) => {
                    let count = words[level.depth as usize].count_ones();
                    if count != u32::from(allocating) {
                        while matches!(
                            steps.peek(),
                            Some(ReadWord(_) | CheckWord(_) | UpdateWord(_) | Propagate(_))
                        ) {
                            steps.next();
                        }
                    }
                }
                ReadPublished => {
                    let k = store.read(self.base + 4)?;
                    let n = u64::from(k) * u64::from(dynamic.unwrap());
                    if n > u64::from(self.len) {
                        return Err(Fault::InvalidRef);
                    }
                    accessible = n as u32;
                }
                ReadFreeCount => {
                    free = store.read(self.base + 3)?;
                    if self.initial_free.is_none() {
                        *self.initial_free = Some(free);
                    }
                }
                CheckFreeCount => {
                    if free > accessible
                        || (free == 0) != (head == 0)
                        || (!allocating && free == accessible)
                    {
                        return Err(Fault::InvalidRef);
                    }
                    if allocating && free == 0 {
                        *self.shortage = Some(
                            u32::try_from(u64::from(self.initial_free.unwrap()) + 1)
                                .map_err(|_| Fault::Arithmetic)?,
                        );
                        return Err(Fault::WouldBlock);
                    }
                }
                WriteFreeCount => {
                    let n = if allocating {
                        free.checked_sub(1)
                    } else {
                        free.checked_add(1)
                    };
                    store.write(self.base + 3, n.ok_or(Fault::Arithmetic)?)?;
                }
                ReadHead => {
                    let slot = if allocating {
                        at(management)?
                    } else {
                        list_slot(code % radix)?
                    };
                    head = store.read(slot)?;
                }
                RequireCandidate => {
                    if head == 0 {
                        return Err(Fault::WouldBlock);
                    }
                    if head > accessible {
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
                ReadNext => next = store.read(field(head, first_link)?)?,
                CheckNext => {
                    if next > accessible
                        || !valid_link(head, next)
                        || (dynamic.is_some() && (next == 0) != (free == 1))
                    {
                        return Err(Fault::InvalidRef);
                    }
                }
                PopHead => store.write(list_slot(head)?, next)?,
                AdvanceGeneration => {
                    let Instruction::Let(dst, Expression::Alloc(_)) = op else {
                        unreachable!()
                    };
                    let generation = u64::from(status / 2) + 1;
                    code = u32::try_from(generation * u64::from(radix) + u64::from(head))
                        .map_err(|_| Fault::GenerationExhausted)?;
                    self.registers[dst] = Scalar::U32(code);
                }
                MarkUsed => store.write(field(head, 0)?, (code / radix) * 2 + 1)?,
                Clear(j) => store.write(field(head, 1 + j)?, 0)?,
                Decode {
                    reference,
                    nullable,
                } => {
                    code = self.operand(reference);
                    let id = code % radix;
                    if !(nullable && code == 0) && (id == 0 || id > accessible || code < radix) {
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
                    if head > accessible || !valid_link(code % radix, head) {
                        return Err(Fault::InvalidRef);
                    }
                }
                PushLink => store.write(field(code % radix, first_link)?, head)?,
                PushHead => store.write(list_slot(code % radix)?, code % radix)?,
                ResolveField => {
                    let (dst, offset) = match op {
                        Instruction::Let(dst, Expression::Field(_, _, link)) => {
                            (dst, link.map_or(1, |j| first_link + j))
                        }
                        Instruction::Let(dst, Expression::NodeValue(i, _, component)) => {
                            // A slot has no public scalar value. Keep its original
                            // reference here for the independent write check.
                            self.registers[dst] = Scalar::U32(code);
                            (
                                dst,
                                1 + crate::word_offset(self.program, i, component) as u32,
                            )
                        }
                        _ => unreachable!(),
                    };
                    self.slots[dst] = field(code % radix, offset)?;
                }
                ReadField => {
                    let Instruction::Let(dst, Expression::ReadAt(r)) = op else {
                        unreachable!()
                    };
                    self.registers[dst] = Scalar::U32(store.read(self.slots[r])?);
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
