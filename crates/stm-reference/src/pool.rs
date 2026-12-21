//! Sequential semantics for the internal pool instructions. Use wide integer
//! arithmetic for layout, generation and reference encoding.
use crate::{Input, Scalar, Store};
use stm_ir::{Expression, Instruction, Level, PoolOperation, PoolPolicy, PoolStep::*, Value};
use stm_spi::Fault;

// Each word covers 32 nodes in the first band, 32² in the next, etc.
// Fixed pools use the full length for both arguments. A segmented pool
// reserves bands for the maximum depth in each individual segment.
fn bitmap_words(length: u128, limit: u32, hierarchical: bool) -> u128 {
    let mut width = 32;
    let mut total = length.div_ceil(width);
    while hierarchical && width < u128::from(limit) {
        width *= 32;
        total += length.div_ceil(width);
    }
    total
}

pub(super) fn fixed_management(len: u32, policy: PoolPolicy) -> u128 {
    use PoolPolicy::*;
    match policy {
        FreeList => 1,
        WorkerFreeList(lists) => u128::from(lists),
        Bitmap | HierarchicalBitmap => {
            bitmap_words(u128::from(len), len, policy == HierarchicalBitmap)
        }
        Indexed => unreachable!("indexed pools are always segmented"),
    }
}

// The address model is deliberately independent of the target and IR layout
// helpers. Every segment has room for the maximum number of words whose
// first represented node belongs to it, even when some bands remain empty.
#[derive(Clone, Copy)]
pub(super) struct Segments {
    length: u128,
    pub header: u128,
    pub padding: u128,
}

impl Segments {
    pub fn new(length: u32, limit: u32, policy: PoolPolicy) -> Self {
        use PoolPolicy::*;
        let length = u128::from(length);
        let extra = match policy {
            WorkerFreeList(lists) => u128::from(lists - 1),
            _ => 0,
        };
        let padding = match policy {
            Indexed => length,
            Bitmap | HierarchicalBitmap => {
                bitmap_words(length, limit, policy == HierarchicalBitmap)
            }
            FreeList | WorkerFreeList(_) => 0,
        };
        Self {
            length,
            header: 14 + extra,
            padding,
        }
    }

    // Locate word q by its first node. The residue counts nodes between
    // the segment start and that node. Each whole span contributes one
    // earlier word in that band.
    fn band(self, stride: u128, depth: u32, q: u32) -> u128 {
        let mut prior = 0;
        let mut span = 32;
        for _ in 0..depth {
            prior += self.length.div_ceil(span);
            span *= 32;
        }
        let start = u128::from(q) * span;
        self.tail(stride, start / self.length) + prior + start % self.length / span
    }

    fn tail(self, stride: u128, segment: u128) -> u128 {
        (segment + 1) * self.length * stride + segment * self.padding
    }
}

