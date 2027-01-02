//! Verification of complete, store-bound shared transactions. The source
//! builder is not trusted to supply register types, provenance or path costs.
use super::*;
use crate::{MAX_INSTRUCTIONS, MAX_REGISTERS, MAX_SCALARS, Values};

/// The parser and the verifier track the same constant array indices.
/// A record may have both known and input-dependent fields.
#[derive(Clone, Default, Debug)]
pub enum ConstantValue {
    #[default]
    Unknown,
    Integer(i128),
    Record(Vec<Option<i128>>),
}

impl ConstantValue {
    pub fn integer(&self) -> Option<i128> {
        match self {
            Self::Integer(n) => Some(*n),
            _ => None,
        }
    }

    pub fn infer(step: &Step, defs: &Definitions, types: &[Ty], registers: &[Self]) -> Self {
        let get = |i: usize| registers.get(i)?.integer();
        let number = match step {
            Step::Construct {
                ty: Ty::Value(Type::Struct(_)) | Ty::Node(..),
                fields,
                ..
            } => {
                return Self::Record(fields.iter().copied().map(get).collect());
            }
            Step::Project(i, name) => {
                let (
                    Some(Ty::Value(Type::Struct(id)) | Ty::Node(_, id)),
                    Some(Self::Record(fields)),
                ) = (types.get(*i), registers.get(*i))
                else {
                    return Self::Unknown;
                };
                defs.structure(*id)
                    .and_then(|d| d.fields.iter().position(|(field, _)| field == name))
                    .and_then(|pos| fields.get(pos).copied().flatten())
            }
            _ => fold_integer(step, types, get),
        };
        number.map_or(Self::Unknown, Self::Integer)
    }

    /// Only straight-line helpers have an unambiguous final return here.
    /// Control-flow joins keep their dynamic checks.
    pub fn returned(code: &[Step], registers: &[Self]) -> Self {
        if let Some((Step::Return(i), body)) = code.split_last()
            && !body.iter().any(|s| {
                matches!(
                    s,
                    Step::If { .. } | Step::Match { .. } | Step::Repeat { .. }
                )
            })
        {
            return registers.get(*i).cloned().unwrap_or_default();
        }
        Self::Unknown
    }
}

// Overflow and invalid casts stay executable faults in their own branch.
fn fold_integer(step: &Step, types: &[Ty], get: impl Fn(usize) -> Option<i128>) -> Option<i128> {
    use Binary::*;
    let (lhs, ty) = match *step {
        Step::Literal(Value::U8(n)) => return Some(n.into()),
        Step::Literal(Value::I8(n)) => return Some(n.into()),
        Step::Literal(Value::U16(n)) => return Some(n.into()),
        Step::Literal(Value::I16(n)) => return Some(n.into()),
        Step::Literal(Value::Constant(n)) => return Some(n.into()),
        Step::Literal(Value::U64(n)) => return Some(n.into()),
        Step::Literal(Value::I32(n)) => return Some(n.into()),
        Step::Literal(Value::I64(n)) => return Some(n.into()),
        Step::Cast(r, t) => (r, t),
        Step::Neg(r) | Step::Not(r) | Step::Binary(_, r, _) => (r, *types.get(r)?),
        _ => return None,
    };
    // Use the operand width even for intermediate results. In particular,
    // signed MIN % -1 fails and shifts truncate to the left operand width.
    macro_rules! evaluate {
        ($t:ty) => {{
            let a = <$t>::try_from(get(lhs)?).ok()?;
            let value = match *step {
                Step::Cast(..) => a,
                Step::Not(_) => !a,
                Step::Neg(_) => a.checked_neg()?,
                Step::Binary(Shl, _, r) => a.checked_shl(u32::try_from(get(r)?).ok()?)?,
                Step::Binary(Shr, _, r) => a.checked_shr(u32::try_from(get(r)?).ok()?)?,
                Step::Binary(op, _, r) => {
                    let b = <$t>::try_from(get(r)?).ok()?;
                    match op {
                        Add => a.checked_add(b)?,
                        Sub => a.checked_sub(b)?,
                        Mul => a.checked_mul(b)?,
                        Div => a.checked_div(b)?,
                        Rem => a.checked_rem(b)?,
                        BitAnd => a & b,
                        BitOr => a | b,
                        BitXor => a ^ b,
                        _ => return None,
                    }
                }
                _ => return None,
            };
            Some(i128::from(value))
        }};
    }
    match ty {
        Ty::Value(Type::U8) => evaluate!(u8),
        Ty::Value(Type::I8) => evaluate!(i8),
        Ty::Value(Type::U16) => evaluate!(u16),
        Ty::Value(Type::I16) => evaluate!(i16),
        Ty::Value(Type::U32) => evaluate!(u32),
        Ty::Value(Type::U64) => evaluate!(u64),
        Ty::Value(Type::I32) => evaluate!(i32),
        Ty::Value(Type::I64) => evaluate!(i64),
        _ => None,
    }
}

