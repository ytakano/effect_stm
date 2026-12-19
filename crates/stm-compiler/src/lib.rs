//! Parse the transaction DSL directly into bounded TIR. No Rust expression trees or
//! user identifiers survive in transaction bodies.
#![forbid(unsafe_code)]

mod generate;
pub use generate::{expand, generated_source};

use proc_macro2::{Delimiter, Literal, Span, TokenStream, TokenTree};
use std::collections::{HashMap, HashSet};
use stm_ir::{
    Argument, Expression, Instruction, Location, MAX_CELLS, MAX_INSTRUCTIONS, MAX_REGISTERS,
    MAX_SCALARS, Program, Value, VerifiedProgram,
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

fn builtin(id: &Ident) -> bool {
    matches!(
        id.to_string().as_str(),
        "read" | "write" | "same_slot" | "abort" | "retry" | "check"
    )
}

struct Definition {
    name: Ident,
    signature_and_body: TokenStream,
    dependencies: Vec<Ident>,
}

// Identify call sites before parsing expressions so the lowering pass can
// inline already verified programs. Only an identifier followed by parentheses
// in a body can name a helper. Syntax and signatures are checked during lowering.
fn dependencies(tokens: TokenStream) -> Vec<Ident> {
    let mut calls = Vec::new();
    let mut groups = vec![tokens];
    while let Some(group) = groups.pop() {
        let mut previous = None;
        for token in group {
            previous = match token {
                TokenTree::Group(g) => {
                    if g.delimiter() == Delimiter::Parenthesis
                        && let Some(id) = previous
                        && !builtin(&id)
                        && id != "if"
                        && id != "return"
                    {
                        calls.push(id);
                    }
                    groups.push(g.stream());
                    None
                }
                TokenTree::Ident(id) => Some(id),
                _ => None,
            };
        }
    }
    calls
}

fn parse_module(input: ParseStream) -> Result<Module> {
    input.parse::<Token![pub]>()?;
    input.parse::<Token![mod]>()?;
    let module = name(input)?;
    let body;
    braced!(body in input);
    let mut names = HashSet::new();
    let mut helpers = Vec::new();
    let mut transactions = Vec::new();
    while !body.is_empty() {
        let public = body.peek(Token![pub]);
        if public {
            body.parse::<Token![pub]>()?;
            body.parse::<kw::transaction>()?;
        } else {
            body.parse::<Token![fn]>()?;
        }
        let id = name(&body)?;
        if matches!(
            id.to_string().as_str(),
            "Stm" | "Context" | "TVar" | "TArray"
        ) || builtin(&id)
            || !names.insert(id.clone())
        {
            return Err(Error::new(
                id.span(),
                "duplicate or reserved definition name",
            ));
        }
        let args: proc_macro2::Group = body.parse()?;
        let arrow: Token![->] = body.parse()?;
        let ty: Ident = body.parse()?;
        let block: proc_macro2::Group = body.parse()?;
        let def = Definition {
            name: id,
            signature_and_body: quote::quote!(#args #arrow #ty #block),
            dependencies: if public {
                Vec::new()
            } else {
                dependencies(block.stream())
            },
        };
        if public {
            transactions.push(def);
        } else {
            helpers.push(def);
        }
    }
    if transactions.is_empty() {
        return Err(body.error("expected a transaction"));
    }
    // Kahn's algorithm avoids recursing through arbitrarily long call chains.
    // Compile every helper once, including unused definitions.
    let indices: HashMap<_, _> = helpers
        .iter()
        .enumerate()
        .map(|(i, d)| (d.name.clone(), i))
        .collect();
    let mut callers = vec![Vec::new(); helpers.len()];
    let mut pending = vec![0usize; helpers.len()];
    let mut ready = Vec::new();
    for (i, def) in helpers.iter().enumerate() {
        for callee in &def.dependencies {
            let &j = indices
                .get(callee)
                .ok_or_else(|| Error::new(callee.span(), "unknown DSL function"))?;
            callers[j].push(i);
            pending[i] += 1;
        }
        if pending[i] == 0 {
            ready.push(i);
        }
    }
    let mut programs = HashMap::new();
    while let Some(i) = ready.pop() {
        let def = &helpers[i];
        let program = def.lower(&programs, &indices)?;
        programs.insert(def.name.clone(), program);
        for &caller in &callers[i] {
            pending[caller] -= 1;
            if pending[caller] == 0 {
                ready.push(caller);
            }
        }
    }
    if let Some(i) = pending.iter().position(|&n| n != 0) {
        return Err(Error::new(
            helpers[i].name.span(),
            "cyclic DSL function calls",
        ));
    }
    let transactions = transactions
        .into_iter()
        .map(|def| {
            let program = def.lower(&programs, &indices)?;
            Ok(Transaction {
                name: def.name,
                program,
            })
        })
        .collect::<Result<_>>()?;
    Ok(Module {
        name: module,
        transactions,
    })
}

type Helpers = HashMap<Ident, VerifiedProgram>;

impl Definition {
    fn lower(&self, helpers: &Helpers, indices: &HashMap<Ident, usize>) -> Result<VerifiedProgram> {
        let builder = Builder {
            helpers,
            indices,
            program: Program::default(),
            names: Vec::new(),
            spans: Vec::new(),
            bools: Vec::new(),
            call_depth: 0,
            diverging_result: None,
        };
        (|input: ParseStream| builder.transaction(input)).parse2(self.signature_and_body.clone())
    }
}

#[derive(Clone, Copy)]
enum Binding {
    Cell(usize),
    Array(usize, u32),
    Value(Value),
}

struct Builder<'a> {
    helpers: &'a Helpers,
    indices: &'a HashMap<Ident, usize>,
    call_depth: usize,
    diverging_result: Option<usize>,
    program: Program,
    spans: Vec<Span>,
    names: Vec<(Ident, Binding)>,
    bools: Vec<bool>,
}

impl Builder<'_> {
    fn bind(&mut self, id: Ident, binding: Binding) -> Result<()> {
        if builtin(&id)
            || self.indices.contains_key(&id)
            || self.names.iter().any(|(other, _)| *other == id)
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

    fn location(&mut self, input: ParseStream) -> Result<Location> {
        let id = name(input)?;
        match self.resolve(&id)? {
            Binding::Cell(i) => Ok(Location::Cell(i)),
            Binding::Array(i, _) => {
                let index;
                let brackets = syn::bracketed!(index in input);
                let value = self.expression(&index)?;
                if !index.is_empty() {
                    return Err(index.error("expected end of index"));
                }
                let Value::Register(reg) =
                    self.assign(brackets.span.open(), Expression::Resolve(i, value))?
                else {
                    unreachable!()
                };
                Ok(Location::Slot(reg))
            }
            _ => Err(Error::new(id.span(), "expected a location")),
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
            let (kind, binding) = if ty == "Var" || ty == "Array" {
                if cells == MAX_CELLS {
                    return Err(Error::new(id.span(), "too many cell arguments"));
                }
                cells += 1;
                if ty == "Array" {
                    args.parse::<Token![<]>()?;
                    let token: Literal = args.parse()?;
                    let len = integer(&token.to_string())
                        .filter(|&n| n != 0)
                        .ok_or_else(|| {
                            Error::new(token.span(), "expected positive u32 array length")
                        })?;
                    args.parse::<Token![>]>()?;
                    (Argument::Array(len), Binding::Array(i, len))
                } else {
                    (Argument::Cell, Binding::Cell(i))
                }
            } else if ty == "u32" {
                if scalars == MAX_SCALARS {
                    return Err(Error::new(id.span(), "too many scalar arguments"));
                }
                scalars += 1;
                (Argument::Scalar, Binding::Value(Value::Scalar(i)))
            } else {
                return Err(Error::new(ty.span(), "expected u32, Var or Array"));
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
        let dst = self.bools.len();
        if dst == MAX_REGISTERS {
            return Err(Error::new(span, "too many registers"));
        }
        self.emit(span, Instruction::Let(dst, expr))?;
        self.bools.push(match expr {
            Expression::Copy(v) | Expression::Not(v) => self.is_bool(v),
            Expression::SameAt(..)
            | Expression::SameSlot(..)
            | Expression::Less(..)
            | Expression::Equal(..) => true,
            _ => false,
        });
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
                let before = self.bools.len();
                let mut value = self.expression(input)?;
                if self.bools.len() == before {
                    value = self.assign(span, Expression::Copy(value))?;
                }
                self.bind(id, Binding::Value(value))?;
            } else if input.peek(Token![return]) {
                input.parse::<Token![return]>()?;
                self.return_expression(span, input)?;
            } else if input.peek(Ident)
                && matches!(
                    input.fork().parse::<Ident>()?.to_string().as_str(),
                    "write" | "abort" | "retry" | "check"
                )
            {
                let op: Ident = input.parse()?;
                let args;
                parenthesized!(args in input);
                let instruction = if op == "write" {
                    let slot = self.location(&args)?;
                    args.parse::<Token![,]>()?;
                    let rhs = self.expression(&args)?;
                    match slot {
                        Location::Cell(i) => Instruction::Write(i, rhs),
                        Location::Slot(reg) => Instruction::WriteAt(reg, rhs),
                    }
                } else if op == "abort" {
                    Instruction::Abort(self.expression(&args)?)
                } else if op == "check" {
                    Instruction::Check(self.expression(&args)?)
                } else {
                    Instruction::Retry
                };
                if !args.is_empty() {
                    return Err(args.error("unexpected argument"));
                }
                self.emit(span, instruction)?;
            } else if input.peek(Ident)
                && self.helpers.contains_key(&input.fork().parse::<Ident>()?)
                && input.peek2(syn::token::Paren)
                && input.peek3(Token![;])
            {
                self.call(name(input)?, input)?;
            } else if outer {
                self.return_expression(span, input)?;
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

    fn return_expression(&mut self, span: Span, input: ParseStream) -> Result<()> {
        self.diverging_result = None;
        let result = self.expression(input)?;
        // Suppress only the return attached to this exact diverging call.
        // Later statements still lower normally and must pass reachability.
        if let Value::Register(dst) = result
            && self.diverging_result == Some(dst)
        {
            return Ok(());
        }
        self.emit(span, Instruction::Return(result))
    }

    fn expression(&mut self, input: ParseStream) -> Result<Value> {
        // Strictly increasing precedence bounds this stack to seven entries.
        // Reduce equal precedence left to right before parsing the next operand.
        let mut pending: Vec<(u8, Span, Binary, Value)> = Vec::new();
        let mut result = self.unary(input)?;
        loop {
            let span = input.span();
            let next = operator(input)?;
            let precedence = next.map_or(0, |(level, _)| level);
            while let Some(&(level, at, op, lhs)) = pending.last() {
                if level < precedence {
                    break;
                }
                if level == 1 && precedence == 1 {
                    return Err(Error::new(span, "chained comparison"));
                }
                pending.pop();
                result = self.assign(at, op(lhs, result))?;
            }
            let Some((_, op)) = next else {
                return Ok(result);
            };
            pending.push((precedence, span, op, result));
            result = self.unary(input)?;
        }
    }

    fn unary(&mut self, input: ParseStream) -> Result<Value> {
        let mut negations = Vec::new();
        while input.peek(Token![!]) {
            if negations.len() == MAX_REGISTERS {
                return Err(input.error("too many unary operators"));
            }
            negations.push(input.span());
            input.parse::<Token![!]>()?;
        }
        let mut lhs = self.atom(input)?;
        for span in negations.into_iter().rev() {
            lhs = self.assign(span, Expression::Not(lhs))?;
        }
        Ok(lhs)
    }

    fn is_bool(&self, v: Value) -> bool {
        matches!(v, Value::Register(i) if self.bools[i])
    }

    fn call(&mut self, id: Ident, input: ParseStream) -> Result<Value> {
        let span = id.span();
        let helper = self
            .helpers
            .get(&id)
            .ok_or_else(|| Error::new(span, "unknown DSL function"))?;
        // Even before actual arguments are lowered, each pending call will
        // require a result register. Bound recursion for nested call syntax.
        if self.call_depth + self.bools.len() >= MAX_REGISTERS {
            return Err(Error::new(span, "too many registers"));
        }
        self.call_depth += 1;
        let args;
        parenthesized!(args in input);
        let mut bindings = Vec::new();
        for &kind in helper.arguments() {
            if !bindings.is_empty() {
                args.parse::<Token![,]>()?;
            }
            bindings.push(match kind {
                Argument::Cell => Binding::Cell(self.cell(&args)?),
                Argument::Array(len) => {
                    let id = name(&args)?;
                    match self.resolve(&id)? {
                        actual @ Binding::Array(_, n) if n == len => actual,
                        _ => {
                            return Err(Error::new(id.span(), "expected array of matching length"));
                        }
                    }
                }
                Argument::Scalar => {
                    let at = args.span();
                    let v = self.expression(&args)?;
                    // Check even unused parameters before substitution.
                    if self.is_bool(v) {
                        return Err(Error::new(at, "expected u32 argument"));
                    }
                    Binding::Value(v)
                }
            });
        }
        if !args.is_empty() {
            return Err(args.error("unexpected argument"));
        }
        self.call_depth -= 1;
        let base = self.program.instructions.len() + 1;
        let dst = self.bools.len();
        let end = base + helper.instructions().len();
        if end > MAX_INSTRUCTIONS {
            return Err(Error::new(span, "too many instructions"));
        }
        if dst + 1 + helper.registers().len() > MAX_REGISTERS {
            return Err(Error::new(span, "too many registers"));
        }
        if can_return(helper) {
            self.emit(span, Instruction::Inline { dst, end })?;
        } else {
            // No continuation or result can be reached. Charge the entry
            // and reserve its register without opening a return scope.
            self.diverging_result = Some(dst);
            self.emit(
                span,
                Instruction::Let(dst, Expression::Copy(Value::Constant(0))),
            )?;
        }
        self.bools.push(false);
        self.bools.extend(
            helper
                .registers()
                .iter()
                .map(|ty| *ty == stm_ir::Type::Bool),
        );
        for &op in helper.instructions() {
            self.emit(span, substitute(op, &bindings, base, dst + 1))?;
        }
        Ok(Value::Register(dst))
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
            let a = self.location(&args)?;
            let expr = if id == "read" {
                match a {
                    Location::Cell(i) => Expression::Read(i),
                    Location::Slot(reg) => Expression::ReadAt(reg),
                }
            } else {
                args.parse::<Token![,]>()?;
                match (a, self.location(&args)?) {
                    (Location::Cell(i), Location::Cell(j)) => Expression::SameSlot(i, j),
                    (a, b) => Expression::SameAt(a, b),
                }
            };
            if !args.is_empty() {
                return Err(args.error("unexpected argument"));
            }
            self.assign(id.span(), expr)
        } else if input.peek(syn::token::Paren) {
            self.call(id, input)
        } else {
            match self.resolve(&id)? {
                Binding::Value(v) => Ok(v),
                _ => Err(Error::new(
                    id.span(),
                    "location argument cannot be used as a scalar",
                )),
            }
        }
    }
}

type Binary = fn(Value, Value) -> Expression;

fn operator(input: ParseStream) -> Result<Option<(u8, Binary)>> {
    macro_rules! parse_op {
        ($token:tt, $level:literal, $op:ident) => {
            if input.peek(Token![$token]) {
                input.parse::<Token![$token]>()?;
                return Ok(Some(($level, Expression::$op)));
            }
        };
    }
    // Match joint punctuation before its prefixes.
    parse_op!(<<, 5, CheckedShl);
    parse_op!(>>, 5, CheckedShr);
    parse_op!(*, 7, CheckedMul);
    parse_op!(/, 7, CheckedDiv);
    parse_op!(%, 7, CheckedRem);
    parse_op!(+, 6, CheckedAdd);
    parse_op!(-, 6, CheckedSub);
    parse_op!(&, 4, BitAnd);
    parse_op!(^, 3, BitXor);
    parse_op!(|, 2, BitOr);
    parse_op!(<, 1, Less);
    parse_op!(==, 1, Equal);
    Ok(None)
}

// All instructions are reachable in a verified program. Returns inside
// nested helpers belong to their own scopes and do not count here.
fn can_return(helper: &VerifiedProgram) -> bool {
    let mut pc = 0;
    while let Some(op) = helper.instructions().get(pc) {
        match op {
            Instruction::Return(_) => return true,
            Instruction::Inline { end, .. } => pc = *end,
            _ => pc += 1,
        }
    }
    false
}

// Remap already verified argument positions, relative PCs and SSA indices.
// Actuals have been evaluated once, in declaration order.
fn substitute(op: Instruction, args: &[Binding], pc: usize, reg: usize) -> Instruction {
    let cell = |i: usize| match args[i] {
        Binding::Cell(slot) | Binding::Array(slot, _) => slot,
        _ => unreachable!(),
    };
    let loc = |v| match v {
        Location::Cell(i) => Location::Cell(cell(i)),
        Location::Slot(r) => Location::Slot(reg + r),
    };
    let val = |v| match v {
        Value::Scalar(i) => match args[i] {
            Binding::Value(v) => v,
            _ => unreachable!(),
        },
        Value::Register(i) => Value::Register(reg + i),
        Value::Constant(_) => v,
    };
    use Expression::*;
    use Instruction::*;
    match op {
        Let(i, expr) => Let(
            reg + i,
            match expr {
                Read(i) => Read(cell(i)),
                Resolve(i, index) => Resolve(cell(i), val(index)),
                ReadAt(r) => ReadAt(reg + r),
                SameAt(a, b) => SameAt(loc(a), loc(b)),
                SameSlot(i, j) => SameSlot(cell(i), cell(j)),
                Copy(v) => Copy(val(v)),
                Not(v) => Not(val(v)),
                CheckedMul(a, b) => CheckedMul(val(a), val(b)),
                CheckedDiv(a, b) => CheckedDiv(val(a), val(b)),
                CheckedRem(a, b) => CheckedRem(val(a), val(b)),
                CheckedShl(a, b) => CheckedShl(val(a), val(b)),
                CheckedShr(a, b) => CheckedShr(val(a), val(b)),
                BitAnd(a, b) => BitAnd(val(a), val(b)),
                BitXor(a, b) => BitXor(val(a), val(b)),
                BitOr(a, b) => BitOr(val(a), val(b)),

                CheckedAdd(a, b) => CheckedAdd(val(a), val(b)),
                CheckedSub(a, b) => CheckedSub(val(a), val(b)),
                Equal(a, b) => Equal(val(a), val(b)),
                Less(a, b) => Less(val(a), val(b)),
            },
        ),
        Write(i, v) => Write(cell(i), val(v)),
        WriteAt(r, v) => WriteAt(reg + r, val(v)),
        If { condition, end } => If {
            condition: val(condition),
            end: pc + end,
        },
        Inline { dst, end } => Inline {
            dst: reg + dst,
            end: pc + end,
        },
        Abort(v) => Abort(val(v)),
        Check(v) => Check(val(v)),
        Return(v) => Return(val(v)),
        Retry => Retry,
    }
}
