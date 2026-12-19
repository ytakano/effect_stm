//! Parse the M1 DSL directly into bounded TIR. No Rust expression trees or
//! user identifiers survive in transaction bodies.
#![forbid(unsafe_code)]

mod generate;
pub use generate::expand;

use proc_macro2::{Delimiter, Literal, Span, TokenStream, TokenTree};
use std::collections::HashSet;
use stm_ir::{
    Argument, Expression, Instruction, MAX_CELLS, MAX_INSTRUCTIONS, MAX_REGISTERS, MAX_SCALARS,
    Program, Value, VerifiedProgram,
};
use syn::{
    Error, Ident, Result, Token, braced, parenthesized,
    parse::{ParseStream, Parser},
};

mod kw {
    syn::custom_keyword!(transaction);
}

#[derive(Debug)]
pub struct Module {
    pub name: Ident,
    pub transactions: Vec<Transaction>,
}

#[derive(Debug)]
pub struct Transaction {
    pub name: Ident,
    pub program: VerifiedProgram,
}

/// Compile the tokens inside `stm_module! { ... }`. Bound delimiter nesting
/// before syn builds its recursive token buffer, even for unsupported syntax.
/// The limit of 256 groups includes the module and transaction braces, leaving
/// room for 253 nested branches and a call in a full 256-instruction program.
pub fn compile(tokens: TokenStream) -> Result<Module> {
    let mut stack = vec![tokens.clone().into_iter()];
    while let Some(iter) = stack.last_mut() {
        match iter.next() {
            Some(TokenTree::Group(group)) => {
                // A forwarded macro expression may have invisible parentheses.
                // Flattening it could silently change operator precedence.
                if group.delimiter() == Delimiter::None {
                    return Err(Error::new(group.span(), "unsupported invisible group"));
                }
                if stack.len() > MAX_INSTRUCTIONS {
                    return Err(Error::new(group.span(), "DSL nesting too deep"));
                }
                stack.push(group.stream().into_iter());
            }
            Some(_) => {}
            None => {
                stack.pop();
            }
        }
    }
    parse_module.parse2(tokens)
}

// Read the original token once with bounded arithmetic. Parsing a wide
// integer through syn::LitInt first would convert it to arbitrary precision.
fn integer(token: &str) -> Option<u32> {
    let text = token.strip_suffix("u32").unwrap_or(token);
    let (radix, digits) = if let Some(rest) = text.strip_prefix("0x") {
        (16, rest)
    } else if let Some(rest) = text.strip_prefix("0o") {
        (8, rest)
    } else if let Some(rest) = text.strip_prefix("0b") {
        (2, rest)
    } else {
        (10, text)
    };
    let mut value = 0u32;
    let mut seen = false;
    for ch in digits.chars().filter(|&ch| ch != '_') {
        value = value.checked_mul(radix)?.checked_add(ch.to_digit(radix)?)?;
        seen = true;
    }
    seen.then_some(value)
}

fn name(input: ParseStream) -> Result<Ident> {
    let id: Ident = input.parse()?;
    if id.to_string().starts_with("r#") || id == "gen" {
        return Err(Error::new(id.span(), "unsupported identifier"));
    }
    Ok(id)
}

fn parse_module(input: ParseStream) -> Result<Module> {
    input.parse::<Token![pub]>()?;
    input.parse::<Token![mod]>()?;
    let module = name(input)?;
    let body;
    braced!(body in input);
    let mut names = HashSet::new();
    let mut transactions = Vec::new();
    while !body.is_empty() {
        body.parse::<Token![pub]>()?;
        body.parse::<kw::transaction>()?;
        let id = name(&body)?;
        if matches!(id.to_string().as_str(), "Stm" | "Context" | "TVar")
            || !names.insert(id.clone())
        {
            return Err(Error::new(
                id.span(),
                "duplicate or reserved transaction name",
            ));
        }
        let program = Builder::default().transaction(&body)?;
        transactions.push(Transaction { name: id, program });
    }
    if transactions.is_empty() {
        return Err(body.error("expected a transaction"));
    }
    Ok(Module {
        name: module,
        transactions,
    })
}