/// Conservative 32-bit words for a saved slice, three usize layout fields,
/// per-segment count and optional initial free count, including 64-bit padding.
/// The backing array of saved write values is accounted for separately.
pub const BRANCH_FRAME_WORDS: u32 = 14;

/// Per-instruction metadata follows emission order, including unreachable
/// code. Visit alternatives left first and match arms in tag order.
#[derive(Debug)]
pub struct Emission {
    pub bounds: Bounds,
    pub local_words: u32,
    pub arithmetic: Vec<Ty>,
    /// One entry per OrElse, before its nested alternatives.
    pub branch_writes: Vec<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerificationError {
    Invalid,
    /// Requested temporary words before enforcing the array transaction cap.
    ArrayTempWords(u32),
}

// Keep savepoints in emission order. Their sizes can only be finalized
// after computing how many writes precede the last iteration of a loop.
struct Savepoint {
    parent: Option<usize>,
    writes: Option<u32>,
    local_words: u32,
}

struct Verifier<'a> {
    store: &'a Store,
    placement: Placement,
    locals: &'a [Local],
    value_locals: Vec<Ty>,
    values: Values,
    types: Vec<Ty>,
    // Inlined parameters alias caller registers. Linked records are never
    // parameters, even when their fields would be legal parameters.
    function_base: usize,
    constants: Vec<ConstantValue>,
    instructions: usize,
    components: usize,
    register_words: u32,
    uses_arrays: bool,
    // Record consumption even on paths whose writes will be discarded.
    stops: Path,
    retries: Path,
    cells: u32,
    loop_depth: usize,
    active: Option<usize>,
    savepoints: Vec<Savepoint>,
    arithmetic: Vec<Ty>,
}

// None denotes no reachable path. Even an always-aborting helper may occur
// in an expression. Verify its remaining syntax without charging the suffix.
#[derive(Default, Clone, Copy)]
struct Path(Option<Bounds>);

impl Path {
    fn transfer(&mut self, ty: Ty, defs: &Definitions) -> Option<()> {
        self.append(Bounds {
            ticks: ty.transfer_ticks(defs)?,
            ..Bounds::default()
        })
    }

    fn append(&mut self, cost: Bounds) -> Option<()> {
        if let Some(bounds) = &mut self.0 {
            bounds.append(cost)?;
        }
        Some(())
    }

    fn include_path(&mut self, other: Self) {
        if let Some(cost) = other.0 {
            self.0.get_or_insert_default().include_path(cost);
        }
    }
}

#[derive(Default)]
struct Frame {
    // None bars a return across an alternative, including in if/match.
    output: Option<Ty>,
    returns: Path,
    // Only an iteration can receive breaks. Functions and alternatives
    // start a new frame, so neither can break out of its caller's loop.
    breaks: Option<Path>,
    constant: ConstantValue,
}

enum Scope {
    Function,
    Branch,
    Arm(Option<Ty>),
    Iteration,
}

enum Flow {
    Exit,
    Continue(Path),
}

impl Store {
    /// A helper can carry references to declared pools. Whole linked records
    /// stay in expressions, and neither type crosses a transaction boundary.
    fn signature_type(&self, ty: Ty, helper: bool) -> bool {
        match ty {
            Ty::Ref(p) => {
                helper
                    && self
                        .fields
                        .get(p)
                        .is_some_and(|f| matches!(f.kind, Kind::Pool(..)))
            }
            Ty::Node(..) | Ty::Unit => false,
            _ => ty.words(&self.definitions).is_some(),
        }
    }

    /// Check the whole shared transaction and compute the upper bounds used
    /// for code generation. Parameters must form the initial ordered prefix.
    pub fn verify_shared(&self, args: &[Ty], output: Ty, code: &[Step]) -> Option<Bounds> {
        self.shared_layout()?;
        self.verify_with_types(args, output, code)
            .map(|(bounds, _)| bounds)
    }

