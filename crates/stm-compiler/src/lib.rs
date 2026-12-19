//! Parse the transaction DSL directly into bounded TIR. No Rust expression trees or
//! user identifiers survive in transaction bodies.
#![forbid(unsafe_code)]

mod generate;
pub use generate::{expand, expand_for, generated_source};
pub use stm_ir::PoolPolicy;

use proc_macro2::{Delimiter, Literal, Span, TokenStream, TokenTree};
use std::collections::{HashMap, HashSet};
use stm_ir::{
    Argument, ExpansionLimits, Expression, Instruction, Location, MAX_CELLS, MAX_INSTRUCTIONS,
    MAX_REGISTERS, MAX_SCALARS, Program, Type, Value, VerifiedProgram,
};
use syn::{
    Error, Ident, Result, Token, braced, parenthesized,
    parse::{ParseStream, Parser},
};

mod kw {
    syn::custom_keyword!(transaction);
    syn::custom_keyword!(worker_lists);
}

/// Choose one policy for host compilation. Generated code and the reference
/// evaluator always receive a concrete policy, including the list count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selection {
    Exact(PoolPolicy),
    /// Use the module's `#[worker_lists(S)]` or default to min(L, 4).
    WorkerLists,
}

impl From<PoolPolicy> for Selection {
    fn from(policy: PoolPolicy) -> Self {
        Self::Exact(policy)
    }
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
    compile_for(tokens, PoolPolicy::FreeList)
}

/// Build the policy-specific program used for differential checks.
pub fn compile_for(tokens: TokenStream, policy: impl Into<Selection>) -> Result<Module> {
    compile_module(tokens, policy.into()).map(|(module, _)| module)
}

