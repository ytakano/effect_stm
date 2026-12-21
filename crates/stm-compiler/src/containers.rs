//! Store-bound transactions with scoped SSA registers and exhaustive matches.
mod emit;
use crate::{
    check_nesting, enums, integer, integer_literal, kw::transaction, name, parse_fields,
    scalar_type,
};
pub(crate) use emit::codec_methods;
use proc_macro2::{Delimiter, Literal, Span, TokenStream, TokenTree};
use std::collections::{HashMap, HashSet};
use stm_ir::{
    Definitions, MAX_INSTRUCTIONS, MAX_REGISTERS, MAX_SCALARS, Type, TypeDef, Value, Values,
    containers::{Binary, Bounds, Kind, MAX_EXPRESSION_DEPTH, Method, Operation, Step, Store, Ty},
};
use syn::{
    Error, Ident, Result, Token, braced, parenthesized,
    parse::{ParseStream, Parser},
};

mod kw {
    syn::custom_keyword!(store);
}

#[derive(Debug)]
pub struct Module {
    pub name: Ident,
    pub store: Store,
    pub transactions: Vec<Transaction>,
}

#[derive(Debug)]
pub struct Transaction {
    pub name: Ident,
    pub args: Vec<Ty>,
    pub output: Ty,
    pub code: Vec<Step>,
    pub bounds: Bounds,
}

// Scan only top-level items, ignoring transactions and type bodies. This
// also preserves the old grammar for a transaction named 'store'.
pub fn has_store(input: &TokenStream) -> bool {
    let Some(TokenTree::Group(group)) = input.clone().into_iter().last() else {
        return false;
    };
    if group.delimiter() != Delimiter::Brace {
        return false;
    }
    let mut public = false;
    for token in group.stream() {
        if public && matches!(&token,TokenTree::Ident(id) if id=="store") {
            return true;
        }
        public = matches!(token,TokenTree::Ident(id) if id=="pub");
    }
    false
}

pub fn compile(tokens: TokenStream) -> Result<Module> {
    check_nesting(&tokens)?;
    parse_module.parse2(tokens)
}

/// As in the macro, only tokens can enter the generator. A caller modifying
/// the host diagnostic representation cannot bypass verification.
pub fn generated_source(tokens: TokenStream) -> Result<TokenStream> {
    expand(tokens, quote::quote!(::stm))
}

pub(super) fn expand(tokens: TokenStream, runtime: TokenStream) -> Result<TokenStream> {
    Ok(emit::module(&compile(tokens)?, runtime))
}

fn number(input: ParseStream) -> Result<u32> {
    let n: Literal = input.parse()?;
    integer(&n.to_string()).ok_or_else(|| Error::new(n.span(), "expected a u32 literal"))
}

fn ty(input: ParseStream, defs: &Definitions) -> Result<Ty> {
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
        return Err(Error::new(id.span(), "invalid container value width"));
    }
    Ok(value)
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
            if name(&fields)? != "u32" {
                return Err(Error::new(id.span(), "expected Var<u32>"));
            }
            fields.parse::<Token![>]>()?;
            kinds.push(Kind::Var);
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
                let first = ty(&fields, &defs)?;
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

fn parse_module(input: ParseStream) -> Result<Module> {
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
        if body.peek(kw::store) {
            body.parse::<kw::store>()?;
            break;
        }
        if body.peek(Token![struct]) {
            body.parse::<Token![struct]>()?;
            let id = name(&body)?;
            unique(&id)?;
            defs.push(TypeDef::Struct(parse_fields(id, &body, false)?));
        } else {
            body.parse::<Token![enum]>()?;
            let id = name(&body)?;
            unique(&id)?;
            defs.push(TypeDef::Enum(enums::parse(id, &body)?));
        }
    }
    let (store, fields) = parse_store(&body, Definitions::new(defs))?;
    let mut transactions = Vec::new();
    while !body.is_empty() {
        body.parse::<Token![pub]>()?;
        body.parse::<transaction>()?;
        let id = name(&body)?;
        unique(&id)?;
        transactions.push(Builder::parse(&body, id, &store, &fields)?);
    }
    if transactions.is_empty() {
        return Err(body.error("expected a transaction"));
    }
    Ok(Module {
        name: module,
        store,
        transactions,
    })
}

