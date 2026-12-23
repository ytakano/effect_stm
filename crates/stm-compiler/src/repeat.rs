//! Lower a closed loop body without expanding its iterations or helper calls.

use super::{Binding, Builder, builtin, integer, name, parse_binary};
use proc_macro2::{Delimiter, Literal, Span};
use std::collections::HashMap;
use stm_ir::{
    Argument, Expression, Instruction, Location, MAX_INSTRUCTIONS, MAX_REGISTERS, Type, Value,
    repeat::{MAX_DEPTH, MAX_ITERATIONS, Repeat, Step},
};
use syn::{
    Error, Ident, Result, Token, braced, bracketed, parenthesized,
    parse::{ParseStream, discouraged::Speculative},
};

// Only a capacity failure after expanding a candidate can trigger a
// second pass. A helper or a compact pass can never request a retry.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LoopMode {
    Helper,
    Original,
    Unrolled,
    Retry,
    Compact,
}

impl LoopMode {
    pub(super) fn capacity_error(mode: &std::cell::Cell<Self>) {
        if mode.get() == Self::Unrolled {
            mode.set(Self::Retry);
        }
    }
}

enum Count {
    Name(Ident),
    Constant(u32),
}

struct Header {
    index: Ident,
    limit: u32,
    count: Option<Count>,
}

fn number(input: ParseStream) -> Result<u32> {
    let token: Literal = input.parse()?;
    integer(&token.to_string()).ok_or_else(|| Error::new(token.span(), "expected a u32 literal"))
}

impl Header {
    fn parse(input: ParseStream, structured: bool) -> Result<Self> {
        input.parse::<Token![for]>()?;
        let index = name(input)?;
        input.parse::<Token![in]>()?;
        let start = input.span();
        if number(input)? != 0 {
            return Err(Error::new(start, "loop must start at zero"));
        }
        input.parse::<Token![..]>()?;
        let max = if structured { MAX_ITERATIONS } else { 32 };
        let bound = |tokens: ParseStream| {
            let span = tokens.span();
            number(tokens)
                .ok()
                .filter(|n| (1..=max).contains(n))
                .ok_or_else(|| Error::new(span, format!("expected loop bound in 1..={max}")))
        };
        let (limit, count) = if structured && input.peek(Ident) {
            let id = name(input)?;
            if id != "bounded" {
                return Err(Error::new(
                    id.span(),
                    "expected a literal or bounded(count, MAX)",
                ));
            }
            let args;
            parenthesized!(args in input);
            let count = if args.peek(Ident) {
                Count::Name(name(&args)?)
            } else {
                Count::Constant(number(&args)?)
            };
            args.parse::<Token![,]>()?;
            let limit = bound(&args)?;
            if !args.is_empty() {
                return Err(args.error("expected end of bounded(count, MAX)"));
            }
            (limit, Some(count))
        } else {
            (bound(input)?, None)
        };
        Ok(Self {
            index,
            limit,
            count,
        })
    }
}

// Only syntax that was never valid in an unrolled loop can select a
// structured body before the first expansion of a short literal loop.
fn structured_control(input: ParseStream) -> bool {
    let mut cursor = input.cursor();
    while let Some((_, next)) = cursor.token_tree() {
        if cursor.ident().is_some_and(|(id, _)| id == "for")
            || cursor
                .group(Delimiter::Brace)
                .is_some_and(|(body, _, _)| body.ident().is_some_and(|(id, _)| id == "break"))
        {
            return true;
        }
        cursor = next;
    }
    false
}