    /// Check a shared or explicit transaction. Return bounds and the
    /// result types of Neg and Binary in emission order, including nested
    /// blocks and match arms in declaration order. Register numbers alone
    /// are ambiguous because different branches reuse local indices.
    pub fn verify_with_types(
        &self,
        args: &[Ty],
        output: Ty,
        code: &[Step],
    ) -> Option<(Bounds, Vec<Ty>)> {
        let checked = self.verify_for_emission(args, output, code)?;
        Some((checked.bounds, checked.arithmetic))
    }

    /// Verify the whole program and derive all code generation metadata.
    pub fn verify_for_emission(&self, args: &[Ty], output: Ty, code: &[Step]) -> Option<Emission> {
        self.check_for_emission(args, output, code).ok()
    }

    /// Report the requested temporary footprint for source-level diagnostics.
    pub fn check_for_emission(
        &self,
        args: &[Ty],
        output: Ty,
        code: &[Step],
    ) -> Result<Emission, VerificationError> {
        self.check(args, output, code, Placement::Final)
    }

    /// Validate a helper even if it will never be inlined. No index is
    /// required yet, and no bounds or emission metadata are returned.
    pub fn check_logical(
        &self,
        args: &[Ty],
        output: Ty,
        code: &[Step],
    ) -> Result<(), VerificationError> {
        self.check(args, output, code, Placement::Logical).map(drop)
    }

    fn check(
        &self,
        args: &[Ty],
        output: Ty,
        code: &[Step],
        placement: Placement,
    ) -> Result<Emission, VerificationError> {
        let (emission, uses_arrays) = self
            .analyze(args, output, code, placement)
            .ok_or(VerificationError::Invalid)?;
        let words = emission.bounds.temp_words;
        if uses_arrays && words > MAX_ARRAY_TEMP_WORDS {
            return Err(VerificationError::ArrayTempWords(words));
        }
        Ok(emission)
    }

    fn analyze(
        &self,
        args: &[Ty],
        output: Ty,
        code: &[Step],
        placement: Placement,
    ) -> Option<(Emission, bool)> {
        if args.len() > MAX_SCALARS || code.len() > MAX_INSTRUCTIONS {
            return None;
        }
        let cells = if self.shared_layout().is_some() && self.layout.1 == 0 {
            self.layout.0
        } else {
            shared::pool_words(self.layout)?
        };
        let mut v = Verifier {
            store: self,
            placement,
            locals: &[],
            value_locals: Vec::new(),
            values: Values {
                definitions: self.definitions.clone(),
                ..Values::default()
            },
            types: Vec::new(),
            function_base: 0,
            constants: Vec::new(),
            instructions: args.len(),
            components: 0,
            register_words: 0,
            uses_arrays: false,
            stops: Path::default(),
            retries: Path::default(),
            cells,
            loop_depth: 0,
            active: None,
            savepoints: Vec::new(),
            arithmetic: Vec::new(),
        };
        let mut param_ticks = 0u32;
        for (i, &ty) in args.iter().enumerate() {
            if !self.signature_type(ty, matches!(placement, Placement::Logical))
                || !matches!(code.get(i),Some(Step::Param(p)) if *p==i)
            {
                return None;
            }
            v.push(&code[i], ty, None)?;
            if matches!(ty, Ty::Array(..)) {
                param_ticks = param_ticks.checked_add(ty.array_words(self.definitions())?)?;
            }
            if v.components > MAX_SCALARS {
                return None;
            }
        }
        v.components = 0;
        let mut body = &code[args.len()..];
        let mut local = LocalLayout::default();
        if let Some((Step::LocalDecl(declarations), rest)) = body.split_first() {
            self.shared_layout()?;
            local = LocalLayout::checked(declarations, self.definitions())?;
            v.locals = declarations;
            v.instructions += 1;
            v.push(&body[0], Ty::Unit, None)?;
            body = rest;
        }
        let start = Path(Some(Bounds {
            ticks: local.ticks.checked_add(param_ticks)?,
            reads: u32::from(self.shared_layout().is_none_or(|l| l.growable.is_some())),
            ..Bounds::default()
        }));
        let mut paths = v.function(body, output, start, 0)?.returns;
        // Scratch containers cannot be rolled back, even across an inlined call.
        if !v.locals.is_empty() && !v.savepoints.is_empty() {
            return None;
        }
        paths.include_path(v.stops);
        let mut bounds = paths.0?;
        bounds.reads = bounds.reads.min(cells);
        bounds.writes = bounds.writes.min(cells);
        let mut saved = Vec::<u32>::new();
        let mut branch_writes = Vec::new();
        for frame in v.savepoints {
            branch_writes.push(frame.writes.unwrap_or(0));
            let outer = frame.parent.map_or(0, |i| saved[i]);
            saved.push(match frame.writes {
                Some(writes) => outer
                    .checked_add(BRANCH_FRAME_WORDS)?
                    .checked_add(writes)?
                    .checked_add(frame.local_words)?,
                None => 0,
            });
        }
        bounds.temp_words = bounds
            .temp_words
            .checked_add(v.register_words)?
            // The transaction result can coexist with its source register.
            // Nested results already have Inline/Match/OrElse registers.
            .checked_add(output.array_words(self.definitions()).unwrap_or(0))?
            .checked_add(local.temp_words)?
            .checked_add(saved.into_iter().max().unwrap_or(0))?;
        Some((
            Emission {
                local_words: local.words,
                bounds,
                arithmetic: v.arithmetic,
                branch_writes,
            },
            v.uses_arrays,
        ))
    }
}

