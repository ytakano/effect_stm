//! Lower verified, structured TIR to ordinary Rust statements.
use crate::{DEFAULT_FIXED, Module, Selection, Transaction, compile_sets, compile_variants};
use proc_macro2::{Ident, Span, TokenStream, TokenTree};
use quote::{format_ident, quote};
use stm_ir::{
    Argument, Expression, Instruction, Location, PoolPolicy, Type, Value, VerifiedProgram,
};
use syn::{Error, Result};

/// The public macro forwards its hygienic `$crate` token before the DSL.
pub fn expand(input: TokenStream) -> Result<TokenStream> {
    expand_sets(input, None)
}

/// The default entry accepts only shared declarations, independently of
/// the set of physical pool policies selected by the application.
pub fn expand_shared(input: TokenStream) -> Result<TokenStream> {
    if !crate::containers::has_shared(&input) {
        return Err(Error::new(
            Span::call_site(),
            "expected pub shared { value: u32 = 0, } and read(value); enable stm/explicit-layout for pub layout, pub store or region handles",
        ));
    }
    expand(input)
}

/// Build one specialized implementation per selected policy. In particular,
/// an unselected linear scan cannot make a hierarchical-only build fail.
pub fn expand_for(
    input: TokenStream,
    policies: &[impl Copy + Into<Selection>],
) -> Result<TokenStream> {
    let selected: Vec<_> = policies.iter().copied().map(Into::into).collect();
    expand_sets(input, Some(&selected))
}