// Report policy-dependent declarations before discarding private helpers.
fn compile_module(tokens: TokenStream, policy: Selection) -> Result<(Module, bool)> {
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
    (|input: ParseStream| parse_module(input, policy)).parse2(tokens)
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
        "alloc"
            | "free"
            | "node"
            | "null"
            | "is_null"
            | "same_ref"
            | "read"
            | "write"
            | "same_slot"
            | "abort"
            | "retry"
            | "check"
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

fn parse_module(input: ParseStream, mut policy: Selection) -> Result<(Module, bool)> {
    if input.peek(Token![#]) {
        input.parse::<Token![#]>()?;
        let attr;
        syn::bracketed!(attr in input);
        attr.parse::<kw::worker_lists>()?;
        let args;
        parenthesized!(args in attr);
        let token: Literal = args.parse()?;
        let s = integer(&token.to_string())
            .filter(|s| (1..=0x7fff_ffff).contains(s))
            .ok_or_else(|| {
                Error::new(token.span(), "expected worker list count in 1..=2147483647")
            })?;
        if !args.is_empty() || !attr.is_empty() {
            return Err(Error::new(token.span(), "expected one worker list count"));
        }
        match policy {
            Selection::WorkerLists => policy = PoolPolicy::WorkerFreeList(s).into(),
            Selection::Exact(PoolPolicy::WorkerFreeList(n)) if n != s => {
                return Err(Error::new(token.span(), "conflicting worker list counts"));
            }
            _ => {}
        }
    }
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
            "Stm" | "Context" | "TVar" | "TArray" | "TArena" | "TPool"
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
        let program = def.lower(&programs, &indices, policy)?;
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
            let program = def.lower(&programs, &indices, policy)?.program;
            Ok(Transaction {
                name: def.name,
                program,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let uses_pools = programs
        .values()
        .map(|p| &p.program)
        .chain(transactions.iter().map(|t| &t.program))
        .any(|program| {
            program
                .arguments()
                .iter()
                .any(|arg| matches!(arg, Argument::Pool(..)))
        });
    Ok((
        Module {
            name: module,
            transactions,
        },
        uses_pools,
    ))
}

struct Lowered {
    program: VerifiedProgram,
    spans: Vec<(Span, Option<u32>)>,
    contains_loop: bool,
}

type Helpers = HashMap<Ident, Lowered>;

impl Definition {
    fn lower(
        &self,
        helpers: &Helpers,
        indices: &HashMap<Ident, usize>,
        policy: Selection,
    ) -> Result<Lowered> {
        let builder = Builder {
            helpers,
            indices,
            policy: match policy {
                Selection::Exact(p) => p,
                Selection::WorkerLists => PoolPolicy::WorkerFreeList(4),
            },
            program: Program::default(),
            limits: None,
            names: Vec::new(),
            spans: Vec::new(),
            types: Vec::new(),
            iteration: None,
            contains_loop: false,
            call_depth: 0,
            diverging_result: None,
        };
        (|input: ParseStream| builder.transaction(input, policy == Selection::WorkerLists))
            .parse2(self.signature_and_body.clone())
    }
}

#[derive(Clone, Copy)]
enum Binding {
    Cell(usize),
    Array(usize, u32),
    Arena(usize, u32, u32),
    Pool(usize, u32, u32),
    Value(Value),
}

impl Binding {
    fn region(self) -> usize {
        match self {
            Self::Cell(i) | Self::Array(i, _) | Self::Arena(i, _, _) | Self::Pool(i, _, _) => i,
            Self::Value(_) => unreachable!("verified region argument"),
        }
    }
}

struct Builder<'a> {
    helpers: &'a Helpers,
    policy: PoolPolicy,
    indices: &'a HashMap<Ident, usize>,
    call_depth: usize,
    diverging_result: Option<usize>,
    program: Program,
    limits: Option<ExpansionLimits>,
    spans: Vec<(Span, Option<u32>)>,
    names: Vec<(Ident, Binding)>,
    types: Vec<Type>,
    iteration: Option<u32>,
    contains_loop: bool,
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
            Binding::Arena(i, _, links) | Binding::Pool(i, _, links) => {
                let is_pool = matches!(self.program.arguments[i], Argument::Pool(..));
                let (span, expr) = if input.peek(Token![.]) {
                    input.parse::<Token![.]>()?;
                    let field = name(input)?;
                    if field == "root" {
                        (field.span(), Expression::Root(i))
                    } else if is_pool && field == "tail" {
                        (field.span(), Expression::Tail(i))
                    } else {
                        return Err(Error::new(
                            field.span(),
                            if is_pool {
                                "expected root or tail"
                            } else {
                                "expected root"
                            },
                        ));
                    }
                } else {
                    let index;
                    let brackets = syn::bracketed!(index in input);
                    let r = self.expression(&index)?;
                    if !index.is_empty() {
                        return Err(index.error("expected end of reference"));
                    }
                    input.parse::<Token![.]>()?;
                    let field = name(input)?;
                    let link = if field == "value" {
                        None
                    } else if field == "link" {
                        let args;
                        syn::bracketed!(args in input);
                        let token: Literal = args.parse()?;
                        let j = integer(&token.to_string())
                            .filter(|&n| n < links)
                            .ok_or_else(|| {
                                Error::new(
                                    token.span(),
                                    if is_pool {
                                        "link index outside pool shape"
                                    } else {
                                        "link index outside arena shape"
                                    },
                                )
                            })?;
                        if !args.is_empty() {
                            return Err(args.error("expected literal link index"));
                        }
                        Some(j)
                    } else {
                        return Err(Error::new(field.span(), "expected value or link"));
                    };
                    (brackets.span.open(), Expression::Field(i, r, link))
                };
                let Value::Register(reg) = self.assign(span, expr)? else {
                    unreachable!()
                };
                Ok(Location::Slot(reg))
            }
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

    fn transaction(mut self, input: ParseStream, default_lists: bool) -> Result<Lowered> {
        let args;
        parenthesized!(args in input);
        let mut cells = 0;
        let mut scalars = 0;
        while !args.is_empty() {
            let id = name(&args)?;
            args.parse::<Token![:]>()?;
            let ty: Ident = args.parse()?;
            let i = self.program.arguments.len();
            let (kind, binding) = if ty == "Var" || ty == "Array" || ty == "Arena" || ty == "Pool" {
                if cells == MAX_CELLS {
                    return Err(Error::new(id.span(), "too many cell arguments"));
                }
                cells += 1;
                if ty == "Arena" || ty == "Pool" {
                    args.parse::<Token![<]>()?;
                    let token: Literal = args.parse()?;
                    let len = integer(&token.to_string())
                        .filter(|&n| n > 0 && (ty == "Arena" || n <= 0x7fff_ffff))
                        .ok_or_else(|| {
                            Error::new(
                                token.span(),
                                if ty == "Pool" {
                                    "expected pool length in 1..=2147483647"
                                } else {
                                    "expected positive u32 arena length"
                                },
                            )
                        })?;
                    args.parse::<Token![,]>()?;
                    let token: Literal = args.parse()?;
                    let links = integer(&token.to_string())
                        .filter(|&n| matches!(n, 1 | 2))
                        .ok_or_else(|| Error::new(token.span(), "expected 1 or 2 links"))?;
                    args.parse::<Token![>]>()?;
                    if ty == "Pool" {
                        if default_lists && let PoolPolicy::WorkerFreeList(s) = self.policy {
                            self.policy = PoolPolicy::WorkerFreeList(s.min(len));
                        }
                        if !self.policy.valid_for(len) {
                            return Err(Error::new(
                                ty.span(),
                                format!("expected 1..={len} lists for {:?}", self.policy),
                            ));
                        }
                        (Argument::Pool(len, links), Binding::Pool(i, len, links))
                    } else {
                        (Argument::Arena(len, links), Binding::Arena(i, len, links))
                    }
                } else if ty == "Array" {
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
                return Err(Error::new(
                    ty.span(),
                    "expected u32, Var, Array, Arena or Pool",
                ));
            };
            self.bind(id, binding)?;
            if matches!(kind, Argument::Pool(..)) {
                self.limits = Some(ExpansionLimits::default());
            }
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
        self.block(&body, true, None)?;
        let policy = self.policy_suffix();
        let program = self.program.verify_for(self.policy).map_err(|error| {
            let (span, iteration) = error
                .pc
                .map_or((braces.span.close(), None), |pc| self.spans[pc]);
            let context = iteration.map_or_else(String::new, |n| format!(" in iteration {n}"));
            let message = match error.reason {
                stm_ir::Error::TooManyInstructions => {
                    format!("too many instructions (limit {MAX_INSTRUCTIONS}){context}{policy}")
                }
                stm_ir::Error::TooManyRegisters => {
                    format!("too many registers (limit {MAX_REGISTERS}){context}{policy}")
                }
                _ => format!("invalid transaction{context}: {:?}", error.reason),
            };
            Error::new(span, message)
        })?;
        Ok(Lowered {
            program,
            spans: self.spans,
            contains_loop: self.contains_loop,
        })
    }

    fn policy_suffix(&self) -> String {
        if self.limits.is_some() {
            format!(" for {:?}", self.policy)
        } else {
            String::new()
        }
    }

    fn limit_error(&self, span: Span, resource: &str, limit: usize) -> Error {
        let context = match self.iteration {
            Some(n) => format!(" (limit {limit}) in iteration {n}"),
            None if self.contains_loop => format!(" (limit {limit}) after loop expansion"),
            None if self.limits.is_some() => format!(" (limit {limit})"),
            None => String::new(),
        };
        Error::new(
            span,
            format!("too many {resource}{context}{}", self.policy_suffix()),
        )
    }

    fn emit(&mut self, span: Span, op: Instruction) -> Result<()> {
        if self.program.instructions.len() == MAX_INSTRUCTIONS {
            return Err(self.limit_error(span, "instructions", MAX_INSTRUCTIONS));
        }
        if let Some(limits) = &mut self.limits
            && let Err(reason) = limits.charge(&self.program.arguments, self.policy, op)
        {
            return Err(match reason {
                stm_ir::Error::TooManyInstructions => {
                    self.limit_error(span, "instructions", MAX_INSTRUCTIONS)
                }
                stm_ir::Error::TooManyRegisters => {
                    self.limit_error(span, "registers", MAX_REGISTERS)
                }
                _ => Error::new(span, format!("invalid transaction: {reason:?}")),
            });
        }
        self.spans.push((span, self.iteration));
        self.program.instructions.push(op);
        Ok(())
    }

    fn assign(&mut self, span: Span, expr: Expression) -> Result<Value> {
        let dst = self.types.len();
        if dst == MAX_REGISTERS {
            return Err(self.limit_error(span, "registers", MAX_REGISTERS));
        }
        self.emit(span, Instruction::Let(dst, expr))?;
        self.types.push(match expr {
            Expression::Copy(v) | Expression::Not(v) => self.value_type(v),
            Expression::Alloc(i) | Expression::Null(i) | Expression::Node(i, _) => Type::Ref(i),
            Expression::Root(i) | Expression::Tail(i) | Expression::Field(i, _, Some(_)) => {
                Type::RefSlot(i)
            }
            Expression::Resolve(i, _) | Expression::Field(i, _, None) => Type::Slot(i),
            Expression::ReadAt(r) => match self.types[r] {
                Type::RefSlot(i) => Type::Ref(i),
                _ => Type::U32,
            },
            Expression::IsNull(_) | Expression::SameRef(_, _) => Type::Bool,
            Expression::SameAt(..)
            | Expression::SameSlot(..)
            | Expression::Less(..)
            | Expression::Equal(..) => Type::Bool,
            _ => Type::U32,
        });
        Ok(Value::Register(dst))
    }

    fn binding_value(&mut self, span: Span, input: ParseStream) -> Result<Value> {
        let before = self.types.len();
        let value = self.expression(input)?;
        if self.types.len() == before {
            self.assign(span, Expression::Copy(value))
        } else {
            Ok(value)
        }
    }

    fn unroll(&mut self, input: ParseStream, carry: Option<usize>) -> Result<()> {
        if self.iteration.is_some() {
            return Err(input.error("nested loops are not supported"));
        }
        self.contains_loop = true;
        input.parse::<Token![for]>()?;
        let index = name(input)?;
        input.parse::<Token![in]>()?;
        let start: Literal = input.parse()?;
        if integer(&start.to_string()) != Some(0) {
            return Err(Error::new(start.span(), "loop must start at zero"));
        }
        input.parse::<Token![..]>()?;
        let bound: Literal = input.parse()?;
        let count = integer(&bound.to_string())
            .filter(|n| (1..=32).contains(n))
            .ok_or_else(|| Error::new(bound.span(), "expected loop bound in 1..=32"))?;
        let body;
        braced!(body in input);
        let scope = self.names.len();
        for i in 0..count {
            self.iteration = Some(i + 1);
            self.bind(index.clone(), Binding::Value(Value::Constant(i)))?;
            // Reuse the same token buffer. Only the last pass consumes it.
            let fork;
            let pass = if i + 1 == count {
                &body
            } else {
                fork = body.fork();
                &fork
            };
            self.block(pass, false, carry)?;
            self.names.truncate(scope);
        }
        self.iteration = None;
        Ok(())
    }

    fn update_carry(&mut self, input: ParseStream, carry: Option<usize>) -> Result<()> {
        let id = name(input)?;
        let Some(slot) = carry.filter(|&slot| self.names[slot].0 == id) else {
            return Err(Error::new(
                id.span(),
                "only the loop carry may be assigned at the end of an iteration",
            ));
        };
        input.parse::<Token![=]>()?;
        let value = self.binding_value(id.span(), input)?;
        let Binding::Value(previous) = self.names[slot].1 else {
            unreachable!()
        };
        if self.value_type(value) != self.value_type(previous) {
            return Err(Error::new(id.span(), "loop carry type mismatch"));
        }
        input.parse::<Token![;]>()?;
        if !input.is_empty() {
            return Err(input.error("carry assignment must be the last statement"));
        }
        self.names[slot].1 = Binding::Value(value);
        Ok(())
    }

    fn block(&mut self, input: ParseStream, outer: bool, mut carry: Option<usize>) -> Result<()> {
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
                self.block(&body, false, None)?;
                let end = self.program.instructions.len();
                self.program.instructions[pc] = Instruction::If { condition, end };
                continue;
            }
            if input.peek(Token![for]) {
                self.unroll(input, None)?;
                continue;
            }
            if input.peek(Ident) && input.peek2(Token![=]) && !input.peek2(Token![==]) {
                self.update_carry(input, carry.take())?;
                continue;
            }
            if input.peek(Token![let]) {
                input.parse::<Token![let]>()?;
                let mutable = input.parse::<Option<Token![mut]>>()?.is_some();
                let id = name(input)?;
                input.parse::<Token![=]>()?;
                let value = self.binding_value(span, input)?;
                self.bind(id, Binding::Value(value))?;
                input.parse::<Token![;]>()?;
                if mutable {
                    if !input.peek(Token![for]) {
                        return Err(input.error("let mut must immediately precede a for loop"));
                    }
                    self.unroll(input, Some(self.names.len() - 1))?;
                }
                continue;
            } else if input.peek(Token![return]) {
                input.parse::<Token![return]>()?;
                self.return_expression(span, input)?;
            } else if input.peek(Ident)
                && matches!(
                    input.fork().parse::<Ident>()?.to_string().as_str(),
                    "write" | "abort" | "retry" | "check" | "free"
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
                } else if op == "free" {
                    let id = name(&args)?;
                    let Binding::Pool(i, _, _) = self.resolve(&id)? else {
                        return Err(Error::new(id.span(), "expected pool argument"));
                    };
                    args.parse::<Token![,]>()?;
                    Instruction::Free(i, self.expression(&args)?)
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
        if carry.is_some() {
            return Err(input.error("missing loop carry assignment"));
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
                return Err(self.limit_error(input.span(), "unary operators", MAX_REGISTERS));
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

    fn value_type(&self, v: Value) -> Type {
        match v {
            Value::Register(i) => self.types[i],
            _ => Type::U32,
        }
    }

    fn call(&mut self, id: Ident, input: ParseStream) -> Result<Value> {
        let span = id.span();
        let helper = self
            .helpers
            .get(&id)
            .ok_or_else(|| Error::new(span, "unknown DSL function"))?;
        if self.iteration.is_some() && helper.contains_loop {
            return Err(Error::new(span, "nested loop through helper"));
        }
        self.contains_loop |= helper.contains_loop;
        let spans = &helper.spans;
        let helper = &helper.program;
        // Even before actual arguments are lowered, each pending call will
        // require a result register. Bound recursion for nested call syntax.
        if self.call_depth + self.types.len() >= MAX_REGISTERS {
            return Err(self.limit_error(span, "registers", MAX_REGISTERS));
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
                Argument::Pool(len, links) => {
                    let id = name(&args)?;
                    match self.resolve(&id)? {
                        actual @ Binding::Pool(_, n, d) if n == len && d == links => actual,
                        _ => return Err(Error::new(id.span(), "expected pool of matching shape")),
                    }
                }
                Argument::Arena(len, links) => {
                    let id = name(&args)?;
                    match self.resolve(&id)? {
                        actual @ Binding::Arena(_, n, d) if n == len && d == links => actual,
                        _ => return Err(Error::new(id.span(), "expected arena of matching shape")),
                    }
                }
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
                    if self.value_type(v) != Type::U32 {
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
        let dst = self.types.len();
        let end = base + helper.instructions().len();
        if dst == MAX_REGISTERS {
            return Err(self.limit_error(span, "registers", MAX_REGISTERS));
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
        // Preserve source iterations through transitive inlining. Check each
        // destination before appending any types from the callee.
        let caller_iteration = self.iteration;
        for (&op, &(origin, iteration)) in helper.instructions().iter().zip(spans) {
            self.iteration = iteration.or(caller_iteration);
            let at = if iteration.is_some() { origin } else { span };
            let op = substitute(op, &bindings, base, dst + 1);
            if let Instruction::Let(reg, _) | Instruction::Inline { dst: reg, .. } = op
                && reg >= MAX_REGISTERS
            {
                return Err(self.limit_error(at, "registers", MAX_REGISTERS));
            }
            self.emit(at, op)?;
        }
        self.iteration = caller_iteration;
        self.types.push(Type::U32);
        self.types
            .extend(helper.outer_registers().iter().map(|&ty| match ty {
                Type::Slot(i) => Type::Slot(bindings[i].region()),
                Type::Ref(i) => Type::Ref(bindings[i].region()),
                Type::RefSlot(i) => Type::RefSlot(bindings[i].region()),
                _ => ty,
            }));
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
        if matches!(
            id.to_string().as_str(),
            "node" | "null" | "same_ref" | "is_null" | "alloc"
        ) {
            let args;
            parenthesized!(args in input);
            let expr = if id == "alloc" {
                let arg = name(&args)?;
                let Binding::Pool(i, _, _) = self.resolve(&arg)? else {
                    return Err(Error::new(arg.span(), "expected pool argument"));
                };
                Expression::Alloc(i)
            } else if id == "node" || id == "null" {
                let arg = name(&args)?;
                let i = match self.resolve(&arg)? {
                    Binding::Arena(i, _, _) => i,
                    Binding::Pool(i, _, _) if id == "null" => i,
                    _ => return Err(Error::new(arg.span(), "expected arena argument")),
                };
                if id == "null" {
                    Expression::Null(i)
                } else {
                    args.parse::<Token![,]>()?;
                    Expression::Node(i, self.expression(&args)?)
                }
            } else {
                let r = self.expression(&args)?;
                if id == "is_null" {
                    Expression::IsNull(r)
                } else {
                    args.parse::<Token![,]>()?;
                    Expression::SameRef(r, self.expression(&args)?)
                }
            };
            if !args.is_empty() {
                return Err(args.error("unexpected argument"));
            }
            self.assign(id.span(), expr)
        } else if id == "read" || id == "same_slot" {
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
    let cell = |i: usize| args[i].region();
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
                Null(i) => Null(cell(i)),
                Node(i, v) => Node(cell(i), val(v)),
                Root(i) => Root(cell(i)),
                Tail(i) => Tail(cell(i)),
                Alloc(i) => Alloc(cell(i)),
                Field(i, r, j) => Field(cell(i), val(r), j),
                SameRef(a, b) => SameRef(val(a), val(b)),
                IsNull(v) => IsNull(val(v)),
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
        Free(i, v) => Free(cell(i), val(v)),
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