fn integer(ty: Ty) -> bool {
    matches!(ty,Ty::Value(t) if t.is_integer())
}

impl Verifier<'_> {
    fn push(&mut self, step: &Step, ty: Ty, inline: Option<ConstantValue>) -> Option<()> {
        // An initializer occupies mutable storage but has no SSA result.
        // The source and every later immutable snapshot are charged separately.
        let storage = match *step {
            Step::LocalInit { ty, .. } => ty,
            _ => ty,
        };
        let words = storage.words(&self.store.definitions)?;
        if matches!(storage, Ty::Array(..)) {
            self.store.shared_layout()?;
            self.uses_arrays = true;
        }
        self.register_words = self.register_words.checked_add(words)?;
        if self.store.shared_layout().is_none() || !matches!(step, Step::Literal(_)) {
            self.components += match storage {
                Ty::Value(t) => self.values.width(t)?,
                Ty::Node(pool, id) => {
                    if self.store.node_target(pool, None)?.0 != storage {
                        return None;
                    }
                    self.store.definitions.structure(id)?.fields.len()
                }
                Ty::Ref(_) | Ty::Array(..) | Ty::FixedStr(_) | Ty::SymbolId => 1,
                Ty::Unit => 0,
            };
            if self.components > MAX_REGISTERS {
                return None;
            }
        }
        let value = inline.unwrap_or_else(|| {
            ConstantValue::infer(step, self.store.definitions(), &self.types, &self.constants)
        });
        self.constants.push(value);
        // An index register is internal. Only its matching array call may
        // consume it, even though its emitted representation is a u32.
        self.types.push(if matches!(step, Step::Index { .. }) {
            Ty::Unit
        } else {
            ty
        });
        Some(())
    }

    fn reg(&self, i: usize) -> Option<Ty> {
        match *self.types.get(i)? {
            Ty::Unit => None,
            Ty::Node(..) if i < self.function_base => None,
            ty => Some(ty),
        }
    }

    fn expect(&self, i: usize, ty: Ty) -> Option<()> {
        (self.reg(i)? == ty).then_some(())
    }

    fn check_index(&self, index: usize, capacity: u32) -> Option<()> {
        self.expect(index, WORD)?;
        if let Some(i) = self.constants.get(index)?.integer()
            && !(0..i128::from(capacity)).contains(&i)
        {
            return None;
        }
        Some(())
    }

    fn function(&mut self, body: &[Step], output: Ty, start: Path, depth: usize) -> Option<Frame> {
        if matches!(output, Ty::Array(..)) {
            self.store.shared_layout()?;
            self.uses_arrays = true;
        }
        if !self.store.signature_type(
            output,
            depth > 0 || matches!(self.placement, Placement::Logical),
        ) {
            return None;
        }
        let mut frame = Frame {
            output: Some(output),
            ..Frame::default()
        };
        self.block(body, start, &mut frame, Scope::Function, depth)?;
        Some(frame)
    }

    fn or_else(
        &mut self,
        left: &[Step],
        right: &[Step],
        output: Option<Ty>,
        mut entry: Path,
        depth: usize,
    ) -> Option<Flow> {
        self.store.shared_layout()?;
        // Save whole values once, including those changed only on the right.
        // Reserve both possible restorations before entering either arm.
        let mut local_words = 0u32;
        if !self.value_locals.is_empty() {
            let mut modified = written_locals(left);
            modified.extend(written_locals(right));
            for id in modified {
                if let Some(ty) = self.value_locals.get(id) {
                    local_words = local_words.checked_add(ty.words(self.store.definitions())?)?;
                }
            }
            entry.append(Bounds {
                ticks: local_words.checked_mul(3)?,
                ..Bounds::default()
            })?;
        }
        let parent = self.active.replace(self.savepoints.len());
        let writes = entry.0.map(|b| b.writes.min(self.cells));
        self.savepoints.push(Savepoint {
            parent,
            writes,
            local_words,
        });

        // A helper installs its own return frame but keeps the retry target.
        // Only the left branch gets a new retry target. The right branch
        // propagates retries to the enclosing alternative or transaction.
        let mut frame = Frame::default();
        let outer = std::mem::take(&mut self.retries);
        let lhs = self.block(left, entry, &mut frame, Scope::Arm(output), depth)?;
        let mut fallback = std::mem::replace(&mut self.retries, outer);
        if let Some(bounds) = &mut fallback.0 {
            // Keep all reads and ticks up to the retry, including nested ones.
            bounds.writes = writes?;
        }
        let rhs = self.block(right, fallback, &mut frame, Scope::Arm(output), depth)?;
        self.active = parent;
        let mut join = Flow::Exit;
        for arm in [lhs, rhs] {
            if let Flow::Continue(normal) = arm {
                match &mut join {
                    Flow::Exit => join = Flow::Continue(normal),
                    Flow::Continue(path) => path.include_path(normal),
                }
            }
        }
        (output.is_some() == matches!(join, Flow::Continue(_))).then_some(join)
    }

    fn repeat(
        &mut self,
        body: &[Step],
        limit: u32,
        mut entry: Path,
        frame: &mut Frame,
        depth: usize,
    ) -> Option<Path> {
        self.store.shared_layout()?;
        if self.loop_depth >= crate::repeat::MAX_DEPTH
            || !(1..=crate::repeat::MAX_ITERATIONS).contains(&limit)
        {
            return None;
        }
        // Analyze one iteration relative to the loop entry. A zero count
        // always allows fallthrough, even when a helper never returns.
        self.loop_depth += 1;
        let first = self.savepoints.len();
        let stops = std::mem::take(&mut self.stops);
        let retries = std::mem::take(&mut self.retries);
        let mut iteration = Frame {
            output: frame.output,
            breaks: Some(Path::default()),
            ..Frame::default()
        };
        let start = Path(entry.0.map(|_| Bounds {
            ticks: 1,
            ..Bounds::default()
        }));
        let Flow::Continue(mut normal) =
            self.block(body, start, &mut iteration, Scope::Iteration, depth)?
        else {
            return None;
        };
        self.loop_depth -= 1;
        // Each exit may occur on the last iteration, after up to limit-1
        // complete iterations. Locals and savepoints reuse the same space.
        if let Some(cost) = normal.0 {
            entry.append(Bounds {
                ticks: cost.ticks.checked_mul(limit - 1)?,
                reads: cost.reads.checked_mul(limit - 1)?,
                writes: cost.writes.checked_mul(limit - 1)?,
                temp_words: cost.temp_words,
            })?;
        }
        // A break reaches the continuation but cannot start another
        // iteration, so include it only after scaling the back edge.
        normal.include_path(iteration.breaks?);
        if let Some(prefix) = entry.0 {
            for point in &mut self.savepoints[first..] {
                if let Some(writes) = &mut point.writes {
                    *writes = writes.checked_add(prefix.writes)?.min(self.cells);
                }
            }
            normal.append(prefix)?;
            iteration.returns.append(prefix)?;
            self.stops.append(prefix)?;
            self.retries.append(prefix)?;
        }
        entry.include_path(normal);
        frame.returns.include_path(iteration.returns);
        self.stops.include_path(stops);
        self.retries.include_path(retries);
        Some(entry)
    }

    fn block(
        &mut self,
        code: &[Step],
        mut path: Path,
        frame: &mut Frame,
        scope: Scope,
        depth: usize,
    ) -> Option<Flow> {
        if depth >= MAX_EXPRESSION_DEPTH || code.len() > MAX_INSTRUCTIONS - self.instructions {
            return None;
        }
        self.instructions += code.len();
        let base = self.types.len();
        let mut indices = vec![];
        let mut flow = None;
        let mut prefix = matches!(scope, Scope::Function);
        // The entire scratch block belongs to the transaction entry. No
        // control flow or scratch access may run before its last array fill.
        let scratch = if depth == 0 { self.locals } else { &[] };
        let mut fills = scratch
            .iter()
            .enumerate()
            .filter_map(|(i, decl)| {
                if let Local::Filled(ty, _) = decl {
                    Some((i, *ty))
                } else {
                    None
                }
            })
            .peekable();
        for step in code {
            if flow.is_some() {
                return None;
            }
            prefix &= matches!(
                step,
                Step::Literal(_)
                    | Step::Call(
                        Operation {
                            method: Method::Null | Method::IsNull | Method::SameRef,
                            ..
                        },
                        _
                    )
                    | Step::Construct { .. }
                    | Step::Project(..)
                    | Step::Binary(..)
                    | Step::Not(_)
                    | Step::Neg(_)
                    | Step::Cast(..)
                    | Step::LocalInit { .. }
                    | Step::LocalTransfer { .. }
                    | Step::LocalFill { .. }
            );
            if !prefix && fills.peek().is_some() {
                return None;
            }
            if !matches!(
                step,
                Step::Call(..)
                    | Step::LocalOp { .. }
                    | Step::LocalFill { .. }
                    | Step::LocalInit { .. }
                    | Step::LocalTransfer { .. }
                    | Step::LocalRead { .. }
                    | Step::LocalWrite { .. }
            ) {
                path.append(Bounds {
                    ticks: 1,
                    ..Bounds::default()
                })?;
            }
            let mut inline = None;
            let ty = match *step {
                Step::Param(_) | Step::LocalDecl(_) => return None,
                Step::ArrayRepeat { ty, value } => {
                    let Ty::Array(element, _) = ty else {
                        return None;
                    };
                    self.expect(value, Ty::Value(element))?;
                    ty
                }
                Step::ArrayLiteral { ty, ref values } => {
                    let Ty::Array(element, len) = ty else {
                        return None;
                    };
                    ty.array_words(self.store.definitions())?;
                    if values.len() != usize::try_from(len).ok()? {
                        return None;
                    }
                    for &value in values {
                        self.expect(value, Ty::Value(element))?;
                    }
                    ty
                }
                Step::LocalFill { local, value } => {
                    let (expected, ty) = fills.next()?;
                    if local != expected {
                        return None;
                    }
                    self.expect(value, ty)?;
                    // LocalDecl reserved the cost of all encoded array words.
                    Ty::Unit
                }
                Step::LocalInit { local, ty, value } => {
                    self.store.shared_layout()?;
                    if !prefix || local != self.value_locals.len() {
                        return None;
                    }
                    let defs = self.store.definitions();
                    self.expect(value, ty.local_target(None, defs)?)?;
                    self.value_locals.push(ty);
                    path.transfer(ty, defs)?;
                    Ty::Unit
                }
                Step::LocalTransfer { ty, value } => {
                    self.store.shared_layout()?;
                    let defs = self.store.definitions();
                    self.expect(value, ty)?;
                    if !matches!(ty, Ty::Array(..))
                        && ty.local_target(None, defs)?.words(defs)? <= 1
                    {
                        return None;
                    }
                    path.transfer(ty, defs)?;
                    Ty::Unit
                }
                Step::LocalRead { local, field } | Step::LocalWrite { local, field, .. } => {
                    let defs = self.store.definitions();
                    let ty = self.value_locals.get(local)?.local_target(field, defs)?;
                    path.transfer(ty, defs)?;
                    if let Step::LocalWrite { value, .. } = *step {
                        self.expect(value, ty)?;
                        Ty::Unit
                    } else {
                        ty
                    }
                }
                Step::LocalOp {
                    local,
                    method,
                    operand,
                } => {
                    let ty = match operand {
                        Some(i) => Some(self.reg(i)?),
                        None => None,
                    };
                    let decl = self.locals.get(local)?;
                    let output = decl.verify(method, ty)?;
                    path.append(Bounds {
                        ticks: decl.ticks(method, self.store.definitions())?,
                        ..Bounds::default()
                    })?;
                    output
                }
                Step::LocalSet {
                    local,
                    index,
                    value,
                } => {
                    let decl = self.locals.get(local)?;
                    self.expect(index, WORD)?;
                    self.expect(value, decl.element())?;
                    path.transfer(decl.element(), self.store.definitions())?;
                    decl.indexed().then_some(Ty::Unit)?
                }
                Step::Index { field, index } => {
                    let Kind::Value(_, Some(n)) = self.store.fields.get(field)?.kind else {
                        return None;
                    };
                    self.check_index(index, n)?;
                    indices.push((field, self.types.len()));
                    WORD
                }
                Step::Call(op, ref ids) => {
                    if ids.len() > 3 {
                        return None;
                    }
                    let mut args = [Ty::Unit; 3];
                    for (j, &id) in ids.iter().enumerate() {
                        args[j] = if j == 0
                            && matches!(
                                self.store.fields.get(op.field)?.kind,
                                Kind::Value(_, Some(_))
                            ) {
                            if indices.pop() != Some((op.field, id)) {
                                return None;
                            }
                            WORD
                        } else {
                            self.reg(id)?
                        };
                    }
                    let (ty, cost) =
                        self.store
                            .operation(op, &args[..ids.len()], self.placement)?;
                    if let Method::DequeRead { inner, .. } | Method::DequeWrite { inner, .. } =
                        op.method
                    {
                        let Kind::RingDeque(item, capacity) =
                            self.store.fields[op.field].shared?.kind
                        else {
                            return None;
                        };
                        self.check_index(ids[0], capacity)?;
                        if inner {
                            let Ty::Array(_, len) = item else {
                                return None;
                            };
                            self.check_index(ids[1], len)?;
                        }
                    }
                    // A move never exposes the intermediate value as a register.
                    if matches!(op.method, Method::MoveTo(_))
                        && matches!(
                            self.store.fields[op.field].kind,
                            Kind::RingQueue(Ty::Array(..), _)
                                | Kind::RingDeque(Ty::Array(..), _)
                                | Kind::VecDeque(Ty::Array(..), _)
                        )
                    {
                        self.uses_arrays = true;
                    }
                    path.append(cost)?;
                    ty
                }
                Step::If {
                    condition,
                    ref body,
                } => {
                    self.expect(condition, BOOL)?;
                    if let Flow::Continue(normal) =
                        self.block(body, path, frame, Scope::Branch, depth + 1)?
                    {
                        path.include_path(normal);
                    }
                    Ty::Unit
                }
                Step::Repeat {
                    count,
                    limit,
                    ref body,
                } => {
                    self.expect(count, WORD)?;
                    let base = self.types.len();
                    // Model the implicit index as a single, nonconstant word.
                    self.push(step, WORD, None)?;
                    path = self.repeat(body, limit, path, frame, depth + 1)?;
                    self.types.truncate(base);
                    self.constants.truncate(base);
                    Ty::Unit
                }
                Step::BreakIf(condition) => {
                    self.expect(condition, BOOL)?;
                    frame.breaks.as_mut()?.include_path(path);
                    Ty::Unit
                }
                Step::Break => {
                    if !matches!(scope, Scope::Branch) {
                        return None;
                    }
                    frame.breaks.as_mut()?.include_path(path);
                    flow = Some(Flow::Exit);
                    Ty::Unit
                }
                Step::Inline { ref body, output } => {
                    let outer = std::mem::take(&mut self.locals);
                    let values = std::mem::take(&mut self.value_locals);
                    let base = std::mem::replace(&mut self.function_base, self.types.len());
                    let helper = self.function(body, output, path, depth + 1)?;
                    self.function_base = base;
                    self.value_locals = values;
                    self.locals = outer;
                    path = helper.returns;
                    inline = Some(helper.constant);
                    output
                }
                Step::OrElse {
                    ref left,
                    ref right,
                    output,
                } => {
                    match self.or_else(left, right, output, path, depth + 1)? {
                        Flow::Continue(normal) => path = normal,
                        Flow::Exit => flow = Some(Flow::Exit),
                    }
                    output.unwrap_or(Ty::Unit)
                }
                Step::Match {
                    subject,
                    id,
                    ref arms,
                    output,
                } => {
                    self.expect(subject, Ty::Value(Type::Enum(id)))?;
                    let def = self.store.definitions.enumeration(id)?;
                    if arms.len() != def.variants.len() {
                        return None;
                    }
                    let mut join = Path::default();
                    let mut yields = false;
                    let outer = self.types.len();
                    for (arm, variant) in arms.iter().zip(&def.variants) {
                        // Pattern payloads alias the matched value.
                        self.types
                            .extend(variant.fields.iter().map(|f| Ty::Value(f.1)));
                        self.constants
                            .resize(self.types.len(), ConstantValue::Unknown);
                        if let Flow::Continue(normal) =
                            self.block(arm, path, frame, Scope::Arm(output), depth + 1)?
                        {
                            yields = true;
                            join.include_path(normal);
                        }
                        self.types.truncate(outer);
                        self.constants.truncate(outer);
                    }
                    if output.is_some() != yields {
                        return None;
                    }
                    if !yields {
                        flow = Some(Flow::Exit);
                    }
                    path = join;
                    output.unwrap_or(Ty::Unit)
                }
                Step::Yield(i) => {
                    let Scope::Arm(Some(ty)) = scope else {
                        return None;
                    };
                    self.expect(i, ty)?;
                    self.array_transfer(&mut path, ty)?;
                    flow = Some(Flow::Continue(path));
                    Ty::Unit
                }
                Step::Return(i) => {
                    self.expect(i, frame.output?)?;
                    self.array_transfer(&mut path, frame.output?)?;
                    frame.returns.include_path(path);
                    flow = Some(Flow::Exit);
                    Ty::Unit
                }
                Step::Check(i) | Step::Guard(i, _) => {
                    self.expect(i, BOOL)?;
                    if let Step::Guard(_, Some(code)) = *step {
                        self.expect(code, WORD)?;
                    } else {
                        self.retries.include_path(path);
                    }
                    self.stops.include_path(path);
                    Ty::Unit
                }
                Step::Retry | Step::Abort(_) => {
                    if let Step::Abort(i) = *step {
                        self.expect(i, WORD)?;
                    } else {
                        self.retries.include_path(path);
                    }
                    self.stops.include_path(path);
                    flow = Some(Flow::Exit);
                    Ty::Unit
                }
                _ => self.expression(step)?,
            };
            if matches!(step, Step::ArrayRepeat { .. } | Step::ArrayLiteral { .. }) {
                self.array_transfer(&mut path, ty)?;
            }
            if matches!(step, Step::Neg(_) | Step::Binary(..)) {
                self.arithmetic.push(ty);
            }
            self.push(step, ty, inline)?;
        }
        if !indices.is_empty() {
            return None;
        }
        if matches!(scope, Scope::Function) {
            frame.constant = ConstantValue::returned(code, &self.constants);
        }
        self.types.truncate(base);
        self.constants.truncate(base);
        match (flow, scope) {
            (Some(flow), _) => Some(flow),
            (None, Scope::Branch | Scope::Iteration) => Some(Flow::Continue(path)),
            _ => None,
        }
    }

    /// The instruction itself already paid for the first word.
    fn array_transfer(&self, path: &mut Path, ty: Ty) -> Option<()> {
        if matches!(ty, Ty::Array(..)) {
            path.append(Bounds {
                ticks: ty.array_words(self.store.definitions())?.checked_sub(1)?,
                ..Bounds::default()
            })?;
        }
        Some(())
    }

    fn expression(&self, step: &Step) -> Option<Ty> {
        let defs = &self.store.definitions;
        match *step {
            Step::Literal(value) => value.literal_type().map(Ty::Value),
            Step::Construct {
                ty,
                tag,
                ref fields,
            } => {
                let d = match ty {
                    Ty::Value(Type::Struct(id)) | Ty::Node(_, id) if tag == 0 => {
                        defs.structure(id)?
                    }
                    Ty::Value(Type::Enum(id)) => defs.enumeration(id)?.variants.get(tag)?,
                    _ => return None,
                };
                if d.fields.len() != fields.len() {
                    return None;
                }
                for ((_, t), &i) in d.fields.iter().zip(fields) {
                    self.expect(i, ty.member(*t)?)?;
                }
                Some(ty)
            }
            Step::Project(i, ref name) => {
                let ty = self.reg(i)?;
                let (Ty::Value(Type::Struct(id)) | Ty::Node(_, id)) = ty else {
                    return None;
                };
                let field = defs.structure(id)?.fields.iter().find(|f| f.0 == *name)?;
                ty.member(field.1)
            }
            Step::Binary(op, a, b) => {
                use Binary::*;
                let ty = self.reg(a)?;
                self.expect(b, if matches!(op, Shl | Shr) { WORD } else { ty })?;
                match op.compare_op() {
                    Some(cmp) => ty.comparison(defs).allows(cmp).then_some(BOOL),
                    None if matches!(ty, Ty::Value(t) if t.is_float()) => {
                        matches!(op, Add | Sub | Mul | Div).then_some(ty)
                    }
                    None => integer(ty).then_some(ty),
                }
            }
            Step::Not(i) => {
                let ty = self.reg(i)?;
                (ty == BOOL || integer(ty)).then_some(ty)
            }
            Step::Neg(i) => {
                let ty = self.reg(i)?;
                matches!(ty, Ty::Value(t) if t.is_signed() || t.is_float()).then_some(ty)
            }
            Step::Cast(i, ty) => (integer(self.reg(i)?) && integer(ty)).then_some(ty),
            _ => None,
        }
    }
}
