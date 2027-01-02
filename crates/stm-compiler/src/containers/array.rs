//! Array values are distinct from indexed shared fields and scratch arrays.
use super::*;
use stm_ir::containers::MAX_ARRAY_WORDS;
use syn::bracketed;

/// Only shared function signatures and Queue/Deque elements opt into this grammar.
pub(super) fn value_type(input: ParseStream, defs: &Definitions) -> Result<Ty> {
    if !input.peek(syn::token::Bracket) {
        return ty(input, defs);
    }
    let inner;
    let span = bracketed!(inner in input).span.open();
    let element = ty(&inner, defs)?;
    inner.parse::<Token![;]>()?;
    checked(defs, element, length(&inner)?, span)
}

fn length(input: ParseStream) -> Result<u32> {
    let literal: Literal = input.parse()?;
    let text = literal.to_string();
    let n = integer(&text).ok_or_else(|| {
        Error::new(
            literal.span(),
            format!(
                "expected a u32 array length, requested {text} (maximum {})",
                u32::MAX
            ),
        )
    })?;
    if !input.is_empty() {
        return Err(input.error("array length must be a single integer literal"));
    }
    Ok(n)
}

pub(super) fn checked(defs: &Definitions, element: Ty, n: u32, span: Span) -> Result<Ty> {
    let Ty::Value(item) = element else {
        return Err(invalid_element(defs, element, span));
    };
    let ty = Ty::Array(item, n);
    if ty.words(defs).is_some() {
        return Ok(ty);
    }
    if n == 0 {
        return Err(Error::new(span, "array length must be positive"));
    }
    if let Some(width) = element.words(defs)
        && (item.is_scalar() || matches!(item, Type::Struct(_)))
    {
        let words = u64::from(width) * u64::from(n);
        let name = comparison_type(defs, ty);
        return Err(Error::new(
            span,
            format!("{name} requires {words} words (maximum {MAX_ARRAY_WORDS})"),
        ));
    }
    Err(invalid_element(defs, element, span))
}

fn invalid_element(defs: &Definitions, element: Ty, span: Span) -> Error {
    let name = comparison_type(defs, element);
    Error::new(
        span,
        format!("invalid array element {name}, expected a scalar or reference-free struct"),
    )
}

impl Builder<'_> {
    pub(super) fn array_expression(&mut self, input: ParseStream, depth: usize) -> Result<usize> {
        if self.helpers.is_none() {
            return Err(input.error("array values require pub shared"));
        }
        let inner;
        let span = bracketed!(inner in input).span.open();
        if inner.is_empty() {
            return Err(Error::new(span, "array length must be positive"));
        }
        let first = self.value_expr(&inner, 0, depth)?;
        let element = self.types[first];
        if inner.peek(Token![;]) {
            inner.parse::<Token![;]>()?;
            let ty = checked(self.store.definitions(), element, length(&inner)?, span)?;
            return self.push(Step::ArrayRepeat { ty, value: first }, ty, span);
        }
        let mut values = vec![first];
        while !inner.is_empty() {
            inner.parse::<Token![,]>()?;
            if inner.is_empty() {
                break;
            }
            let at = inner.span();
            let r = self.value_expr(&inner, 0, depth)?;
            self.expect(r, element, at)?;
            values.push(r);
            // Repeated uses of an existing binding consume no instructions.
            if values.len() > MAX_ARRAY_WORDS as usize {
                return Err(Error::new(
                    at,
                    format!("too many array elements (maximum {MAX_ARRAY_WORDS})"),
                ));
            }
        }
        let ty = checked(self.store.definitions(), element, values.len() as u32, span)?;
        self.push(Step::ArrayLiteral { ty, values }, ty, span)
    }
}
