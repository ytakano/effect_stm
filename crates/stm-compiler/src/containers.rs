//! Store-bound transactions with scoped SSA registers and exhaustive matches.
mod array;
mod control;
mod emit;
mod local;
mod shared;
use crate::{
    check_nesting, enums, integer, integer_literal, kw::transaction, name, parse_fields,
    scalar_type,
};
pub(crate) use emit::codec_methods;
use proc_macro2::{Delimiter, Literal, Span, TokenStream, TokenTree};
pub use shared::Declaration;
use std::collections::{BTreeSet, HashMap, HashSet};
use stm_ir::{
    Definitions, MAX_INSTRUCTIONS, MAX_REGISTERS, MAX_SCALARS, Type, TypeDef, Value, Values,
    containers::{
        Binary, Bounds, ConstantValue, Kind, MAX_ARRAY_TEMP_WORDS, MAX_EXPRESSION_DEPTH, Method,
        Operation, Step, Store, Ty, VerificationError,
    },
};
use syn::{
    Error, Ident, Result, Token, braced, parenthesized,
    parse::{ParseStream, Parser},
};

mod kw {
    syn::custom_keyword!(store);
    syn::custom_keyword!(shared);
    syn::custom_keyword!(local);
    syn::custom_keyword!(Ref);
}

#[derive(Debug)]
pub struct Module {
    pub name: Ident,
    pub store: Store,
    pub shared: Option<Vec<Declaration>>,
    pub transactions: Vec<Transaction>,
}

#[derive(Debug)]
pub struct Transaction {
    pub name: Ident,
    pub args: Vec<Ty>,
    pub output: Ty,
    pub code: Vec<Step>,
    pub bounds: Bounds,
    /// Worker-private storage in 32-bit words, independent of the shared logs.
    pub local_words: u32,
    /// Maximum live writes at each or_else entry, in preorder.
    pub branch_writes: Vec<u32>,
}

// Lowering records only logical operands. Resource bounds and emission
// metadata depend on the final layout shared by all public transactions.
struct Lowered {
    name: Ident,
    args: Vec<Ty>,
    output: Ty,
    code: Vec<Step>,
}

impl Lowered {
    fn error(&self, error: VerificationError) -> Error {
        let id = &self.name;
        match error {
            VerificationError::Invalid => Error::new(
                id.span(),
                "invalid store transaction or resource bound overflow",
            ),
            VerificationError::ArrayTempWords(n) => Error::new(
                id.span(),
                format!(
                    "{id} requires {n} TEMP_WORDS (maximum {MAX_ARRAY_TEMP_WORDS} for array values)"
                ),
            ),
        }
    }

    fn verify(self, store: &Store) -> Result<(Transaction, Vec<Ty>)> {
        let verified = store
            .check_for_emission(&self.args, self.output, &self.code)
            .map_err(|error| self.error(error))?;
        Ok((
            Transaction {
                name: self.name,
                args: self.args,
                output: self.output,
                code: self.code,
                bounds: verified.bounds,
                local_words: verified.local_words,
                branch_writes: verified.branch_writes,
            },
            verified.arithmetic,
        ))
    }
}

// Scan only top-level items, ignoring transactions and type bodies. This
// also preserves the old grammar for a transaction named 'store'.
pub fn has_store(input: &TokenStream) -> bool {
    has_item(input, "store")
}

pub fn has_shared(input: &TokenStream) -> bool {
    has_item(input, "shared")
}

fn has_item(input: &TokenStream, keyword: &str) -> bool {
    let Some(TokenTree::Group(group)) = input.clone().into_iter().last() else {
        return false;
    };
    if group.delimiter() != Delimiter::Brace {
        return false;
    }
    let mut public = false;
    for token in group.stream() {
        if public && matches!(&token,TokenTree::Ident(id) if id==keyword) {
            return true;
        }
        public = matches!(token,TokenTree::Ident(id) if id=="pub");
    }
    false
}

pub fn compile(tokens: TokenStream) -> Result<Module> {
    Ok(compile_checked(tokens)?.module)
}

// Keep the verifier's arithmetic results paired with the immutable input to
// emission. The public diagnostic Module remains freely editable.
struct CheckedModule {
    module: Module,
    arithmetic: Vec<Vec<Ty>>,
    // Shared DSL names are for the worker signatures only. The verified
    // transaction and its program hash keep positional arguments.
    parameter_names: Vec<Vec<Ident>>,
}

impl CheckedModule {
    fn new(name: Ident, store: Store, shared: Option<Vec<Declaration>>) -> Self {
        Self {
            module: Module {
                name,
                store,
                shared,
                transactions: Vec::new(),
            },
            arithmetic: Vec::new(),
            parameter_names: Vec::new(),
        }
    }

    fn push(&mut self, (tx, arithmetic): (Transaction, Vec<Ty>)) {
        self.module.transactions.push(tx);
        self.arithmetic.push(arithmetic);
    }
}