#[derive(Clone, Copy)]
enum Binding {
    Cell(usize),
    Value(Value),
}

#[derive(Default)]
struct Builder {
    program: Program,
    spans: Vec<Span>,
    names: Vec<(Ident, Binding)>,
    registers: usize,
}

impl Builder {
    fn bind(&mut self, id: Ident, binding: Binding) -> Result<()> {
        if matches!(
            id.to_string().as_str(),
            "read" | "write" | "same_slot" | "abort" | "retry"
        ) || self.names.iter().any(|(other, _)| *other == id)
        {
            return Err(Error::new(id.span(), "duplicate or reserved binding"));
        }
        self.names.push((id, binding));
        Ok(())
    }

    fn resolve(&self, id: &Ident) -> Result<Binding> {
        self.names
            .iter()
            .find(|(other, _)| other == id)
            .map(|(_, binding)| *binding)
            .ok_or_else(|| Error::new(id.span(), "unknown DSL name"))
    }

    fn cell(&self, input: ParseStream) -> Result<usize> {
        let id = name(input)?;
        match self.resolve(&id)? {
            Binding::Cell(i) => Ok(i),
            _ => Err(Error::new(id.span(), "expected a Var argument")),
        }
    }

    fn transaction(mut self, input: ParseStream) -> Result<VerifiedProgram> {
        let args;
        parenthesized!(args in input);
        let mut cells = 0;
        let mut scalars = 0;
        while !args.is_empty() {
            let id = name(&args)?;
            args.parse::<Token![:]>()?;
            let ty: Ident = args.parse()?;
            let i = self.program.arguments.len();
            let (kind, binding) = if ty == "Var" {
                if cells == MAX_CELLS {
                    return Err(Error::new(id.span(), "too many cell arguments"));
                }
                cells += 1;
                (Argument::Cell, Binding::Cell(i))
            } else if ty == "u32" {
                if scalars == MAX_SCALARS {
                    return Err(Error::new(id.span(), "too many scalar arguments"));
                }
                scalars += 1;
                (Argument::Scalar, Binding::Value(Value::Scalar(i)))
            } else {
                return Err(Error::new(ty.span(), "expected u32 or Var"));
            };
            self.bind(id, binding)?;
            self.program.arguments.push(kind);
            if !args.is_empty() {
                args.parse::<Token![,]>()?;
            }
        }
        input.parse::<Token![->]>()?;
        let ty: Ident = input.parse()?;
        if ty != "u32" {
            return Err(Error::new(ty.span(), "expected u32 result"));
        }
        let body;
        let braces = braced!(body in input);
        self.block(&body, true)?;
        self.program.verify().map_err(|error| {
            let span = error.pc.map_or(braces.span.close(), |pc| self.spans[pc]);
            Error::new(span, format!("invalid transaction: {:?}", error.reason))
        })
    }

    fn emit(&mut self, span: Span, op: Instruction) -> Result<()> {
        if self.program.instructions.len() == MAX_INSTRUCTIONS {
            return Err(Error::new(span, "too many instructions"));
        }
        self.spans.push(span);
        self.program.instructions.push(op);
        Ok(())
    }

    fn assign(&mut self, span: Span, expr: Expression) -> Result<Value> {
        let dst = self.registers;
        if dst == MAX_REGISTERS {
            return Err(Error::new(span, "too many registers"));
        }
        self.emit(span, Instruction::Let(dst, expr))?;
        self.registers += 1;
        Ok(Value::Register(dst))
    }

