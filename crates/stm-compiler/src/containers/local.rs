//! Value locals belong to each function. Scratch containers belong to the transaction.
//! SSA registers carry operation results only. Names are resolved here.
use super::*;
use stm_ir::{
    MAX_CELLS,
    containers::{Local, LocalLayout, LocalMethod, MAX_LOCAL_WORDS},
};

fn capacity(input: ParseStream) -> Result<u32> {
    let literal: Literal = input.parse()?;
    let at = literal.span();
    let requested = literal.to_string();
    let n = integer(&requested).ok_or_else(|| {
        Error::new(
            at,
            format!(
                "expected a u32 literal for local capacity, requested {requested} (maximum {})",
                u32::MAX
            ),
        )
    })?;
    if n == 0 {
        return Err(Error::new(at, "local capacity must be positive"));
    }
    Ok(n)
}

fn element(input: ParseStream, defs: &Definitions) -> Result<Ty> {
    let at = input.span();
    let item = ty(input, defs)?;
    item.local_target(None, defs)
        .ok_or_else(|| Error::new(at, "expected a reference-free DSL value"))
}

fn shape(input: ParseStream, defs: &Definitions) -> Result<Local> {
    if input.peek(syn::token::Bracket) {
        let array;
        syn::bracketed!(array in input);
        let item = element(&array, defs)?;
        array.parse::<Token![;]>()?;
        let n = capacity(&array)?;
        if !array.is_empty() {
            return Err(array.error("expected [T; N]"));
        }
        return if input.peek(Token![=]) {
            Ok(Local::Filled(item, n))
        } else if item == WORD {
            Ok(Local::Array(n))
        } else {
            Err(input.error("a typed local array needs an initializer [value; N]"))
        };
    }
    let kind = name(input)?;
    input.parse::<Token![<]>()?;
    let item = if kind == "BitSet" {
        WORD
    } else {
        let ty = element(input, defs)?;
        input.parse::<Token![,]>()?;
        ty
    };
    let n = capacity(input)?;
    input.parse::<Token![>]>()?;
    match (kind.to_string().as_str(), item) {
        ("Queue", WORD) => Ok(Local::Queue(n)),
        ("Stack", WORD) => Ok(Local::Stack(n)),
        ("Vec", WORD) => Ok(Local::Vec(n)),
        ("BitSet", _) => Ok(Local::BitSet(n)),
        ("Queue", t) => Ok(Local::TypedQueue(t, n)),
        ("Stack", t) => Ok(Local::TypedStack(t, n)),
        ("Vec", t) => Ok(Local::TypedVec(t, n)),
        _ => Err(Error::new(
            kind.span(),
            "expected local Queue<T, N>, Stack<T, N>, Vec<T, N>, BitSet<N> or [T; N]",
        )),
    }
}

enum Destination {
    Variable(usize),
    Array(usize, u32),
}

struct Initializer {
    span: Span,
    dest: Destination,
    ty: Ty,
    tokens: TokenStream,
}

impl Initializer {
    // Defer the pure expression until the transaction's layout prefix is known.
    fn parse(input: ParseStream, dest: Destination, ty: Ty) -> Result<Self> {
        input.parse::<Token![=]>()?;
        let span = input.span();
        let mut tokens = TokenStream::new();
        if let Destination::Array(_, n) = dest {
            let array;
            syn::bracketed!(array in input);
            while !array.is_empty() && !array.peek(Token![;]) {
                tokens.extend([array.parse::<TokenTree>()?]);
            }
            array.parse::<Token![;]>()?;
            let size = array.span();
            if number(&array)? != n || !array.is_empty() {
                return Err(Error::new(size, "local array initializer length mismatch"));
            }
        } else {
            while !input.is_empty() && !input.peek(Token![,]) {
                tokens.extend([input.parse::<TokenTree>()?]);
            }
        }
        if tokens.is_empty() {
            return Err(input.error("missing local initializer"));
        }
        Ok(Self {
            span,
            dest,
            ty,
            tokens,
        })
    }
}

fn impure_initializer(at: Span) -> Error {
    Error::new(
        at,
        "local initializer must be a pure expression of parameters and constants",
    )
}

