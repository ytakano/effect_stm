//! A single declaration block belongs to the transaction, never a helper.
//! SSA registers carry operation results only. Names are resolved here.
use super::*;
use stm_ir::{
    MAX_CELLS,
    containers::{Local, LocalLayout, LocalMethod, MAX_LOCAL_WORDS},
};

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
                    "local" | "BitSet" | "cast" | "bounded" | "or_else"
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
            let kind = name(&declarations)?;
            if kind != "Queue" && kind != "BitSet" {
                return Err(Error::new(
                    kind.span(),
                    "expected local Queue<u32, N> or BitSet<N>",
                ));
            }
            declarations.parse::<Token![<]>()?;
            if kind == "Queue" {
                let item = name(&declarations)?;
                if item != "u32" {
                    return Err(Error::new(item.span(), "local queue elements must be u32"));
                }
                declarations.parse::<Token![,]>()?;
            }
            let at = declarations.span();
            let capacity = number(&declarations)?;
            if capacity == 0 {
                return Err(Error::new(at, "local capacity must be positive"));
            }
            declarations.parse::<Token![>]>()?;
            let local = if kind == "Queue" {
                Local::Queue(capacity)
            } else {
                Local::BitSet(capacity)
            };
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
        use LocalMethod::*;
        let method = match op.to_string().as_str() {
            "push_back" => PushBack,
            "pop_front" => PopFront,
            "len" => Len,
            "is_empty" => IsEmpty,
            "clear" => Clear,
            "contains" => Contains,
            "insert" => Insert,
            "remove" => Remove,
            _ => return Err(Error::new(op.span(), "unknown local operation")),
        };
        let args;
        parenthesized!(args in input);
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