    fn block(&mut self, input: ParseStream, outer: bool) -> Result<()> {
        let scope = self.names.len();
        while !input.is_empty() {
            let span = input.span();
            if input.peek(Token![if]) {
                input.parse::<Token![if]>()?;
                let condition = self.expression(input)?;
                let pc = self.program.instructions.len();
                self.emit(span, Instruction::If { condition, end: 0 })?;
                let body;
                braced!(body in input);
                self.block(&body, false)?;
                let end = self.program.instructions.len();
                self.program.instructions[pc] = Instruction::If { condition, end };
                continue;
            }
            if input.peek(Token![let]) {
                input.parse::<Token![let]>()?;
                let id = name(input)?;
                input.parse::<Token![=]>()?;
                let before = self.registers;
                let mut value = self.expression(input)?;
                if self.registers == before {
                    value = self.assign(span, Expression::Copy(value))?;
                }
                self.bind(id, Binding::Value(value))?;
            } else if input.peek(Token![return]) {
                input.parse::<Token![return]>()?;
                let value = self.expression(input)?;
                self.emit(span, Instruction::Return(value))?;
            } else if input.peek(Ident)
                && matches!(
                    input.fork().parse::<Ident>()?.to_string().as_str(),
                    "write" | "abort" | "retry"
                )
            {
                let op: Ident = input.parse()?;
                let args;
                parenthesized!(args in input);
                let instruction = if op == "write" {
                    let slot = self.cell(&args)?;
                    args.parse::<Token![,]>()?;
                    Instruction::Write(slot, self.expression(&args)?)
                } else if op == "abort" {
                    Instruction::Abort(self.expression(&args)?)
                } else {
                    Instruction::Retry
                };
                if !args.is_empty() {
                    return Err(args.error("unexpected argument"));
                }
                self.emit(span, instruction)?;
            } else if outer {
                let result = self.expression(input)?;
                self.emit(span, Instruction::Return(result))?;
                if !input.is_empty() {
                    return Err(input.error("expected end of transaction"));
                }
                break;
            } else {
                return Err(input.error("expected DSL statement"));
            }
            input.parse::<Token![;]>()?;
        }
        self.names.truncate(scope);
        Ok(())
    }

    fn expression(&mut self, input: ParseStream) -> Result<Value> {
        let lhs = self.sum(input)?;
        let span = input.span();
        if input.peek(Token![<]) {
            input.parse::<Token![<]>()?;
            let rhs = self.sum(input)?;
            self.assign(span, Expression::Less(lhs, rhs))
        } else if input.peek(Token![==]) {
            input.parse::<Token![==]>()?;
            let rhs = self.sum(input)?;
            self.assign(span, Expression::Equal(lhs, rhs))
        } else {
            Ok(lhs)
        }
    }

    fn sum(&mut self, input: ParseStream) -> Result<Value> {
        let mut lhs = self.atom(input)?;
        while input.peek(Token![+]) || input.peek(Token![-]) {
            let span = input.span();
            let op = if input.peek(Token![+]) {
                input.parse::<Token![+]>()?;
                Expression::CheckedAdd
            } else {
                input.parse::<Token![-]>()?;
                Expression::CheckedSub
            };
            let rhs = self.atom(input)?;
            lhs = self.assign(span, op(lhs, rhs))?;
        }
        Ok(lhs)
    }

    fn atom(&mut self, input: ParseStream) -> Result<Value> {
        if input.cursor().literal().is_some() {
            let token: Literal = input.parse()?;
            return integer(&token.to_string())
                .map(Value::Constant)
                .ok_or_else(|| Error::new(token.span(), "expected u32 literal"));
        }
        if input.peek(syn::token::Paren) {
            let nested;
            parenthesized!(nested in input);
            let value = self.expression(&nested)?;
            if !nested.is_empty() {
                return Err(nested.error("expected end of expression"));
            }
            return Ok(value);
        }
        let id = name(input)?;
        if id == "read" || id == "same_slot" {
            let args;
            parenthesized!(args in input);
            let a = self.cell(&args)?;
            let expr = if id == "read" {
                Expression::Read(a)
            } else {
                args.parse::<Token![,]>()?;
                Expression::SameSlot(a, self.cell(&args)?)
            };
            if !args.is_empty() {
                return Err(args.error("unexpected argument"));
            }
            self.assign(id.span(), expr)
        } else {
            match self.resolve(&id)? {
                Binding::Value(v) => Ok(v),
                _ => Err(Error::new(id.span(), "Var cannot be used as a scalar")),
            }
        }
    }
}