impl Builder<'_> {
    pub(super) fn require_body(&self, at: Span) -> Result<()> {
        if self.in_initializer {
            return Err(impure_initializer(at));
        }
        Ok(())
    }

    pub(super) fn starts_local(&self, input: ParseStream) -> bool {
        input.peek(kw::local)
            && input.peek2(syn::token::Brace)
            && self.store.definitions().type_id("local").is_none()
    }

    pub(super) fn local_declarations(&mut self, input: ParseStream, helper: bool) -> Result<()> {
        let span = input.span();
        input.parse::<kw::local>()?;
        let declarations;
        braced!(declarations in input);
        if declarations.is_empty() {
            return Err(Error::new(span, "expected at least one local declaration"));
        }
        let mut locals = Vec::new();
        let mut initializers = Vec::new();
        while !declarations.is_empty() {
            let id = name(&declarations)?;
            let text = id.to_string();
            if crate::builtin(&id)
                || shared::reserved(&text)
                || stm_ir::reserved_type(&text)
                || text.starts_with("__")
                || matches!(
                    text.as_str(),
                    "local" | "BitSet" | "Stack" | "Vec" | "cast" | "bounded" | "or_else"
                )
                || self.locals.contains_key(&id)
                || (!helper && self.scratch.contains_key(&id))
                || self.mutable.contains_key(&id)
                || self.fields.contains_key(&id)
                || self.store.definitions().type_id(&text).is_some()
                || self
                    .helpers
                    .is_some_and(|helpers| helpers.contains_key(&id))
                || self.active.contains(&id)
            {
                return Err(Error::new(id.span(), "duplicate or reserved local name"));
            }
            declarations.parse::<Token![:]>()?;
            if declarations.peek(syn::token::Bracket)
                || (declarations.peek2(Token![<]) && !declarations.peek(kw::Ref))
            {
                if helper {
                    return Err(Error::new(
                        id.span(),
                        "local containers require the transaction start",
                    ));
                }
                if locals.len() == MAX_CELLS {
                    return Err(Error::new(
                        id.span(),
                        "too many local declarations (maximum 32)",
                    ));
                }
                let local = shape(&declarations, self.store.definitions())?;
                if let Local::Filled(ty, n) = local {
                    initializers.push(Initializer::parse(
                        &declarations,
                        Destination::Array(locals.len(), n),
                        ty,
                    )?);
                }
                self.scratch.insert(id, (locals.len(), local));
                locals.push(local);
            } else {
                let t = if declarations.peek(kw::Ref) {
                    shared::reference_type(&declarations, self.store, self.fields)?
                } else {
                    element(&declarations, self.store.definitions())?
                };
                let local = self.mutable.len();
                self.mutable.insert(id, (local, t));
                initializers.push(Initializer::parse(
                    &declarations,
                    Destination::Variable(local),
                    t,
                )?);
            }
            if !declarations.is_empty() {
                declarations.parse::<Token![,]>()?;
            }
        }
        if !locals.is_empty() && LocalLayout::checked(&locals, self.store.definitions()).is_none() {
            let requested = locals
                .iter()
                .try_fold(0u64, |n, local| {
                    n.checked_add(local.words(self.store.definitions())?)
                })
                .ok_or_else(|| Error::new(span, "local storage size overflow"))?;
            return Err(Error::new(
                span,
                format!("local storage requires {requested} words (maximum {MAX_LOCAL_WORDS})"),
            ));
        }
        if !locals.is_empty() {
            self.push(Step::LocalDecl(locals), Ty::Unit, span)?;
        }
        if self.promote
            && !self.mutable.is_empty()
            && self
                .mutable
                .values()
                .all(|(_, t)| !matches!(t, Ty::Value(Type::Struct(_))))
        {
            self.unrolled = Some(Vec::with_capacity(self.mutable.len()));
        }
        for Initializer {
            span: at,
            dest,
            ty,
            tokens,
        } in initializers
        {
            let start = self.code.len();
            self.in_initializer = true;
            let value = (|expr: ParseStream| self.value_expr(expr, 0, 0)).parse2(tokens);
            self.in_initializer = false;
            let value = value?;
            if !self.code[start..].iter().all(|s| {
                matches!(
                    s,
                    Step::Literal(_)
                        | Step::Binary(..)
                        | Step::Neg(_)
                        | Step::Not(_)
                        | Step::Cast(..)
                        | Step::Construct { .. }
                        | Step::Project(..)
                        | Step::Call(
                            Operation {
                                method: Method::Null | Method::IsNull | Method::SameRef,
                                ..
                            },
                            _
                        )
                )
            }) {
                return Err(impure_initializer(at));
            }
            self.expect(value, ty, at)?;
            let step = match dest {
                Destination::Variable(_) if self.unrolled.is_some() => {
                    self.unrolled.as_mut().unwrap().push(value);
                    self.transfer_alias(value, ty, at)?;
                    continue;
                }
                Destination::Variable(local) => Step::LocalInit { local, ty, value },
                Destination::Array(local, _) => Step::LocalFill { local, value },
            };
            self.push(step, Ty::Unit, at)?;
        }
        Ok(())
    }

    pub(super) fn starts_assignment(&self, input: ParseStream) -> Result<bool> {
        if !input.peek(Ident) {
            return Ok(false);
        }
        let look = input.fork();
        let id = name(&look)?;
        if !self.mutable.contains_key(&id) {
            return Ok(false);
        }
        if look.peek(Token![.]) {
            look.parse::<Token![.]>()?;
            name(&look)?;
        }
        Ok(look.peek(Token![=]) && !look.peek(Token![==]))
    }

    fn local_field(&self, input: ParseStream, ty: Ty) -> Result<(Option<usize>, Ty)> {
        if !input.peek(Token![.]) {
            return Ok((None, ty));
        }
        input.parse::<Token![.]>()?;
        let field = name(input)?;
        let Ty::Value(Type::Struct(id)) = ty else {
            return Err(Error::new(field.span(), "expected a struct local"));
        };
        let (index, (_, field_ty)) = self
            .store
            .definitions()
            .structure(id)
            .unwrap()
            .fields
            .iter()
            .enumerate()
            .find(|(_, (f, _))| field == f)
            .ok_or_else(|| Error::new(field.span(), "unknown local field"))?;
        Ok((Some(index), Ty::Value(*field_ty)))
    }

    // SSA aliases need neither a mutable slot nor a second register. Keep
    // wide transfers in the instruction stream at their original positions.
    fn transfer_alias(&mut self, value: usize, ty: Ty, at: Span) -> Result<()> {
        if ty.words(self.store.definitions()) != Some(1) {
            self.push(Step::LocalTransfer { ty, value }, Ty::Unit, at)?;
        }
        Ok(())
    }

    pub(super) fn read_local(
        &mut self,
        input: ParseStream,
        local: usize,
        ty: Ty,
        at: Span,
    ) -> Result<usize> {
        self.require_body(at)?;
        let (field, ty) = self.local_field(input, ty)?;
        if let Some(aliases) = &self.unrolled {
            let value = aliases[local];
            self.transfer_alias(value, ty, at)?;
            return Ok(value);
        }
        // Reuse a whole single-word write's immutable source in the same block.
        // A branch or loop that may update this local ends the equivalence.
        if field.is_none() && ty.words(self.store.definitions()) == Some(1) {
            for (distance, step) in self.code.iter().rev().enumerate() {
                match *step {
                    Step::LocalRead {
                        local: source,
                        field: None,
                    } if source == local => {
                        return Ok(self.types.len() - distance - 1);
                    }
                    Step::LocalWrite {
                        local: dst,
                        field,
                        value,
                    } if dst == local => {
                        if field.is_none() {
                            return Ok(value);
                        }
                        break;
                    }
                    Step::If { .. }
                    | Step::Repeat { .. }
                    | Step::Match { .. }
                    | Step::OrElse { .. }
                        if stm_ir::containers::written_locals(std::slice::from_ref(step))
                            .contains(&local) =>
                    {
                        break;
                    }
                    _ => {}
                }
            }
        }
        self.push(Step::LocalRead { local, field }, ty, at)
    }

    pub(super) fn assign_local(&mut self, input: ParseStream, depth: usize) -> Result<()> {
        self.require_body(input.span())?;
        let id = name(input)?;
        let (local, ty) = self.mutable[&id];
        let (field, ty) = self.local_field(input, ty)?;
        input.parse::<Token![=]>()?;
        let value = self.value_expr(input, 0, depth)?;
        self.expect(value, ty, id.span())?;
        input.parse::<Token![;]>()?;
        if let Some(aliases) = &mut self.unrolled {
            if !self.linear {
                // This alias would escape its SSA block. Keep the original
                // resource diagnostic instead of lowering an invalid join.
                return Err(Error::new(id.span(), "local needs mutable storage"));
            }
            aliases[local] = value;
            return self.transfer_alias(value, ty, id.span());
        }
        self.push(
            Step::LocalWrite {
                local,
                field,
                value,
            },
            Ty::Unit,
            id.span(),
        )?;
        Ok(())
    }

    pub(super) fn is_scratch_array(&self, id: &Ident) -> bool {
        self.active.len() == 1
            && matches!(
                self.scratch.get(id),
                Some((_, Local::Array(_) | Local::Filled(..)))
            )
    }

    /// The shorthand accepts exactly one bare array name, never a subexpression.
    pub(super) fn push_array_argument(&mut self, args: ParseStream) -> Result<Option<usize>> {
        if !args.peek(Ident) {
            return Ok(None);
        }
        let look = args.fork();
        let id = name(&look)?;
        look.parse::<Option<Token![,]>>()?;
        if !look.is_empty() || !self.is_scratch_array(&id) {
            return Ok(None);
        }
        name(args)?;
        args.parse::<Option<Token![,]>>()?;
        self.local_method(&id, LocalMethod::ToArray, None, id.span())
            .map(Some)
    }

    pub(super) fn local_op(
        &mut self,
        id: Ident,
        input: ParseStream,
        depth: usize,
    ) -> Result<usize> {
        self.require_body(id.span())?;
        let (local, kind) = self.scratch[&id];
        if !input.peek(Token![.]) {
            if self.is_scratch_array(&id) {
                return Err(Error::new(
                    id.span(),
                    format!("use {id}.to_array() to take a local array value"),
                ));
            }
            return Err(Error::new(
                id.span(),
                "a local container cannot be used as a value",
            ));
        }
        input.parse::<Token![.]>()?;
        let op = name(input)?;
        let args;
        parenthesized!(args in input);
        if op == "set" {
            if !kind.indexed() {
                return Err(Error::new(op.span(), "set requires a local Vec or array"));
            }
            let index = self.value_expr(&args, 0, depth)?;
            self.expect(index, WORD, op.span())?;
            args.parse::<Token![,]>()?;
            let value = self.value_expr(&args, 0, depth)?;
            self.expect(value, kind.element(), op.span())?;
            args.parse::<Option<Token![,]>>()?;
            if !args.is_empty() {
                return Err(args.error("expected set(index, value)"));
            }
            return self.push(
                Step::LocalSet {
                    local,
                    index,
                    value,
                },
                Ty::Unit,
                op.span(),
            );
        }
        use LocalMethod::*;
        let method = match op.to_string().as_str() {
            "push_back" => PushBack,
            "pop_front" => PopFront,
            "len" => Len,
            "push" => Push,
            "pop" => Pop,
            "get" => Get,
            "is_empty" => IsEmpty,
            "clear" => Clear,
            "contains" => Contains,
            "insert" => Insert,
            "remove" => Remove,
            "to_array" => ToArray,
            "copy_from" => CopyFrom,
            _ => return Err(Error::new(op.span(), "unknown local operation")),
        };
        let operand = if args.is_empty() {
            None
        } else {
            let r = self.value_expr(&args, 0, depth)?;
            args.parse::<Option<Token![,]>>()?;
            if !args.is_empty() {
                return Err(args.error("too many local operation arguments"));
            }
            Some(r)
        };
        self.local_method(&id, method, operand, op.span())
    }

    fn local_method(
        &mut self,
        id: &Ident,
        method: LocalMethod,
        operand: Option<usize>,
        at: Span,
    ) -> Result<usize> {
        let (local, kind) = self.scratch[id];
        if matches!(method, LocalMethod::ToArray | LocalMethod::CopyFrom) {
            self.require_body(at)?;
            let (Local::Array(n) | Local::Filled(_, n)) = kind else {
                return Err(Error::new(
                    at,
                    "to_array and copy_from require a local array",
                ));
            };
            let expected = array::checked(self.store.definitions(), kind.element(), n, at)?;
            if let (LocalMethod::CopyFrom, Some(r)) = (method, operand) {
                self.expect(r, expected, at)?;
            }
        }
        let ty = kind
            .verify(method, operand.map(|r| self.types[r]))
            .ok_or_else(|| Error::new(at, "invalid local operation or operand type"))?;
        self.push(
            Step::LocalOp {
                local,
                method,
                operand,
            },
            ty,
            at,
        )
    }
}
