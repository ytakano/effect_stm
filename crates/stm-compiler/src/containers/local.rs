//! Value locals belong to each function. Scratch containers belong to the transaction.
//! SSA registers carry operation results only. Names are resolved here.
use super::*;
use stm_ir::{
    MAX_CELLS,
    containers::{Local, LocalLayout, LocalMethod, MAX_LOCAL_WORDS},
};

fn capacity(input: ParseStream) -> Result<u32> {
    let at = input.span();
    let n = number(input)?;
    if n == 0 {
        return Err(Error::new(at, "local capacity must be positive"));
    }
    Ok(n)
}

fn element(input: ParseStream) -> Result<()> {
    let item = name(input)?;
    if item != "u32" {
        return Err(Error::new(item.span(), "local elements must be u32"));
    }
    Ok(())
}

fn shape(input: ParseStream) -> Result<Local> {
    if input.peek(syn::token::Bracket) {
        let array;
        syn::bracketed!(array in input);
        element(&array)?;
        array.parse::<Token![;]>()?;
        let n = capacity(&array)?;
        if !array.is_empty() {
            return Err(array.error("expected [u32; N]"));
        }
        return Ok(Local::Array(n));
    }
    let kind = name(input)?;
    let constructor: fn(u32) -> Local = match kind.to_string().as_str() {
        "Queue" => Local::Queue,
        "BitSet" => Local::BitSet,
        "Stack" => Local::Stack,
        "Vec" => Local::Vec,
        _ => {
            return Err(Error::new(
                kind.span(),
                "expected local Queue<u32, N>, Stack<u32, N>, Vec<u32, N>, BitSet<N> or [u32; N]",
            ));
        }
    };
    input.parse::<Token![<]>()?;
    if kind != "BitSet" {
        element(input)?;
        input.parse::<Token![,]>()?;
    }
    let n = capacity(input)?;
    input.parse::<Token![>]>()?;
    Ok(constructor(n))
}

impl Builder<'_> {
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
            if declarations.peek(syn::token::Bracket) || declarations.peek2(Token![<]) {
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
                let local = shape(&declarations)?;
                self.scratch.insert(id, (locals.len(), local));
                locals.push(local);
            } else {
                let t = ty(&declarations, self.store.definitions())?;
                if t.local_target(None, self.store.definitions()).is_none() {
                    return Err(Error::new(id.span(), "expected a reference-free DSL value"));
                }
                declarations.parse::<Token![=]>()?;
                // Delay expressions until all scratch declarations occupy their single prefix.
                let mut tokens = TokenStream::new();
                while !declarations.is_empty() && !declarations.peek(Token![,]) {
                    tokens.extend([declarations.parse::<TokenTree>()?]);
                }
                if tokens.is_empty() {
                    return Err(declarations.error("missing local initializer"));
                }
                let local = self.mutable.len();
                self.mutable.insert(id.clone(), (local, t));
                initializers.push((id.span(), local, t, tokens));
            }
            if !declarations.is_empty() {
                declarations.parse::<Token![,]>()?;
            }
        }
        if !locals.is_empty() && LocalLayout::checked(&locals).is_none() {
            // At most 32 u32 capacities, plus two header words per queue.
            let requested: u64 = locals.iter().map(|local| local.words()).sum();
            return Err(Error::new(
                span,
                format!("local storage requires {requested} words (maximum {MAX_LOCAL_WORDS})"),
            ));
        }
        if !locals.is_empty() {
            self.push(Step::LocalDecl(locals), Ty::Unit, span)?;
        }
        for (at, local, ty, tokens) in initializers {
            let start = self.code.len();
            let value = (|expr: ParseStream| self.value_expr(expr, 0, 0)).parse2(tokens)?;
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
                )
            }) {
                return Err(Error::new(
                    at,
                    "local initializer must be a pure expression of parameters and constants",
                ));
            }
            self.expect(value, ty, at)?;
            self.push(Step::LocalInit { local, ty, value }, Ty::Unit, at)?;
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

    pub(super) fn read_local(
        &mut self,
        input: ParseStream,
        local: usize,
        ty: Ty,
        at: Span,
    ) -> Result<usize> {
        let (field, ty) = self.local_field(input, ty)?;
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
        let id = name(input)?;
        let (local, ty) = self.mutable[&id];
        let (field, ty) = self.local_field(input, ty)?;
        input.parse::<Token![=]>()?;
        let value = self.value_expr(input, 0, depth)?;
        self.expect(value, ty, id.span())?;
        input.parse::<Token![;]>()?;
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

    pub(super) fn local_op(
        &mut self,
        id: Ident,
        input: ParseStream,
        depth: usize,
    ) -> Result<usize> {
        let (local, kind) = self.scratch[&id];
        if !input.peek(Token![.]) {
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
            self.expect(value, WORD, op.span())?;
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
        let ty = kind
            .verify(method, operand.map(|r| self.types[r]))
            .ok_or_else(|| Error::new(op.span(), "invalid local operation or operand type"))?;
        self.push(
            Step::LocalOp {
                local,
                method,
                operand,
            },
            ty,
            op.span(),
        )
    }
}