impl Builder<'_> {
    pub(super) fn for_loop(&mut self, input: ParseStream, carry: Option<usize>) -> Result<()> {
        if self.iteration.is_some() {
            return Err(input.error("nested loops are not supported in unrolled loops"));
        }
        self.contains_loop = true;
        let span = input.span();
        let slot = carry.filter(|_| self.loops.get() != LoopMode::Helper);
        let header = Header::parse(input, slot.is_some())?;
        let body;
        braced!(body in input);
        let Some(slot) = slot else {
            return self.unroll(&body, header.index, header.limit, carry);
        };
        let short = header.limit <= 32 && header.count.is_none();
        let required = !short || structured_control(&body);
        if self.loops.get() == LoopMode::Compact || required {
            // A failed eligibility check must not leak helper IDs, operands
            // or parser state into the legacy expansion.
            let fork = body.fork();
            let mut parser = Body {
                root: self,
                frames: Vec::new(),
                helpers: self.repeat_helpers.clone(),
                total_steps: self.repeat_steps,
                call_depth: 0,
            };
            let (id, Binding::Value(initial)) = &self.names[slot] else {
                unreachable!()
            };
            let candidate = if self.value_type(*initial) == Type::U32 {
                parser.parse(&fork, id.clone(), *initial, &header)
            } else {
                Err(Error::new(id.span(), "structured loop carry must be u32"))
            };
            match candidate {
                Ok(repeat) => {
                    body.advance_to(&fork);
                    (self.repeat_helpers, self.repeat_steps) = (parser.helpers, parser.total_steps);
                    let dst = self.types.len();
                    if dst == MAX_REGISTERS {
                        return Err(self.register_limit(span));
                    }
                    let body = self.repeats.bodies.len();
                    self.emit(span, Instruction::Repeat { dst, body })?;
                    self.repeats.bodies.push(repeat);
                    self.types.push(Type::U32);
                    self.names[slot].1 = Binding::Value(Value::Register(dst));
                    return Ok(());
                }
                Err(error) if required || parser.total_steps > MAX_INSTRUCTIONS => {
                    return Err(error);
                }
                Err(_) => {}
            }
        }
        if self.loops.get() == LoopMode::Original {
            self.loops.set(LoopMode::Unrolled);
        }
        self.unroll(&body, header.index, header.limit, carry)
    }
}

#[derive(Default)]
struct Frame {
    names: HashMap<Ident, Value>,
    captures: Vec<Value>,
    steps: Vec<Step>,
    registers: usize,
}

struct Body<'a, 'b> {
    root: &'a Builder<'b>,
    frames: Vec<Frame>,
    helpers: Vec<Ident>,
    // Includes earlier retained bodies and every frame of this candidate.
    // Only commit the count when the candidate is retained.
    total_steps: usize,
    call_depth: usize,
}

impl Body<'_, '_> {
    fn frame(&mut self) -> &mut Frame {
        self.frames.last_mut().expect("inside loop")
    }

    fn fresh(&self, id: &Ident) -> Result<()> {
        if builtin(id)
            || self.root.indices.contains_key(id)
            || self.root.names.iter().any(|(other, _)| other == id)
            || self.frames.iter().any(|frame| frame.names.contains_key(id))
        {
            return Err(Error::new(id.span(), "duplicate or reserved binding"));
        }
        Ok(())
    }

    fn lookup(&mut self, id: &Ident) -> Result<Value> {
        let (start, mut value) = if let Some((i, value)) = self
            .frames
            .iter()
            .enumerate()
            .rev()
            .find_map(|(i, f)| f.names.get(id).map(|&v| (i, v)))
        {
            (i + 1, value)
        } else {
            let Binding::Value(value) = self.root.resolve(id)? else {
                return Err(Error::new(id.span(), "expected a u32 operand"));
            };
            if self.root.value_type(value) != Type::U32 {
                return Err(Error::new(id.span(), "only u32 values can be captured"));
            }
            (0, value)
        };
        // An arbitrary number of distinct literal aliases may be bound
        // without emitting a step. They need no parent input slot.
        if matches!(value, Value::Constant(_)) {
            return Ok(value);
        }
        // Forward through *every* intervening scope. An outer register
        // number never addresses the registers of a child iteration.
        for frame in &mut self.frames[start..] {
            let i = frame
                .captures
                .iter()
                .position(|&v| v == value)
                .unwrap_or_else(|| {
                    frame.captures.push(value);
                    frame.captures.len() - 1
                });
            value = Value::Scalar(2 + i);
            frame.names.insert(id.clone(), value);
        }
        Ok(value)
    }

