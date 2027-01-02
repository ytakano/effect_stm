//! Parse the logical declarations before lowering any transaction. Initializers
//! are reconstructed from checked constants, never spliced Rust expressions.
use super::*;
use quote::quote;
use stm_ir::containers::Shared;
use syn::bracketed;

#[derive(Debug)]
pub struct Declaration {
    pub name: Ident,
    pub default: Option<TokenStream>,
}

pub(super) fn reserved(text: &str) -> bool {
    matches!(
        text,
        "shared"
            | "Initial"
            | "Values"
            | "Queue"
            | "Deque"
            | "List"
            | "Set"
            | "Map"
            | "CELLS"
            | "FIXED_CELLS"
            | "INITIAL_SEGMENTS"
            | "SEGMENTS"
            | "PER_SEGMENT"
            | "READ_BOUND"
            | "WRITE_BOUND"
            | "Hosted"
            | "Builder"
    )
}

fn growable(input: ParseStream) -> Result<Option<u32>> {
    if !input.peek(Token![#]) {
        return Ok(None);
    }
    input.parse::<Token![#]>()?;
    let attr;
    bracketed!(attr in input);
    let id = name(&attr)?;
    if id != "growable" {
        return Err(Error::new(id.span(), "expected #[growable]"));
    }
    let initial = if attr.is_empty() {
        0
    } else {
        let args;
        parenthesized!(args in attr);
        if name(&args)? != "initial" {
            return Err(args.error("expected initial = count"));
        }
        args.parse::<Token![=]>()?;
        let initial = number(&args)?;
        if !args.is_empty() || !attr.is_empty() {
            return Err(attr.error("expected #[growable(initial = count)]"));
        }
        initial
    };
    if input.peek(Token![#]) {
        return Err(input.error("duplicate growable attribute"));
    }
    Ok(Some(initial))
}

fn reference(input: ParseStream) -> Result<Ident> {
    input.parse::<kw::Ref>()?;
    input.parse::<Token![<]>()?;
    let target = name(input)?;
    input.parse::<Token![>]>()?;
    Ok(target)
}

pub(super) fn reference_type(
    input: ParseStream,
    store: &Store,
    fields: &HashMap<Ident, usize>,
) -> Result<Ty> {
    let target = reference(input)?;
    fields
        .get(&target)
        .copied()
        .filter(|&i| matches!(store.fields()[i].kind, Kind::Pool(..)))
        .map(Ty::Ref)
        .ok_or_else(|| Error::new(target.span(), "expected a shared Pool"))
}

fn shape(input: ParseStream, defs: &Definitions) -> Result<(Kind, u32)> {
    if input.peek(syn::token::Bracket) {
        let array;
        bracketed!(array in input);
        let item = ty(&array, defs)?;
        array.parse::<Token![;]>()?;
        let count = number(&array)?;
        if !array.is_empty() {
            return Err(array.error("expected [T; N]"));
        }
        return Ok((Kind::Value(item, Some(count)), count));
    }
    let id = name(&input.fork())?;
    if id == "Pool" {
        name(input)?;
        input.parse::<Token![<]>()?;
        let item = name(input)?;
        let record = defs
            .type_id(&item.to_string())
            .filter(|&i| defs.structure(i).is_some())
            .ok_or_else(|| Error::new(item.span(), "expected a struct declared in this module"))?;
        input.parse::<Token![,]>()?;
        let count = number(input)?;
        input.parse::<Token![>]>()?;
        return Ok((Kind::Pool(record, count), count));
    }
    if !matches!(
        id.to_string().as_str(),
        "Queue" | "Deque" | "List" | "Map" | "Set"
    ) {
        return Ok((Kind::Value(ty(input, defs)?, None), 1));
    }
    name(input)?;
    input.parse::<Token![<]>()?;
    let first = if id == "Queue" || id == "Deque" {
        array::value_type(input, defs)?
    } else {
        super::element_type(input, defs, &id)?
    };
    input.parse::<Token![,]>()?;
    let value = if id == "Map" {
        let t = ty(input, defs)?;
        input.parse::<Token![,]>()?;
        Some(t)
    } else {
        None
    };
    let count = number(input)?;
    input.parse::<Token![>]>()?;
    let kind = match id.to_string().as_str() {
        "Queue" => Kind::RingQueue(first, count),
        "Deque" => Kind::RingDeque(first, count),
        "List" => Kind::List(first),
        // The IR computes the actual tree height from the logical count.
        _ => Kind::Tree(first, value, 4, 1),
    };
    Ok((kind, count))
}

fn constant(input: ParseStream, expected: Ty, defs: &Definitions) -> Result<TokenStream> {
    let span = input.span();
    let mismatch = || Error::new(span, "invalid or mismatched shared initializer");
    match expected {
        Ty::Value(Type::Struct(id) | Type::Enum(id)) => {
            let ty = name(input)?;
            if ty != defs[id].name() {
                return Err(mismatch());
            }
            let (constructor, def) = match &defs[id] {
                TypeDef::Struct(def) => (quote!(self::#ty), def),
                TypeDef::Enum(e) => {
                    let def = &e.variants[enums::variant(e, input)?];
                    let variant = Ident::new(&def.name, span);
                    (quote!(self::#ty::#variant), def)
                }
            };
            if def.fields.is_empty() {
                return Ok(constructor);
            }
            let body;
            braced!(body in input);
            let mut seen = HashSet::new();
            let mut fields = vec![];
            while !body.is_empty() {
                let field = name(&body)?;
                let (_, t) = def
                    .fields
                    .iter()
                    .find(|(n, _)| field == n)
                    .ok_or_else(|| Error::new(field.span(), "unknown initializer field"))?;
                if !seen.insert(field.clone()) {
                    return Err(Error::new(field.span(), "duplicate initializer field"));
                }
                body.parse::<Token![:]>()?;
                let value = constant(&body, Ty::Value(*t), defs)?;
                fields.push(quote!(#field: #value));
                if !body.is_empty() {
                    body.parse::<Token![,]>()?;
                }
            }
            if seen.len() != def.fields.len() {
                return Err(Error::new(span, "missing initializer field"));
            }
            Ok(quote!(#constructor {#(#fields),*}))
        }
        BOOL => {
            let b: syn::LitBool = input.parse()?;
            let v = b.value;
            Ok(quote!(#v))
        }
        Ty::Value(t) if t.is_float() => {
            let negative = input.parse::<Option<Token![-]>>()?.is_some();
            let token: Literal = input.parse()?;
            let value = crate::float_literal(&token.to_string(), token.span())?
                .filter(|v| v.literal_type() == Some(t))
                .ok_or_else(mismatch)?;
            let value = match (negative, value) {
                (true, Value::F32Bits(bits)) => Value::F32Bits(bits ^ (1 << 31)),
                (true, Value::F64Bits(bits)) => Value::F64Bits(bits ^ (1 << 63)),
                _ => value,
            };
            Ok(crate::generate::literal(value, quote!(__p)))
        }
        Ty::Value(t) if t.is_integer() => {
            let negative = input.parse::<Option<Token![-]>>()?.is_some();
            let token: Literal = input.parse()?;
            let value = crate::integer_with_default(&token.to_string(), negative, t)
                .filter(|v| v.literal_type() == Some(t))
                .ok_or_else(mismatch)?;
            Ok(crate::generate::literal(value, quote!(__p)))
        }
        _ => Err(mismatch()),
    }
}

fn initializer(
    input: ParseStream,
    t: Ty,
    size: Option<u32>,
    defs: &Definitions,
) -> Result<TokenStream> {
    let Some(count) = size else {
        return constant(input, t, defs);
    };
    let array;
    let brackets = bracketed!(array in input);
    let first = constant(&array, t, defs)?;
    if array.peek(Token![;]) {
        array.parse::<Token![;]>()?;
        if number(&array)? != count || !array.is_empty() {
            return Err(array.error("array repetition length mismatch"));
        }
        let n = count as usize;
        return Ok(quote!([#first; #n]));
    }
    let mut values = vec![first];
    while !array.is_empty() {
        array.parse::<Token![,]>()?;
        if !array.is_empty() {
            values.push(constant(&array, t, defs)?);
        }
    }
    if values.len() != count as usize {
        return Err(Error::new(
            brackets.span.close(),
            "array initializer length mismatch",
        ));
    }
    Ok(quote!([#(#values),*]))
}

pub(super) fn module(
    module: Ident,
    input: ParseStream,
    defs: Definitions,
    mut unique: impl FnMut(&Ident) -> Result<()>,
) -> Result<CheckedModule> {
    let body;
    let braces = braced!(body in input);
    let mut fields = HashMap::new();
    let mut declarations = vec![];
    let mut shapes = vec![];
    let mut roots = vec![];
    while !body.is_empty() {
        let initial = growable(&body)?;
        let field = name(&body)?;
        unique(&field)?;
        body.parse::<Token![:]>()?;
        let (kind, capacity) = if body.peek(kw::Ref) {
            // Resolve forward references after collecting all declaration names.
            roots.push((shapes.len(), reference(&body)?));
            (Kind::Root(usize::MAX), 1)
        } else {
            shape(&body, &defs)?
        };
        if initial.is_some() && matches!(kind, Kind::Pool(..) | Kind::Root(_)) {
            return Err(Error::new(field.span(), "Pool and Ref cannot be growable"));
        }
        if capacity == 0 || initial.is_some_and(|n| n > capacity) {
            return Err(Error::new(
                field.span(),
                "expected positive capacity and initial <= capacity",
            ));
        }
        let default = if let Kind::Value(t, size) = kind {
            if initial.is_some() {
                return Err(Error::new(field.span(), "only containers can be growable"));
            }
            if !matches!(t, Ty::Value(_)) {
                return Err(Error::new(
                    field.span(),
                    "expected an integer, boolean, struct or enum",
                ));
            }
            if body.parse::<Option<Token![=]>>()?.is_some() {
                Some(initializer(&body, t, size, &defs)?)
            } else {
                None
            }
        } else {
            if body.peek(Token![=]) {
                return Err(body.error("containers start empty"));
            }
            None
        };
        fields.insert(field.clone(), shapes.len());
        declarations.push(Declaration {
            name: field,
            default,
        });
        shapes.push(Shared {
            kind,
            capacity,
            initial,
        });
        if !body.is_empty() {
            body.parse::<Token![,]>()?;
        }
    }
    for (i, target) in roots {
        let pool = fields
            .get(&target)
            .copied()
            .filter(|&p| matches!(shapes[p].kind, Kind::Pool(..)))
            .ok_or_else(|| Error::new(target.span(), "expected a shared Pool"))?;
        shapes[i].kind = Kind::Root(pool);
    }
    let store = Store::shared(defs.clone(), &shapes).ok_or_else(|| {
        // Refine the diagnostic only after a rejected layout.
        let failed = (1..=shapes.len()).find(|&n| {
            n > stm_ir::MAX_CELLS
                || (!shapes[..n]
                    .iter()
                    .any(|s| matches!(s.kind, Kind::Root(p) if p >= n))
                    && Store::shared(defs.clone(), &shapes[..n]).is_none())
        });
        let span = failed.map_or(braces.span.close(), |n| declarations[n - 1].name.span());
        if let Some(n) = failed.filter(|&n| n <= stm_ir::MAX_CELLS)
            && let Kind::RingQueue(t, count) | Kind::RingDeque(t, count) = shapes[n - 1].kind
            && let Some(width) = t.array_words(&defs)
        {
            let ty = comparison_type(&defs, t);
            let words = u64::from(count) * u64::from(width);
            return Error::new(
                span,
                format!(
                    "invalid shared layout for {count} values of {ty} ({words} payload words), \
                     maximum {} cells and {} pool nodes",
                    u32::MAX,
                    i32::MAX
                ),
            );
        }
        Error::new(
            span,
            "invalid shared layout: expected 1..=32 fields and representable cell and node counts",
        )
    })?;
    let mut helpers = HashMap::new();
    let mut public = Vec::new();
    while !input.is_empty() {
        let export = input.parse::<Option<Token![pub]>>()?.is_some();
        if export {
            if !input.peek(transaction) {
                return Err(input.error("expected one pub shared declaration and pub transaction items; do not mix pub layout or pub store"));
            }
            input.parse::<transaction>()?;
        } else {
            input.parse::<Token![fn]>()?;
        }
        let id = name(input)?;
        unique(&id)?;
        let function = control::Function::parse(input, &store, &fields, export)?;
        if export {
            public.push((id, function));
        } else {
            helpers.insert(id, function);
        }
    }
    if public.is_empty() {
        return Err(input.error("expected a transaction"));
    }
    for (id, function) in &helpers {
        let (helper, _) =
            Builder::compile_function(id.clone(), function, &store, &fields, &helpers)?;
        store
            .check_logical(&helper.args, helper.output, &helper.code)
            .map_err(|error| helper.error(error))?;
    }
    // Every helper call is inlined into its caller's builder. Only public
    // bodies (including every branch and loop) contribute index requirements.
    let mut indexed = BTreeSet::new();
    let mut pending = Vec::with_capacity(public.len());
    for (id, function) in public {
        let (tx, indices) = Builder::compile_function(id, &function, &store, &fields, &helpers)?;
        indexed.extend(indices);
        let names = function.params.into_iter().map(|(name, _)| name).collect();
        pending.push((tx, names));
    }
    let store = if indexed.is_empty() {
        store
    } else {
        let indexed = indexed.into_iter().collect::<Vec<_>>();
        Store::shared_indexed(defs, &shapes, &indexed).ok_or_else(|| {
            Error::new(
                braces.span.close(),
                "shared layout with Deque indices exceeds capacity",
            )
        })?
    };
    let mut checked = CheckedModule::new(module, store, Some(declarations));
    for (tx, names) in pending {
        checked.push(tx.verify(&checked.module.store)?);
        checked.parameter_names.push(names);
    }
    Ok(checked)
}