fn expand_sets(input: TokenStream, selected: Option<&[Selection]>) -> Result<TokenStream> {
    use crate::containers::{Api, Facade};
    let mut tokens = input.into_iter();
    let runtime = match tokens.next() {
        Some(TokenTree::Ident(id)) if id == "$crate" => id,
        _ => return Err(Error::new(Span::call_site(), "use stm::stm_module!")),
    };
    // Only the effect-stm facade supplies a marker before the DSL.
    let mut tokens = tokens.peekable();
    let api = match tokens.peek() {
        Some(TokenTree::Ident(id)) if id == "__effect_worker" => {
            tokens.next();
            Api::Worker
        }
        Some(TokenTree::Ident(id)) if id == "__effect_default" => {
            tokens.next();
            let facade = match tokens.peek() {
                Some(TokenTree::Ident(id)) if id == "__alloc" => Facade::Alloc,
                Some(TokenTree::Ident(id)) if id == "__std" => Facade::Std,
                _ => Facade::Fixed,
            };
            if facade != Facade::Fixed {
                tokens.next();
            }
            Api::WorkerWithDefault(facade)
        }
        _ => Api::Core,
    };
    let tokens: TokenStream = tokens.collect();
    if crate::containers::has_shared(&tokens) || crate::containers::has_store(&tokens) {
        return crate::containers::expand(tokens, quote!(#runtime), api);
    }
    let (module, variants) = match selected {
        Some(policies) => compile_variants(tokens, policies)?,
        None => compile_sets(tokens, &DEFAULT_FIXED, &[PoolPolicy::FreeList.into()])?,
    };
    Ok(emit(&module, &variants, quote!(#runtime)))
}

/// Reproduce the macro's selected specializations on the host. Derive every
/// variant from the same checked source, never from supplied program metadata.
pub fn generated_source_for(
    input: TokenStream,
    policies: &[impl Copy + Into<Selection>],
) -> Result<(Module, TokenStream)> {
    let (module, variants) = compile_variants(input, policies)?;
    let source = emit(&module, &variants, quote!(::stm));
    Ok((module, source))
}

/// Reproduce the generated Rust for host-side diagnostics, using the canonical
/// runtime path in place of the hygienic macro token. A manually assembled
/// module with incompatible declarations produces a compile error.
pub fn generated_source(module: &Module) -> TokenStream {
    // The public transaction list can combine independently verified programs.
    // All bodies must use the declaration order and layout emitted for the first
    // program. Normal compilation shares one immutable slice across the module.
    for tx in &module.transactions {
        if matches!(tx.program.result_type(), Type::Ref(_))
            || tx
                .program
                .arguments()
                .iter()
                .any(|arg| matches!(arg, Argument::Typed(Type::Ref(_))))
        {
            return Error::new(tx.name.span(), "reference escaped a DSL helper")
                .into_compile_error();
        }
    }
    if let Some((first, rest)) = module.transactions.split_first() {
        let expected = &first.program.values().definitions[..];
        for tx in rest {
            let actual = &tx.program.values().definitions[..];
            if !std::ptr::eq(actual, expected) && actual != expected {
                return Error::new(tx.name.span(), "incompatible module type definitions")
                    .into_compile_error();
            }
        }
    }
    for layout in &module.layouts {
        if module.transactions.first().is_none_or(|tx| {
            let expected = &tx.program.values().definitions[..];
            let actual = &layout.definitions[..];
            !std::ptr::eq(actual, expected) && actual != expected
        }) {
            return Error::new(layout.name.span(), "incompatible layout type definitions")
                .into_compile_error();
        }
    }
    emit(module, &[], quote!(::stm))
}

pub(super) fn scalar_ident(ty: Type) -> Ident {
    let (name, _) = crate::SCALARS
        .iter()
        .find(|(_, t)| *t == ty)
        .expect("scalar type");
    Ident::new(name, Span::call_site())
}

pub(super) fn literal(value: Value, primitive: TokenStream) -> TokenStream {
    match value {
        Value::Constant(n) => quote!(#n),
        Value::U8(n) => quote!(#n),
        Value::I8(n) => quote!(#n),
        Value::U16(n) => quote!(#n),
        Value::I16(n) => quote!(#n),
        Value::I32(n) => quote!(#n),
        Value::U64(n) => quote!(#n),
        Value::I64(n) => quote!(#n),
        Value::Bool(b) => quote!(#b),
        Value::F32Bits(bits) => quote!(#primitive::f32::from_bits(#bits)),
        Value::F64Bits(bits) => quote!(#primitive::f64::from_bits(#bits)),
        _ => unreachable!("verified literal"),
    }
}

fn comparison_traits(rt: &TokenStream, capability: stm_ir::Comparison) -> TokenStream {
    use stm_ir::Comparison;
    let cmp = quote!(#rt::__core::cmp);
    match capability {
        Comparison::None => quote!(),
        Comparison::Equality => quote!(#cmp::PartialEq),
        Comparison::Partial => quote!(#cmp::PartialEq, #cmp::PartialOrd),
        Comparison::Total => quote!(#cmp::PartialEq, #cmp::PartialOrd, #cmp::Eq, #cmp::Ord),
    }
}

pub(super) fn declaration(
    defs: &stm_ir::Definitions,
    id: usize,
    runtime: &TokenStream,
) -> TokenStream {
    let def = &defs[id];
    let ty = match def {
        stm_ir::TypeDef::Struct(_) => Type::Struct(id),
        stm_ir::TypeDef::Enum(_) => Type::Enum(id),
    };
    let traits = comparison_traits(runtime, defs.comparison(ty));
    let name = Ident::new(def.name(), Span::call_site());
    let fields = |d: &stm_ir::StructDef, public: bool| {
        let visibility = public.then(|| quote!(pub));
        let fields = d.fields.iter().map(|(name, ty)| {
            let name = Ident::new(name, Span::call_site());
            let ty = scalar_ident(*ty);
            quote!(#visibility #name:#runtime::__core::primitive::#ty,)
        });
        quote!({#(#fields)*})
    };
    let declaration = match def {
        stm_ir::TypeDef::Struct(d) => {
            let body = fields(d, true);
            quote!(pub struct #name #body)
        }
        stm_ir::TypeDef::Enum(d) => {
            let variants = d.variants.iter().map(|variant| {
                let name = Ident::new(&variant.name, Span::call_site());
                let body = (!variant.fields.is_empty()).then(|| fields(variant, false));
                quote!(#name #body,)
            });
            quote!(pub enum #name { #(#variants)* })
        }
    };
    quote! {
        #[derive(#runtime::__core::marker::Copy, #runtime::__core::clone::Clone,
            #runtime::__core::fmt::Debug, #traits)]
        #declaration
    }
}

mod dispatch;
mod layout;
mod prefetch;
mod repeat;
mod revisit;

fn emit(
    Module {
        name,
        transactions,
        layouts,
    }: &Module,
    variants: &[Module],
    runtime: TokenStream,
) -> TokenStream {
    let definitions = transactions.first().map(|tx| tx.program.values());
    let empty = stm_ir::Values::default();
    let values = definitions.unwrap_or(&empty);
    let types = layout::declarations(values, &runtime);
    let used_names = transactions
        .iter()
        .map(|tx| tx.name.to_string())
        .chain(layouts.iter().map(|layout| layout.name.to_string()))
        .chain(values.definitions.iter().map(|def| def.name().to_owned()))
        .collect::<std::collections::HashSet<_>>();
    let fresh = |base: &str| {
        let mut name = base.to_owned();
        let mut suffix = 0usize;
        while used_names.contains(&name) {
            name = format!("{base}{suffix}");
            suffix += 1;
        }
        Ident::new(&name, Span::call_site())
    };
    let seal = fresh("__stm_node");

    let usize = quote!(#runtime::__core::primitive::usize);
    let segmented = transactions
        .iter()
        .any(|tx| tx.program.arguments().iter().any(|arg| arg.is_segmented()))
        || layouts.iter().any(|l| {
            l.fields
                .iter()
                .any(|f| matches!(f.kind, crate::layout::Kind::Segmented(..)))
        });
    let storage = layout::storage(layouts, values, segmented, &seal, &runtime);
    let codecs = definitions.into_iter().flat_map(|v| {
        v.definitions.iter().enumerate().filter_map(|(id, def)| {
            let stm_ir::TypeDef::Enum(e) = def else {
                return None;
            };
            let name = Ident::new(&e.name, Span::call_site());
            let methods = crate::containers::codec_methods(id, &v.definitions, v.node_cells(id)?);
            Some(quote! {
                const _: () = {
                    use #runtime::containers as __c;
                    use #runtime::__core::{primitive as __p, result::Result as __r};
                    use #runtime::__core::iter::Iterator as _;
                    impl EnumValue for super::#name { #methods }
                };
            })
        })
    });
    let images = layout::codecs(values, &runtime);
    let dispatch = dispatch::store(transactions, &runtime);
    let transactions = transactions.iter().enumerate().map(|(index, Transaction { name, program })| {
        let api = transaction(program, index, variants, &seal, &runtime);
        // Pool expansion can force only a subset of policies to retain a short loop.
        let retained = !program.repeats().bodies.is_empty()
            || variants.iter().any(|m| !m.transactions[index].program.repeats().bodies.is_empty());
        let loop_ops = retained.then(|| quote! {
            #[allow(unused_imports)]
            use #runtime::__core::ops as __ops;
        });
        quote! {
            pub mod #name {
                use #runtime::{Attempt, AttemptState, Backend, Error, Fault, Policy, Report, spi::BodyExit};
                use #runtime::__core::{convert::TryFrom, ops::ControlFlow, primitive, ptr, result::Result::{self, Ok, Err}};
                #[allow(unused_imports)]
                use super::#seal::EnumValue as _EnumValue;
                #[allow(unused_imports)]
                use #runtime::__core::cmp as __cmp;
                #loop_ops
                #api
            }
        }
    });
    // Keep the outer scope free of imports that could collide with a
    // transaction name, including primitive names and runtime aliases.
    let u32 = quote!(#runtime::__core::primitive::u32);
    quote! {
        pub mod #name {
            #(#types)*
            mod #seal {
                pub trait Sealed {}
                pub trait EnumValue: #runtime::__core::marker::Sized {
                    fn encode(self, out:&mut [#u32]);
                    fn decode(input:&[#u32])->#runtime::containers::Result<Self>;
                }
                #(#codecs)*
                #images
                #dispatch
            }
            #storage

            pub struct Context<B: #runtime::Backend, const R: #usize, const W: #usize> {
                scratch: B::Scratch<{ R }, { W }>,
            }

            impl<B: #runtime::Backend, const R: #usize, const W: #usize> Context<B, { R }, { W }> {
                pub fn new() -> Self {
                    Self { scratch: B::scratch() }
                }

                /// Read the optional scan breakdown before resetting the counters.
                pub fn scan_details(&self) -> #runtime::__core::option::Option<#runtime::spi::ScanDetails> {
                    B::scan_details(&self.scratch)
                }

                pub fn take_counters(&mut self) -> #runtime::__core::option::Option<#runtime::Counters> {
                    B::take_counters(&mut self.scratch)
                }

                /// Scheduling hint after a conflict, invalidated on the next begin.
                pub fn last_conflict_slot(&self) -> #runtime::__core::option::Option<#usize> {
                    B::last_conflict_slot(&self.scratch)
                }
            }

            #(#transactions)*
        }
    }
}

pub(crate) fn waiter_controls(rt: &TokenStream, watch: TokenStream) -> TokenStream {
    quote! {
        /// Maximum simultaneous registrations for this store.
        pub fn wait_capacity(&self) -> #rt::__core::primitive::usize {
            (#watch).capacity()
        }
        /// Selected bucket count. Zero indicates broadcast notifications.
        pub fn wait_buckets(&self) -> #rt::__core::primitive::usize {
            (#watch).bucket_count()
        }
        /// Stop admission and wake registered callers before joining them.
        pub fn close_waiters(&self) {
            #rt::Notify::close(&#watch);
        }
        pub fn waiters_closed(&self) -> #rt::__core::primitive::bool {
            #rt::Notify::is_closed(&#watch)
        }
    }
}

/// The NoWait hooks are no-ops. A failed waiting rebase stays closed.
pub(crate) fn rebase_method(
    rt: &TokenStream,
    watch: TokenStream,
    rebase: TokenStream,
) -> TokenStream {
    let result = quote!(#rt::__core::result::Result);
    quote! {
        /// Reset version metadata after all requests have ended. Reopen only
        /// on success, then obtain fresh handles and resolve parked rights.
        /// On error the store must stay offline.
        pub fn rebase(&mut self) -> #result<(), #rt::RebaseError> {
            #rt::Notify::close(&#watch);
            if !#rt::Notify::is_idle(&#watch) {
                return #result::Err(#rt::RebaseError::Registered);
            }
            #rebase?;
            #rt::Notify::reopen(&mut #watch);
            #result::Ok(())
        }
    }
}

pub(crate) fn waiting_management(
    rt: &TokenStream,
    watch: TokenStream,
    db: TokenStream,
) -> TokenStream {
    let seg = quote!(#rt::segmented);
    let registry = quote!(#rt::WaitRegistry<__Port,{__Q}>);
    quote! {
        pub fn management(&self) -> <S as #seg::WaitManage<#registry>>::Management<'_>
        where S:#seg::WaitManage<#registry> {
            #seg::WaitManage::wait_management(&#db, &#watch)
        }
        pub fn resume_growth(&mut self) -> #rt::retry::ResumeResult<
            <S as #seg::WaitResume<#registry>>::Right<'_>
        > where S:#seg::WaitResume<#registry> {
            #seg::WaitResume::wait_resume(&mut #db, &#watch)
        }
    }
}

/// The pending closure owns only the bound call and the context borrow.
/// A fresh request reacquires every attempt and resets all local state.
pub(crate) fn poll_method(
    rt: &TokenStream,
    context: TokenStream,
    report: TokenStream,
    attempt: TokenStream,
    extra_bounds: Option<TokenStream>,
    registry: TokenStream,
) -> TokenStream {
    let p = quote!(#rt::__core::primitive);
    quote! {
        pub fn poll<'w, const R:#p::usize, const W:#p::usize>(
            self, cx:&'w mut #context, policy:#rt::Policy, wait:#rt::WaitPolicy
        ) -> #rt::WaitPoll<'w,__Port,{__Q},
            impl #rt::__core::ops::FnMut()->#rt::retry::Request<#report> + 'w, #report>
        where 's:'w, for<'t> #attempt: #rt::AttemptLog #extra_bounds
        {
            #rt::retry::poll(#registry, wait, move || self.request(cx,policy))
        }

        /// Park the calling task between requests. Only call from a context
        /// where the port allows sleeping, with no locks needed for progress.
        pub fn run_wait<const R:#p::usize, const W:#p::usize>(
            self, cx:&mut #context, policy:#rt::Policy, wait:#rt::WaitPolicy
        ) -> #rt::WaitReport<#report>
        where __Port:#rt::spi::ParkPort<{__Q}>, for<'t> #attempt: #rt::AttemptLog #extra_bounds
        {
            #rt::retry::run_wait(#registry, wait, move || self.request(cx,policy))
        }

        /// Submit on the first poll, then resubmit at most once per poll.
        /// Dropping a pending future unregisters it and releases the context.
        pub fn run_async<'w, const R:#p::usize, const W:#p::usize>(
            self, cx:&'w mut #context, policy:#rt::Policy, wait:#rt::WaitPolicy
        ) -> impl #rt::__core::future::Future<Output=#rt::WaitReport<#report>> + 'w
        where 's:'w, __Port:#rt::spi::WakerPort<{__Q}>, for<'t> #attempt: #rt::AttemptLog #extra_bounds
        {
            #rt::retry::run_async(#registry, wait, move || self.request(cx,policy))
        }
    }
}

fn argument(i: usize) -> Ident {
    format_ident!("_arg{i}")
}

fn register(i: usize) -> Ident {
    format_ident!("_reg{i}")
}

fn pool_argument(program: &VerifiedProgram) -> Option<Argument> {
    program
        .arguments()
        .iter()
        .copied()
        .find(|arg| arg.is_pool())
}

fn rust_type(program: &VerifiedProgram, ty: Type) -> TokenStream {
    match ty {
        Type::EnumPayload | Type::NodeRef(_) => unreachable!(),
        Type::Struct(id) | Type::Enum(id) => {
            let name = Ident::new(program.values().definitions[id].name(), Span::call_site());
            quote!(super::#name)
        }
        Type::Slot(_) | Type::RefSlot(_) | Type::NodeSlot(..) => quote!(primitive::usize),
        Type::Ref(_) => quote!(primitive::u32),
        scalar => {
            let ty = scalar_ident(scalar);
            quote!(primitive::#ty)
        }
    }
}

fn distinct<'a>(
    program: &'a VerifiedProgram,
    index: usize,
    variants: &'a [Module],
) -> impl Iterator<Item = &'a VerifiedProgram> {
    let mut seen = Vec::new();
    std::iter::once(program)
        .chain(variants.iter().map(move |m| &m.transactions[index].program))
        .filter(move |p| {
            if seen.contains(&p.pool_policy()) {
                return false;
            }
            seen.push(p.pool_policy());
            true
        })
}

fn transaction(
    program: &VerifiedProgram,
    index: usize,
    variants: &[Module],
    seal: &Ident,
    runtime: &TokenStream,
) -> TokenStream {
    let pool = pool_argument(program);
    if let Some(arg @ Argument::SegmentedPool(..)) = pool {
        return segmented::transaction(program, arg, index, variants, runtime);
    }
    let (param, reservation, marker, init) = if pool.is_some() {
        (
            quote!(,P),
            quote!(P),
            quote!(_shape: #runtime::__core::marker::PhantomData<P>,),
            quote!(_shape: #runtime::__core::marker::PhantomData,),
        )
    } else {
        let reservation = program
            .arguments()
            .iter()
            .find_map(|arg| match arg {
                Argument::TypedArena(len, id) => {
                    let ty = rust_type(program, program.values().node_type(*id).unwrap());
                    Some(quote!(#runtime::spi::TypedArena<#len,#ty>))
                }
                Argument::Arena(len) => {
                    Some(quote!(#runtime::spi::TypedArena<#len,primitive::u32>))
                }
                _ => None,
            })
            .unwrap_or_else(|| quote!(impl #runtime::__core::marker::Sized));
        (quote!(), reservation, quote!(), quote!())
    };
    let mut implementations = specialization(program, runtime);
    let mut single = true;
    if pool.is_some() {
        for variant in distinct(program, index, variants).skip(1) {
            implementations.extend(specialization(variant, runtime));
            single = false;
        }
    }
    let constants = single.then(|| bounds(program));
    let mut fields = TokenStream::new();
    let mut params = TokenStream::new();
    let mut checks = TokenStream::new();
    let mut bindings = TokenStream::new();
    for (i, kind) in program.arguments().iter().enumerate() {
        let arg = argument(i);
        match kind {
            Argument::SegmentedPool(..) => unreachable!(),
            Argument::Var(_)
            | Argument::Array(..)
            | Argument::Arena(..)
            | Argument::TypedArena(..)
            | Argument::TypedPool(..)
            | Argument::Pool(..) => {
                fields.extend(quote!(#arg: primitive::usize,));
                if let Argument::Pool(len) | Argument::TypedPool(len, _) = kind {
                    let record = kind.node_id().map(|id| {
                        let ty = rust_type(program, program.values().node_type(id).unwrap());
                        quote!(,#ty)
                    });
                    let worker = format_ident!("_worker{i}");
                    fields.extend(quote!(#worker:primitive::usize,));
                    params.extend(quote!(#arg:super::TPool<'s,B,{N},#len,P #record>,));
                    bindings.extend(quote!(#worker:#arg.worker,));
                } else if let Argument::Arena(len) = kind {
                    params.extend(quote!(#arg: super::TArena<'s,B,{N},#len>,));
                } else if let Argument::TypedArena(len, id) = kind {
                    let ty = rust_type(program, program.values().node_type(*id).unwrap());
                    params.extend(quote!(#arg: super::TArena<'s,B,{N},#len,#ty>,));
                } else if let Argument::Array(len, ty) = kind {
                    let ty = rust_type(program, *ty);
                    let len = *len as usize;
                    params.extend(quote!(#arg: super::TArray<'s,B,{N},#len,#ty>,));
                } else if let Argument::Var(ty) = kind {
                    let ty = rust_type(program, *ty);
                    params.extend(quote!(#arg: super::TVar<'s,B,{N},#ty>,));
                }
                checks.extend(quote! {
                    if !ptr::eq(&db.store, #arg.owner) {
                        return Err(Error::ForeignStore);
                    }
                });
                bindings.extend(quote!(#arg: #arg.slot,));
            }
            Argument::Scalar | Argument::Typed(_) => {
                let ty = rust_type(program, kind.value_type().unwrap());
                fields.extend(quote!(#arg: #ty,));
                params.extend(quote!(#arg: #ty,));
                bindings.extend(quote!(#arg,));
            }
        }
    }
    let bind_lint = (program.arguments().len() >= 7).then(|| {
        quote! {
            #[allow(clippy::too_many_arguments, reason = "bind preserves the typed positional DSL signature")]
        }
    });
    let dispatch = dispatch::call(program, index, &fields, seal, runtime);
    quote! {
        #constants
        pub struct Bounds<M>(#runtime::__core::marker::PhantomData<M>);
        #implementations

        pub struct Call<'s, B: Backend, const N: primitive::usize #param, H=#runtime::NoWait> {
            db: &'s B::Store<{ N }>,
            watch: H,
            #marker
            #fields
        }
        #dispatch

        #bind_lint
        pub fn bind<'s, B: Backend, const N: primitive::usize #param>(
            db: &'s super::Stm<B, { N }, #reservation, impl #runtime::__core::marker::Sized>, #params
        ) -> Result<Call<'s, B, { N } #param>, Error> {
            #checks
            Ok(Call { db: &db.store, watch:#runtime::NoWait, #init #bindings })
        }

        #bind_lint
        pub fn bind_wait<'s, B: Backend, const N: primitive::usize #param, const Q:primitive::usize,T:#runtime::spi::WaitPort<{Q}>>(
            db: &'s super::Stm<B,{N},#reservation,impl #runtime::__core::marker::Sized,#runtime::WaitRegistry<T,{Q}>>, #params
        ) -> Result<Call<'s,B,{N} #param,&'s #runtime::WaitRegistry<T,{Q}>>,Error> {
            #checks
            Ok(Call { db:&db.store, watch:&db.watch, #init #bindings })
        }

    }
}

fn bounds(program: &VerifiedProgram) -> TokenStream {
    let k = program.longest_path() as u32;
    let reads = program.effects().read_bound();
    let writes = program.effects().write_bound();
    let hash = program.program_hash();
    quote! {
        pub const K:primitive::u32=#k;
        pub const READ_BOUND:primitive::u32=#reads;
        pub const WRITE_BOUND:primitive::u32=#writes;
        pub const PROGRAM_HASH:primitive::u64=#hash;
    }
}

fn policy_type(program: &VerifiedProgram, runtime: &TokenStream) -> TokenStream {
    policy_marker(program.pool_policy(), runtime)
}

fn policy_marker(policy: PoolPolicy, runtime: &TokenStream) -> TokenStream {
    match policy {
        PoolPolicy::Indexed => quote!(#runtime::Indexed),
        PoolPolicy::FreeList => quote!(#runtime::FreeList),
        PoolPolicy::Bitmap => quote!(#runtime::Bitmap),
        PoolPolicy::HierarchicalBitmap => quote!(#runtime::HierarchicalBitmap),
        PoolPolicy::WorkerFreeList(s) => quote!(#runtime::WorkerFreeList<#s>),
    }
}

pub(crate) const READ_PREFIX: usize = 16;

// Hints never evaluate an index, branch, or user computation early. Keep
// duplicates: the limit counts instructions, including aliases.
fn attempt_hooks(program: &VerifiedProgram) -> (TokenStream, TokenStream) {
    let mut slots = Vec::new();
    for op in program.instructions() {
        let (i, width) = match *op {
            Instruction::Let(_, Expression::Read(i)) => (i, 1),
            Instruction::ReadNode { slot, .. } => {
                // The verifier accepts only Resolve(i, 0) for a typed Var.
                // A typed array or region also uses ReadNode, but its base
                // may depend on a checked index or a previous observation.
                let Type::NodeSlot(i, None) = program.outer_registers()[slot] else {
                    break;
                };
                let Argument::Var(ty) = program.arguments()[i] else {
                    break;
                };
                (i, program.values().fixed_cells(ty).unwrap())
            }
            Instruction::Let(
                _,
                Expression::ReadAt(_)
                | Expression::Alloc(_)
                | Expression::Field(..)
                | Expression::NodeValue(..),
            ) => break,
            Instruction::Let(..) | Instruction::Construct { .. } | Instruction::CopyEnum { .. } => {
                continue;
            }
            _ => break,
        };
        slots.extend((0..width).take(READ_PREFIX - slots.len()).map(|j| (i, j)));
        if slots.len() == READ_PREFIX {
            break;
        }
    }
    let effects = program.effects();
    let eligible = program.longest_path() <= 256
        && match effects.write_bound() {
            0 => false,
            1 => slots.contains(&(effects.writes.trailing_zeros() as usize, 0)),
            _ => true,
        };
    let hints = (slots.len() >= 2).then(|| {
        let slots = slots.into_iter().map(|(i, j)| {
            let arg = argument(i);
            if j == 0 {
                quote!(self.#arg)
            } else {
                // The entire Var reservation already fits in the store.
                quote!(self.#arg + #j)
            }
        });
        quote! {
            if B::PREFETCH_READS {
                Attempt::prefetch_reads(_tx, &[#(#slots),*]);
            }
        }
    });
    let finish = if eligible {
        quote! {
            if B::RETRY_BACKOFF && !METERED {
                state.finish_with_backoff::<B, _, { R }, { W }>(outcome, &mut cx.scratch)
            } else {
                state.finish(outcome)
            }
        }
    } else {
        quote!(state.finish(outcome))
    };
    (quote!(#hints), finish)
}

fn specialization(program: &VerifiedProgram, runtime: &TokenStream) -> TokenStream {
    let policy = policy_type(program, runtime);
    let (bound_type, specialization) = if let Some(arg) = pool_argument(program) {
        let reservation = match arg {
            Argument::Pool(len) => quote!(#runtime::spi::Pool<#len,#policy>),
            Argument::TypedPool(len, id) => {
                let ty = rust_type(program, program.values().node_type(id).unwrap());
                quote!(#runtime::spi::TypedPool<#len,#ty,#policy>)
            }
            _ => unreachable!(),
        };
        (quote!(impl Bounds<#policy>), quote!(, #reservation))
    } else {
        (quote!(impl<M> Bounds<M>), quote!())
    };
    let k = program.longest_path() as u32;
    let constants = bounds(program);
    let result = rust_type(program, program.result_type());
    let body = body(program, prefetch::first_loop(program, runtime));
    let (hints, finish) = attempt_hooks(program);
    let cx = quote!(super::Context<B,{R},{W}>);
    let report = quote!(Report<#result>);
    let attempt = quote!(B::Tx<'t, { N }, { R }, { W }>);
    let watch = quote!(where for<'t> H:#runtime::retry::Watch<#attempt>);
    let poll = poll_method(
        runtime,
        cx.clone(),
        report.clone(),
        attempt,
        None,
        quote!(self.watch),
    );
    quote! {
        #bound_type { #constants }
        impl<'s,B:Backend,const N:primitive::usize,const __Q:primitive::usize,__Port:#runtime::spi::WaitPort<{__Q}>>
            Call<'s,B,{N} #specialization,&'s #runtime::WaitRegistry<__Port,{__Q}>> {
            #poll
        }
        impl<B: Backend, const N: primitive::usize,H> Call<'_, B, { N } #specialization,H> {
            pub fn run<const R: primitive::usize, const W: primitive::usize>(
                self, cx: &mut #cx, policy: Policy,
            ) -> #report #watch {
                if #runtime::retry::Admission::closed(&self.watch) {
                    return Report{result:Err(Error::WouldBlock),attempts:0,conflicts:0};
                }
                self.request(cx,policy).report
            }

            pub(super) fn request<const R: primitive::usize, const W: primitive::usize>(
                &self, cx:&mut #cx, policy:Policy,
            ) -> #runtime::retry::Request<#report, <H as #runtime::retry::Admission>::Dependency> #watch {
                if policy.instruction_budget() >= #k {
                    self.run_inner::<false, { R }, { W }>(cx, policy)
                } else {
                    self.run_inner::<true, { R }, { W }>(cx, policy)
                }
            }

            fn run_inner<const METERED: primitive::bool, const R: primitive::usize, const W: primitive::usize>(
                &self, cx: &mut #cx, policy: Policy,
            ) -> #runtime::retry::Request<#report, <H as #runtime::retry::Admission>::Dependency> #watch {
                use #runtime::__core::option::Option::{None,Some};
                let mut state = policy.start();
                loop {
                    let mut retry=None;
                    let outcome = match B::begin::<{ N }, { R }, { W }>(self.db, &mut cx.scratch) {
                        Err(fault) => Err(fault),
                        Ok(mut tx) => {
                            let before=#runtime::retry::Watch::reads(&self.watch,&tx);
                            match self.body::<{ METERED }>(&mut tx, &mut state) {
                                Ok(value) => #runtime::retry::Watch::commit(&self.watch,tx).map(|()| value),
                                Err(exit) => {
                                    if let BodyExit::Retry=exit {
                                        retry=Some(#runtime::retry::Watch::dependency(&self.watch,&tx,before));
                                    }
                                    Attempt::abort(tx);
                                    Err(exit.into_error(Fault::WouldBlock))
                                }
                            }
                        }
                    };
                    match #finish {
                        ControlFlow::Break(report) => return #runtime::retry::Request{report,retry},
                        ControlFlow::Continue(next) => state = next,
                    }
                }
            }

            #[inline]
            fn body<const METERED: primitive::bool>(
                &self, _tx: &mut impl Attempt, state: &mut AttemptState,
            ) -> Result<#result, BodyExit<Fault>> {
                #hints
                #body
            }
        }
    }
}

// Verified record operands are flat, with one entry per enum regardless of payload width.
fn record_value(
    program: &VerifiedProgram,
    id: usize,
    leaves: &mut impl Iterator<Item = Value>,
) -> TokenStream {
    let ty = rust_type(program, Type::Struct(id));
    let def = program.values().definitions.structure(id).unwrap();
    let fields = def.fields.iter().map(|(name, field)| {
        let name = Ident::new(name, Span::call_site());
        let operand = match field {
            Type::Struct(child) => record_value(program, *child, leaves),
            _ => value(program, leaves.next().unwrap()),
        };
        quote!(#name:#operand,)
    });
    quote!(#ty { #(#fields)* })
}

fn value(program: &VerifiedProgram, v: Value) -> TokenStream {
    match v {
        Value::Payload(start, field) => {
            let ident = format_ident!("_arm{start}_field{field}");
            quote!(#ident)
        }
        Value::Component(i, j) => {
            let Argument::Typed(Type::Struct(id)) = program.arguments()[i] else {
                unreachable!()
            };
            let arg = argument(i);
            let field = Ident::new(
                &program.values().definitions.structure(id).unwrap().fields[j].0,
                Span::call_site(),
            );
            quote!(self.#arg.#field)
        }
        Value::Record(i) => {
            let record = &program.values().records[i];
            record_value(program, record.id, &mut record.fields.iter().map(|f| f.1))
        }
        Value::Scalar(i) => {
            let arg = argument(i);
            quote!(self.#arg)
        }
        Value::Register(i) => TokenTree::Ident(register(i)).into(),
        v => literal(v, quote!(primitive)),
    }
}

fn location(loc: Location) -> TokenStream {
    match loc {
        Location::Cell(i) => {
            let arg = argument(i);
            quote!(self.#arg)
        }
        Location::Slot(r) => TokenTree::Ident(register(r)).into(),
    }
}

pub(super) fn comparison(op: stm_ir::CompareOp, a: TokenStream, b: TokenStream) -> TokenStream {
    use stm_ir::CompareOp::*;
    let method = match op {
        Eq => quote!(__cmp::PartialEq::eq),
        Ne => quote!(__cmp::PartialEq::ne),
        Lt => quote!(__cmp::PartialOrd::lt),
        Le => quote!(__cmp::PartialOrd::le),
        Gt => quote!(__cmp::PartialOrd::gt),
        Ge => quote!(__cmp::PartialOrd::ge),
    };
    quote!(#method(&(#a), &(#b)))
}

// Only arithmetic results are canonicalized. Copies and sign changes must
// preserve even a signaling NaN's quiet bit and payload.
pub(super) fn float_binary(t: Type, ty: &TokenStream, result: TokenStream) -> TokenStream {
    let nan = match t {
        Type::F32 => quote!(0x7fc0_0000u32),
        Type::F64 => quote!(0x7ff8_0000_0000_0000u64),
        _ => unreachable!("verified float operation"),
    };
    quote!({
        let _result: #ty = #result;
        if #ty::is_nan(_result) { #ty::from_bits(#nan) } else { _result }
    })
}

pub(super) fn float_neg(t: Type, ty: &TokenStream, operand: TokenStream) -> TokenStream {
    let sign = match t {
        Type::F32 => quote!(0x8000_0000u32),
        Type::F64 => quote!(0x8000_0000_0000_0000u64),
        _ => unreachable!("verified float operation"),
    };
    quote!(#ty::from_bits(#ty::to_bits(#operand) ^ #sign))
}

fn expression(
    program: &VerifiedProgram,
    expr: Expression,
    t: Type,
    ty: &TokenStream,
    value: impl Fn(Value) -> TokenStream,
    revisit: bool,
) -> TokenStream {
    let checked = |a, b, op: TokenStream| {
        let (a, b) = (value(a), value(b));
        quote!(#ty::#op(#a, #b).ok_or(Fault::Arithmetic)?)
    };
    match expr {
        Expression::Copy(v) => value(v),
        Expression::Null(_) => quote!(0u32),
        Expression::Node(i, index) => {
            let (Argument::Arena(len) | Argument::TypedArena(len, _)) = program.arguments()[i]
            else {
                unreachable!()
            };
            let index = value(index);
            quote!({
                let index=#index;
                if index>=#len {return Err(BodyExit::Failure(Fault::OutOfBounds));}
                index.checked_add(1).ok_or(Fault::OutOfBounds)?
            })
        }
        Expression::IsNull(v) => {
            let v = value(v);
            quote!(#v == 0)
        }
        Expression::SameRef(a, b) => {
            let (a, b) = (value(a), value(b));
            quote!(#a == #b)
        }
        Expression::Alloc(_) => unreachable!("verified pool expansion"),
        Expression::Tail(i) => {
            let arg = argument(i);
            quote!(self.#arg.checked_add(1).ok_or(Fault::OutOfBounds)?)
        }
        Expression::Root(i) => {
            let arg = argument(i);
            quote!(self.#arg)
        }
        Expression::Field(i, r, _) | Expression::NodeValue(i, r, _) => {
            let arg = argument(i);
            let r = value(r);
            let stride = program.arguments()[i]
                .node_id()
                .map_or(1, |id| program.values().node_cells(id).unwrap());
            let field = match expr {
                Expression::Field(_, _, Some(j)) => 1 + node_offset(program, i, Some(j as u8)),
                Expression::NodeValue(_, _, field) => 1 + node_offset(program, i, field),
                _ => 1,
            };
            quote!({
                let index=#r.checked_sub(1).ok_or(Fault::OutOfBounds)?;
                let offset=<primitive::usize as TryFrom<primitive::u32>>::try_from(index)
                    .map_err(|_|Fault::OutOfBounds)?
                    .checked_mul(#stride).ok_or(Fault::OutOfBounds)?
                    .checked_add(#field).ok_or(Fault::OutOfBounds)?;
                self.#arg.checked_add(offset).ok_or(Fault::OutOfBounds)?
            })
        }
        Expression::Resolve(i, index) => {
            let arg = argument(i);
            let Argument::Array(len, element) = program.arguments()[i] else {
                // A Var already carries the checked base of its one element.
                return quote!(self.#arg);
            };
            let width = program.values().fixed_cells(element).unwrap();
            let scale = (width > 1).then(|| {
                quote! {
                    let offset = offset.checked_mul(#width).ok_or(Fault::OutOfBounds)?;
                }
            });
            let index = value(index);
            quote!({
                let index = #index;
                if index >= #len {return Err(BodyExit::Failure(Fault::OutOfBounds));}
                let offset = <primitive::usize as TryFrom<primitive::u32>>::try_from(index)
                    .map_err(|_| Fault::OutOfBounds)?;
                #scale
                self.#arg.checked_add(offset).ok_or(Fault::OutOfBounds)?
            })
        }
        Expression::ReadAt(r) => {
            let reg = register(r);
            if let Type::RefSlot(i) = program.registers()[r] {
                let (Argument::Arena(len) | Argument::TypedArena(len, _)) = program.arguments()[i]
                else {
                    unreachable!()
                };
                quote!({
                    let code=Attempt::read(_tx,#reg)?;
                    if code>#len {return Err(BodyExit::Failure(Fault::OutOfBounds));}
                    code
                })
            } else {
                revisit::read(revisit, quote!(#reg))
            }
        }
        Expression::SameAt(a, b) => {
            let (a, b) = (location(a), location(b));
            quote!(#a == #b)
        }
        Expression::Read(i) => {
            let arg = argument(i);
            revisit::read(revisit, quote!(self.#arg))
        }
        Expression::SameSlot(a, b) => {
            let (a, b) = (argument(a), argument(b));
            quote!(self.#a == self.#b)
        }
        Expression::FloatNeg(v) => float_neg(t, ty, value(v)),
        Expression::FloatAdd(a, b)
        | Expression::FloatSub(a, b)
        | Expression::FloatMul(a, b)
        | Expression::FloatDiv(a, b) => {
            let (a, b) = (value(a), value(b));
            let op = match expr {
                Expression::FloatAdd(..) => quote!(+),
                Expression::FloatSub(..) => quote!(-),
                Expression::FloatMul(..) => quote!(*),
                _ => quote!(/),
            };
            float_binary(t, ty, quote!((#a) #op (#b)))
        }
        Expression::CheckedAdd(a, b) => checked(a, b, quote!(checked_add)),
        Expression::CheckedSub(a, b) => checked(a, b, quote!(checked_sub)),
        Expression::CheckedMul(a, b) => checked(a, b, quote!(checked_mul)),
        Expression::CheckedDiv(a, b) => checked(a, b, quote!(checked_div)),
        Expression::CheckedRem(a, b) => checked(a, b, quote!(checked_rem)),
        Expression::CheckedNeg(v) => {
            let v = value(v);
            quote!(#ty::checked_neg(#v).ok_or(Fault::Arithmetic)?)
        }
        Expression::CheckedCast(_, v) => {
            let v = value(v);
            quote!(<#ty as TryFrom<_>>::try_from(#v).map_err(|_| Fault::Arithmetic)?)
        }
        Expression::CheckedShl(a, b) => checked(a, b, quote!(checked_shl)),
        Expression::CheckedShr(a, b) => checked(a, b, quote!(checked_shr)),
        Expression::BitAnd(a, b) => {
            let (a, b) = (value(a), value(b));
            quote!(#a & #b)
        }
        Expression::BitXor(a, b) => {
            let (a, b) = (value(a), value(b));
            quote!(#a ^ #b)
        }
        Expression::BitOr(a, b) => {
            let (a, b) = (value(a), value(b));
            quote!(#a | #b)
        }
        Expression::Not(v) => {
            let v = value(v);
            quote!(!#v)
        }
        Expression::Compare(op, a, b) => comparison(op, value(a), value(b)),
        Expression::Less(a, b) => comparison(stm_ir::CompareOp::Lt, value(a), value(b)),
        Expression::Equal(a, b) => comparison(stm_ir::CompareOp::Eq, value(a), value(b)),
    }
}

// Use the same declaration order for constructor operands and pattern aliases.
fn variant(
    program: &VerifiedProgram,
    id: usize,
    tag: usize,
    operand: impl Fn(usize) -> TokenStream,
) -> TokenStream {
    let ty = rust_type(program, Type::Enum(id));
    let variant = &program
        .values()
        .definitions
        .enumeration(id)
        .unwrap()
        .variants[tag];
    let name = Ident::new(&variant.name, Span::call_site());
    let fields = (!variant.fields.is_empty()).then(|| {
        let bindings = variant.fields.iter().enumerate().map(|(i, (name, _))| {
            let name = Ident::new(name, Span::call_site());
            let v = operand(i);
            quote!(#name:#v,)
        });
        quote!({#(#bindings)*})
    });
    quote!(#ty::#name #fields)
}

fn bind_result(program: &VerifiedProgram, dst: usize, result: Type) -> TokenStream {
    let ty = rust_type(program, result);
    let reg = if let Type::Struct(id) = result {
        let fields = program
            .values()
            .definitions
            .structure(id)
            .unwrap()
            .fields
            .iter()
            .enumerate()
            .map(|(j, (name, _))| {
                let name = Ident::new(name, Span::call_site());
                let reg = register(dst + j);
                quote!(#name:#reg,)
            });
        quote!(#ty {#(#fields)*})
    } else {
        let reg = register(dst);
        quote!(#reg)
    };
    quote!(let #reg: #ty =)
}

// Verification guarantees properly nested forward branches. Build one Rust
// block per branch, including when several branches share a join point.
fn body(program: &VerifiedProgram, mut prefetch: Option<prefetch::Plan>) -> TokenStream {
    let value = |v| value(program, v);
    enum Block {
        Branch(TokenStream),
        Helper(usize, Type),
        Arm {
            pc: usize,
            index: usize,
            cases: TokenStream,
        },
    }
    let mut blocks = Vec::new();
    let mut labels: Vec<syn::Lifetime> = Vec::new();
    let mut code = repeat::helpers(program);
    let mut reads = revisit::Reads::default();
    let cursors = revisit::cursors(program);
    for pc in 0..=program.instructions().len() {
        while matches!(blocks.last(), Some((end, _, _)) if *end == pc) {
            let (_, condition, mut parent): (_, _, TokenStream) = blocks.pop().unwrap();
            match condition {
                Block::Branch(test) => parent.extend(quote!(if #test { #code })),
                Block::Helper(dst, result) => {
                    let binding = bind_result(program, dst, result);
                    let label = labels.pop().unwrap();
                    parent.extend(quote!(#binding #label: { #code };));
                }
                Block::Arm {
                    pc: owner,
                    index,
                    mut cases,
                } => {
                    let Instruction::Match {
                        id,
                        value: subject,
                        arms,
                        end,
                        result,
                    } = program.instructions()[owner]
                    else {
                        unreachable!()
                    };
                    let list = &program.values().arms[arms];
                    let arm = list[index];
                    let pattern = variant(program, id, arm.tag, |i| {
                        value(Value::Payload(arm.start, i))
                    });
                    cases.extend(quote!(#pattern => {#code},));
                    if pc != end {
                        let next = list.get(index + 2).map_or(end, |arm| arm.start);
                        blocks.push((
                            next,
                            Block::Arm {
                                pc: owner,
                                index: index + 1,
                                cases,
                            },
                            parent,
                        ));
                        code = TokenStream::new();
                        break;
                    }
                    let binding = result.map(|(dst, ty)| bind_result(program, dst, ty));
                    let subject = value(subject);
                    parent.extend(quote!(#binding match #subject {#cases};));
                }
            }
            code = parent;
        }
        let Some(&op) = program.instructions().get(pc) else {
            break;
        };
        if let Some(block) = program.pool_operation(pc) {
            code.extend(pool::emit(program, op, block));
            continue;
        }
        if let Some(block) = program.node_operation(pc) {
            let access = node_access(program, op);
            for &step in &block.steps {
                code.extend(quote!(if METERED {
                    state.charge()?;
                }));
                code.extend(access(step));
            }
            continue;
        }
        // A structured loop charges its executed operations, never the loop itself.
        if !matches!(op, Instruction::Repeat { .. }) {
            code.extend(quote!(if METERED {
                state.charge()?;
            }));
        }
        match op {
            Instruction::Repeat { dst, body } => {
                let reg = register(dst);
                let cursor = match cursors.get(&body) {
                    Some(revisit::Cursor::Save(name)) => {
                        code.extend(quote!(let mut #name = Attempt::read_prefix_len(_tx);));
                        None
                    }
                    Some(revisit::Cursor::Use(name)) => Some(name),
                    None => None,
                };
                let hints = repeat::Hints {
                    cursor,
                    prefetch: prefetch.take(),
                };
                let expr = repeat::emit(program, body, &mut reads, hints);
                code.extend(quote!(let #reg: primitive::u32 = #expr;));
            }
            Instruction::Reserve { .. } => {}
            Instruction::Match { arms, end, .. } => {
                let next = program.values().arms[arms]
                    .get(1)
                    .map_or(end, |arm| arm.start);
                blocks.push((
                    next,
                    Block::Arm {
                        pc,
                        index: 0,
                        cases: TokenStream::new(),
                    },
                    std::mem::take(&mut code),
                ));
            }
            Instruction::Yield(v) => code.extend(value(v)),
            Instruction::Construct {
                dst,
                id,
                tag,
                fields,
            } => {
                let operands = &program.values().payloads[fields];
                let expr = variant(program, id, tag, |i| value(operands[i].1));
                let reg = register(dst);
                code.extend(quote!(let #reg = #expr;));
            }
            Instruction::CopyEnum { dst, value: v, .. } => {
                let reg = register(dst);
                let expr = value(v);
                code.extend(quote!(let #reg = #expr;));
            }
            Instruction::If { condition, end } => {
                blocks.push((
                    end,
                    Block::Branch(value(condition)),
                    std::mem::take(&mut code),
                ));
            }
            Instruction::Let(dst, expr) => {
                let reg = register(dst);
                let ty = rust_type(program, program.registers()[dst]);
                let revisit = reads.record(dst, expr);
                let expr = expression(program, expr, program.registers()[dst], &ty, value, revisit);
                code.extend(quote!(let #reg: #ty = #expr;));
            }
            Instruction::Free(..) => unreachable!("verified pool expansion"),
            Instruction::ReadNode { .. } | Instruction::WriteNode { .. } => {
                unreachable!("verified node expansion")
            }
            Instruction::WriteAt(r, v) => {
                let (reg, v) = (register(r), value(v));
                code.extend(quote!(Attempt::write(_tx,#reg,#v)?;));
            }
            Instruction::Write(i, v) => {
                let (arg, v) = (argument(i), value(v));
                code.extend(quote!(Attempt::write(_tx, self.#arg, #v)?;));
            }
            Instruction::Inline { dst, end } | Instruction::TypedInline { dst, end, .. } => {
                labels.push(syn::Lifetime::new(
                    &format!("'helper{dst}"),
                    Span::call_site(),
                ));
                blocks.push((
                    end,
                    Block::Helper(
                        dst,
                        match op {
                            Instruction::TypedInline { result, .. } => result,
                            _ => Type::U32,
                        },
                    ),
                    std::mem::take(&mut code),
                ));
            }
            Instruction::Check(v) => {
                let v = value(v);
                code.extend(quote!(if !#v { return Err(BodyExit::Retry); }));
            }
            Instruction::Return(v) => {
                let v = value(v);
                if let Some(label) = labels.last() {
                    code.extend(quote!(break #label #v;));
                } else {
                    code.extend(quote!(return Ok(#v);));
                }
            }
            Instruction::Abort(v) => {
                let v = value(v);
                code.extend(quote!(return Err(BodyExit::Failure(Fault::Aborted(#v)));));
            }
            Instruction::Retry => code.extend(quote!(return Err(BodyExit::Retry);)),
        }
    }
    code
}

fn node_offset(program: &VerifiedProgram, i: usize, field: Option<u8>) -> usize {
    program.arguments()[i]
        .node_offset(field, program.values())
        .unwrap()
}

fn small_word_mask(ty: Type) -> u32 {
    (1u32 << ty.integer_bits().expect("small integer")) - 1
}

fn node_access(
    program: &VerifiedProgram,
    op: Instruction,
) -> impl Fn(stm_ir::NodeStep) -> TokenStream {
    use stm_ir::NodeStep::*;
    // A plain u32 is its own storage word. For the other fields generate
    // private locals, never addressable through a TIR register operand.
    let mut direct = [None; 2 * stm_ir::MAX_SCALARS];
    if let Instruction::ReadNode { slot, .. } | Instruction::WriteNode { slot, .. } = op {
        let Type::NodeSlot(i, field) = program.outer_registers()[slot] else {
            unreachable!()
        };
        let ty = program.arguments()[i]
            .access_type(field, program.values())
            .unwrap();
        for f in program.values().node_fields(ty).unwrap() {
            if matches!(f.ty, Type::U32 | Type::NodeRef(_)) {
                direct[f.word] = Some(match op {
                    Instruction::ReadNode { .. } => f.register,
                    _ => f.index,
                });
            }
        }
    }
    let raw = |word: usize| format_ident!("_node_word{word}");
    let source = move |v, index: usize| {
        let operand = match v {
            Value::Record(i) => program.values().records[i].fields[index].1,
            _ => v,
        };
        value(program, operand)
    };
    // The reservation fits in N, and the verifier selects a contiguous
    // subrange of one node. Adding a relative word index cannot wrap.
    move |step| match (op, step) {
        (Instruction::ReadNode { dst, slot }, ReadValue(j)) => {
            let reg = direct[j].map_or_else(|| raw(j), |index| register(dst + index));
            let slot = register(slot);
            quote!(let #reg = Attempt::read(_tx, #slot + #j)?;)
        }
        (_, CheckRef(i, reference)) => {
            let Argument::TypedArena(len, _) = program.arguments()[i] else {
                unreachable!()
            };
            let word = value(program, reference);
            quote!(if #word > #len {return Err(BodyExit::Failure(Fault::OutOfBounds));})
        }
        (Instruction::ReadNode { .. }, CheckBool(j)) => {
            let word = raw(j);
            quote!(if #word > 1 {return Err(BodyExit::Failure(Fault::OutOfBounds));})
        }
        (Instruction::ReadNode { .. }, CheckSmall(f)) => {
            let word = raw(f.word);
            let max = small_word_mask(f.ty);
            quote!(if #word > #max {return Err(BodyExit::Failure(Fault::OutOfBounds));})
        }
        (Instruction::ReadNode { dst, .. }, Restore(f)) => {
            let reg = register(dst + f.register);
            let low = raw(f.word);
            let high = raw(f.word + 1);
            let decoded = match f.ty {
                Type::Enum(_) => {
                    let ty = rust_type(program, f.ty);
                    let words = (f.word..f.word + f.words()).map(raw);
                    quote!(<#ty as _EnumValue>::decode(&[#(#words),*]).map_err(|_| Fault::OutOfBounds)?)
                }
                Type::Bool => quote!(#low != 0),
                Type::F32 => quote!(primitive::f32::from_bits(#low)),
                Type::F64 => {
                    quote!(primitive::f64::from_bits((#low as primitive::u64) | ((#high as primitive::u64) << 32)))
                }
                ty if ty == Type::I32 || ty.is_small_integer() => {
                    let ty = rust_type(program, ty);
                    quote!(#low as #ty)
                }
                Type::U64 | Type::I64 => {
                    let ty = rust_type(program, f.ty);
                    quote!((#low as #ty) | ((#high as #ty) << 32))
                }
                _ => unreachable!(),
            };
            quote!(let #reg = #decoded;)
        }
        (Instruction::WriteNode { value: v, .. }, Encode(f) | EncodeHigh(f)) => {
            let field = source(v, f.index);
            if let Type::Enum(_) = f.ty {
                let n = f.words();
                let words = (f.word..f.word + n).map(raw);
                return quote!(
                    let [#(#words),*] = {
                        let mut _encoded = [0u32; #n];
                        _EnumValue::encode(#field, &mut _encoded);
                        _encoded
                    };
                );
            }
            let high = matches!(step, EncodeHigh(_));
            let word = raw(f.word + usize::from(high));
            let field = if f.ty.is_float() {
                let ty = rust_type(program, f.ty);
                quote!(#ty::to_bits(#field))
            } else {
                field
            };
            if high {
                quote!(let #word = ((#field) >> 32) as primitive::u32;)
            } else if f.ty.is_small_integer() && f.ty.is_signed() {
                // The storage word contains only the source width's two's complement bits.
                let mask = small_word_mask(f.ty);
                quote!(let #word = ((#field) as primitive::u32) & #mask;)
            } else {
                quote!(let #word = (#field) as primitive::u32;)
            }
        }
        (Instruction::WriteNode { slot, value: v }, WriteValue(j)) => {
            let slot = register(slot);
            let word = match direct[j] {
                Some(index) => source(v, index),
                None => {
                    let name = raw(j);
                    quote!(#name)
                }
            };
            quote!(Attempt::write(_tx, #slot + #j, #word)?;)
        }
        _ => unreachable!("verified value access"),
    }
}

mod pool;
mod segmented;