    fn push(&mut self, span: Span, step: Step) -> Result<()> {
        // Bound work before verification, even for invalid trees of calls.
        // The verifier also charges outer instructions and helper definitions.
        self.total_steps += 1;
        if self.total_steps > MAX_INSTRUCTIONS {
            return Err(Error::new(
                span,
                format!("too many instructions (limit {MAX_INSTRUCTIONS})"),
            ));
        }
        self.frame().steps.push(step);
        Ok(())
    }

    fn define(&mut self, span: Span, make: impl FnOnce(usize) -> Step) -> Result<Value> {
        let dst = self.frame().registers;
        self.push(span, make(dst))?;
        self.frame().registers += 1;
        Ok(Value::Register(dst))
    }

    fn parse(
        &mut self,
        input: ParseStream,
        carry: Ident,
        initial: Value,
        header: &Header,
    ) -> Result<Repeat> {
        let count = match &header.count {
            None => None,
            Some(Count::Name(id)) => Some(self.lookup(id)?),
            Some(Count::Constant(n)) => Some(Value::Constant(*n)),
        };
        self.fresh(&header.index)?;
        let mut frame = Frame::default();
        frame.names.insert(header.index.clone(), Value::Scalar(0));
        frame.names.insert(carry.clone(), Value::Scalar(1));
        self.frames.push(frame);
        let next = loop {
            let span = input.span();
            if input.is_empty() {
                return Err(input.error("missing loop carry assignment"));
            }
            if input.peek(Token![let]) {
                self.binding(input)?;
            } else if input.peek(Token![if]) {
                input.parse::<Token![if]>()?;
                let test = self.expression(input)?;
                let block;
                braced!(block in input);
                block.parse::<Token![break]>()?;
                block.parse::<Token![;]>()?;
                if !block.is_empty() {
                    return Err(block.error("expected only break;"));
                }
                self.push(span, Step::BreakIf(test))?;
            } else {
                let id = name(input)?;
                if id == carry {
                    input.parse::<Token![=]>()?;
                    let value = self.expression(input)?;
                    input.parse::<Token![;]>()?;
                    if !input.is_empty() {
                        return Err(input.error("carry assignment must be the last statement"));
                    }
                    break value;
                } else if id == "write" {
                    self.write(span, input)?;
                } else if input.peek(syn::token::Paren) {
                    self.call(id, input)?;
                } else {
                    return Err(Error::new(span, "only the loop carry may be assigned"));
                }
                input.parse::<Token![;]>()?;
            }
        };
        let Frame {
            captures, steps, ..
        } = self.frames.pop().unwrap();
        if steps.is_empty() {
            return Err(Error::new(
                carry.span(),
                "structured loop must perform work",
            ));
        }
        Ok(Repeat {
            limit: header.limit,
            count,
            initial,
            captures,
            steps,
            next,
        })
    }

    fn binding(&mut self, input: ParseStream) -> Result<()> {
        input.parse::<Token![let]>()?;
        let nested = input.parse::<Option<Token![mut]>>()?.is_some();
        let id = name(input)?;
        self.fresh(&id)?;
        input.parse::<Token![=]>()?;
        let initial = self.expression(input)?;
        input.parse::<Token![;]>()?;
        self.frame().names.insert(id.clone(), initial);
        if nested {
            if self.frames.len() >= MAX_DEPTH {
                return Err(input.error(format!("maximum structured loop depth is {MAX_DEPTH}")));
            }
            let span = input.span();
            let header = Header::parse(input, true)?;
            let block;
            braced!(block in input);
            let body = Box::new(self.parse(&block, id.clone(), initial, &header)?);
            let result = self.define(span, |dst| Step::Repeat { dst, body })?;
            self.frame().names.insert(id, result);
        }
        Ok(())
    }

    fn expression(&mut self, input: ParseStream) -> Result<Value> {
        parse_binary(self, input, Self::unary, Self::assign)
    }

    fn assign(&mut self, span: Span, expr: Expression) -> Result<Value> {
        self.define(span, |dst| Step::Let(dst, expr))
    }

