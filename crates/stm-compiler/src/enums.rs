//! Lower enum construction, pattern aliases and expression-valued arms.
use super::{Binding, Block, Builder, name, parse_fields};
use stm_ir::{Arm, EnumDef, Instruction, MAX_REGISTERS, MAX_VARIANTS, StructDef, Type, Value};
use syn::{Error, Ident, Result, Token, braced, parse::ParseStream};

pub(super) fn parse(id: Ident, input: ParseStream) -> Result<EnumDef> {
    let body;
    braced!(body in input);
    let mut variants = Vec::<StructDef>::new();
    while !body.is_empty() {
        let variant = name(&body)?;
        if variants.len() == MAX_VARIANTS {
            return Err(Error::new(variant.span(), "more than 16 variants"));
        }
        if variants.iter().any(|v| variant == v.name) {
            return Err(Error::new(variant.span(), "duplicate enum variant"));
        }
        let definition = if body.peek(syn::token::Brace) {
            parse_fields(variant, &body, true)?
        } else {
            StructDef {
                name: variant.to_string(),
                fields: Vec::new(),
            }
        };
        variants.push(definition);
        if !body.is_empty() {
            body.parse::<Token![,]>()?;
        }
    }
    if variants.is_empty() {
        return Err(Error::new(id.span(), "expected at least one variant"));
    }
    Ok(EnumDef {
        name: id.to_string(),
        variants,
    })
}

pub(super) fn variant(def: &EnumDef, input: ParseStream) -> Result<usize> {
    input.parse::<Token![::]>()?;
    let variant = name(input)?;
    def.variants
        .iter()
        .position(|v| variant == v.name)
        .ok_or_else(|| Error::new(variant.span(), "unknown enum variant"))
}

pub(super) fn pattern(
    def: &StructDef,
    input: ParseStream,
    mut bind: impl FnMut(Ident, usize) -> Result<()>,
) -> Result<()> {
    if def.fields.is_empty() {
        return Ok(());
    }
    let pattern;
    let braces = braced!(pattern in input);
    let mut bound = vec![false; def.fields.len()];
    while !pattern.is_empty() {
        let field = name(&pattern)?;
        let index = def
            .fields
            .iter()
            .position(|(n, _)| field == n)
            .ok_or_else(|| Error::new(field.span(), "unknown pattern field"))?;
        if bound[index] {
            return Err(Error::new(field.span(), "duplicate pattern field"));
        }
        bound[index] = true;
        let alias = if pattern.peek(Token![:]) {
            pattern.parse::<Token![:]>()?;
            name(&pattern)?
        } else {
            field
        };
        bind(alias, index)?;
        if !pattern.is_empty() {
            pattern.parse::<Token![,]>()?;
        }
    }
    if bound.contains(&false) {
        return Err(Error::new(braces.span.close(), "missing pattern field"));
    }
    Ok(())
}