pub(super) struct Frame<'a> {
    pub initial_free: &'a mut Option<u32>,
    pub shortage: &'a mut Option<u32>,
    pub base: usize,
    pub worker: usize,
    pub policy: PoolPolicy,
    pub len: u32,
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
        let free_link = self.cells;
        let stride = 1 + u128::from(self.cells);
        let dynamic = match self.program.arguments()[block.argument] {
            stm_ir::Argument::SegmentedPool(_, l, ..) => Some(l),
            _ => None,
        };
        let mut accessible = self.len;
        let mut free = 0;
        let segments = dynamic.map(|l| Segments::new(l, self.len, self.policy));
        let first = self.base as u128 + segments.map_or(2, |s| s.header);
        let management = if dynamic.is_some() {
            self.base as u128 + 2
        } else {
            first + stride * u128::from(self.len)
        };
        let at = |n: u128| usize::try_from(n).map_err(|_| Fault::OutOfBounds);
        let field = |id: u32, offset: u32| {
            let index = id.checked_sub(1).ok_or(Fault::InvalidRef)?;
            let preceding = segments.map_or(0, |s| u128::from(index) / s.length * s.padding);
            at(first + preceding + stride * u128::from(index) + u128::from(offset))
        };
        let word_slot = |level: Option<Level>, index: u32| match segments {
            Some(s) => at(first + s.band(stride, level.map_or(0, |l| l.depth), index)),
            None => at(management + u128::from(level.map_or(0, |l| l.offset)) + u128::from(index)),
        };
        let allocating = matches!(op, Instruction::Let(_, Expression::Alloc(_)));
        let index_slot = |free: u32| {
            let s = segments.unwrap();
            let pos = u128::from(free - u32::from(allocating));
            at(first + s.tail(stride, pos / s.length) + pos % s.length)
        };
        let unavailable = if segments.is_some() {
            Fault::InvalidRef
        } else {
            Fault::WouldBlock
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
        let head_slot = |index: u32| {
            if segments.is_some() && index != 0 {
                at(self.base as u128 + 13 + u128::from(index))
            } else {
                at(management + u128::from(index))
            }
        };
        let list_slot = |node: u32| {
            let index = node.checked_sub(1).ok_or(Fault::InvalidRef)?;
            head_slot(index % lists)
        };
        let valid_link = |node: u32, link: u32| {
            link == 0
                || (link <= self.len && link != node && link.abs_diff(node).is_multiple_of(lists))
        };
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
                ReadValue(_) | WriteValue(_) | CheckBool(_) | CheckSmall(_) | Restore(_)
                | Encode(_) | EncodeHigh(_) | CheckRef(..) => {
                    unreachable!("typed accesses follow the declaration in evaluate")
                }
                ListRead(distance) => {
                    head = store.read(head_slot(search(distance))?)?;
                }
                ListCheck(distance) => {
                    if head != 0 {
                        if head > accessible || (head - 1) % lists != search(distance) {
                            return Err(Fault::InvalidRef);
                        }
                        while matches!(steps.peek(), Some(ListRead(_) | ListCheck(_))) {
                            steps.next();
                        }
                    } else if distance + 1 == lists {
                        return Err(unavailable);
                    }
                }
                ScanRead(index) => words[0] = store.read(word_slot(None, index)?)?,
                ScanCheck(index) => {
                    let left = accessible - index * 32;
                    if words[0].leading_zeros() + left.min(32) < 32 {
                        return Err(Fault::InvalidRef);
                    }
                    if words[0] != 0 {
                        selected = Some(index);
                        while matches!(steps.peek(), Some(ScanRead(_) | ScanCheck(_))) {
                            steps.next();
                        }
                    } else if left <= 32 {
                        return Err(unavailable);
                    }
                }
                ReadWord(level) => {
                    let index = if allocating {
                        descend(level, head)?
                    } else {
                        ordinal(level, head, code) / 32
                    };
                    words[level.depth as usize] = store.read(word_slot(Some(level), index)?)?;
                }
                CheckWord(level) => {
                    let word = words[level.depth as usize];
                    let index = if allocating {
                        descend(level, head)?
                    } else {
                        ordinal(level, head, code) / 32
                    };
                    let width = u64::from(index) * 32 + u64::from(u32::BITS - word.leading_zeros());
                    if width > u64::from(accessible.div_ceil(32u32.pow(level.depth))) {
                        return Err(Fault::InvalidRef);
                    }
                    if allocating {
                        if word == 0 {
                            return Err(if level.bits <= 32 {
                                unavailable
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
                    let slot = word_slot(Some(level), position / 32)?;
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
                ReadIndex => head = store.read(index_slot(free)?)?,
                CheckIndex => {
                    if head > accessible || (head != 0) != allocating {
                        return Err(Fault::InvalidRef);
                    }
                }
                WriteIndex => {
                    store.write(index_slot(free)?, if allocating { 0 } else { code % radix })?
                }
                CheckFreeCount | CheckCount => {
                    if free > accessible
                        || (step == CheckFreeCount && (free == 0) != (head == 0))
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
                ReadNext => next = store.read(field(head, free_link)?)?,
                CheckNext => {
                    if next > accessible
                        || !valid_link(head, next)
                        || (dynamic.is_some() && free == 1 && next != 0)
                        || (dynamic.is_some()
                            && self.policy == PoolPolicy::FreeList
                            && free > 1
                            && next == 0)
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
                    if head > accessible
                        || !valid_link(code % radix, head)
                        || (dynamic.is_some() && free == 0 && head != 0)
                    {
                        return Err(Fault::InvalidRef);
                    }
                }
                PushLink => store.write(field(code % radix, free_link)?, head)?,
                PushHead => store.write(list_slot(code % radix)?, code % radix)?,
                ResolveField => {
                    let (dst, offset) = match op {
                        Instruction::Let(dst, Expression::Field(i, _, field)) => (
                            dst,
                            field.map_or(1, |j| {
                                1 + crate::word_offset(self.program, i, Some(j as u8)) as u32
                            }),
                        ),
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
