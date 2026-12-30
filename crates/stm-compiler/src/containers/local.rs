//! A single declaration block belongs to the transaction, never a helper.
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

    pub(super) fn local_declarations(&mut self, input: ParseStream) -> Result<()> {
        let span = input.span();
        input.parse::<kw::local>()?;
        let declarations;
        braced!(declarations in input);
        if declarations.is_empty() {
            return Err(Error::new(span, "expected at least one local declaration"));
        }
        let mut locals = Vec::new();
        while !declarations.is_empty() {
            let id = name(&declarations)?;
            if locals.len() == MAX_CELLS {
                return Err(Error::new(
                    id.span(),
                    "too many local declarations (maximum 32)",
                ));
            }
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
                || self.scratch.contains_key(&id)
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
            let local = shape(&declarations)?;
            self.scratch.insert(id, (locals.len(), local));
            locals.push(local);
            if !declarations.is_empty() {
                declarations.parse::<Token![,]>()?;
            }
        }
        if LocalLayout::checked(&locals).is_none() {
            // At most 32 u32 capacities, plus two header words per queue.
            let requested: u64 = locals.iter().map(|local| local.words()).sum();
            return Err(Error::new(
                span,
                format!("local storage requires {requested} words (maximum {MAX_LOCAL_WORDS})"),
            ));
        }
        self.push(Step::LocalDecl(locals), Ty::Unit, span)?;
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