fn compile_checked(tokens: TokenStream) -> Result<CheckedModule> {
    check_nesting(&tokens)?;
    let shared = has_shared(&tokens);
    (|input: ParseStream| parse_module(input, shared)).parse2(tokens)
}

/// As in the macro, only tokens can enter the generator. A caller modifying
/// the host diagnostic representation cannot bypass verification.
pub fn generated_source(tokens: TokenStream) -> Result<TokenStream> {
    expand(tokens, quote::quote!(::stm), Api::Core)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Api {
    Core,
    Worker,
    WorkerWithDefault(Facade),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Facade {
    Fixed,
    Alloc,
    Std,
}

pub(super) fn expand(tokens: TokenStream, runtime: TokenStream, api: Api) -> Result<TokenStream> {
    Ok(emit::module(compile_checked(tokens)?, runtime, api))
}

fn number(input: ParseStream) -> Result<u32> {
    let n: Literal = input.parse()?;
    integer(&n.to_string()).ok_or_else(|| Error::new(n.span(), "expected a u32 literal"))
}

fn ty(input: ParseStream, defs: &Definitions) -> Result<Ty> {
    if input.peek(syn::token::Bracket) {
        return Err(input.error("array values are not allowed in this type position"));
    }
    checked_type(input, defs, None)
}

fn checked_type(input: ParseStream, defs: &Definitions, key_of: Option<&Ident>) -> Result<Ty> {
    let id = name(input)?;
    let text = id.to_string();
    let value = if let Some(s) = scalar_type(&text) {
        Ty::Value(s)
    } else if id == "SymbolId" {
        Ty::SymbolId
    } else if id == "FixedStr" {
        input.parse::<Token![<]>()?;
        let n = number(input)?;
        input.parse::<Token![>]>()?;
        Ty::FixedStr(n)
    } else if let Some(i) = defs.type_id(&text) {
        Ty::Value(match &defs[i] {
            TypeDef::Struct(_) => Type::Struct(i),
            TypeDef::Enum(_) => Type::Enum(i),
        })
    } else {
        return Err(Error::new(id.span(), "unknown container value type"));
    };
    if value.words(defs).is_none() {
        let name = comparison_type(defs, value);
        let message = match key_of {
            Some(container) => format!("invalid width for {container} key {name}"),
            None => format!("invalid container value width for {name}"),
        };
        return Err(Error::new(id.span(), message));
    }
    Ok(value)
}

fn comparison_type(defs: &Definitions, ty: Ty) -> String {
    match ty {
        Ty::Ref(pool) => format!("Ref<pool #{pool}>"),
        Ty::Node(pool, id) => format!("{} in pool #{pool}", defs[id].name()),
        Ty::Value(t) => crate::comparison_type(defs, t),
        Ty::Array(t, n) => format!("[{}; {n}]", crate::comparison_type(defs, t)),
        Ty::FixedStr(n) => format!("FixedStr<{n}>"),
        Ty::SymbolId => "SymbolId".into(),
        Ty::Unit => "()".into(),
    }
}

fn element_type(input: ParseStream, defs: &Definitions, container: &Ident) -> Result<Ty> {
    if input.peek(syn::token::Bracket) {
        return Err(input.error(format!("array elements are not allowed in {container}")));
    }
    if !matches!(
        container.to_string().as_str(),
        "TreeMap" | "TreeSet" | "Map" | "Set"
    ) {
        return ty(input, defs);
    }
    let span = input.span();
    let invalid =
        |ty: String| Error::new(span, format!("{container} key {ty} requires a total order"));
    if input.peek(syn::token::Paren) {
        let inner;
        parenthesized!(inner in input);
        if inner.is_empty() {
            return Err(invalid("()".into()));
        }
        return Err(Error::new(span, "expected a container value type"));
    }
    let probe = input.fork();
    if name(&probe)? == "Ref" {
        let ty = if probe.peek(Token![<]) {
            probe.parse::<Token![<]>()?;
            format!("Ref<{}>", name(&probe)?)
        } else {
            "Ref".into()
        };
        return Err(invalid(ty));
    }
    let key = checked_type(input, defs, Some(container))?;
    if key.comparison(defs) != stm_ir::Comparison::Total {
        return Err(invalid(comparison_type(defs, key)));
    }
    Ok(key)
}

fn parse_store(input: ParseStream, defs: Definitions) -> Result<(Store, HashMap<Ident, usize>)> {
    let fields;
    braced!(fields in input);
    let mut indices = HashMap::new();
    let mut kinds = Vec::new();
    let mut pool = None;
    while !fields.is_empty() {
        let field = name(&fields)?;
        if indices.insert(field.clone(), kinds.len()).is_some() || crate::builtin(&field) {
            return Err(Error::new(
                field.span(),
                "duplicate or reserved store field",
            ));
        }
        fields.parse::<Token![:]>()?;
        let id = name(&fields)?;
        if id == "Var" {
            if !fields.peek(Token![<]) {
                return Err(Error::new(
                    id.span(),
                    "a container variable requires an explicit type, use Var<u32>",
                ));
            }
            fields.parse::<Token![<]>()?;
            let element = name(&fields)?;
            let kind = match scalar_type(&element.to_string()) {
                Some(Type::U32) => Kind::Var,
                Some(t) if t.is_float() => Kind::Value(Ty::Value(t), None),
                _ => {
                    return Err(Error::new(
                        element.span(),
                        "expected Var<u32>, Var<f32> or Var<f64>",
                    ));
                }
            };
            fields.parse::<Token![>]>()?;
            kinds.push(kind);
        } else {
            fields.parse::<Token![<]>()?;
            if id == "Pool" {
                let n = number(&fields)?;
                if !fields.peek(Token![,]) || {
                    fields.parse::<Token![,]>()?;
                    name(&fields)? != "ContainerNode"
                } {
                    return Err(Error::new(
                        id.span(),
                        "a shared container pool requires Pool<N, ContainerNode>",
                    ));
                }
                if pool.replace(n).is_some() || n == 0 {
                    return Err(Error::new(id.span(), "expected one non-empty pool"));
                }
                indices.insert(field, usize::MAX);
            } else {
                let first = element_type(&fields, &defs, &id)?;
                let size = || {
                    fields.parse::<Token![,]>()?;
                    number(&fields)
                };
                kinds.push(match id.to_string().as_str() {
                    "RingQueue" => Kind::RingQueue(first, size()?),
                    "RingDeque" => Kind::RingDeque(first, size()?),
                    "VecDeque" => Kind::VecDeque(first, size()?),
                    "List" => Kind::List(first),
                    "TreeMap" | "TreeSet" => {
                        let val = if id == "TreeMap" {
                            fields.parse::<Token![,]>()?;
                            Some(ty(&fields, &defs)?)
                        } else {
                            None
                        };
                        Kind::Tree(first, val, size()?, size()?)
                    }
                    _ => return Err(Error::new(id.span(), "unknown store field type")),
                });
            }
            fields.parse::<Token![>]>()?;
        }
        if !fields.is_empty() {
            fields.parse::<Token![,]>()?;
        }
    }
    let store = Store::new(defs, &kinds, pool.unwrap_or_default()).ok_or_else(|| {
        fields.error("invalid store layout, capacity, fanout, height or missing pool")
    })?;
    Ok((store, indices))
}

fn parse_module(input: ParseStream, shared: bool) -> Result<CheckedModule> {
    input.parse::<Token![pub]>()?;
    input.parse::<Token![mod]>()?;
    let module = name(input)?;
    let body;
    braced!(body in input);
    let mut defs = Vec::new();
    let mut names = HashSet::new();
    let mut unique = |id: &Ident| {
        let s = id.to_string();
        if stm_ir::reserved_type(&s)
            || (shared && shared::reserved(&s))
            || s.starts_with("__")
            || matches!(
                s.as_str(),
                "ContainerNode" | "FixedStr" | "SymbolId" | "LAYOUT" | "TOTAL" | "store"
            )
            || !names.insert(id.clone())
        {
            return Err(Error::new(id.span(), "duplicate or reserved declaration"));
        }
        Ok(())
    };
    loop {
        body.parse::<Token![pub]>()?;
        if body.peek(kw::shared) {
            body.parse::<kw::shared>()?;
            return shared::module(module, &body, Definitions::new(defs), unique);
        }
        if shared && (body.peek(kw::store) || body.peek(Ident)) {
            return Err(body.error("pub shared cannot be mixed with pub layout or pub store"));
        }
        if body.peek(kw::store) {
            body.parse::<kw::store>()?;
            break;
        }
        if body.peek(Token![struct]) {
            body.parse::<Token![struct]>()?;
            let id = name(&body)?;
            unique(&id)?;
            let record = if shared {
                let mut embedded = vec![];
                let def = crate::parse_record(id, &body, false, Some((defs.len(), &mut embedded)))?;
                if let Some((_, _, ty)) = embedded.first() {
                    return Err(Error::new(ty.span(), "expected a scalar or self reference"));
                }
                def
            } else {
                parse_fields(id, &body, false)?
            };
            defs.push(TypeDef::Struct(record));
        } else {
            body.parse::<Token![enum]>()?;
            let id = name(&body)?;
            unique(&id)?;
            defs.push(TypeDef::Enum(enums::parse(id, &body)?));
        }
    }
    let (store, fields) = parse_store(&body, Definitions::new(defs))?;
    let mut checked = CheckedModule::new(module, store, None);
    while !body.is_empty() {
        body.parse::<Token![pub]>()?;
        body.parse::<transaction>()?;
        let id = name(&body)?;
        unique(&id)?;
        checked.push(Builder::parse(&body, id, &checked.module.store, &fields)?);
    }
    if checked.module.transactions.is_empty() {
        return Err(body.error("expected a transaction"));
    }
    Ok(checked)
}

struct Builder<'a> {
    store: &'a Store,
    helpers: Option<&'a HashMap<Ident, control::Function>>,
    active: Vec<Ident>,
    indexed: BTreeSet<usize>,
    constants: Vec<ConstantValue>,
    loop_depth: usize,
    can_break: bool,
    in_alternative: bool,
    in_initializer: bool,
    fields: &'a HashMap<Ident, usize>,
    locals: HashMap<Ident, usize>,
    mutable: HashMap<Ident, (usize, Ty)>,
    unrolled: Option<Vec<usize>>,
    promote: bool,
    linear: bool,
    saw_fixed: bool,
    limit_hit: bool,
    scratch: HashMap<Ident, (usize, stm_ir::containers::Local)>,
    bindings: Vec<Ident>,
    types: Vec<Ty>,
    code: Vec<Step>,
    // Legacy stores accumulate costs here. Shared stores are verified in IR.
    bounds: Bounds,
    exits: Bounds,
    output: Ty,
    instructions: usize,
    register_words: u32,
    components: usize,
    values: Values,
}

const WORD: Ty = Ty::Value(Type::U32);
const BOOL: Ty = Ty::Value(Type::Bool);

impl<'a> Builder<'a> {
    fn new(
        store: &'a Store,
        fields: &'a HashMap<Ident, usize>,
        helpers: Option<&'a HashMap<Ident, control::Function>>,
    ) -> Self {
        Self {
            helpers,
            active: Vec::new(),
            indexed: BTreeSet::new(),
            constants: Vec::new(),
            loop_depth: 0,
            can_break: false,
            in_alternative: false,
            in_initializer: false,
            store,
            fields,
            locals: HashMap::new(),
            mutable: HashMap::new(),
            unrolled: None,
            promote: false,
            linear: false,
            saw_fixed: false,
            limit_hit: false,
            scratch: HashMap::new(),
            bindings: Vec::new(),
            types: vec![],
            code: vec![],
            // The segmented backend reads the publication count on begin.
            bounds: Bounds {
                reads: u32::from(store.shared_layout().is_none_or(|s| s.growable.is_some())),
                ..Bounds::default()
            },
            exits: Bounds::default(),
            output: Ty::Unit,
            instructions: 0,
            register_words: 0,
            components: 0,
            values: Values {
                definitions: store.definitions().clone(),
                ..Values::default()
            },
        }
    }

    fn parse(
        input: ParseStream,
        id: Ident,
        store: &'a Store,
        fields: &'a HashMap<Ident, usize>,
    ) -> Result<(Transaction, Vec<Ty>)> {
        let mut builder = Self::new(store, fields, None);
        let mut args = Vec::new();
        let params;
        parenthesized!(params in input);
        while !params.is_empty() {
            let arg = name(&params)?;
            params.parse::<Token![:]>()?;
            let t = ty(&params, store.definitions())?;
            let r = builder.push(Step::Param(args.len()), t, arg.span())?;
            builder.bind(arg, r)?;
            args.push(t);
            if !params.is_empty() {
                params.parse::<Token![,]>()?;
            }
        }
        builder.components = 0;
        input.parse::<Token![->]>()?;
        let output = ty(input, store.definitions())?;
        let body;
        braced!(body in input);
        builder.output = output;
        builder.block(&body, 0)?;
        let (mut tx, arithmetic) = Lowered {
            name: id,
            args,
            output,
            code: builder.code,
        }
        .verify(store)?;
        // An explicit store always includes its pool header.
        let mut bounds = builder.exits;
        let (prefix, capacity, width) = store.layout();
        let words = prefix + stm_ir::SEGMENTED_HEADER_WORDS + capacity * (width + 3);
        bounds.reads = bounds.reads.min(words);
        bounds.writes = bounds.writes.min(words);
        bounds.temp_words = bounds
            .temp_words
            .checked_add(builder.register_words)
            .ok_or_else(|| Error::new(tx.name.span(), "temporary storage overflow"))?;
        tx.bounds = bounds;
        Ok((tx, arithmetic))
    }

    fn bind(&mut self, id: Ident, r: usize) -> Result<()> {
        if self.types[r] == Ty::Unit {
            return Err(Error::new(id.span(), "expected a value"));
        }
        if crate::builtin(&id)
            || (self.helpers.is_some()
                && (shared::reserved(&id.to_string())
                    || id.to_string().starts_with("__")
                    || stm_ir::reserved_type(&id.to_string())))
            || self.fields.contains_key(&id)
            || (self.active.len() == 1 && self.scratch.contains_key(&id))
            || self.mutable.contains_key(&id)
            || self.locals.insert(id.clone(), r).is_some()
        {
            return Err(Error::new(id.span(), "duplicate or reserved binding"));
        }
        self.bindings.push(id);
        Ok(())
    }

    fn push(&mut self, step: Step, t: Ty, span: Span) -> Result<usize> {
        let r = self.types.len();
        if self.instructions == MAX_INSTRUCTIONS {
            self.limit_hit = true;
            return Err(Error::new(span, "too many container instructions"));
        }
        self.instructions += 1;
        let storage = match step {
            Step::LocalInit { ty, .. } => ty,
            _ => t,
        };
        self.components += match storage {
            _ if self.helpers.is_some() && matches!(step, Step::Literal(_)) => 0,
            Ty::Value(t) => self.values.width(t).expect("verified type"),
            Ty::Node(_, id) => self.store.definitions().structure(id).unwrap().fields.len(),
            Ty::Ref(_) | Ty::Array(..) | Ty::FixedStr(_) | Ty::SymbolId => 1,
            Ty::Unit => 0,
        };
        if matches!(step, Step::Param(_)) && self.components > MAX_SCALARS {
            return Err(Error::new(span, "too many input components"));
        }
        if self.components > MAX_REGISTERS {
            self.limit_hit = true;
            return Err(Error::new(span, "too many register components"));
        }
        if self.helpers.is_none() {
            self.register_words += t.words(self.store.definitions()).expect("checked type");
            if !matches!(
                step,
                Step::Call(..)
                    | Step::Param(_)
                    | Step::Match { .. }
                    | Step::If { .. }
                    | Step::Inline { .. }
            ) {
                self.tick(span)?;
            }
        } else {
            self.constants.resize(r, ConstantValue::Unknown);
            let constant = ConstantValue::infer(
                &step,
                self.store.definitions(),
                &self.types,
                &self.constants,
            );
            self.constants.push(constant);
        }
        self.code.push(step);
        self.types.push(t);
        Ok(r)
    }

    fn tick(&mut self, span: Span) -> Result<()> {
        self.bounds.ticks = self
            .bounds
            .ticks
            .checked_add(1)
            .ok_or_else(|| Error::new(span, "instruction budget overflow"))?;
        Ok(())
    }

    fn expect(&self, r: usize, t: Ty, span: Span) -> Result<()> {
        if self.types[r] != t {
            let defs = self.store.definitions();
            let expected = comparison_type(defs, t);
            let actual = comparison_type(defs, self.types[r]);
            return Err(Error::new(
                span,
                format!("operand type mismatch, expected {expected}, got {actual}"),
            ));
        }
        Ok(())
    }

    // Only an arm with a normal tail can resume after the match.
    fn block(&mut self, input: ParseStream, depth: usize) -> Result<Option<Ty>> {
        loop {
            let span = input.span();
            if input.peek(Token![let]) {
                input.parse::<Token![let]>()?;
                let id = name(input)?;
                input.parse::<Token![=]>()?;
                let r = self.value_expr(input, 0, depth)?;
                self.bind(id, r)?;
                input.parse::<Token![;]>()?;
            } else if input.peek(Token![if]) {
                input.parse::<Token![if]>()?;
                let r = self.value_expr(input, 0, depth)?;
                self.expect(r, BOOL, span)?;
                let body;
                braced!(body in input);
                // A guard cannot perform work speculatively. Its code is an
                // existing value or a literal, never a nested operation.
                let action = name(&body)?;
                let args;
                parenthesized!(args in body);
                let code = if action == "abort" {
                    let arg = if args.peek(Ident) {
                        let id = name(&args)?;
                        *self
                            .locals
                            .get(&id)
                            .ok_or_else(|| Error::new(id.span(), "expected a bound abort code"))?
                    } else {
                        self.push(Step::Literal(Value::Constant(number(&args)?)), WORD, span)?
                    };
                    self.expect(arg, WORD, span)?;
                    Some(arg)
                } else if action == "retry" {
                    None
                } else {
                    return Err(body.error("expected abort or retry"));
                };
                body.parse::<Token![;]>()?;
                if !args.is_empty() || !body.is_empty() {
                    return Err(body.error("expected a single guard failure"));
                }
                self.push(Step::Guard(r, code), Ty::Unit, span)?;
            } else {
                let explicit = input.peek(Token![return]);
                if explicit {
                    input.parse::<Token![return]>()?;
                }
                let r = self.expr(input, 0, depth)?;
                let terminal = match self.code.last() {
                    Some(Step::Match { output: None, .. }) => {
                        input.parse::<Option<Token![;]>>()?;
                        true
                    }
                    Some(Step::Abort(_) | Step::Retry) => {
                        input.parse::<Token![;]>()?;
                        true
                    }
                    _ if explicit => {
                        input.parse::<Token![;]>()?;
                        false
                    }
                    _ if input.peek(Token![;]) => {
                        input.parse::<Token![;]>()?;
                        continue;
                    }
                    _ => false,
                };
                if !input.is_empty() {
                    return Err(input.error("unreachable instruction"));
                }
                if !terminal {
                    if depth > 0 && !explicit {
                        let output = self.types[r];
                        if output == Ty::Unit {
                            return Err(Error::new(span, "expected a value"));
                        }
                        self.push(Step::Yield(r), Ty::Unit, span)?;
                        return Ok(Some(output));
                    }
                    self.expect(r, self.output, span)?;
                    self.push(Step::Return(r), Ty::Unit, span)?;
                }
                self.exits.include_path(self.bounds);
                return Ok(None);
            }
        }
    }

    fn match_expression(&mut self, input: ParseStream, depth: usize) -> Result<usize> {
        let span = input.span();
        input.parse::<Token![match]>()?;
        let subject = self.value_expr(input, 0, depth)?;
        let Ty::Value(Type::Enum(id)) = self.types[subject] else {
            return Err(Error::new(span, "expected an enum match subject"));
        };
        let def = self.store.definitions().enumeration(id).unwrap();
        let body;
        let braces = braced!(body in input);
        let mut arms = Vec::from_iter((0..def.variants.len()).map(|_| Vec::new()));
        let mut output = None;
        self.tick(span)?;
        let entry = self.bounds;
        let mut join = Bounds::default();
        let base = self.types.len();
        let outer = std::mem::take(&mut self.code);
        while !body.is_empty() {
            let ty = name(&body)?;
            if ty != def.name {
                return Err(Error::new(ty.span(), "match pattern type mismatch"));
            }
            let tag = enums::variant(def, &body)?;
            if !arms[tag].is_empty() {
                return Err(Error::new(ty.span(), "duplicate match arm"));
            }
            // Payload bindings alias the subject and never consume a tick.
            let scope = self.bindings.len();
            let variant = &def.variants[tag];
            self.types
                .extend(variant.fields.iter().map(|(_, t)| Ty::Value(*t)));
            enums::pattern(variant, &body, |alias, i| self.bind(alias, base + i))?;
            body.parse::<Token![=>]>()?;
            let arm;
            let block = braced!(arm in body);
            self.bounds = entry;
            let result = if self.helpers.is_some() {
                self.shared_block(&arm, depth, control::Block::Arm)?
                    .yield_type()
            } else {
                self.block(&arm, depth)?
            };
            if let Some(result) = result {
                if output.is_some_and(|previous| previous != result) {
                    return Err(Error::new(block.span.close(), "match arm type mismatch"));
                }
                output = Some(result);
                join.include_path(self.bounds);
            }
            arms[tag] = std::mem::take(&mut self.code);
            for binding in self.bindings.drain(scope..) {
                self.locals.remove(&binding);
            }
            self.types.truncate(base);
            self.constants.truncate(base);
            body.parse::<Option<Token![,]>>()?;
        }
        if arms.iter().any(Vec::is_empty) {
            return Err(Error::new(braces.span.close(), "non-exhaustive match"));
        }
        self.bounds = join;
        self.code = outer;
        self.push(
            Step::Match {
                subject,
                id,
                arms,
                output,
            },
            output.unwrap_or(Ty::Unit),
            span,
        )
    }

    fn value_expr(&mut self, input: ParseStream, min: u8, depth: usize) -> Result<usize> {
        let span = input.span();
        let r = self.expr(input, min, depth)?;
        if self.types[r] == Ty::Unit {
            return Err(Error::new(span, "expected a value"));
        }
        Ok(r)
    }

    fn expr(&mut self, input: ParseStream, min: u8, depth: usize) -> Result<usize> {
        if depth >= MAX_EXPRESSION_DEPTH {
            return Err(input.error("container expression too deep"));
        }
        let span = input.span();
        let mut r = self.atom(input, depth + 1)?;
        while input.peek(Token![.]) {
            input.parse::<Token![.]>()?;
            let field = name(input)?;
            let (Ty::Value(Type::Struct(id)) | Ty::Node(_, id)) = self.types[r] else {
                return Err(Error::new(field.span(), "expected a struct"));
            };
            let fields = &self.store.definitions().structure(id).unwrap().fields;
            let ty = fields
                .iter()
                .find(|(n, _)| field == n)
                .and_then(|(_, t)| self.types[r].member(*t))
                .ok_or_else(|| Error::new(field.span(), "unknown field"))?;
            r = self.push(Step::Project(r, field.to_string()), ty, span)?;
        }
        loop {
            use Binary::*;
            let operator_span = input.span();
            let Some((op, prec)) = control::operator(input, min)? else {
                break;
            };
            let rhs = self.expr(input, prec + 1, depth + 1)?;
            let ty = self.types[r];
            let output = if let Some(cmp) = op.compare_op() {
                let defs = self.store.definitions();
                if ty != self.types[rhs] || !ty.comparison(defs).allows(cmp) {
                    return Err(crate::comparison_error(
                        operator_span,
                        cmp,
                        comparison_type(defs, ty),
                        comparison_type(defs, self.types[rhs]),
                    ));
                }
                BOOL
            } else {
                self.expect(rhs, if matches!(op, Shl | Shr) { WORD } else { ty }, span)?;
                if !matches!(ty,Ty::Value(t) if t.is_integer() || (t.is_float() && matches!(op,Add|Sub|Mul|Div)))
                {
                    return Err(Error::new(span, "expected matching integer operands"));
                }
                ty
            };
            r = self.push(Step::Binary(op, r, rhs), output, span)?;
        }
        Ok(r)
    }

    fn atom(&mut self, input: ParseStream, depth: usize) -> Result<usize> {
        let span = input.span();
        if input.peek(syn::token::Bracket) {
            return self.array_expression(input, depth);
        }
        if input.peek(Token![match]) {
            return self.match_expression(input, depth);
        }
        if input.peek(syn::token::Paren) {
            let inner;
            parenthesized!(inner in input);
            let r = self.value_expr(&inner, 0, depth)?;
            if !inner.is_empty() {
                return Err(inner.error("expected one expression"));
            }
            return Ok(r);
        }
        if input.peek(Token![!]) {
            input.parse::<Token![!]>()?;
            let r = self.value_expr(input, 8, depth)?;
            if !matches!(self.types[r], Ty::Value(t) if t.is_integer()) {
                self.expect(r, BOOL, span)?;
            }
            return self.push(Step::Not(r), self.types[r], span);
        }
        if input.peek(syn::LitBool) {
            let v: syn::LitBool = input.parse()?;
            return self.push(Step::Literal(Value::Bool(v.value)), BOOL, span);
        }
        let neg = input.parse::<Option<Token![-]>>()?.is_some();
        if input.cursor().literal().is_some() {
            let token: Literal = input.parse()?;
            let text = token.to_string();
            if let Some(v) = crate::float_literal(&text, token.span())? {
                let ty = Ty::Value(v.literal_type().unwrap());
                let r = self.push(Step::Literal(v), ty, token.span())?;
                return if neg {
                    self.push(Step::Neg(r), ty, span)
                } else {
                    Ok(r)
                };
            }
            let v = integer_literal(&text, neg)
                .ok_or_else(|| Error::new(span, "invalid integer literal"))?;
            let t = v.literal_type().expect("integer literal");
            return self.push(Step::Literal(v), Ty::Value(t), span);
        }
        if neg {
            let r = self.value_expr(input, 8, depth)?;
            if !matches!(self.types[r], Ty::Value(t) if t.is_signed() || t.is_float()) {
                return Err(Error::new(
                    span,
                    "negation requires a signed integer or float",
                ));
            }
            return self.push(Step::Neg(r), self.types[r], span);
        }
        let id = name(input)?;
        if crate::or_else_blocks(&id, input) {
            if self.helpers.is_none() {
                return Err(Error::new(span, "or_else blocks require pub shared"));
            }
            return self.or_else(input, depth, span);
        }
        if id == "cast" && input.peek(Token![::]) {
            return self.cast(input, depth);
        }
        if let Some(&r) = self.locals.get(&id) {
            return Ok(r);
        }
        if let Some(&(local, ty)) = self.mutable.get(&id) {
            return self.read_local(input, local, ty, span);
        }
        if self.active.len() == 1 && self.scratch.contains_key(&id) {
            return self.local_op(id, input, depth);
        }
        if let Some(helpers) = self.helpers {
            if id == "read" || id == "write" {
                return self.access(id, input, depth);
            }
            let method = match id.to_string().as_str() {
                "alloc" => Some(Method::Alloc),
                "free" => Some(Method::Free),
                "null" => Some(Method::Null),
                "is_null" => Some(Method::IsNull),
                "same_ref" => Some(Method::SameRef),
                _ => None,
            };
            if let Some(method) = method {
                return self.reference_op(method, input, depth, span);
            }
            if let Some(f) = helpers.get(&id) {
                return self.inline(id, f, input, depth);
            }
        }
        // Explicit stores may have a field with the same name as a type.
        if (input.peek(Token![::]) || input.peek(syn::token::Brace))
            && let Some(i) = self.store.definitions().type_id(&id.to_string())
        {
            return self.construct(i, input, depth);
        }
        let args;
        let (field, method) = match id.to_string().as_str() {
            "read" | "write" => {
                parenthesized!(args in input);
                let field = self.field(&args)?;
                if id == "write" {
                    args.parse::<Token![,]>()?;
                    (field, Method::Write)
                } else {
                    (field, Method::Read)
                }
            }
            "abort" | "check" | "retry" => {
                parenthesized!(args in input);
                let step = if id == "retry" {
                    Step::Retry
                } else {
                    let r = self.value_expr(&args, 0, depth)?;
                    if id == "check" {
                        self.expect(r, BOOL, span)?;
                        Step::Check(r)
                    } else {
                        self.expect(r, WORD, span)?;
                        Step::Abort(r)
                    }
                };
                if !args.is_empty() {
                    return Err(args.error("unexpected argument"));
                }
                return self.push(step, Ty::Unit, span);
            }
            _ => {
                let field = self.lookup(&id)?;
                input.parse::<Token![.]>()?;
                let m = name(input)?;
                parenthesized!(args in input);
                use Method::*;
                let method = match m.to_string().as_str() {
                    "push_front" => PushFront,
                    "push_back" => PushBack,
                    "pop_front" => PopFront,
                    "pop_back" => PopBack,
                    "peek_front" => PeekFront,
                    "peek_back" => PeekBack,
                    "len" => Len,
                    "insert" => Insert,
                    "remove" => Remove,
                    "contains" => Contains,
                    "get" => Get,
                    "at" => At,
                    "range" => Range,
                    "range_at" => RangeAt,
                    "move_to" => {
                        let dst = self.field(&args)?;
                        if !args.is_empty() {
                            args.parse::<Token![,]>()?;
                        }
                        MoveTo(dst)
                    }
                    _ => return Err(Error::new(m.span(), "unknown container operation")),
                };
                (field, method)
            }
        };
        let declaration = self.store.fields()[field];
        let kind = declaration.kind;
        use Method::*;
        let scan = matches!(
            (kind, method),
            (Kind::List(_), Contains | At | Insert | Remove | MoveTo(_))
                | (Kind::Tree(..), Range | At | RangeAt)
        );
        let mut operands = vec![];
        let mut limit = None;
        if let Some(shared) = declaration.shared
            && matches!(
                (shared.kind, method),
                (Kind::RingDeque(..), PushFront | PushBack) | (Kind::RingQueue(..), PushBack)
            )
            && let Some(r) = self.push_array_argument(&args)?
        {
            operands.push(r);
        }
        while !args.is_empty() {
            // Only the final argument is a bound. Earlier literals keep
            // their declared width (for example a u64 map key).
            let fork = args.fork();
            if scan && fork.parse::<Literal>().is_ok() && fork.is_empty() {
                limit = Some(number(&args)?);
                break;
            }
            if operands.len() == 3 {
                return Err(args.error("too many container arguments"));
            }
            operands.push(self.value_expr(&args, 0, depth)?);
            if !args.is_empty() {
                args.parse::<Token![,]>()?;
            }
        }
        let op = Operation {
            field,
            method,
            limit,
        };
        self.operation(op, operands, span)
    }

    fn operation(&mut self, op: Operation, operands: Vec<usize>, span: Span) -> Result<usize> {
        let types = operands.iter().map(|&r| self.types[r]).collect::<Vec<_>>();
        if let (
            Kind::RingQueue(t, _) | Kind::RingDeque(t, _) | Kind::VecDeque(t, _),
            Method::PushFront | Method::PushBack,
            [r],
        ) = (
            self.store.fields()[op.field].kind,
            op.method,
            operands.as_slice(),
        ) {
            self.expect(*r, t, span)?;
        }
        if matches!(op.method, Method::DequeWrite { .. })
            && let Some((target, _, _)) = self.store.deque_target(op)
        {
            self.expect(*operands.last().unwrap(), target, span)?;
        }
        let invalid = || {
            Error::new(
                span,
                "invalid container operation, operand types, destination or literal scan bound",
            )
        };
        let output = if self.helpers.is_some() {
            self.store.logical_result(op, &types).ok_or_else(invalid)?
        } else {
            let (output, bounds) = self.store.verify(op, &types).ok_or_else(invalid)?;
            self.bounds
                .append(bounds)
                .ok_or_else(|| Error::new(span, "container bounds overflow"))?;
            output
        };
        self.push(Step::Call(op, operands), output, span)
    }

    fn lookup(&self, id: &Ident) -> Result<usize> {
        self.fields
            .get(id)
            .copied()
            .filter(|&i| i != usize::MAX)
            .ok_or_else(|| Error::new(id.span(), "expected an accessible store field"))
    }

    fn field(&self, input: ParseStream) -> Result<usize> {
        self.lookup(&name(input)?)
    }
}

impl Transaction {
    /// FNV-1a fingerprint over normalized declarations and SSA instructions.
    /// The v1 format excludes all spans, field aliases and local names.
    pub fn program_hash(&self, store: &Store) -> u64 {
        stm_ir::containers::program_hash(store, &self.args, self.output, &self.code)
    }
}

#[test]
fn worker_signatures_preserve_the_dsl_parameter_names() {
    use quote::quote;

    let input = quote! {
        pub mod bank {
            pub shared { accounts: [u32; 2] }
            pub transaction transfer(from: u32, to: u32, amount: u32) -> u32 {
                write(accounts[from], read(accounts[from]) - amount);
                write(accounts[to], read(accounts[to]) + amount);
                read(accounts[from])
            }
        }
    };
    let source = expand(
        input,
        quote!(::effect_stm),
        Api::WorkerWithDefault(Facade::Fixed),
    )
    .unwrap()
    .to_string()
    .replace(' ', "");
    assert!(source.contains("fntransfer(&mutself,from:__p::u32,to:__p::u32,amount:__p::u32)"));
    assert!(!source.contains("pubfnnew("));
}
