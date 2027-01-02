//! Structured control flow for shared declarations. Arm, branch and inlined
//! helper registers are lexical extensions of the enclosing register file.
use super::*;
use syn::bracketed;

pub(super) struct Function {
    pub(super) params: Vec<(Ident, Ty)>,
    result: Ty,
    body: TokenStream,
}

impl Function {
    pub(super) fn parse(
        input: ParseStream,
        store: &Store,
        fields: &HashMap<Ident, usize>,
        export: bool,
    ) -> Result<Self> {
        let signature_type = |input: ParseStream| {
            if input.peek(kw::Ref) {
                if export {
                    return Err(
                        input.error("references cannot cross a public transaction boundary")
                    );
                }
                shared::reference_type(input, store, fields)
            } else {
                array::value_type(input, store.definitions())
            }
        };
        let args;
        parenthesized!(args in input);
        let mut params = vec![];
        while !args.is_empty() {
            let id = name(&args)?;
            args.parse::<Token![:]>()?;
            params.push((id, signature_type(&args)?));
            if !args.is_empty() {
                args.parse::<Token![,]>()?;
            }
        }
        input.parse::<Token![->]>()?;
        let result = signature_type(input)?;
        let body;
        braced!(body in input);
        Ok(Self {
            params,
            result,
            body: body.parse()?,
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Block {
    Function,
    Arm,
    Statements,
    Fixed,
    Conditional,
}
pub(super) enum Flow {
    Exit,
    Yield(Ty),
    Continue,
}
impl Flow {
    pub(super) fn yield_type(&self) -> Option<Ty> {
        if let Self::Yield(t) = self {
            Some(*t)
        } else {
            None
        }
    }
}

pub(super) fn operator(input: ParseStream, min: u8) -> Result<Option<(Binary, u8)>> {
    use Binary::*;
    macro_rules! op {
        ($token:tt,$name:ident,$prec:literal) => {
            if input.peek(Token![$token]) {
                if $prec < min {
                    return Ok(None);
                }
                input.parse::<Token![$token]>()?;
                return Ok(Some(($name, $prec)));
            }
        };
    }
    op!(<<, Shl,5);
    op!(>>, Shr,5);
    op!(&,BitAnd,4);
    op!(^,BitXor,3);
    op!(|,BitOr,2);
    op!(==,Eq,1);
    op!(!=,Ne,1);
    op!(<=,Le,1);
    op!(>=,Ge,1);
    op!(<,Lt,1);
    op!(>,Gt,1);
    op!(+,Add,6);
    op!(-,Sub,6);
    op!(*,Mul,7);
    op!(/,Div,7);
    op!(%,Rem,7);
    Ok(None)
}

impl<'a> Builder<'a> {
    pub(super) fn compile_function(
        id: Ident,
        f: &Function,
        store: &'a Store,
        fields: &'a HashMap<Ident, usize>,
        helpers: &'a HashMap<Ident, Function>,
    ) -> Result<(Lowered, BTreeSet<usize>)> {
        let mut builder = Self::new(store, fields, Some(helpers));
        let parse = |builder: &mut Self| {
            builder.output = f.result;
            builder.active.push(id.clone());
            for (i, (arg, t)) in f.params.iter().enumerate() {
                let r = builder.push(Step::Param(i), *t, arg.span())?;
                builder.bind(arg.clone(), r)?;
            }
            builder.components = 0;
            (|body: ParseStream| {
                if builder.starts_local(body) {
                    builder.local_declarations(body, helpers.contains_key(&id))?;
                }
                builder.shared_block(body, 0, Block::Function)
            })
            .parse2(f.body.clone())
        };
        // Retry a static limit failure at most once. A fixed loop may
        // occur after the original failure. Distinguish writes at joins
        // from straight-line assignments, independently of identifier names.
        if let Err(original) = parse(&mut builder) {
            if !builder.limit_hit {
                return Err(original);
            }
            builder = Self::new(store, fields, Some(helpers));
            builder.promote = true;
            if parse(&mut builder).is_err() || !builder.saw_fixed {
                return Err(original);
            }
        }
        let lowered = Lowered {
            name: id,
            args: f.params.iter().map(|(_, t)| *t).collect(),
            output: f.result,
            code: builder.code,
        };
        Ok((lowered, builder.indexed))
    }

    fn leave_scope(&mut self, scope: usize) {
        for id in self.bindings.drain(scope..) {
            self.locals.remove(&id);
        }
    }

    pub(super) fn shared_block(
        &mut self,
        input: ParseStream,
        depth: usize,
        block: Block,
    ) -> Result<Flow> {
        let outer = self.linear;
        self.linear = block == Block::Function || (outer && block == Block::Fixed);
        let result = self.shared_statements(input, depth, block);
        self.linear = outer;
        result
    }

    fn shared_statements(
        &mut self,
        input: ParseStream,
        depth: usize,
        block: Block,
    ) -> Result<Flow> {
        if depth >= MAX_EXPRESSION_DEPTH {
            return Err(input.error("shared block nesting too deep"));
        }
        while !input.is_empty() {
            let span = input.span();
            if self.starts_local(input) {
                return Err(input.error("a local block is allowed only once at transaction start"));
            }
            if input.peek(Token![let]) {
                input.parse::<Token![let]>()?;
                if input.peek(Token![mut]) {
                    return Err(input.error("replace let mut with local { name: Type = value } at the start of the transaction or helper"));
                }
                let id = name(input)?;
                input.parse::<Token![=]>()?;
                let r = self.value_expr(input, 0, depth)?;
                self.bind(id, r)?;
                input.parse::<Token![;]>()?;
            } else if input.peek(Token![for]) {
                self.for_loop(input, depth)?;
            } else if input.peek(Token![break]) {
                if block != Block::Conditional || !self.can_break {
                    return Err(
                        input.error("expected if condition { break; } inside a bounded loop")
                    );
                }
                input.parse::<Token![break]>()?;
                input.parse::<Token![;]>()?;
                if !input.is_empty() {
                    return Err(input.error("unreachable instruction after break"));
                }
                self.push(Step::Break, Ty::Unit, span)?;
                return Ok(Flow::Exit);
            } else if self.starts_assignment(input)? {
                self.assign_local(input, depth)?;
            } else if input.peek(Ident) && input.peek2(Token![=]) && !input.peek2(Token![==]) {
                let id = name(&input.fork())?;
                if self.is_scratch_array(&id) {
                    return Err(input.error(format!(
                        "use {id}.copy_from(value) to replace a local array"
                    )));
                }
                return Err(input.error("only a local value variable can be assigned"));
            } else if input.peek(Token![if]) {
                input.parse::<Token![if]>()?;
                let condition = self.value_expr(input, 0, depth)?;
                self.expect(condition, BOOL, span)?;
                let branch;
                braced!(branch in input);
                if branch.peek(Token![break]) {
                    if !self.can_break {
                        return Err(branch.error("break requires an enclosing bounded loop in this function or alternative"));
                    }
                    branch.parse::<Token![break]>()?;
                    branch.parse::<Token![;]>()?;
                    if !branch.is_empty() {
                        return Err(branch.error("unreachable instruction after break"));
                    }
                    self.push(Step::BreakIf(condition), Ty::Unit, span)?;
                    continue;
                }
                let scope = self.bindings.len();
                let base = self.types.len();
                let outer = std::mem::take(&mut self.code);
                self.shared_block(&branch, depth + 1, Block::Conditional)?;
                self.leave_scope(scope);
                self.types.truncate(base);
                self.constants.truncate(base);
                let body = std::mem::replace(&mut self.code, outer);
                self.push(Step::If { condition, body }, Ty::Unit, span)?;
            } else {
                let explicit = input.parse::<Option<Token![return]>>()?.is_some();
                if explicit && self.in_alternative {
                    return Err(Error::new(span, "return cannot exit an or_else branch"));
                }
                let before = self.code.len();
                let r = self.expr(input, 0, depth)?;
                let terminal = self.code.len() > before
                    && matches!(
                        self.code.last(),
                        Some(
                            Step::Abort(_)
                                | Step::Retry
                                | Step::Match { output: None, .. }
                                | Step::OrElse { output: None, .. }
                        )
                    );
                if explicit {
                    self.expect(r, self.output, span)?;
                    input.parse::<Token![;]>()?;
                } else if terminal {
                    if matches!(
                        self.code.last(),
                        Some(Step::Match { .. } | Step::OrElse { .. })
                    ) {
                        input.parse::<Option<Token![;]>>()?;
                    } else {
                        input.parse::<Token![;]>()?;
                    }
                } else if input.peek(Token![;]) {
                    input.parse::<Token![;]>()?;
                    continue;
                } else if matches!(block, Block::Statements | Block::Fixed | Block::Conditional) {
                    return Err(input.error("expected a semicolon after statement"));
                }
                if !input.is_empty() {
                    return Err(input.error("unreachable instruction"));
                }
                if !terminal {
                    if !explicit && block == Block::Arm {
                        let t = self.types[r];
                        if t == Ty::Unit {
                            return Err(Error::new(span, "expected a branch result"));
                        }
                        self.push(Step::Yield(r), Ty::Unit, span)?;
                        return Ok(Flow::Yield(t));
                    }
                    self.expect(r, self.output, span)?;
                    self.push(Step::Return(r), Ty::Unit, span)?;
                }
                return Ok(Flow::Exit);
            }
        }
        if !matches!(block, Block::Statements | Block::Fixed | Block::Conditional) {
            return Err(input.error("missing transaction or arm result"));
        }
        Ok(Flow::Continue)
    }

    pub(super) fn or_else(
        &mut self,
        input: ParseStream,
        depth: usize,
        span: Span,
    ) -> Result<usize> {
        let args;
        parenthesized!(args in input);
        if !self.scratch.is_empty() {
            return Err(Error::new(
                span,
                "or_else cannot be combined with local containers",
            ));
        }
        let mut output = None;
        let outer = std::mem::take(&mut self.code);
        let enclosing = std::mem::replace(&mut self.in_alternative, true);
        let can_break = std::mem::take(&mut self.can_break);
        let mut branch = || -> Result<Vec<Step>> {
            let body;
            let braces = braced!(body in args);
            let scope = self.bindings.len();
            let base = self.types.len();
            if let Flow::Yield(ty) = self.shared_block(&body, depth, Block::Arm)? {
                if output.is_some_and(|other| other != ty) {
                    return Err(Error::new(
                        braces.span.close(),
                        "or_else branch type mismatch",
                    ));
                }
                output = Some(ty);
            }
            self.leave_scope(scope);
            self.types.truncate(base);
            self.constants.truncate(base);
            Ok(std::mem::take(&mut self.code))
        };
        let left = branch()?;
        args.parse::<Token![,]>()?;
        let right = branch()?;
        args.parse::<Option<Token![,]>>()?;
        if !args.is_empty() {
            return Err(args.error("or_else expects two blocks"));
        }
        self.in_alternative = enclosing;
        self.can_break = can_break;
        self.code = outer;
        self.push(
            Step::OrElse {
                left,
                right,
                output,
            },
            output.unwrap_or(Ty::Unit),
            span,
        )
    }

    fn for_loop(&mut self, input: ParseStream, depth: usize) -> Result<()> {
        if self.loop_depth >= stm_ir::repeat::MAX_DEPTH {
            return Err(input.error("at most two nested loops are supported"));
        }
        input.parse::<Token![for]>()?;
        let index = name(input)?;
        input.parse::<Token![in]>()?;
        if number(input)? != 0 {
            return Err(input.error("loop must start at zero"));
        }
        input.parse::<Token![..]>()?;
        if input.peek(Ident) {
            return self.bounded_loop(input, depth, index);
        }
        self.saw_fixed = true;
        let count = number(input)?;
        if !(1..=32).contains(&count) {
            return Err(input.error("expected loop bound in 1..=32"));
        }
        let body;
        braced!(body in input);
        let scope = self.bindings.len();
        self.loop_depth += 1;
        let can_break = std::mem::take(&mut self.can_break);
        for i in 0..count {
            let r = self.push(Step::Literal(Value::Constant(i)), WORD, index.span())?;
            self.bind(index.clone(), r)?;
            let pass = body.fork();
            if matches!(
                self.shared_block(&pass, depth + 1, Block::Fixed)?,
                Flow::Exit
            ) {
                return Err(body.error("unconditional exit from loop body"));
            }
            self.leave_scope(scope);
        }
        body.parse::<TokenStream>()?;
        self.can_break = can_break;
        self.loop_depth -= 1;
        Ok(())
    }

    fn bounded_loop(&mut self, input: ParseStream, depth: usize, index: Ident) -> Result<()> {
        let marker = name(input)?;
        if marker != "bounded" {
            return Err(Error::new(marker.span(), "expected bounded(count, MAX)"));
        }
        let args;
        parenthesized!(args in input);
        let count = self.value_expr(&args, 0, depth)?;
        self.expect(count, WORD, marker.span())?;
        args.parse::<Token![,]>()?;
        let at = args.span();
        let limit = number(&args)?;
        if !(1..=stm_ir::repeat::MAX_ITERATIONS).contains(&limit) {
            return Err(Error::new(at, "expected loop bound in 1..=32768"));
        }
        if !args.is_empty() {
            return Err(args.error("expected end of bounded(count, MAX)"));
        }

        let body;
        braced!(body in input);
        let scope = self.bindings.len();
        let base = self.types.len();
        let outer = std::mem::take(&mut self.code);
        self.loop_depth += 1;
        let can_break = std::mem::replace(&mut self.can_break, true);
        let index_reg = self.types.len();
        self.types.push(WORD);
        self.constants
            .resize(self.types.len(), ConstantValue::Unknown);
        self.components += 1;
        self.bind(index, index_reg)?;
        if matches!(
            self.shared_block(&body, depth + 1, Block::Statements)?,
            Flow::Exit
        ) {
            return Err(body.error("unconditional exit from loop body"));
        }
        self.can_break = can_break;
        self.loop_depth -= 1;
        self.leave_scope(scope);
        self.types.truncate(base);
        self.constants.truncate(base);
        let body = std::mem::replace(&mut self.code, outer);
        self.push(Step::Repeat { count, limit, body }, Ty::Unit, marker.span())?;
        Ok(())
    }

    pub(super) fn inline(
        &mut self,
        id: Ident,
        f: &Function,
        input: ParseStream,
        depth: usize,
    ) -> Result<usize> {
        // A callee's own declarations would start a fresh expression depth.
        self.require_body(id.span())?;
        if self.active.contains(&id) {
            return Err(Error::new(id.span(), "recursive helper"));
        }
        let args;
        parenthesized!(args in input);
        let mut bindings = vec![];
        for (i, (param, ty)) in f.params.iter().enumerate() {
            if i > 0 {
                args.parse::<Token![,]>()?;
            }
            let r = self.value_expr(&args, 0, depth)?;
            self.expect(r, *ty, id.span())?;
            if matches!(ty, Ty::Array(..)) {
                // Inlined parameters alias the caller's SSA registers.
                self.push(
                    Step::LocalTransfer { ty: *ty, value: r },
                    Ty::Unit,
                    id.span(),
                )?;
            }
            bindings.push((param.clone(), r));
        }
        if !args.is_empty() {
            return Err(args.error("unexpected helper argument"));
        }
        self.active.push(id.clone());
        let outer = std::mem::take(&mut self.code);
        let params = std::mem::take(&mut self.locals);
        let mutable = std::mem::take(&mut self.mutable);
        let unrolled = self.unrolled.take();
        let scope = self.bindings.len();
        let base = self.types.len();
        let output = std::mem::replace(&mut self.output, f.result);
        for (param, r) in bindings {
            self.bind(param, r)?;
        }
        let enclosing = std::mem::replace(&mut self.in_alternative, false);
        let can_break = std::mem::take(&mut self.can_break);
        (|body: ParseStream| {
            if self.starts_local(body) {
                self.local_declarations(body, true)?;
            }
            self.shared_block(body, depth, Block::Function)
        })
        .parse2(f.body.clone())?;
        self.in_alternative = enclosing;
        self.can_break = can_break;
        self.output = output;
        let body = std::mem::replace(&mut self.code, outer);
        let result = ConstantValue::returned(&body, &self.constants);
        self.types.truncate(base);
        self.constants.truncate(base);
        self.bindings.truncate(scope);
        self.locals = params;
        self.mutable = mutable;
        self.unrolled = unrolled;
        self.active.pop();
        let register = self.push(
            Step::Inline {
                body,
                output: f.result,
            },
            f.result,
            id.span(),
        )?;
        self.constants[register] = result;
        Ok(register)
    }

    fn shared_index(&mut self, args: ParseStream, depth: usize, len: u32) -> Result<(usize, Span)> {
        let index;
        let brackets = bracketed!(index in args);
        let span = brackets.span.open();
        let r = self.value_expr(&index, 0, depth)?;
        self.expect(r, WORD, span)?;
        if !index.is_empty() {
            return Err(index.error("expected one index"));
        }
        if self
            .constants
            .get(r)
            .and_then(ConstantValue::integer)
            .is_some_and(|n| n >= i128::from(len))
        {
            return Err(Error::new(span, "constant shared index out of bounds"));
        }
        Ok((r, span))
    }

    pub(super) fn reference_op(
        &mut self,
        method: Method,
        input: ParseStream,
        depth: usize,
        span: Span,
    ) -> Result<usize> {
        let args;
        parenthesized!(args in input);
        let mut operands = vec![];
        let field = if matches!(method, Method::IsNull | Method::SameRef) {
            let r = self.value_expr(&args, 0, depth)?;
            let Ty::Ref(pool) = self.types[r] else {
                return Err(Error::new(span, "expected a shared node reference"));
            };
            operands.push(r);
            pool
        } else {
            let field = self.field(&args)?;
            if !matches!(self.store.fields()[field].kind, Kind::Pool(..)) {
                return Err(Error::new(span, "expected a shared Pool"));
            }
            field
        };
        if matches!(method, Method::Free | Method::SameRef) {
            args.parse::<Token![,]>()?;
            let r = self.value_expr(&args, 0, depth)?;
            self.expect(r, Ty::Ref(field), span)?;
            operands.push(r);
        }
        if !args.is_empty() {
            return Err(args.error("unexpected reference operand"));
        }
        self.operation(
            Operation {
                field,
                method,
                limit: None,
            },
            operands,
            span,
        )
    }

    pub(super) fn access(&mut self, id: Ident, input: ParseStream, depth: usize) -> Result<usize> {
        let args;
        parenthesized!(args in input);
        let field = self.field(&args)?;
        let declaration = self.store.fields()[field].shared.unwrap();
        let mut operands = vec![];
        let t = match declaration.kind {
            Kind::Root(pool) => Ty::Ref(pool),
            Kind::Pool(..) => {
                // Keep the reference itself until the call. The right hand
                // side of a write may free and reallocate its destination.
                let index;
                let at = bracketed!(index in args).span.open();
                let r = self.value_expr(&index, 0, depth)?;
                self.expect(r, Ty::Ref(field), at)?;
                if !index.is_empty() {
                    return Err(index.error("expected one node reference"));
                }
                operands.push(r);
                self.store
                    .node_target(field, None)
                    .ok_or_else(|| Error::new(at, "invalid node type"))?
                    .0
            }
            Kind::Value(item, count) => {
                if let Some(len) = count {
                    let (index, span) = self.shared_index(&args, depth, len)?;
                    operands.push(self.push(Step::Index { field, index }, WORD, span)?);
                }
                item
            }
            Kind::RingDeque(item, capacity) => {
                if declaration.initial.is_some() {
                    self.indexed.insert(field);
                }
                // A later operand can change the head or length. Keep only
                // the logical indices until the call runs after all operands.
                operands.push(self.shared_index(&args, depth, capacity)?.0);
                if args.peek(syn::token::Bracket) {
                    let Ty::Array(element, len) = item else {
                        return Err(args.error("expected a Deque of arrays"));
                    };
                    operands.push(self.shared_index(&args, depth, len)?.0);
                    Ty::Value(element)
                } else {
                    item
                }
            }
            _ => {
                return Err(Error::new(
                    id.span(),
                    "expected a shared value, array, Deque, root or Pool node",
                ));
            }
        };
        let projection = if args.peek(Token![.]) {
            args.parse::<Token![.]>()?;
            let member = name(&args)?;
            let (Ty::Value(Type::Struct(i)) | Ty::Node(_, i)) = t else {
                return Err(Error::new(member.span(), "expected a shared struct"));
            };
            Some(
                self.store
                    .definitions()
                    .structure(i)
                    .unwrap()
                    .fields
                    .iter()
                    .position(|(n, _)| member == n)
                    .ok_or_else(|| Error::new(member.span(), "unknown shared field"))?,
            )
        } else {
            None
        };
        let write = id == "write";
        let method = if matches!(declaration.kind, Kind::Pool(..)) {
            if write {
                Method::NodeWrite(projection)
            } else {
                Method::NodeRead(projection)
            }
        } else if matches!(declaration.kind, Kind::RingDeque(..)) {
            let inner = operands.len() == 2;
            if write {
                Method::DequeWrite {
                    inner,
                    field: projection,
                }
            } else {
                Method::DequeRead {
                    inner,
                    field: projection,
                }
            }
        } else if write {
            projection.map_or(Method::Write, Method::WriteField)
        } else {
            projection.map_or(Method::Read, Method::ReadField)
        };
        if write {
            args.parse::<Token![,]>()?;
            operands.push(self.value_expr(&args, 0, depth)?);
        }
        if !args.is_empty() {
            return Err(args.error("unexpected shared access operand"));
        }
        self.operation(
            Operation {
                field,
                method,
                limit: None,
            },
            operands,
            id.span(),
        )
    }

    pub(super) fn cast(&mut self, input: ParseStream, depth: usize) -> Result<usize> {
        input.parse::<Token![::]>()?;
        input.parse::<Token![<]>()?;
        let t = ty(input, self.store.definitions())?;
        input.parse::<Token![>]>()?;
        let args;
        parenthesized!(args in input);
        let r = self.value_expr(&args, 0, depth)?;
        if !args.is_empty()
            || ![t, self.types[r]]
                .iter()
                .all(|ty| matches!(ty,Ty::Value(n) if n.is_integer()))
        {
            return Err(args.error("cast requires integer types"));
        }
        self.push(Step::Cast(r, t), t, input.span())
    }

    pub(super) fn construct(
        &mut self,
        i: usize,
        input: ParseStream,
        depth: usize,
    ) -> Result<usize> {
        let span = input.span();
        let (mut ty, tag, def) = match &self.store.definitions()[i] {
            TypeDef::Struct(def) => (Ty::Value(Type::Struct(i)), 0, def),
            TypeDef::Enum(def) => {
                let tag = enums::variant(def, input)?;
                (Ty::Value(Type::Enum(i)), tag, &def.variants[tag])
            }
        };
        let mut fields = vec![None; def.fields.len()];
        if !fields.is_empty() {
            let body;
            braced!(body in input);
            while !body.is_empty() {
                let field = name(&body)?;
                let j = def
                    .fields
                    .iter()
                    .position(|(n, _)| field == n)
                    .ok_or_else(|| Error::new(field.span(), "unknown constructor field"))?;
                let r = if body.peek(Token![:]) {
                    body.parse::<Token![:]>()?;
                    self.value_expr(&body, 0, depth)?
                } else if let Some(&(local, ty)) = self.mutable.get(&field) {
                    self.read_local(&body, local, ty, field.span())?
                } else {
                    *self
                        .locals
                        .get(&field)
                        .ok_or_else(|| Error::new(field.span(), "expected a bound field value"))?
                };
                if let Type::NodeRef(owner) = def.fields[j].1 {
                    let Ty::Ref(pool) = self.types[r] else {
                        return Err(Error::new(field.span(), "expected a shared node reference"));
                    };
                    if !matches!(self.store.fields()[pool].kind, Kind::Pool(id, _) if id == owner)
                        || matches!(ty, Ty::Node(other, _) if other != pool)
                    {
                        return Err(Error::new(
                            field.span(),
                            "node references must belong to the same Pool of this type",
                        ));
                    }
                    ty = Ty::Node(pool, owner);
                } else {
                    self.expect(r, Ty::Value(def.fields[j].1), field.span())?;
                }
                if fields[j].replace(r).is_some() {
                    return Err(Error::new(field.span(), "duplicate constructor field"));
                }
                if !body.is_empty() {
                    body.parse::<Token![,]>()?;
                }
            }
        }
        let fields = fields
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| Error::new(span, "missing constructor field"))?;
        self.push(Step::Construct { ty, tag, fields }, ty, span)
    }
}