    fn unary(&mut self, input: ParseStream) -> Result<Value> {
        let mut operators = Vec::new();
        while input.peek(Token![!]) {
            if operators.len() == MAX_REGISTERS {
                return Err(input.error("too many unary operators"));
            }
            operators.push(input.span());
            input.parse::<Token![!]>()?;
        }
        let mut value = self.atom(input)?;
        for span in operators.into_iter().rev() {
            value = self.assign(span, Expression::Not(value))?;
        }
        Ok(value)
    }

    fn atom(&mut self, input: ParseStream) -> Result<Value> {
        if input.cursor().literal().is_some() {
            return Ok(Value::Constant(number(input)?));
        }
        if input.peek(syn::LitBool) {
            return Ok(Value::Bool(input.parse::<syn::LitBool>()?.value));
        }
        if input.peek(syn::token::Paren) {
            let group;
            parenthesized!(group in input);
            return self.single(&group);
        }
        let id = name(input)?;
        if id == "read" {
            let args;
            parenthesized!(args in input);
            let expr = match self.location(&args)? {
                Location::Cell(i) => Expression::Read(i),
                Location::Slot(reg) => Expression::ReadAt(reg),
            };
            if !args.is_empty() {
                return Err(args.error("unexpected argument"));
            }
            self.assign(id.span(), expr)
        } else if input.peek(syn::token::Paren) {
            self.call(id, input)
        } else {
            self.lookup(&id)
        }
    }

    fn single(&mut self, input: ParseStream) -> Result<Value> {
        let value = self.expression(input)?;
        if !input.is_empty() {
            return Err(input.error("expected end of expression"));
        }
        Ok(value)
    }

    fn call(&mut self, id: Ident, input: ParseStream) -> Result<Value> {
        if crate::or_else_blocks(&id, input) {
            return Err(Error::new(id.span(), "or_else blocks require pub shared"));
        }
        let span = id.span();
        let definition = self
            .root
            .helpers
            .get(&id)
            .ok_or_else(|| Error::new(span, "unknown DSL function"))?;
        let Some(helper) = &definition.pure else {
            return Err(Error::new(
                span,
                "structured loops require a nonempty straight-line u32 helper without loops or calls",
            ));
        };
        let arity = helper.arity();
        if self.call_depth >= MAX_REGISTERS {
            return Err(input.error("helper call nesting too deep"));
        }
        self.call_depth += 1;
        let tokens;
        parenthesized!(tokens in input);
        let mut args = Vec::new();
        for i in 0..arity {
            if i != 0 {
                tokens.parse::<Token![,]>()?;
            }
            args.push(self.expression(&tokens)?);
        }
        if !tokens.is_empty() {
            return Err(tokens.error("unexpected argument"));
        }
        self.call_depth -= 1;
        let helper = self
            .helpers
            .iter()
            .position(|other| other == &id)
            .unwrap_or_else(|| {
                self.helpers.push(id);
                self.helpers.len() - 1
            });
        self.define(span, |dst| Step::Call { dst, helper, args })
    }

    fn location(&mut self, input: ParseStream) -> Result<Location> {
        let id = name(input)?;
        let args = &self.root.program.arguments;
        match self.root.resolve(&id)? {
            Binding::Var(i) if args[i] == Argument::Var(Type::U32) => Ok(Location::Cell(i)),
            Binding::Array(i) if matches!(args[i], Argument::Array(_, Type::U32)) => {
                let index;
                let brackets = bracketed!(index in input);
                let value = self.single(&index)?;
                let Value::Register(reg) =
                    self.assign(brackets.span.open(), Expression::Resolve(i, value))?
                else {
                    unreachable!()
                };
                Ok(Location::Slot(reg))
            }
            _ => Err(Error::new(
                id.span(),
                "expected a u32 variable or array element",
            )),
        }
    }

    fn write(&mut self, span: Span, input: ParseStream) -> Result<()> {
        let args;
        parenthesized!(args in input);
        let location = self.location(&args)?;
        args.parse::<Token![,]>()?;
        let value = self.single(&args)?;
        self.push(
            span,
            match location {
                Location::Cell(i) => Step::Write(i, value),
                Location::Slot(reg) => Step::WriteAt(reg, value),
            },
        )
    }
}
