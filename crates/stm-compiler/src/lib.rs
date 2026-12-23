//! Parse the transaction DSL directly into bounded TIR. No Rust expression trees or
//! user identifiers survive in transaction bodies.
#![forbid(unsafe_code)]

pub mod containers;
mod enums;
mod generate;
pub mod layout;
mod repeat;
pub use generate::{expand, expand_for, expand_shared, generated_source, generated_source_for};
pub use stm_ir::PoolPolicy;

use proc_macro2::{Delimiter, Literal, Span, TokenStream, TokenTree};
use repeat::LoopMode;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use stm_ir::repeat::{PureHelper, Repeats};
use stm_ir::{
    Argument, CompareOp, ExpansionLimits, Expression, Instruction, Location, MAX_CELLS,
    MAX_INSTRUCTIONS, MAX_REGISTERS, MAX_SCALARS, Program, Record, StructDef, Type, TypeDef, Value,
    Values, VerifiedHelper, VerifiedProgram,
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
    pub layouts: Vec<layout::Layout>,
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

const DEFAULT_FIXED: [Selection; 4] = [
    Selection::Exact(PoolPolicy::FreeList),
    Selection::Exact(PoolPolicy::Bitmap),
    Selection::Exact(PoolPolicy::HierarchicalBitmap),
    Selection::WorkerLists,
];

/// Build one policy-specific program, rejecting Indexed on any fixed pool.
/// Use [`compile_variants`] to reconstruct a mixed macro with Indexed alone.
pub fn compile_for(tokens: TokenStream, policy: impl Into<Selection>) -> Result<Module> {
    let policy = policy.into();
    compile_module(tokens, policy, policy).map(|(module, _)| module)
}

/// Reconstruct the same selected programs as macro expansion. Fixed pools
/// use selection order (excluding Indexed). Segmented pools place FreeList
/// first for compatibility. A shorter selection repeats its first policy.
/// With only Indexed selected, fixed pools retain the default four policies.
pub fn compile_variants(
    tokens: TokenStream,
    policies: &[impl Copy + Into<Selection>],
) -> Result<(Module, Vec<Module>)> {
    let selected: Vec<_> = policies.iter().copied().map(Into::into).collect();
    let fixed: Vec<_> = selected
        .iter()
        .copied()
        .filter(|p| *p != Selection::Exact(PoolPolicy::Indexed))
        .collect();
    compile_sets(
        tokens,
        if fixed.is_empty() {
            &DEFAULT_FIXED
        } else {
            &fixed
        },
        &selected,
    )
}

fn compile_sets(
    tokens: TokenStream,
    fixed: &[Selection],
    dynamic: &[Selection],
) -> Result<(Module, Vec<Module>)> {
    if fixed.is_empty() || dynamic.is_empty() {
        return Err(Error::new(Span::call_site(), "expected a pool policy"));
    }
    let mut dynamic = dynamic.to_vec();
    dynamic.sort_by_key(|&p| p != Selection::Exact(PoolPolicy::FreeList));
    let (module, (uses_fixed, uses_dynamic)) =
        compile_module(tokens.clone(), fixed[0], dynamic[0])?;
    let count = usize::from(uses_fixed) * fixed.len();
    let count = count.max(usize::from(uses_dynamic) * dynamic.len());
    let mut variants = Vec::new();
    for i in 1..count {
        let f = fixed.get(i).unwrap_or(&fixed[0]);
        let d = dynamic.get(i).unwrap_or(&dynamic[0]);
        variants.push(compile_module(tokens.clone(), *f, *d)?.0);
    }
    Ok((module, variants))
}

// Report policy-dependent declarations before discarding private helpers.
fn compile_module(
    tokens: TokenStream,
    policy: Selection,
    dynamic_policy: Selection,
) -> Result<(Module, (bool, bool))> {
    check_nesting(&tokens)?;
    (|input: ParseStream| parse_module(input, policy, dynamic_policy)).parse2(tokens)
}

// A normal call to a user-defined helper named or_else remains valid.
fn or_else_blocks(id: &Ident, input: ParseStream) -> bool {
    id == "or_else"
        && input
            .cursor()
            .group(Delimiter::Parenthesis)
            .is_some_and(|(args, _, _)| args.group(Delimiter::Brace).is_some())
}

fn check_nesting(tokens: &TokenStream) -> Result<()> {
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
    Ok(())
}

const SCALARS: [(&str, Type); 11] = [
    ("u32", Type::U32),
    ("i32", Type::I32),
    ("u64", Type::U64),
    ("i64", Type::I64),
    ("u8", Type::U8),
    ("i8", Type::I8),
    ("u16", Type::U16),
    ("i16", Type::I16),
    ("bool", Type::Bool),
    ("f32", Type::F32),
    ("f64", Type::F64),
];

fn scalar_type(name: &str) -> Option<Type> {
    SCALARS
        .iter()
        .find_map(|&(s, ty)| (s == name).then_some(ty))
}

// The suffix can also be the last digits of a hexadecimal integer.
// Parse decimal text directly at the requested precision to avoid double rounding.
fn float_literal(text: &str, span: Span) -> Result<Option<Value>> {
    if text.starts_with("0x") || text.starts_with("0o") || text.starts_with("0b") {
        return Ok(None);
    }
    let invalid = || {
        Error::new(
            span,
            "expected a finite decimal literal with suffix f32 or f64",
        )
    };
    let value = if let Some(digits) = text.strip_suffix("f32") {
        let value = digits
            .replace('_', "")
            .parse::<f32>()
            .map_err(|_| invalid())?;
        if !value.is_finite() {
            return Err(invalid());
        }
        Value::F32Bits(value.to_bits())
    } else if let Some(digits) = text.strip_suffix("f64") {
        let value = digits
            .replace('_', "")
            .parse::<f64>()
            .map_err(|_| invalid())?;
        if !value.is_finite() {
            return Err(invalid());
        }
        Value::F64Bits(value.to_bits())
    } else if text.contains(['.', 'e', 'E']) {
        return Err(invalid());
    } else {
        return Ok(None);
    };
    Ok(Some(value))
}

// Shape, index and loop literals are always u32.
fn integer(token: &str) -> Option<u32> {
    match integer_literal(token, false)? {
        Value::Constant(n) => Some(n),
        _ => None,
    }
}

// Read the original token once with bounded arithmetic. Parsing a wide
// integer through syn::LitInt first would convert it to arbitrary precision.
fn integer_literal(token: &str, negative: bool) -> Option<Value> {
    integer_with_default(token, negative, Type::U32)
}

// Shared initializers supply the declared type for an unsuffixed literal.
fn integer_with_default(token: &str, negative: bool, default: Type) -> Option<Value> {
    let (text, ty) = SCALARS
        .iter()
        .filter(|(_, ty)| ty.is_integer())
        .find_map(|&(suffix, ty)| token.strip_suffix(suffix).map(|text| (text, ty)))
        .unwrap_or((token, default));
    let (radix, digits) = if let Some(rest) = text.strip_prefix("0x") {
        (16, rest)
    } else if let Some(rest) = text.strip_prefix("0o") {
        (8, rest)
    } else if let Some(rest) = text.strip_prefix("0b") {
        (2, rest)
    } else {
        (10, text)
    };
    let mut value = 0u64;
    let mut seen = false;
    for ch in digits.chars().filter(|&ch| ch != '_') {
        value = value
            .checked_mul(u64::from(radix))?
            .checked_add(u64::from(ch.to_digit(radix)?))?;
        seen = true;
    }
    if !seen {
        return None;
    }
    // Apply a directly preceding sign before checking the signed range.
    let signed = if negative {
        -i128::from(value)
    } else {
        i128::from(value)
    };
    match ty {
        Type::U8 if !negative => u8::try_from(value).ok().map(Value::U8),
        Type::I8 => i8::try_from(signed).ok().map(Value::I8),
        Type::U16 if !negative => u16::try_from(value).ok().map(Value::U16),
        Type::I16 => i16::try_from(signed).ok().map(Value::I16),
        Type::U32 if !negative => u32::try_from(value).ok().map(Value::Constant),
        Type::U64 if !negative => Some(Value::U64(value)),
        Type::I32 => i32::try_from(signed).ok().map(Value::I32),
        Type::I64 => i64::try_from(signed).ok().map(Value::I64),
        _ => None,
    }
}

fn normalized_ident(id: Ident) -> Ident {
    let spelling = id.to_string();
    // Raw identifiers are rejected by name(), including those found while
    // scanning dependencies before the full parse.
    if spelling.starts_with("r#") {
        return id;
    }
    match stm_ir::normalized_name(&spelling) {
        std::borrow::Cow::Borrowed(_) => id,
        std::borrow::Cow::Owned(name) => Ident::new(&name, id.span()),
    }
}

fn name(input: ParseStream) -> Result<Ident> {
    let id: Ident = input.parse()?;
    if id.to_string().starts_with("r#") || id == "gen" || id == "$crate" {
        return Err(Error::new(id.span(), "unsupported identifier"));
    }
    Ok(normalized_ident(id))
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

fn parse_fields(id: Ident, input: ParseStream, variant: bool) -> Result<StructDef> {
    parse_record(id, input, variant, None)
}

type EmbeddedField = (usize, usize, Ident);

// Resolve embedded types after parsing the module, so declaration order
// is immaterial. Enum payloads and container elements remain scalar-only.
fn parse_record(
    id: Ident,
    input: ParseStream,
    variant: bool,
    mut node: Option<(usize, &mut Vec<EmbeddedField>)>,
) -> Result<StructDef> {
    let body;
    braced!(body in input);
    let mut fields = Vec::new();
    let mut names = HashSet::new();
    while !body.is_empty() {
        let field = name(&body)?;
        if fields.len() + usize::from(variant) == MAX_SCALARS {
            return Err(Error::new(
                field.span(),
                if variant {
                    "enum width exceeds 16"
                } else {
                    "struct width exceeds 16"
                },
            ));
        }
        if !names.insert(field.clone()) {
            return Err(Error::new(field.span(), "duplicate field"));
        }
        body.parse::<Token![:]>()?;
        let ty = name(&body)?;
        let field_type = if let Some(t) = scalar_type(&ty.to_string()) {
            t
        } else if let Some((owner, pending)) = &mut node {
            if ty == "Ref" {
                body.parse::<Token![<]>()?;
                let target = name(&body)?;
                if target != id {
                    return Err(Error::new(
                        target.span(),
                        "expected a reference to this node type",
                    ));
                }
                body.parse::<Token![>]>()?;
                Type::NodeRef(*owner)
            } else {
                pending.push((*owner, fields.len(), ty));
                Type::Struct(usize::MAX)
            }
        } else {
            return Err(Error::new(ty.span(), "expected a scalar field type"));
        };
        fields.push((field.to_string(), field_type));
        if !body.is_empty() {
            body.parse::<Token![,]>()?;
        }
    }
    if fields.is_empty() {
        return Err(Error::new(id.span(), "expected at least one field"));
    }
    Ok(StructDef {
        name: id.to_string(),
        fields,
    })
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
        let mut dots = 0usize;
        for token in group {
            let range_end = dots == 2;
            if matches!(&token, TokenTree::Punct(p) if p.as_char() == '.') {
                dots += 1;
            } else {
                dots = 0;
            }
            previous = match token {
                TokenTree::Group(g) => {
                    if g.delimiter() == Delimiter::Parenthesis
                        && let Some(id) = previous
                        && !builtin(&id)
                        && id != "match"
                        && id != "if"
                        && id != "return"
                    {
                        calls.push(id);
                    }
                    groups.push(g.stream());
                    None
                }
                // The marker in 0..bounded(n, MAX) is not a helper call.
                // A regular function named bounded still participates in the graph.
                TokenTree::Ident(id) if range_end && id == "bounded" => None,
                TokenTree::Ident(id) => Some(normalized_ident(id)),
                _ => None,
            };
        }
    }
    calls
}

fn parse_module(
    input: ParseStream,
    mut policy: Selection,
    mut dynamic_policy: Selection,
) -> Result<(Module, (bool, bool))> {
    let mut worker_lists = None;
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
        worker_lists = Some(s);
        for selected in [&mut policy, &mut dynamic_policy] {
            match *selected {
                Selection::WorkerLists => *selected = PoolPolicy::WorkerFreeList(s).into(),
                Selection::Exact(PoolPolicy::WorkerFreeList(n)) if n != s => {
                    return Err(Error::new(token.span(), "conflicting worker list counts"));
                }
                _ => {}
            }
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
    let mut layouts = Vec::new();
    let mut definitions = Vec::new();
    let mut embedded = Vec::new();
    let mut check_name = |id: &Ident| {
        if stm_ir::reserved_api(&id.to_string()) || builtin(id) || !names.insert(id.clone()) {
            return Err(Error::new(
                id.span(),
                "duplicate or reserved definition name",
            ));
        }
        Ok(())
    };
    while !body.is_empty() {
        let public = body.peek(Token![pub]);
        if public && body.peek2(layout::kw::layout) {
            let layout = layout::Layout::parse(&body)?;
            check_name(&layout.name)?;
            check_name(&quote::format_ident!("{}Store", layout.name))?;
            if layout.fields.len() > 1
                && layout
                    .fields
                    .iter()
                    .any(|f| matches!(f.kind, layout::Kind::Segmented(..)))
            {
                check_name(&quote::format_ident!("{}Values", layout.name))?;
            }
            layouts.push(layout);
            continue;
        }
        let declaration = if public {
            body.parse::<Token![pub]>()?;
            if body.peek(Token![struct]) {
                body.parse::<Token![struct]>()?;
                Some(false)
            } else if body.peek(Token![enum]) {
                body.parse::<Token![enum]>()?;
                Some(true)
            } else {
                body.parse::<kw::transaction>()?;
                None
            }
        } else {
            body.parse::<Token![fn]>()?;
            None
        };
        let id = name(&body)?;
        check_name(&id)?;
        if let Some(is_enum) = declaration {
            if stm_ir::reserved_type(&id.to_string()) {
                return Err(Error::new(id.span(), "reserved type name"));
            }
            definitions.push(if is_enum {
                TypeDef::Enum(enums::parse(id, &body)?)
            } else {
                TypeDef::Struct(parse_record(
                    id,
                    &body,
                    false,
                    Some((definitions.len(), &mut embedded)),
                )?)
            });
            continue;
        }
        let args: proc_macro2::Group = body.parse()?;
        let arrow: Token![->] = body.parse()?;
        let ty = name(&body)?;
        let region = if ty == "Ref" {
            body.parse::<Token![<]>()?;
            let arg = name(&body)?;
            body.parse::<Token![>]>()?;
            Some(quote::quote!(<#arg>))
        } else {
            None
        };
        let block: proc_macro2::Group = body.parse()?;
        let def = Definition {
            name: id,
            signature_and_body: quote::quote!(#args #arrow #ty #region #block),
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
    if !embedded.is_empty() {
        let ids: HashMap<_, _> = definitions
            .iter()
            .enumerate()
            .map(|(i, d)| (d.name().to_owned(), i))
            .collect();
        for (id, field, name) in embedded {
            let target = ids
                .get(&name.to_string())
                .ok_or_else(|| Error::new(name.span(), "unknown field type"))?;
            let ty = match definitions[*target] {
                TypeDef::Struct(_) => Type::Struct(*target),
                TypeDef::Enum(_) => Type::Enum(*target),
            };
            let TypeDef::Struct(def) = &mut definitions[id] else {
                unreachable!()
            };
            def.fields[field].1 = ty;
        }
    }
    let declarations = Values {
        definitions: stm_ir::Definitions::new(definitions),
        ..Values::default()
    };
    if !declarations.definitions.is_valid() {
        return Err(Error::new(
            module.span(),
            "invalid type declaration: expected scalar fields, enums, self references or embedded scalar records with total width <= 16",
        ));
    }
    for (id, def) in declarations.definitions.iter().enumerate() {
        if declarations.definitions.has_refs(id) {
            check_name(&quote::format_ident!(
                "{}Init",
                def.name(),
                span = module.span()
            ))?;
        }
    }
    layout::validate(&mut layouts, &declarations, worker_lists)?;
    let mut programs = HashMap::new();
    while let Some(i) = ready.pop() {
        let def = &helpers[i];
        let mut program = def.lower(
            &programs,
            &indices,
            policy,
            declarations.clone(),
            dynamic_policy,
            |p, policy, result, values, _| p.verify_helper_values(policy, result, values),
        )?;
        // Inlining and unrolling erase the source-level restrictions on calls.
        if def.dependencies.is_empty() && !program.contains_loop {
            program.pure = PureHelper::certify(&program.program).ok();
        }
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
            let program = def
                .lower(
                    &programs,
                    &indices,
                    policy,
                    declarations.clone(),
                    dynamic_policy,
                    Program::verify_repeats,
                )?
                .program;
            Ok(Transaction {
                name: def.name,
                program,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let uses_pools = programs
        .values()
        .map(|p| &*p.program)
        .chain(transactions.iter().map(|t| &t.program))
        .flat_map(|program| program.arguments())
        .fold((false, false), |(fixed, dynamic), arg| {
            (
                fixed || (arg.is_pool() && !arg.is_segmented()),
                dynamic || arg.is_segmented(),
            )
        });
    Ok((
        Module {
            name: module,
            transactions,
            layouts,
        },
        uses_pools,
    ))
}

struct Lowered<T> {
    program: T,
    spans: Vec<(Span, Option<u32>)>,
    contains_loop: bool,
    pure: Option<PureHelper>,
}

type Helpers = HashMap<Ident, Lowered<VerifiedHelper>>;
type Verify<T> = fn(
    Program,
    PoolPolicy,
    Type,
    Values,
    Repeats,
) -> std::result::Result<T, stm_ir::VerificationError>;

impl Definition {
    fn lower<T>(
        &self,
        helpers: &Helpers,
        indices: &HashMap<Ident, usize>,
        policy: Selection,
        values: Values,
        dynamic_policy: Selection,
        verify: Verify<T>,
    ) -> Result<Lowered<T>> {
        let loops = Cell::new(if indices.contains_key(&self.name) {
            LoopMode::Helper
        } else {
            LoopMode::Original
        });
        let lower = || {
            let builder = Builder {
                helpers,
                loops: &loops,
                repeats: Repeats::default(),
                repeat_helpers: Vec::new(),
                repeat_steps: 0,
                indices,
                policy: match policy {
                    Selection::Exact(p) => p,
                    Selection::WorkerLists => PoolPolicy::WorkerFreeList(4),
                },
                program: Program::default(),
                values: values.clone(),
                limits: None,
                names: Vec::new(),
                spans: Vec::new(),
                types: Vec::new(),
                iteration: None,
                contains_loop: false,
                call_depth: 0,
                subject_depth: 0,
                payload_types: HashMap::new(),
                result: Type::U32,
                diverging_result: None,
            };
            (|input: ParseStream| {
                builder.transaction(
                    input,
                    policy == Selection::WorkerLists,
                    dynamic_policy,
                    verify,
                )
            })
            .parse2(self.signature_and_body.clone())
        };
        let first = lower();
        if first.is_err() && loops.get() == LoopMode::Retry {
            loops.set(LoopMode::Compact);
            lower()
        } else {
            first
        }
    }
}

#[derive(Clone, Copy)]
enum Binding {
    Var(usize),
    Array(usize),
    Arena(usize),
    Pool(usize),
    Value(Value),
}

impl Binding {
    fn region(self) -> usize {
        match self {
            Self::Var(i) | Self::Array(i) | Self::Arena(i) | Self::Pool(i) => i,
            Self::Value(_) => unreachable!("verified region argument"),
        }
    }
}

// A match with no continuation can only close a block. This index is
// outside the verified register file and never becomes a local binding.
const NO_JOIN: Value = Value::Register(MAX_REGISTERS);

#[derive(Clone, Copy, PartialEq)]
enum Block {
    Return,
    Function,
    Statements,
    Arm,
}

struct Builder<'a> {
    helpers: &'a Helpers,
    loops: &'a Cell<LoopMode>,
    repeats: Repeats,
    repeat_helpers: Vec<Ident>,
    repeat_steps: usize,
    policy: PoolPolicy,
    indices: &'a HashMap<Ident, usize>,
    call_depth: usize,
    subject_depth: usize,
    payload_types: HashMap<usize, (usize, usize)>,
    result: Type,
    diverging_result: Option<(Value, Type)>,
    values: Values,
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

    fn location(&mut self, input: ParseStream) -> Result<Location> {
        let id = name(input)?;
        match self.resolve(&id)? {
            Binding::Var(i) if self.program.arguments[i] == Argument::Var(Type::U32) => {
                Ok(Location::Cell(i))
            }
            Binding::Var(i) => {
                let Value::Register(reg) =
                    self.assign(id.span(), Expression::Resolve(i, Value::Constant(0)))?
                else {
                    unreachable!()
                };
                Ok(Location::Slot(reg))
            }
            Binding::Arena(i) | Binding::Pool(i) => {
                let is_pool = self.program.arguments[i].is_pool();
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
                    let expr = if let Some(record) = self.program.arguments[i].node_id() {
                        if input.peek(Token![.]) {
                            input.parse::<Token![.]>()?;
                            let field = name(input)?;
                            let child = if input.peek(Token![.]) {
                                input.parse::<Token![.]>()?;
                                Some(name(input)?.to_string())
                            } else {
                                None
                            };
                            let (index, (_, ty, _, _)) = self
                                .values
                                .projections(record)
                                .ok_or_else(|| {
                                    Error::new(
                                        field.span(),
                                        "scalar and enum nodes have no addressable fields",
                                    )
                                })?
                                .enumerate()
                                .find(|(_, (_, _, n, c))| field == *n && child.as_deref() == *c)
                                .ok_or_else(|| Error::new(field.span(), "unknown node field"))?;
                            if matches!(ty, Type::NodeRef(_)) {
                                Expression::Field(i, r, Some(index as u32))
                            } else {
                                Expression::NodeValue(i, r, Some(index as u8))
                            }
                        } else {
                            Expression::NodeValue(i, r, None)
                        }
                    } else {
                        Expression::Field(i, r, None)
                    };
                    (brackets.span.open(), expr)
                };
                let Value::Register(reg) = self.assign(span, expr)? else {
                    unreachable!()
                };
                Ok(Location::Slot(reg))
            }
            Binding::Array(i) => {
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

    fn declared_type(&self, name: &Ident) -> Result<Type> {
        let spelling = name.to_string();
        if let Some(ty) = scalar_type(&spelling) {
            return Ok(ty);
        }
        self.values
            .definitions
            .type_id(&spelling)
            .map(|id| match self.values.definitions[id] {
                TypeDef::Struct(_) => Type::Struct(id),
                TypeDef::Enum(_) => Type::Enum(id),
            })
            .ok_or_else(|| Error::new(name.span(), "unknown DSL value type"))
    }

    fn record(&mut self, id: usize, components: impl IntoIterator<Item = Value>) -> Value {
        let index = self.values.records.len();
        let record = Record {
            pc: self.program.instructions.len(),
            id,
            fields: components.into_iter().enumerate().collect(),
        };
        // Projections can regroup identical operands many times without
        // emitting a single instruction. Share their verified representation
        // before inlining, but never across a different PC or nominal type.
        if self.values.records.last() == Some(&record) {
            return Value::Record(index - 1);
        }
        self.values.records.push(record);
        Value::Record(index)
    }

    fn signature_type(&self, name: &Ident) -> Result<Type> {
        let ty = self.declared_type(name)?;
        if matches!(ty, Type::Struct(id) if self.values.definitions.is_node(id)) {
            return Err(Error::new(
                name.span(),
                "node records are local to a transaction",
            ));
        }
        Ok(ty)
    }

    fn reference_type(&self, id: &Ident) -> Result<Type> {
        match self.resolve(id)? {
            Binding::Pool(i) | Binding::Arena(i) => Ok(Type::Ref(i)),
            _ => Err(Error::new(id.span(), "expected a region argument")),
        }
    }

    fn transaction<T>(
        mut self,
        input: ParseStream,
        default_lists: bool,
        dynamic_policy: Selection,
        verify: Verify<T>,
    ) -> Result<Lowered<T>> {
        let args;
        parenthesized!(args in input);
        let mut cells = 0;
        let mut scalars = 0;
        let mut references = Vec::new();
        let mut reservation = None;
        let mut incompatible_region = None;
        while !args.is_empty() {
            let id = name(&args)?;
            args.parse::<Token![:]>()?;
            let ty = name(&args)?;
            let i = self.program.arguments.len();
            let dynamic = ty == "SegmentedPool";
            let region = dynamic || ty == "Arena" || ty == "Pool";
            let (kind, binding) = if region || ty == "Var" || ty == "Array" {
                if cells == MAX_CELLS {
                    return Err(Error::new(id.span(), "too many cell arguments"));
                }
                cells += 1;
                let missing_type = || {
                    let example = match ty.to_string().as_str() {
                        "Var" => "Var<u32>",
                        "Array" => "Array<8, u32>",
                        "Arena" => "Arena<32, u32>",
                        "Pool" => "Pool<64, u32>",
                        _ => "SegmentedPool<4, 64, u32>",
                    };
                    Error::new(
                        ty.span(),
                        format!("missing element type for {ty}, use {example}"),
                    )
                };
                args.parse::<Token![<]>().map_err(|_| missing_type())?;
                let element = |has_length: bool| -> Result<Type> {
                    if has_length {
                        args.parse::<Token![,]>().map_err(|_| missing_type())?;
                    }
                    if args.peek(Token![>]) || args.is_empty() {
                        return Err(missing_type());
                    }
                    let id = name(&args)?;
                    let element = self.declared_type(&id)?;
                    args.parse::<Token![>]>()?;
                    if !region && self.values.fixed_cells(element).is_none() {
                        return Err(Error::new(
                            id.span(),
                            "fixed elements cannot contain references",
                        ));
                    }
                    Ok(element)
                };
                if region {
                    let segments =
                        if dynamic {
                            let count: Literal = args.parse()?;
                            let s = integer(&count.to_string()).filter(|&s| s > 0).ok_or_else(
                                || Error::new(count.span(), "expected positive segment count"),
                            )?;
                            args.parse::<Token![,]>()?;
                            Some(s)
                        } else {
                            None
                        };
                    let token: Literal = args.parse()?;
                    let len = integer(&token.to_string())
                        .filter(|&n| n > 0 && (ty == "Arena" || n <= 0x7fff_ffff))
                        .ok_or_else(|| {
                            Error::new(
                                token.span(),
                                if dynamic || ty == "Pool" {
                                    "expected pool length in 1..=2147483647"
                                } else {
                                    "expected positive u32 arena length"
                                },
                            )
                        })?;
                    let record = match element(true)? {
                        Type::U32 => None,
                        t if t.is_float() => t.float_node_id(),
                        Type::Struct(id) | Type::Enum(id) => Some(id),
                        _ => {
                            return Err(Error::new(
                                ty.span(),
                                "expected u32, f32, f64 or a DSL struct or enum",
                            ));
                        }
                    };
                    if ((record.is_some() || dynamic) && self.limits.is_some())
                        || (ty == "Pool"
                            && self
                                .program
                                .arguments
                                .iter()
                                .any(|arg| arg.node_id().is_some() || arg.is_segmented()))
                    {
                        return Err(Error::new(
                            ty.span(),
                            "a typed transaction allows only one reserved region",
                        ));
                    }
                    if let Some(s) = segments {
                        let capacity =
                            s.checked_mul(len)
                                .filter(|&n| n < (1 << 31))
                                .ok_or_else(|| {
                                    Error::new(ty.span(), "segment capacity exceeds 31 bits")
                                })?;
                        self.policy = match dynamic_policy {
                            Selection::Exact(p) => p,
                            Selection::WorkerLists => PoolPolicy::WorkerFreeList(capacity.min(4)),
                        };
                        if !self.policy.valid_for(capacity) {
                            return Err(Error::new(
                                ty.span(),
                                format!("expected 1..={capacity} lists for {:?}", self.policy),
                            ));
                        }
                        (Argument::SegmentedPool(s, len, record), Binding::Pool(i))
                    } else if ty == "Pool" {
                        if self.policy == PoolPolicy::Indexed {
                            return Err(Error::new(ty.span(), "Indexed requires SegmentedPool"));
                        }
                        if default_lists && let PoolPolicy::WorkerFreeList(s) = self.policy {
                            self.policy = PoolPolicy::WorkerFreeList(s.min(len));
                        }
                        if !self.policy.valid_for(len) {
                            return Err(Error::new(
                                ty.span(),
                                format!("expected 1..={len} lists for {:?}", self.policy),
                            ));
                        }
                        let kind = match record {
                            Some(id) => Argument::TypedPool(len, id),
                            None => Argument::Pool(len),
                        };
                        (kind, Binding::Pool(i))
                    } else {
                        let kind = match record {
                            Some(id) => Argument::TypedArena(len, id),
                            None => Argument::Arena(len),
                        };
                        (kind, Binding::Arena(i))
                    }
                } else if ty == "Array" {
                    let token: Literal = args.parse()?;
                    let len = integer(&token.to_string())
                        .filter(|&n| n != 0)
                        .ok_or_else(|| {
                            Error::new(token.span(), "expected positive u32 array length")
                        })?;
                    (Argument::Array(len, element(true)?), Binding::Array(i))
                } else {
                    (Argument::Var(element(false)?), Binding::Var(i))
                }
            } else {
                let ty = if ty == "Ref" {
                    args.parse::<Token![<]>()?;
                    references.push((i, name(&args)?));
                    args.parse::<Token![>]>()?;
                    Type::Ref(usize::MAX)
                } else {
                    self.signature_type(&ty)?
                };
                let width = self
                    .values
                    .width(ty)
                    .ok_or_else(|| Error::new(id.span(), "invalid argument type"))?;
                scalars += width;
                if scalars > MAX_SCALARS {
                    return Err(Error::new(id.span(), "too many scalar arguments"));
                }
                let value = match ty {
                    Type::Struct(id) => {
                        self.record(id, (0..width).map(|field| Value::Component(i, field)))
                    }
                    _ => Value::Scalar(i),
                };
                (
                    if ty == Type::U32 {
                        Argument::Scalar
                    } else {
                        Argument::Typed(ty)
                    },
                    Binding::Value(value),
                )
            };
            if kind.is_region() && *reservation.get_or_insert(kind) != kind {
                incompatible_region.get_or_insert(ty.span());
            }
            self.bind(id, binding)?;
            if kind.is_pool() || kind.node_id().is_some() {
                self.limits = Some(ExpansionLimits::default());
            }
            self.program.arguments.push(kind);
            if !args.is_empty() {
                args.parse::<Token![,]>()?;
            }
        }
        if self
            .program
            .arguments
            .iter()
            .any(|arg| arg.fixed_type().is_some_and(|t| t != Type::U32))
        {
            self.limits = Some(ExpansionLimits::default());
        }
        for (i, region) in references {
            self.program.arguments[i] = Argument::Typed(self.reference_type(&region)?);
        }
        input.parse::<Token![->]>()?;
        let ty = name(input)?;
        self.result = if ty == "Ref" {
            input.parse::<Token![<]>()?;
            let t = self.reference_type(&name(input)?)?;
            input.parse::<Token![>]>()?;
            t
        } else {
            self.signature_type(&ty)?
        };
        let body;
        let braces = braced!(body in input);
        self.block(&body, Block::Function, None)?;
        let policy = self.policy_suffix();
        self.repeats.helpers = self
            .repeat_helpers
            .iter()
            .map(|id| {
                self.helpers[id]
                    .pure
                    .clone()
                    .expect("certified loop helper")
            })
            .collect();
        let program = verify(
            self.program,
            self.policy,
            self.result,
            self.values,
            self.repeats,
        )
        .map_err(|error| {
            let (span, iteration) = error
                .pc
                .map_or((braces.span.close(), None), |pc| self.spans[pc]);
            let context = iteration.map_or_else(String::new, |n| format!(" in iteration {n}"));
            if matches!(
                error.reason,
                stm_ir::Error::TooManyInstructions | stm_ir::Error::TooManyRegisters
            ) {
                LoopMode::capacity_error(self.loops);
            }
            let message = match error.reason {
                stm_ir::Error::TooManyInstructions => {
                    format!("too many instructions (limit {MAX_INSTRUCTIONS}){context}{policy}")
                }
                stm_ir::Error::TooManyRegisters => {
                    format!("too many registers (limit {MAX_REGISTERS}){context}{policy}")
                }
                stm_ir::Error::BoundOverflow => format!(
                    "instruction budget or log bound exceeds u32 (limit {}){context}{policy}",
                    u32::MAX
                ),
                _ => format!("invalid transaction{context}: {:?}", error.reason),
            };
            Error::new(span, message)
        })?;
        // Low-level TIR can describe independent regions for diagnostics.
        // Keep its type and reference-domain errors ahead of the DSL check.
        if let Some(span) = incompatible_region {
            return Err(Error::new(
                span,
                "a layout has only one reserved region, so repeated Arena or Pool arguments must have the same kind, length and element type",
            ));
        }
        Ok(Lowered {
            program,
            spans: self.spans,
            contains_loop: self.contains_loop,
            pure: None,
        })
    }

    fn policy_suffix(&self) -> String {
        if self.program.arguments.iter().any(|arg| arg.is_pool()) {
            format!(" for {:?}", self.policy)
        } else {
            String::new()
        }
    }

    fn register_limit(&self, span: Span) -> Error {
        LoopMode::capacity_error(self.loops);
        self.limit_error(span, "registers", MAX_REGISTERS)
    }

    fn instruction_limit(&self, span: Span) -> Error {
        LoopMode::capacity_error(self.loops);
        self.limit_error(span, "instructions", MAX_INSTRUCTIONS)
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
            return Err(self.instruction_limit(span));
        }
        if let Some(limits) = &mut self.limits
            && let Err(reason) =
                limits.charge_values(&self.program.arguments, self.policy, op, &self.values)
        {
            return Err(match reason {
                stm_ir::Error::TooManyInstructions => self.instruction_limit(span),
                stm_ir::Error::TooManyRegisters => self.register_limit(span),
                _ => Error::new(span, format!("invalid transaction: {reason:?}")),
            });
        }
        self.spans.push((span, self.iteration));
        self.program.instructions.push(op);
        Ok(())
    }

    fn operand_mismatch(&self, span: Span) -> Error {
        let context = self
            .iteration
            .map_or_else(String::new, |n| format!(" in iteration {n}"));
        Error::new(span, format!("invalid transaction{context}: TypeMismatch"))
    }

    fn assign(&mut self, span: Span, expr: Expression) -> Result<Value> {
        let expr = match expr {
            Expression::CheckedNeg(v) if self.value_type(v).is_float() => Expression::FloatNeg(v),
            Expression::CheckedAdd(a, b) if self.value_type(a).is_float() => {
                Expression::FloatAdd(a, b)
            }
            Expression::CheckedSub(a, b) if self.value_type(a).is_float() => {
                Expression::FloatSub(a, b)
            }
            Expression::CheckedMul(a, b) if self.value_type(a).is_float() => {
                Expression::FloatMul(a, b)
            }
            Expression::CheckedDiv(a, b) if self.value_type(a).is_float() => {
                Expression::FloatDiv(a, b)
            }
            Expression::Not(v) if self.value_type(v).is_float() => {
                return Err(Error::new(span, "expected an integer or bool operand"));
            }
            _ => expr,
        };
        if let Expression::Compare(op, a, b) = expr {
            let (lhs, rhs) = (self.value_type(a), self.value_type(b));
            let defs = &self.values.definitions;
            if lhs != rhs || !defs.comparison(lhs).allows(op) {
                let describe = |ty| match ty {
                    Type::Ref(i) => format!("Ref<{}>", self.names[i].0),
                    _ => comparison_type(defs, ty),
                };
                return Err(comparison_error(span, op, describe(lhs), describe(rhs)));
            }
        }
        if let Expression::Not(v) = expr
            && matches!(self.value_type(v), Type::Struct(_) | Type::Enum(_))
        {
            return Err(Error::new(
                span,
                match self.value_type(v) {
                    Type::Struct(_) => "invalid struct operand",
                    _ => "invalid enum operand",
                },
            ));
        }
        let dst = self.types.len();
        if dst == MAX_REGISTERS {
            return Err(self.register_limit(span));
        }
        self.emit(span, Instruction::Let(dst, expr))?;
        self.types.push(match expr {
            Expression::Copy(v) | Expression::Not(v) | Expression::FloatNeg(v) => {
                self.value_type(v)
            }
            Expression::FloatAdd(a, b)
            | Expression::FloatSub(a, b)
            | Expression::FloatMul(a, b)
            | Expression::FloatDiv(a, b) => {
                let t = self.value_type(a);
                if t != self.value_type(b) {
                    return Err(Error::new(
                        span,
                        "expected matching floating-point operands",
                    ));
                }
                t
            }
            Expression::CheckedCast(target, value) => {
                if !self.value_type(value).is_integer() {
                    return Err(Error::new(span, "expected an integer cast operand"));
                }
                target
            }
            Expression::CheckedNeg(v) => match self.value_type(v) {
                t if t.is_signed() => t,
                _ => return Err(Error::new(span, "expected a signed integer operand")),
            },
            Expression::CheckedAdd(a, b)
            | Expression::CheckedSub(a, b)
            | Expression::CheckedMul(a, b)
            | Expression::CheckedDiv(a, b)
            | Expression::CheckedRem(a, b)
            | Expression::CheckedShl(a, b)
            | Expression::CheckedShr(a, b)
            | Expression::BitAnd(a, b)
            | Expression::BitXor(a, b)
            | Expression::BitOr(a, b) => {
                let ty = self.value_type(a);
                let shift = matches!(
                    expr,
                    Expression::CheckedShl(..) | Expression::CheckedShr(..)
                );
                if !ty.is_integer() {
                    return Err(Error::new(span, "integer operand type mismatch"));
                }
                let rhs = if shift { Type::U32 } else { ty };
                if self.value_type(b) != rhs {
                    return Err(self.operand_mismatch(span));
                }
                ty
            }
            Expression::Alloc(i) | Expression::Null(i) | Expression::Node(i, _) => Type::Ref(i),
            Expression::Root(i) | Expression::Tail(i) | Expression::Field(i, _, Some(_)) => {
                Type::RefSlot(i)
            }
            Expression::Resolve(i, _)
                if self.program.arguments[i].fixed_type() != Some(Type::U32) =>
            {
                Type::NodeSlot(i, None)
            }
            Expression::Resolve(i, _) | Expression::Field(i, _, None) => Type::Slot(i),
            Expression::NodeValue(i, _, field) => Type::NodeSlot(i, field),
            Expression::ReadAt(r) => match self.types[r] {
                Type::RefSlot(i) => Type::Ref(i),
                _ => Type::U32,
            },
            Expression::IsNull(_) | Expression::SameRef(_, _) => Type::Bool,
            Expression::SameAt(..) | Expression::SameSlot(..) => Type::Bool,
            Expression::Less(..) | Expression::Equal(..) | Expression::Compare(..) => Type::Bool,
            Expression::Read(_) => Type::U32,
        });
        Ok(Value::Register(dst))
    }

    fn binding_value(&mut self, span: Span, input: ParseStream) -> Result<Value> {
        let before = self.types.len();
        let value = self.expression(input)?;
        if self.types.len() == before {
            if let Value::Record(i) = value {
                let record = self.values.records[i].clone();
                let mut components = Vec::new();
                for &(_, v) in record.fields.iter() {
                    components.push(self.copy_operand(span, v)?);
                }
                return Ok(self.record(record.id, components));
            }
            self.copy_operand(span, value)
        } else {
            Ok(value)
        }
    }

    fn copy_operand(&mut self, span: Span, value: Value) -> Result<Value> {
        if let Type::Enum(id) = self.value_type(value) {
            let dst = self.types.len();
            self.allocate(span, Type::Enum(id))?;
            self.emit(span, Instruction::CopyEnum { dst, id, value })?;
            Ok(Value::Register(dst))
        } else {
            self.assign(span, Expression::Copy(value))
        }
    }

    fn unroll(
        &mut self,
        body: ParseStream,
        index: Ident,
        count: u32,
        carry: Option<usize>,
    ) -> Result<()> {
        let scope = self.names.len();
        for i in 0..count {
            self.iteration = Some(i + 1);
            self.bind(index.clone(), Binding::Value(Value::Constant(i)))?;
            // Reuse the same token buffer. Only the last pass consumes it.
            let fork;
            let pass = if i + 1 == count {
                body
            } else {
                fork = body.fork();
                &fork
            };
            self.block(pass, Block::Statements, carry)?;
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

    fn discard_branch_results(&mut self, end: usize) {
        // An if statement cannot yield a value. Its final zero-cost
        // groupings have no users in the branch, and the following PC is
        // also reached when the branch was skipped. Retain the type uses
        // at the branch tail without reading the components at the join.
        let records = &mut self.values.records;
        let first = records.partition_point(|r| r.pc < end);
        self.values
            .mentions
            .extend(records.drain(first..).map(|r| (end - 1, r.id)));
    }

    fn block(
        &mut self,
        input: ParseStream,
        kind: Block,
        mut carry: Option<usize>,
    ) -> Result<Option<Type>> {
        let mut yielded = None;
        let scope = self.names.len();
        while !input.is_empty() {
            let span = input.span();
            if input.peek(Token![if]) {
                input.parse::<Token![if]>()?;
                let condition = self.parse_expression(input, false)?;
                let pc = self.program.instructions.len();
                self.emit(span, Instruction::If { condition, end: 0 })?;
                let body;
                braced!(body in input);
                self.block(&body, Block::Statements, None)?;
                let end = self.program.instructions.len();
                self.program.instructions[pc] = Instruction::If { condition, end };
                self.discard_branch_results(end);
                continue;
            }
            if input.peek(Token![for]) {
                self.for_loop(input, None)?;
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
                    self.for_loop(input, Some(self.names.len() - 1))?;
                }
                continue;
            } else if input.peek(Token![return]) {
                input.parse::<Token![return]>()?;
                self.tail(span, input, Block::Return)?;
            } else if input.peek(Ident)
                && matches!(
                    input.fork().parse::<Ident>()?.to_string().as_str(),
                    "write" | "abort" | "retry" | "check" | "free"
                )
            {
                self.operation(span, input)?;
            } else if input.peek(Ident)
                && self.helpers.contains_key(&name(&input.fork())?)
                && input.peek2(syn::token::Paren)
                && input.peek3(Token![;])
            {
                self.call(name(input)?, input)?;
            } else if kind != Block::Statements || input.peek(Token![match]) {
                let is_match = input.peek(Token![match]);
                yielded = self.tail(span, input, kind)?;
                if is_match && input.peek(Token![;]) {
                    input.parse::<Token![;]>()?;
                    continue;
                }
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
        Ok(yielded)
    }

    // Keep the temporaries of effectful operations off the recursive
    // branch and match parser stack.
    fn operation(&mut self, span: Span, input: ParseStream) -> Result<()> {
        let op: Ident = input.parse()?;
        let args;
        parenthesized!(args in input);
        let instruction = if op == "write" {
            let slot = self.location(&args)?;
            args.parse::<Token![,]>()?;
            let rhs = self.expression(&args)?;
            match slot {
                Location::Cell(i) => Instruction::Write(i, rhs),
                Location::Slot(reg) if matches!(self.types[reg], Type::NodeSlot(..)) => {
                    Instruction::WriteNode {
                        slot: reg,
                        value: rhs,
                    }
                }
                Location::Slot(reg) => Instruction::WriteAt(reg, rhs),
            }
        } else if op == "free" {
            let id = name(&args)?;
            let Binding::Pool(i) = self.resolve(&id)? else {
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
        self.emit(span, instruction)
    }

    fn tail(&mut self, span: Span, input: ParseStream, kind: Block) -> Result<Option<Type>> {
        self.diverging_result = None;
        let is_match = kind != Block::Return && input.peek(Token![match]);
        let result = self.parse_expression(input, true)?;
        if result == NO_JOIN || is_match && input.peek(Token![;]) {
            return Ok(None);
        }
        // Suppress only the return attached to this exact diverging call.
        // Later statements still lower normally and must pass reachability.
        if let Some((value, ty)) = self.diverging_result
            && value == result
        {
            if matches!(kind, Block::Function | Block::Return) && ty != self.result {
                return Err(Error::new(span, "helper result type mismatch"));
            }
            return Ok(None);
        }
        match kind {
            Block::Arm => {
                let ty = self.value_type(result);
                if self.values.width(ty).is_none() {
                    return Err(Error::new(span, "invalid match result type"));
                }
                self.emit(span, Instruction::Yield(result))?;
                Ok(Some(ty))
            }
            Block::Function | Block::Return => {
                self.emit(span, Instruction::Return(result))?;
                Ok(None)
            }
            Block::Statements => Err(Error::new(span, "expected DSL statement")),
        }
    }

    fn expression(&mut self, input: ParseStream) -> Result<Value> {
        let span = input.span();
        let value = self.parse_expression(input, true)?;
        if value == NO_JOIN {
            return Err(Error::new(span, "match has no reachable value"));
        }
        Ok(value)
    }

    fn parse_expression(&mut self, input: ParseStream, allow_struct: bool) -> Result<Value> {
        parse_binary(self, input, |p, i| p.unary(i, allow_struct), Self::assign)
    }

    fn unary(&mut self, input: ParseStream, allow_struct: bool) -> Result<Value> {
        let mut negations = Vec::new();
        while input.peek(Token![!]) || input.peek(Token![-]) {
            let span = input.span();
            let minus = input.parse::<Option<Token![-]>>()?.is_some();
            if minus && input.cursor().literal().is_some() {
                let token: Literal = input.parse()?;
                let text = token.to_string();
                if let Some(v) = float_literal(&text, token.span())? {
                    negations.push((span, true));
                    return self.postfix(input, v, negations);
                }
                let v = integer_literal(&text, true).ok_or_else(|| {
                    Error::new(span, "expected an in-range signed integer literal")
                })?;
                return self.postfix(input, v, negations);
            }
            if negations.len() == MAX_REGISTERS {
                return Err(self.limit_error(span, "unary operators", MAX_REGISTERS));
            }
            if !minus {
                input.parse::<Token![!]>()?;
            }
            negations.push((span, minus));
        }
        let lhs = if input.peek(Token![match]) {
            self.match_expression(input)?
        } else {
            self.atom(input, allow_struct)?
        };
        self.postfix(input, lhs, negations)
    }

    fn postfix(
        &mut self,
        input: ParseStream,
        mut lhs: Value,
        negations: Vec<(Span, bool)>,
    ) -> Result<Value> {
        while let Value::Record(i) = lhs
            && input.peek(Token![.])
        {
            input.parse::<Token![.]>()?;
            let field = name(input)?;
            let record = &self.values.records[i];
            let (index, ty, _, _) = self
                .values
                .projections(record.id)
                .unwrap()
                .find(|(_, _, name, child)| child.is_none() && field == *name)
                .ok_or_else(|| Error::new(field.span(), "unknown struct field"))?;
            lhs = if let Type::Struct(id) = ty {
                let width = self.values.width(ty).unwrap();
                let fields = record.fields.clone();
                self.record(id, fields[index..index + width].iter().map(|f| f.1))
            } else {
                record.fields[index].1
            };
        }
        for (span, minus) in negations.into_iter().rev() {
            let expr = if minus {
                Expression::CheckedNeg(lhs)
            } else {
                Expression::Not(lhs)
            };
            lhs = self.assign(span, expr)?;
        }
        Ok(lhs)
    }

    fn value_type(&self, v: Value) -> Type {
        if let Some((value, ty)) = self.diverging_result
            && value == v
        {
            return ty;
        }
        match v {
            Value::Record(i) => Type::Struct(self.values.records[i].id),
            Value::Component(i, j) => {
                let Argument::Typed(Type::Struct(id)) = self.program.arguments[i] else {
                    unreachable!()
                };
                self.values.definitions.structure(id).unwrap().fields[j].1
            }
            Value::Payload(start, field) => {
                let (id, tag) = self.payload_types[&start];
                self.values.definitions.enumeration(id).unwrap().variants[tag].fields[field].1
            }
            NO_JOIN => Type::U32,
            Value::Register(i) => self.types[i],
            Value::Scalar(i) => self.program.arguments[i].value_type().unwrap(),
            literal => literal.literal_type().expect("literal operand"),
        }
    }

    fn call(&mut self, id: Ident, input: ParseStream) -> Result<Value> {
        if or_else_blocks(&id, input) {
            return Err(Error::new(id.span(), "or_else blocks require pub shared"));
        }
        let span = id.span();
        let helper = self
            .helpers
            .get(&id)
            .ok_or_else(|| Error::new(span, "unknown DSL function"))?;
        if self.iteration.is_some() && helper.contains_loop {
            return Err(Error::new(span, "nested loop through helper"));
        }
        self.contains_loop |= helper.contains_loop;
        let lowered = helper;
        let helper = &helper.program;
        // Even before actual arguments are lowered, each pending call will
        // require a result register. Bound recursion for nested call syntax.
        if self.call_depth + self.types.len() >= MAX_REGISTERS {
            return Err(self.register_limit(span));
        }
        self.call_depth += 1;
        let args;
        parenthesized!(args in input);
        let mut bindings = Vec::new();
        let mut references = Vec::new();
        for &kind in helper.arguments() {
            if !bindings.is_empty() {
                args.parse::<Token![,]>()?;
            }
            bindings.push(match kind {
                Argument::Var(_) => {
                    let id = name(&args)?;
                    match self.resolve(&id)? {
                        actual @ Binding::Var(i) if self.program.arguments[i] == kind => actual,
                        _ => {
                            return Err(Error::new(
                                id.span(),
                                "expected a Var argument of matching type",
                            ));
                        }
                    }
                }
                Argument::Pool(..) | Argument::TypedPool(..) | Argument::SegmentedPool(..) => {
                    let id = name(&args)?;
                    match self.resolve(&id)? {
                        actual @ Binding::Pool(i) if self.program.arguments[i] == kind => actual,
                        _ => return Err(Error::new(id.span(), "expected pool of matching shape")),
                    }
                }
                Argument::Arena(_) | Argument::TypedArena(..) => {
                    let id = name(&args)?;
                    match self.resolve(&id)? {
                        actual @ Binding::Arena(i) if self.program.arguments[i] == kind => actual,
                        _ => return Err(Error::new(id.span(), "expected arena of matching shape")),
                    }
                }
                Argument::Array(..) => {
                    let id = name(&args)?;
                    match self.resolve(&id)? {
                        actual @ Binding::Array(i) if self.program.arguments[i] == kind => actual,
                        _ => {
                            return Err(Error::new(
                                id.span(),
                                "expected array of matching length and type",
                            ));
                        }
                    }
                }
                Argument::Scalar | Argument::Typed(_) => {
                    let at = args.span();
                    let v = self.expression(&args)?;
                    // Check even unused parameters before substitution.
                    if let Argument::Typed(Type::Ref(i)) = kind {
                        references.push((at, self.value_type(v), i));
                    } else if Some(self.value_type(v)) != kind.value_type()
                        || matches!(kind, Argument::Typed(Type::Struct(_)))
                            && !matches!(v, Value::Record(_))
                    {
                        return Err(Error::new(at, "value argument type mismatch"));
                    }
                    Binding::Value(v)
                }
            });
        }
        if !args.is_empty() {
            return Err(args.error("unexpected argument"));
        }
        for (at, actual, i) in references {
            if actual != Type::Ref(bindings[i].region()) {
                return Err(Error::new(
                    at,
                    "reference argument belongs to a different region",
                ));
            }
        }
        self.call_depth -= 1;
        self.inline(span, lowered, bindings)
    }

    fn inline(
        &mut self,
        span: Span,
        lowered: &Lowered<VerifiedHelper>,
        bindings: Vec<Binding>,
    ) -> Result<Value> {
        let helper = &lowered.program;
        let spans = &lowered.spans;
        let base = self.program.instructions.len() + 1;
        let dst = self.types.len();
        let end = base + helper.instructions().len();
        let result = substitute_type(helper.result_type(), &bindings);
        let width = self.values.width(result).unwrap();
        if dst + width > MAX_REGISTERS {
            return Err(self.register_limit(span));
        }
        let returns = can_return(helper);
        let op = match (returns, result) {
            (true, Type::U32) => Instruction::Inline { dst, end },
            (true, _) => Instruction::TypedInline { dst, end, result },
            (false, Type::U32) => Instruction::Let(dst, Expression::Copy(Value::Constant(0))),
            (false, _) => Instruction::Reserve { dst, result },
        };
        self.emit(span, op)?;
        let reg = dst + width;
        let offsets = Relocation {
            pc: base,
            reg,
            record_base: self.values.records.len(),
            arms: self.values.arms.len(),
            payloads: self.values.payloads.len(),
        };
        for list in &helper.values().arms {
            self.values.arms.push(
                list.iter()
                    .map(|arm| stm_ir::Arm {
                        tag: arm.tag,
                        start: arm.start + base,
                    })
                    .collect(),
            );
        }
        for fields in &helper.values().payloads {
            let payload = fields
                .iter()
                .map(|&(i, v)| (i, substitute_value(v, &bindings, offsets, &self.values)))
                .collect();
            self.values.payloads.push(payload);
        }
        self.values.mentions.extend(
            helper
                .values()
                .mentions
                .iter()
                .map(|&(pc, id)| (base + pc, id)),
        );
        for r in &helper.values().records {
            // A literal grouping needs no relocation. Share its operands
            // across callers even when each nested literal is distinct.
            let fields = if r.fields.iter().all(|&(_, v)| v.literal_type().is_some()) {
                r.fields.clone()
            } else {
                r.fields
                    .iter()
                    .map(|&(i, v)| (i, substitute_value(v, &bindings, offsets, &self.values)))
                    .collect()
            };
            self.values.records.push(Record {
                pc: base + r.pc,
                id: r.id,
                fields,
            });
        }
        // Preserve source iterations through transitive inlining. Check each
        // destination before appending any types from the callee.
        let caller_iteration = self.iteration;
        let mut joins = Vec::new();
        for (&op, &(origin, iteration)) in helper.instructions().iter().zip(spans) {
            self.iteration = iteration.or(caller_iteration);
            let at = if iteration.is_some() { origin } else { span };
            let op = substitute(op, &bindings, offsets, &self.values);
            if let Some(&(end, dst, ty)) = joins.last()
                && end == self.program.instructions.len()
            {
                joins.pop();
                self.finish_join(at, dst, ty)?;
            }
            let limit = match op {
                Instruction::Let(dst, _) | Instruction::Inline { dst, .. } => dst + 1,
                Instruction::ReadNode { dst, slot } => {
                    let Type::NodeSlot(i, field) = helper.outer_registers()[slot - reg] else {
                        unreachable!("verified node slot")
                    };
                    let ty = helper.arguments()[i]
                        .access_type(field, helper.values())
                        .unwrap();
                    dst + self.values.width(ty).unwrap()
                }
                Instruction::CopyEnum { dst, id, .. } | Instruction::Construct { dst, id, .. } => {
                    dst + self.values.width(Type::Enum(id)).unwrap()
                }
                Instruction::Match {
                    end,
                    result: Some((dst, ty)),
                    ..
                } => {
                    joins.push((end, dst, ty));
                    0
                }
                Instruction::TypedInline { dst, result, .. }
                | Instruction::Reserve { dst, result } => dst + self.values.width(result).unwrap(),
                _ => 0,
            };
            if limit > MAX_REGISTERS {
                return Err(self.register_limit(at));
            }
            self.emit(at, op)?;
        }
        self.iteration = caller_iteration;
        self.types.extend(
            self.values
                .components(result)
                .expect("verified helper result"),
        );
        self.types
            .extend(helper.outer_registers().iter().map(|&ty| match ty {
                Type::Slot(i) => Type::Slot(bindings[i].region()),
                Type::NodeSlot(i, field) => Type::NodeSlot(bindings[i].region(), field),
                Type::Ref(i) => Type::Ref(bindings[i].region()),
                Type::RefSlot(i) => Type::RefSlot(bindings[i].region()),
                _ => ty,
            }));
        let value = match result {
            Type::Struct(id) if returns => self.record(id, (dst..reg).map(Value::Register)),
            // The placeholder for a non-returning call must never be used.
            _ => Value::Register(dst),
        };
        if !returns {
            self.diverging_result = Some((value, result));
        }
        Ok(value)
    }

    fn construct_fields(
        &mut self,
        definition: &StructDef,
        input: ParseStream,
    ) -> Result<Vec<Value>> {
        let body;
        let braces = braced!(body in input);
        let mut fields = vec![None; definition.fields.len()];
        while !body.is_empty() {
            let field = name(&body)?;
            let index = definition
                .fields
                .iter()
                .position(|(n, _)| field == n)
                .ok_or_else(|| Error::new(field.span(), "unknown struct field"))?;
            if fields[index].is_some() {
                return Err(Error::new(field.span(), "duplicate struct field"));
            }
            let value = if body.peek(Token![:]) {
                body.parse::<Token![:]>()?;
                self.expression(&body)?
            } else {
                let Binding::Value(v) = self.resolve(&field)? else {
                    return Err(Error::new(field.span(), "expected a field value"));
                };
                v
            };
            let expected = definition.fields[index].1;
            let actual = self.value_type(value);
            let valid = match (expected, actual) {
                (Type::NodeRef(id), Type::Ref(i)) => {
                    self.program.arguments[i].node_id() == Some(id)
                }
                (Type::Struct(_), _) => actual == expected && matches!(value, Value::Record(_)),
                _ => actual == expected,
            };
            if !valid {
                return Err(Error::new(field.span(), "field type mismatch"));
            }
            fields[index] = Some(value);
            if !body.is_empty() {
                body.parse::<Token![,]>()?;
            }
        }
        let fields = fields
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| Error::new(braces.span.close(), "missing struct field"))?;
        if !fields.iter().any(|v| matches!(v, Value::Record(_))) {
            return Ok(fields);
        }
        let mut leaves = Vec::with_capacity(MAX_SCALARS);
        for value in fields {
            if let Value::Record(i) = value {
                leaves.extend(self.values.records[i].fields.iter().map(|f| f.1));
            } else {
                leaves.push(value);
            }
        }
        Ok(leaves)
    }

    fn atom(&mut self, input: ParseStream, allow_struct: bool) -> Result<Value> {
        if input.cursor().literal().is_some() {
            let token: Literal = input.parse()?;
            let text = token.to_string();
            if let Some(v) = float_literal(&text, token.span())? {
                return Ok(v);
            }
            return integer_literal(&text, false)
                .ok_or_else(|| Error::new(token.span(), "expected an in-range integer literal"));
        }
        if input
            .cursor()
            .ident()
            .is_some_and(|(id, _)| id == "true" || id == "false")
        {
            return Ok(Value::Bool(input.parse::<syn::LitBool>()?.value));
        }
        if input.peek(syn::token::Paren) {
            let nested;
            parenthesized!(nested in input);
            let value = self.parse_expression(&nested, true)?;
            if !nested.is_empty() {
                return Err(nested.error("expected end of expression"));
            }
            return Ok(value);
        }
        let id = name(input)?;
        if input.peek(Token![::]) {
            if id == "cast" {
                return self.cast(id.span(), input);
            }
            return self.construct_enum(id, input, allow_struct);
        }
        if allow_struct
            && input.peek(syn::token::Brace)
            && let Ok(Type::Struct(index)) = self.declared_type(&id)
        {
            let definitions = self.values.definitions.clone();
            let fields = self.construct_fields(definitions.structure(index).unwrap(), input)?;
            return Ok(self.record(index, fields));
        }
        if matches!(
            id.to_string().as_str(),
            "node" | "null" | "same_ref" | "is_null" | "alloc"
        ) {
            self.node_operation(id, input)
        } else if id == "read" || id == "same_slot" {
            self.read_operation(id, input)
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

    fn cast(&mut self, span: Span, input: ParseStream) -> Result<Value> {
        input.parse::<Token![::]>()?;
        input.parse::<Token![<]>()?;
        let target = name(input)?;
        let ty = scalar_type(&target.to_string())
            .filter(|ty| ty.is_integer())
            .ok_or_else(|| Error::new(target.span(), "expected an integer cast target"))?;
        input.parse::<Token![>]>()?;
        let args;
        parenthesized!(args in input);
        if self.call_depth + self.types.len() >= MAX_REGISTERS {
            return Err(self.register_limit(span));
        }
        self.call_depth += 1;
        let v = self.expression(&args)?;
        self.call_depth -= 1;
        if !args.is_empty() {
            return Err(args.error("expected one cast operand"));
        }
        self.assign(span, Expression::CheckedCast(ty, v))
    }

    // Keep recursive expression frames small, including in debug builds.
    // A deeply nested struct literal needs none of the location temporaries.
    fn node_operation(&mut self, id: Ident, input: ParseStream) -> Result<Value> {
        let args;
        parenthesized!(args in input);
        let expr = if id == "alloc" {
            let arg = name(&args)?;
            let Binding::Pool(i) = self.resolve(&arg)? else {
                return Err(Error::new(arg.span(), "expected pool argument"));
            };
            Expression::Alloc(i)
        } else if id == "node" || id == "null" {
            let arg = name(&args)?;
            let i = match self.resolve(&arg)? {
                Binding::Arena(i) => i,
                Binding::Pool(i) if id == "null" => i,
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
    }
    fn read_operation(&mut self, id: Ident, input: ParseStream) -> Result<Value> {
        let args;
        parenthesized!(args in input);
        let a = self.location(&args)?;
        let expr = if id == "read" {
            match a {
                Location::Cell(i) => Expression::Read(i),
                Location::Slot(slot) if matches!(self.types[slot], Type::NodeSlot(..)) => {
                    if !args.is_empty() {
                        return Err(args.error("unexpected argument"));
                    }
                    return self.read_node(id.span(), slot);
                }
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
    }

    fn read_node(&mut self, span: Span, slot: usize) -> Result<Value> {
        let Type::NodeSlot(i, field) = self.types[slot] else {
            unreachable!()
        };
        let ty = self.program.arguments[i]
            .access_type(field, &self.values)
            .unwrap();
        let dst = self.types.len();
        self.allocate(span, ty)?;
        for t in &mut self.types[dst..] {
            if matches!(t, Type::NodeRef(_)) {
                *t = Type::Ref(i);
            }
        }
        self.emit(span, Instruction::ReadNode { dst, slot })?;
        Ok(match ty {
            Type::Struct(id) => {
                // A nested enum is one operand, independent of its reserved width.
                let fields = self.types[dst..]
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| **t != Type::EnumPayload)
                    .map(|(offset, _)| Value::Register(dst + offset))
                    .collect::<Vec<_>>();
                self.record(id, fields)
            }
            _ => Value::Register(dst),
        })
    }
}

fn comparison_type(defs: &stm_ir::Definitions, ty: Type) -> String {
    match ty {
        Type::Struct(id) | Type::Enum(id) => defs[id].name().to_owned(),
        t if t.is_scalar() => generate::scalar_ident(t).to_string(),
        t => format!("{t:?}"),
    }
}

fn comparison_error(span: Span, op: CompareOp, lhs: String, rhs: String) -> Error {
    let symbol = match op {
        CompareOp::Eq => "==",
        CompareOp::Ne => "!=",
        CompareOp::Lt => "<",
        CompareOp::Le => "<=",
        CompareOp::Gt => ">",
        CompareOp::Ge => ">=",
    };
    Error::new(span, format!("cannot compare {lhs} {symbol} {rhs}"))
}

type Binary = fn(Value, Value) -> Expression;

fn parse_binary<P>(
    parser: &mut P,
    input: ParseStream,
    unary: impl Fn(&mut P, ParseStream) -> Result<Value>,
    assign: impl Fn(&mut P, Span, Expression) -> Result<Value>,
) -> Result<Value> {
    // Strictly increasing precedence bounds this stack to seven entries.
    // Reduce equal precedence left to right before parsing the next operand.
    let mut pending: Vec<(u8, Span, Binary, Value)> = Vec::new();
    let mut result = unary(parser, input)?;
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
            result = assign(parser, at, op(lhs, result))?;
        }
        let Some((_, op)) = next else {
            return Ok(result);
        };
        pending.push((precedence, span, op, result));
        result = unary(parser, input)?;
    }
}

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
    macro_rules! compare {
        ($token:tt, $op:ident) => {
            if input.peek(Token![$token]) {
                input.parse::<Token![$token]>()?;
                return Ok(Some((1, |a, b| Expression::Compare(CompareOp::$op, a, b))));
            }
        };
    }
    compare!(==, Eq);
    compare!(!=, Ne);
    compare!(<=, Le);
    compare!(>=, Ge);
    compare!(<, Lt);
    compare!(>, Gt);
    Ok(None)
}

// All instructions are reachable in a verified program. Returns inside
// nested helpers belong to their own scopes and do not count here.
fn can_return(helper: &VerifiedProgram) -> bool {
    let mut pc = 0;
    while let Some(op) = helper.instructions().get(pc) {
        match op {
            Instruction::Return(_) => return true,
            Instruction::Inline { end, .. } | Instruction::TypedInline { end, .. } => pc = *end,
            _ => pc += 1,
        }
    }
    false
}

// Remap already verified argument positions, relative PCs and SSA indices.
// Actuals have been evaluated once, in declaration order.
#[derive(Clone, Copy)]
struct Relocation {
    pc: usize,
    reg: usize,
    record_base: usize,
    arms: usize,
    payloads: usize,
}

fn substitute_value(v: Value, args: &[Binding], offsets: Relocation, values: &Values) -> Value {
    match v {
        Value::Scalar(i) => match args[i] {
            Binding::Value(v) => v,
            _ => unreachable!(),
        },
        Value::Component(i, j) => match args[i] {
            Binding::Value(Value::Record(n)) => values.records[n].fields[j].1,
            _ => unreachable!(),
        },
        Value::Record(i) => Value::Record(offsets.record_base + i),
        Value::Register(i) => Value::Register(offsets.reg + i),
        Value::Payload(start, field) => Value::Payload(offsets.pc + start, field),
        literal => {
            debug_assert!(literal.literal_type().is_some());
            literal
        }
    }
}

fn substitute_type(ty: Type, args: &[Binding]) -> Type {
    match ty {
        Type::Ref(i) => Type::Ref(args[i].region()),
        _ => ty,
    }
}

fn substitute(
    op: Instruction,
    args: &[Binding],
    offsets: Relocation,
    values: &Values,
) -> Instruction {
    let Relocation { pc, reg, .. } = offsets;
    let cell = |i: usize| args[i].region();
    let loc = |v| match v {
        Location::Cell(i) => Location::Cell(cell(i)),
        Location::Slot(r) => Location::Slot(reg + r),
    };
    let val = |v| substitute_value(v, args, offsets, values);
    use Expression::*;
    use Instruction::*;
    match op {
        Repeat { .. } => unreachable!("helpers cannot contain structured loops"),
        Construct {
            dst,
            id,
            tag,
            fields,
        } => Construct {
            dst: reg + dst,
            id,
            tag,
            fields: offsets.payloads + fields,
        },
        CopyEnum { dst, id, value } => CopyEnum {
            dst: reg + dst,
            id,
            value: val(value),
        },
        Match {
            value,
            id,
            arms,
            end,
            result,
        } => Match {
            value: val(value),
            id,
            arms: offsets.arms + arms,
            end: pc + end,
            result: result.map(|(dst, ty)| (reg + dst, substitute_type(ty, args))),
        },
        Yield(v) => Yield(val(v)),
        Let(i, expr) => Let(
            reg + i,
            match expr {
                Null(i) => Null(cell(i)),
                Node(i, v) => Node(cell(i), val(v)),
                Root(i) => Root(cell(i)),
                Tail(i) => Tail(cell(i)),
                Alloc(i) => Alloc(cell(i)),
                Field(i, r, j) => Field(cell(i), val(r), j),
                NodeValue(i, r, j) => NodeValue(cell(i), val(r), j),
                SameRef(a, b) => SameRef(val(a), val(b)),
                IsNull(v) => IsNull(val(v)),
                Read(i) => Read(cell(i)),
                Resolve(i, index) => Resolve(cell(i), val(index)),
                ReadAt(r) => ReadAt(reg + r),
                SameAt(a, b) => SameAt(loc(a), loc(b)),
                SameSlot(i, j) => SameSlot(cell(i), cell(j)),
                Copy(v) => Copy(val(v)),
                Not(v) => Not(val(v)),
                CheckedCast(ty, v) => CheckedCast(ty, val(v)),
                CheckedNeg(v) => CheckedNeg(val(v)),
                FloatNeg(v) => FloatNeg(val(v)),
                FloatAdd(a, b) => FloatAdd(val(a), val(b)),
                FloatSub(a, b) => FloatSub(val(a), val(b)),
                FloatMul(a, b) => FloatMul(val(a), val(b)),
                FloatDiv(a, b) => FloatDiv(val(a), val(b)),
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
                Compare(op, a, b) => Compare(op, val(a), val(b)),
                Equal(a, b) => Equal(val(a), val(b)),
                Less(a, b) => Less(val(a), val(b)),
            },
        ),
        Free(i, v) => Free(cell(i), val(v)),
        ReadNode { dst, slot } => ReadNode {
            dst: reg + dst,
            slot: reg + slot,
        },
        WriteNode { slot, value } => WriteNode {
            slot: reg + slot,
            value: val(value),
        },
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
        TypedInline { dst, end, result } => TypedInline {
            dst: reg + dst,
            end: pc + end,
            result: substitute_type(result, args),
        },
        Reserve { dst, result } => Reserve {
            dst: dst + reg,
            result: substitute_type(result, args),
        },
        Abort(v) => Abort(val(v)),
        Check(v) => Check(val(v)),
        Return(v) => Return(val(v)),
        Retry => Retry,
    }
}