struct Builder<'a> {
    store: &'a Store,
    fields: &'a HashMap<Ident, usize>,
    locals: HashMap<Ident, usize>,
    bindings: Vec<Ident>,
    types: Vec<Ty>,
    code: Vec<Step>,
    // Cumulative cost to the current instruction and maximum over exits.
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
    fn parse(
        input: ParseStream,
        id: Ident,
        store: &'a Store,
        fields: &'a HashMap<Ident, usize>,
    ) -> Result<Transaction> {
        let mut builder = Self {
            store,
            fields,
            locals: HashMap::new(),
            bindings: Vec::new(),
            types: vec![],
            code: vec![],
            // The segmented backend reads the publication count on begin.
            bounds: Bounds {
                reads: 1,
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
        };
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
        let mut bounds = builder.exits;
        // Store::new checked the entire physical layout. Repeated visits
        // consume ticks but can never require more distinct slots than this.
        let (prefix, capacity, width) = store.layout();
        let words = prefix + stm_ir::SEGMENTED_HEADER_WORDS + capacity * (width + 3);
        bounds.reads = bounds.reads.min(words);
        bounds.writes = bounds.writes.min(words);
        bounds.temp_words = bounds
            .temp_words
            .checked_add(builder.register_words)
            .ok_or_else(|| body.error("temporary storage overflow"))?;
        Ok(Transaction {
            name: id,
            args,
            output,
            code: builder.code,
            bounds,
        })
    }

    fn bind(&mut self, id: Ident, r: usize) -> Result<()> {
        if self.types[r] == Ty::Unit {
            return Err(Error::new(id.span(), "expected a value"));
        }
        if crate::builtin(&id)
            || self.fields.contains_key(&id)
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
            return Err(Error::new(span, "too many container instructions"));
        }
        self.instructions += 1;
        self.components += match t {
            Ty::Value(t) => self.values.width(t).expect("verified type"),
            Ty::FixedStr(_) | Ty::SymbolId => 1,
            Ty::Unit => 0,
        };
        if matches!(step, Step::Param(_)) && self.components > MAX_SCALARS {
            return Err(Error::new(span, "too many input components"));
        }
        if self.components > MAX_REGISTERS {
            return Err(Error::new(span, "too many register components"));
        }
        self.register_words += t.words(self.store.definitions()).expect("checked type");
        if !matches!(step, Step::Call(..) | Step::Param(_) | Step::Match { .. }) {
            self.tick(span)?;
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
            return Err(Error::new(span, "operand type mismatch"));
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
            if let Some(result) = self.block(&arm, depth)? {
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
            let Ty::Value(Type::Struct(id)) = self.types[r] else {
                return Err(Error::new(field.span(), "expected a struct"));
            };
            let fields = &self.store.definitions().structure(id).unwrap().fields;
            let ty = fields
                .iter()
                .find(|(n, _)| field == n)
                .ok_or_else(|| Error::new(field.span(), "unknown field"))?
                .1;
            r = self.push(Step::Project(r, field.to_string()), Ty::Value(ty), span)?;
        }
        loop {
            use Binary::*;
            let (op, prec) = if input.peek(Token![==]) {
                (Eq, 1)
            } else if input.peek(Token![!=]) {
                (Ne, 1)
            } else if input.peek(Token![<=]) {
                (Le, 1)
            } else if input.peek(Token![>=]) {
                (Ge, 1)
            } else if input.peek(Token![<]) {
                (Lt, 1)
            } else if input.peek(Token![>]) {
                (Gt, 1)
            } else if input.peek(Token![+]) {
                (Add, 2)
            } else if input.peek(Token![-]) {
                (Sub, 2)
            } else if input.peek(Token![*]) {
                (Mul, 3)
            } else if input.peek(Token![/]) {
                (Div, 3)
            } else if input.peek(Token![%]) {
                (Rem, 3)
            } else {
                break;
            };
            if prec < min {
                break;
            }
            input.parse::<proc_macro2::Punct>()?;
            if matches!(op, Eq | Ne | Ge | Le) {
                input.parse::<Token![=]>()?;
            }
            let rhs = self.value_expr(input, prec + 1, depth + 1)?;
            let ty = self.types[r];
            self.expect(rhs, ty, span)?;
            let output = if prec == 1 && ty != Ty::Unit {
                BOOL
            } else if matches!(ty,Ty::Value(t) if t.is_integer()) {
                ty
            } else {
                return Err(Error::new(span, "expected matching integer operands"));
            };
            r = self.push(Step::Binary(op, r, rhs), output, span)?;
        }
        Ok(r)
    }

    fn atom(&mut self, input: ParseStream, depth: usize) -> Result<usize> {
        let span = input.span();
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
            let r = self.value_expr(input, 4, depth)?;
            self.expect(r, BOOL, span)?;
            return self.push(Step::Not(r), BOOL, span);
        }
        if input.peek(syn::LitBool) {
            let v: syn::LitBool = input.parse()?;
            return self.push(Step::Literal(Value::Bool(v.value)), BOOL, span);
        }
        if input.fork().parse::<Literal>().is_ok() || input.peek(Token![-]) {
            let neg = input.parse::<Option<Token![-]>>()?.is_some();
            let token: Literal = input.parse()?;
            let v = integer_literal(&token.to_string(), neg)
                .ok_or_else(|| Error::new(span, "invalid integer literal"))?;
            let t = match v {
                Value::Constant(_) => Type::U32,
                Value::U64(_) => Type::U64,
                Value::I32(_) => Type::I32,
                Value::I64(_) => Type::I64,
                _ => unreachable!(),
            };
            return self.push(Step::Literal(v), Ty::Value(t), span);
        }
        let id = name(input)?;
        if let Some(&r) = self.locals.get(&id) {
            return Ok(r);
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
        let kind = self.store.fields()[field].kind;
        use Method::*;
        let scan = matches!(
            (kind, method),
            (Kind::List(_), Contains | At | Insert | Remove | MoveTo(_))
                | (Kind::Tree(..), Range | At | RangeAt)
        );
        let mut operands = vec![];
        let mut limit = None;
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
        let types = operands.iter().map(|&r| self.types[r]).collect::<Vec<_>>();
        let (output, bounds) = self.store.verify(op, &types).ok_or_else(|| {
            Error::new(
                span,
                "invalid container operation, operand types, destination or literal scan bound",
            )
        })?;
        self.bounds
            .append(bounds)
            .ok_or_else(|| Error::new(span, "container bounds overflow"))?;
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
        let normalized = format!(
            "effect-stm/containers/v1/{:?}/{:?}/{:?}/{:?}/{:?}/{:?}",
            &store.definitions()[..],
            store.fields(),
            store.layout(),
            self.args,
            self.output,
            self.code
        );
        normalized.bytes().fold(0xcbf29ce484222325, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
        })
    }
}