impl Builder<'_> {
    pub(super) fn allocate(&mut self, span: proc_macro2::Span, ty: Type) -> Result<()> {
        if self.types.len() + self.values.width(ty).unwrap() > MAX_REGISTERS {
            return Err(self.limit_error(span, "registers", MAX_REGISTERS));
        }
        self.types.extend(self.values.components(ty).unwrap());
        Ok(())
    }

    fn variant(&self, ty: &Ident, input: ParseStream) -> Result<(usize, usize)> {
        let Type::Enum(id) = self.declared_type(ty)? else {
            return Err(Error::new(ty.span(), "expected an enum type"));
        };
        let tag = variant(self.values.definitions.enumeration(id).unwrap(), input)?;
        Ok((id, tag))
    }

    pub(super) fn construct_enum(
        &mut self,
        ty: Ident,
        input: ParseStream,
        allow_fields: bool,
    ) -> Result<Value> {
        let (id, tag) = self.variant(&ty, input)?;
        let definitions = self.values.definitions.clone();
        let def = &definitions.enumeration(id).unwrap().variants[tag];
        let payload = if def.fields.is_empty() {
            Vec::new()
        } else {
            if !allow_fields {
                return Err(Error::new(ty.span(), "parenthesize this construction"));
            }
            self.construct_fields(def, input)?
        };
        let dst = self.types.len();
        self.allocate(ty.span(), Type::Enum(id))?;
        let fields = self.values.payloads.len();
        self.values
            .payloads
            .push(payload.into_iter().enumerate().collect());
        self.emit(
            ty.span(),
            Instruction::Construct {
                dst,
                id,
                tag,
                fields,
            },
        )?;
        Ok(Value::Register(dst))
    }

    fn pattern(&mut self, input: ParseStream, id: usize, tag: usize, start: usize) -> Result<()> {
        let definitions = self.values.definitions.clone();
        let def = &definitions.enumeration(id).unwrap().variants[tag];
        pattern(def, input, |alias, index| {
            self.bind(alias, Binding::Value(Value::Payload(start, index)))
        })?;
        if !def.fields.is_empty() {
            self.payload_types.insert(start, (id, tag));
        }
        Ok(())
    }

    pub(super) fn finish_join(
        &mut self,
        span: proc_macro2::Span,
        dst: usize,
        ty: Type,
    ) -> Result<()> {
        if dst + self.values.width(ty).unwrap() > MAX_REGISTERS
            || self
                .limits
                .as_mut()
                .is_some_and(|limits| limits.finish_join(dst, ty, &self.values).is_err())
        {
            return Err(self.limit_error(span, "registers", MAX_REGISTERS));
        }
        Ok(())
    }

    pub(super) fn match_expression(&mut self, input: ParseStream) -> Result<Value> {
        let span = input.span();
        input.parse::<Token![match]>()?;
        // Each pending subject nested directly inside a subject must
        // eventually supply an enum result before its parent can dispatch.
        if self.subject_depth > MAX_REGISTERS {
            return Err(self.limit_error(span, "registers", MAX_REGISTERS));
        }
        self.subject_depth += 1;
        let value = self.parse_expression(input, false)?;
        self.subject_depth -= 1;
        self.dispatch(span, input, value)
    }

    fn dispatch(
        &mut self,
        span: proc_macro2::Span,
        input: ParseStream,
        value: Value,
    ) -> Result<Value> {
        let Type::Enum(id) = self.value_type(value) else {
            return Err(Error::new(span, "expected an enum match subject"));
        };
        let pc = self.program.instructions.len();
        let arms = self.values.arms.len();
        self.values.arms.push(Vec::new());
        let branch = |end, result| Instruction::Match {
            value,
            id,
            arms,
            end,
            result,
        };
        self.emit(span, branch(0, None))?;
        let body;
        let braces = braced!(body in input);
        let mut seen = vec![
            false;
            self.values
                .definitions
                .enumeration(id)
                .unwrap()
                .variants
                .len()
        ];
        let mut output = None;
        while !body.is_empty() {
            let ty = name(&body)?;
            let (actual, tag) = self.variant(&ty, &body)?;
            if actual != id {
                return Err(Error::new(ty.span(), "match pattern type mismatch"));
            }
            if seen[tag] {
                return Err(Error::new(ty.span(), "duplicate match arm"));
            }
            seen[tag] = true;
            let scope = self.names.len();
            let start = self.program.instructions.len();
            self.values.arms[arms].push(Arm { tag, start });
            self.pattern(&body, id, tag, start)?;
            body.parse::<Token![=>]>()?;
            let arm;
            let block = braced!(arm in body);
            if let Some(result) = self.block(&arm, Block::Arm, None)? {
                if output.is_some_and(|old| old != result) {
                    return Err(Error::new(block.span.close(), "match arm type mismatch"));
                }
                output = Some(result);
            }
            if start == self.program.instructions.len() {
                return Err(Error::new(block.span.close(), "empty match arm"));
            }
            self.names.truncate(scope);
            body.parse::<Option<Token![,]>>()?;
        }
        if seen.contains(&false) {
            return Err(Error::new(braces.span.close(), "non-exhaustive match"));
        }
        let result = if let Some(ty) = output {
            let dst = self.types.len();
            self.finish_join(span, dst, ty)?;
            self.allocate(span, ty)?;
            Some((dst, ty))
        } else {
            None
        };
        self.program.instructions[pc] = branch(self.program.instructions.len(), result);
        match result {
            Some((dst, Type::Struct(id))) => {
                Ok(self.record(id, (dst..self.types.len()).map(Value::Register)))
            }
            Some((dst, _)) => Ok(Value::Register(dst)),
            // No value exists. A tail consumes this marker without emitting
            // Return or Yield. Any following instruction must fail reachability.
            None => Ok(super::NO_JOIN),
        }
    }
}
