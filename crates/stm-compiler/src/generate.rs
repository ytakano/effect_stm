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
    let mut tokens = input.into_iter();
    let runtime = match tokens.next() {
        Some(TokenTree::Ident(id)) if id == "$crate" => id,
        _ => return Err(Error::new(Span::call_site(), "use stm::stm_module!")),
    };
    let tokens: TokenStream = tokens.collect();
    if crate::containers::has_store(&tokens) {
        return crate::containers::expand(tokens, quote!(#runtime));
    }
    let (module, variants) = match selected {
        Some(policies) => compile_variants(tokens, policies)?,
        None => compile_sets(tokens, &DEFAULT_FIXED, &[PoolPolicy::FreeList.into()])?,
    };
    Ok(emit(&module, &variants, quote!(#runtime)))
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
    emit(module, &[], quote!(::stm))
}

pub(super) fn declaration(def: &stm_ir::TypeDef, runtime: &TokenStream) -> TokenStream {
    let name = Ident::new(def.name(), Span::call_site());
    let fields = |d: &stm_ir::StructDef, public: bool| {
        let visibility = public.then(|| quote!(pub));
        let fields = d.fields.iter().map(|(name, ty)| {
            let name = Ident::new(name, Span::call_site());
            let ty = match ty {
                Type::U32 => quote!(#runtime::__core::primitive::u32),
                Type::I32 => quote!(#runtime::__core::primitive::i32),
                Type::U64 => quote!(#runtime::__core::primitive::u64),
                Type::I64 => quote!(#runtime::__core::primitive::i64),
                Type::Bool => quote!(#runtime::__core::primitive::bool),
                _ => unreachable!(),
            };
            quote!(#visibility #name:#ty,)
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
            #runtime::__core::fmt::Debug, #runtime::__core::cmp::PartialEq, #runtime::__core::cmp::Eq)]
        #declaration
    }
}

fn emit(
    Module { name, transactions }: &Module,
    variants: &[Module],
    runtime: TokenStream,
) -> TokenStream {
    let definitions = transactions.first().map(|tx| tx.program.values());
    let types = definitions
        .into_iter()
        .flat_map(|v| {
            v.definitions
                .iter()
                .enumerate()
                .map(move |(id, def)| (v, id, def))
        })
        .map(|(v, id, def)| {
            if v.definitions.is_node(id) {
                // A type-level witness for reservations. No raw reference ever
                // becomes a public field, transaction argument or return value.
                let name = Ident::new(def.name(), Span::call_site());
                quote!(pub enum #name {})
            } else {
                declaration(def, &runtime)
            }
        });
    let transaction_names = transactions
        .iter()
        .map(|tx| tx.name.to_string())
        .collect::<std::collections::HashSet<_>>();
    let fresh = |base: &str| {
        let mut name = base.to_owned();
        let mut suffix = 0usize;
        while transaction_names.contains(&name)
            || definitions.is_some_and(|v| v.definitions.type_id(&name).is_some())
        {
            name = format!("{base}{suffix}");
            suffix += 1;
        }
        Ident::new(&name, Span::call_site())
    };
    let seal = fresh("__stm_node");
    let node_value = fresh("NodeValue");
    let usize = quote!(#runtime::__core::primitive::usize);
    let segmented = transactions
        .iter()
        .any(|tx| tx.program.arguments().iter().any(|arg| arg.is_segmented()));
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
    let node_types = definitions
        .into_iter()
        .flat_map(|v| {
            let seal = &seal;
            v.definitions
                .iter()
                .enumerate()
                .filter_map(move |(id, def)| {
                    let cells = v.node_cells(id)?;
                    let checks = v.node_fields(v.node_type(id)?)?.filter_map(|f| {
                        let j = f.word;
                        match f.ty {
                            Type::Bool => Some(quote!(&& _words[#j] <= 1)),
                            Type::NodeRef(_) => Some(quote!(&& _words[#j] <= _len)),
                            Type::Enum(id) => {
                                let ty = Ident::new(v.definitions[id].name(), Span::call_site());
                                let end = j + f.words();
                                Some(quote!(&& <#ty as #seal::EnumValue>::decode(&_words[#j..#end]).is_ok()))
                            }
                            _ => None,
                        }
                    });
                    Some((Ident::new(def.name(), Span::call_site()), cells, quote!(#(#checks)*)))
                })
        })
        .map(|(ty, cells, checks)| {
            let storage = segmented.then(|| {
                quote! {
                    impl #runtime::segmented::NodeCells for #ty { const CELLS: #usize = #cells; }
                }
            });
            quote! {
                #storage
                impl #seal::Sealed for #ty {}
                impl #node_value for #ty {
                    const CELLS: #usize = #cells;
                    fn valid(_words: &[#runtime::__core::primitive::u32], _len: #runtime::__core::primitive::u32)
                        -> #runtime::__core::primitive::bool {
                        _words.len() == #cells #checks
                    }
                }
            }
        });
    let transactions = transactions.iter().enumerate().map(|(index, Transaction { name, program })| {
        let api = transaction(program, index, variants, &runtime);
        quote! {
            pub mod #name {
                use #runtime::{Attempt, AttemptState, Backend, Error, Fault, Policy, Report};
                use #runtime::__core::{convert::TryFrom, ops::ControlFlow, primitive, ptr, result::Result::{self, Ok, Err}};
                #[allow(unused_imports)]
                use super::#seal::EnumValue as _EnumValue;
                #api
            }
        }
    });
    // Keep the outer scope free of imports that could collide with a
    // transaction name, including primitive names and runtime aliases.
    let u32 = quote!(#runtime::__core::primitive::u32);
    let result = quote!(#runtime::__core::result::Result);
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
            }
            #[doc(hidden)]
            pub trait #node_value: #seal::Sealed {
                const CELLS: #usize;
                fn valid(words: &[#u32], len: #u32) -> #runtime::__core::primitive::bool;
            }
            #(#node_types)*
            // Keep the backend layout for benchmark address checks.
            #[repr(C)]
            pub struct Stm<B: #runtime::Backend, const N: #usize, P=()> {
                store: B::Store<{ N }>,
                reservation:P,
            }

            pub struct TVar<'s, B: #runtime::Backend, const N: #usize> {
                owner: &'s B::Store<{ N }>,
                slot: #usize,
            }

            pub struct TArray<'s, B: #runtime::Backend, const N: #usize, const L: #u32> {
                owner: &'s B::Store<{ N }>,
                slot: #usize,
            }

            pub struct TArena<'s,B:#runtime::Backend,const N:#usize,const L:#u32,T=#u32> {
                owner: &'s B::Store<{ N }>,
                slot:#usize,
                record: #runtime::__core::marker::PhantomData<T>,
            }

            pub struct TPool<'s,B:#runtime::Backend,const N:#usize,const L:#u32,P,T=#u32> {
                owner:&'s Stm<B,{N},P>,
                slot:#usize,
                worker:#usize,
                record:#runtime::__core::marker::PhantomData<T>,
            }

            pub struct Context<B: #runtime::Backend, const R: #usize, const W: #usize> {
                scratch: B::Scratch<{ R }, { W }>,
            }

            impl<B: #runtime::Backend, const N: #usize> Stm<B, { N }> {
                pub fn new(initial: [#u32; N]) -> Self {
                    Self { store: B::init(initial),reservation:() }
                }

                pub fn with_typed_arena<const L:#u32,T:#node_value>(base:#usize)
                    -> #result<Stm<B,{N},#runtime::TypedArena<{L},T>>,#runtime::Error>
                {
                    let reservation = #runtime::TypedArena::<{L},T>::reserve(base,N,<T as #node_value>::CELLS)?;
                    #result::Ok(Stm { store:B::init([0u32;N]),reservation })
                }

                /// Import a complete initial image, validating every arena reference
                /// and encoded value before handing ownership to the backend.
                pub fn with_typed_arena_initial<const L:#u32,T:#node_value>(base:#usize, initial:[#u32;N])
                    -> #result<Stm<B,{N},#runtime::TypedArena<{L},T>>,#runtime::Error>
                {
                    use #runtime::__core::iter::Iterator as _;
                    let width = <T as #node_value>::CELLS;
                    let reservation = #runtime::TypedArena::<{L},T>::reserve(base,N,width)?;
                    // The checked reservation covers the root and all L nodes.
                    if initial[base] > L || !initial[base+1..].chunks_exact(width)
                        .take(L as #usize).all(|words| <T as #node_value>::valid(words,L)) {
                        return #result::Err(#runtime::Error::OutOfBounds);
                    }
                    #result::Ok(Stm { store:B::init(initial),reservation })
                }

                pub fn with_pool<const L:#u32,M:#runtime::PoolPolicy>(base:#usize)
                    ->#result<Stm<B,{N},#runtime::Pool<{L},M>>,#runtime::Error>
                {
                    let mut initial=[0u32;N];
                    let reservation=#runtime::Pool::<{L},M>::initialize(&mut initial,base)?;
                    #result::Ok(Stm{store:B::init(initial),reservation})
                }

                pub fn with_typed_pool<const L:#u32,T:#node_value,M:#runtime::PoolPolicy>(base:#usize)
                    ->#result<Stm<B,{N},#runtime::TypedPool<{L},T,M>>,#runtime::Error>
                {
                    let mut initial=[0u32;N];
                    let reservation=#runtime::TypedPool::<{L},T,M>::initialize_with_cells(
                        &mut initial,base,<T as #node_value>::CELLS
                    )?;
                    #result::Ok(Stm{store:B::init(initial),reservation})
                }
            }

            impl<B:#runtime::Backend,const N:#usize,const L:#u32,T:#node_value>
                Stm<B,{N},#runtime::TypedArena<{L},T>>
            {
                pub fn typed_arena(&self) -> #result<TArena<'_,B,{N},{L},T>,#runtime::Error> {
                    #result::Ok(TArena {
                        owner:&self.store,slot:self.reservation.base(),
                        record:#runtime::__core::marker::PhantomData,
                    })
                }
            }

            impl<B:#runtime::Backend,const N:#usize,const L:#u32,M:#runtime::PoolPolicy,T>
                Stm<B,{N},#runtime::Pool<{L},M,T>>
            {
                pub fn pool_for_worker(&self,worker:#usize)
                    ->#result<TPool<'_,B,{N},{L},#runtime::Pool<{L},M,T>,T>,#runtime::Error>
                {
                    #result::Ok(TPool{owner:self,slot:self.reservation.base(),worker,record:#runtime::__core::marker::PhantomData})
                }
            }

            impl<B:#runtime::Backend,const N:#usize,P:#runtime::Reservation> Stm<B,{N},P> {
                fn check_region(&self,base:#usize,len:#usize)->#result<(),#runtime::Error> {
                    let end=base.checked_add(len).ok_or(#runtime::Error::OutOfBounds)?;
                    if len==0 || end>N || #runtime::Reservation::overlaps(&self.reservation,base,end) {
                        return #result::Err(#runtime::Error::OutOfBounds);
                    }
                    #result::Ok(())
                }

                pub fn tvar(&self, slot: #usize) -> #result<TVar<'_,B,{N}>, #runtime::Error> {
                    self.check_region(slot,1)?;
                    #result::Ok(TVar { owner: &self.store, slot })
                }

                pub fn array<const L: #u32>(&self, base: #usize) -> #result<TArray<'_,B,{N},{L}>, #runtime::Error> {
                    let len = <#usize as #runtime::__core::convert::TryFrom<#u32>>::try_from(L)
                        .map_err(|_| #runtime::Error::OutOfBounds)?;
                    self.check_region(base,len)?;
                    #result::Ok(TArray { owner: &self.store, slot:base })
                }

                pub fn arena<const L:#u32>(&self,base:#usize)
                    -> #result<TArena<'_,B,{N},{L}>,#runtime::Error>
                {
                    let invalid=#runtime::Error::OutOfBounds;
                    if L==0 {return #result::Err(invalid);}
                    let len=<#usize as #runtime::__core::convert::TryFrom<#u32>>::try_from(L)
                        .map_err(|_|invalid)?;
                    let size=len.checked_add(1).ok_or(invalid)?;
                    self.check_region(base,size)?;
                    #result::Ok(TArena{owner: &self.store,slot:base,record:#runtime::__core::marker::PhantomData})
                }

                pub fn into_values(self) -> [#u32; N] {
                    B::into_values(self.store)
                }

                fn begin<'a, const R: #usize, const W: #usize>(
                    &'a self, cx: &'a mut Context<B, { R }, { W }>,
                ) -> #result<B::Tx<'a, { N }, { R }, { W }>, #runtime::Fault> {
                    B::begin(&self.store, &mut cx.scratch)
                }
            }

            impl<B: #runtime::Rebase, const N: #usize, P> Stm<B, { N }, P> {
                /// Reset version metadata after all requests have ended.
                /// On success acquire new handles and bind new calls.
                /// On error the store is unchanged and must stay offline.
                pub fn rebase(&mut self) -> #result<(), #runtime::RebaseError> {
                    <B as #runtime::Rebase>::rebase::<{ N }>(&mut self.store)
                }
            }

            impl<B: #runtime::Backend, const R: #usize, const W: #usize> Context<B, { R }, { W }> {
                pub fn new() -> Self {
                    Self { scratch: B::scratch() }
                }

                pub fn take_counters(&mut self) -> #runtime::__core::option::Option<#runtime::Counters> {
                    B::take_counters(&mut self.scratch)
                }
            }

            #(#transactions)*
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
        Type::Bool => quote!(primitive::bool),
        Type::I32 => quote!(primitive::i32),
        Type::U64 => quote!(primitive::u64),
        Type::I64 => quote!(primitive::i64),
        Type::U32 | Type::Ref(_) => quote!(primitive::u32),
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
    runtime: &TokenStream,
) -> TokenStream {
    let pool = pool_argument(program);
    if let Some(arg @ Argument::SegmentedPool(..)) = pool {
        return segmented::transaction(program, arg, index, variants, runtime);
    }
    let (param, reservation, owner, borrow) = if pool.is_some() {
        (
            quote!(, P),
            quote!(P),
            quote!(super::Stm<B,{N},P>),
            quote!(db),
        )
    } else {
        let reservation = program
            .arguments()
            .iter()
            .find_map(|arg| {
                if let Argument::TypedArena(len, id) = arg {
                    let ty = rust_type(program, Type::Struct(*id));
                    Some(quote!(#runtime::TypedArena<#len,#ty>))
                } else {
                    None
                }
            })
            .unwrap_or_else(|| quote!(impl #runtime::Reservation));
        (
            quote!(),
            reservation,
            quote!(B::Store<{ N }>),
            quote!(&db.store),
        )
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
            Argument::Cell
            | Argument::Array(_)
            | Argument::Arena(..)
            | Argument::TypedArena(..)
            | Argument::TypedPool(..)
            | Argument::Pool(..) => {
                fields.extend(quote!(#arg: primitive::usize,));
                if let Argument::Pool(len) | Argument::TypedPool(len, _) = kind {
                    let record = kind.node_id().map(|id| {
                        let ty = rust_type(program, Type::Struct(id));
                        quote!(,#ty)
                    });
                    let worker = format_ident!("_worker{i}");
                    fields.extend(quote!(#worker:primitive::usize,));
                    params.extend(quote!(#arg:super::TPool<'s,B,{N},#len,P #record>,));
                    bindings.extend(quote!(#worker:#arg.worker,));
                } else if let Argument::Arena(len) = kind {
                    params.extend(quote!(#arg: super::TArena<'s,B,{N},#len>,));
                } else if let Argument::TypedArena(len, id) = kind {
                    let ty = rust_type(program, Type::Struct(*id));
                    params.extend(quote!(#arg: super::TArena<'s,B,{N},#len,#ty>,));
                } else if let Argument::Array(len) = kind {
                    params.extend(quote!(#arg: super::TArray<'s,B,{N},#len>,));
                } else {
                    params.extend(quote!(#arg: super::TVar<'s,B,{N}>,));
                }
                let identity = if kind.is_pool() {
                    quote!(db)
                } else {
                    // The SPI requires the store to have nonzero size.
                    quote!(&db.store)
                };
                checks.extend(quote! {
                    if !ptr::eq(#identity, #arg.owner) {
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
    quote! {
        #constants
        pub struct Bounds<M>(#runtime::__core::marker::PhantomData<M>);
        #implementations

        pub struct Call<'s, B: Backend, const N: primitive::usize #param> {
            db: &'s #owner,
            #fields
        }

        #bind_lint
        pub fn bind<'s, B: Backend, const N: primitive::usize #param>(
            db: &'s super::Stm<B, { N }, #reservation>, #params
        ) -> Result<Call<'s, B, { N } #param>, Error> {
            #checks
            Ok(Call { db: #borrow, #bindings })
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
    match program.pool_policy() {
        PoolPolicy::Indexed => quote!(#runtime::Indexed),
        PoolPolicy::FreeList => quote!(#runtime::FreeList),
        PoolPolicy::Bitmap => quote!(#runtime::Bitmap),
        PoolPolicy::HierarchicalBitmap => quote!(#runtime::HierarchicalBitmap),
        PoolPolicy::WorkerFreeList(s) => quote!(#runtime::WorkerFreeList<#s>),
    }
}

fn specialization(program: &VerifiedProgram, runtime: &TokenStream) -> TokenStream {
    let policy = policy_type(program, runtime);
    let (bound_type, specialization, begin) = if let Some(arg) = pool_argument(program) {
        let reservation = match arg {
            Argument::Pool(len) => quote!(#runtime::Pool<#len,#policy>),
            Argument::TypedPool(len, id) => {
                let ty = rust_type(program, Type::Struct(id));
                quote!(#runtime::TypedPool<#len,#ty,#policy>)
            }
            _ => unreachable!(),
        };
        (
            quote!(impl Bounds<#policy>),
            quote!(, #reservation),
            quote!(self.db.begin(cx)),
        )
    } else {
        (
            quote!(impl<M> Bounds<M>),
            quote!(),
            quote!(B::begin::<{ N }, { R }, { W }>(self.db, &mut cx.scratch)),
        )
    };
    let k = program.longest_path() as u32;
    let constants = bounds(program);
    let result = rust_type(program, program.result_type());
    let body = body(program);
    quote! {
        #bound_type { #constants }
        impl<B: Backend, const N: primitive::usize> Call<'_, B, { N } #specialization> {
            pub fn run<const R: primitive::usize, const W: primitive::usize>(
                self, cx: &mut super::Context<B, { R }, { W }>, policy: Policy,
            ) -> Report<#result> {
                if policy.instruction_budget() >= #k {
                    self.run_inner::<false, { R }, { W }>(cx, policy)
                } else {
                    self.run_inner::<true, { R }, { W }>(cx, policy)
                }
            }

            fn run_inner<const METERED: primitive::bool, const R: primitive::usize, const W: primitive::usize>(
                self, cx: &mut super::Context<B, { R }, { W }>, policy: Policy,
            ) -> Report<#result> {
                let mut state = policy.start();
                loop {
                    let outcome = match #begin {
                        Err(fault) => Err(fault),
                        Ok(mut tx) => match self.body::<{ METERED }>(&mut tx, &mut state) {
                            Ok(value) => Attempt::commit(tx).map(|()| value),
                            Err(fault) => {
                                Attempt::abort(tx);
                                Err(fault)
                            }
                        },
                    };
                    match state.finish(outcome) {
                        ControlFlow::Break(report) => return report,
                        ControlFlow::Continue(next) => state = next,
                    }
                }
            }

            #[inline]
            fn body<const METERED: primitive::bool>(
                &self, _tx: &mut impl Attempt, state: &mut AttemptState,
            ) -> Result<#result, Fault> {
                #body
            }
        }
    }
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
            let def = program.values().definitions.structure(record.id).unwrap();
            let ty = rust_type(program, Type::Struct(record.id));
            let fields = record.fields.iter().map(|&(j, v)| {
                let name = Ident::new(&def.fields[j].0, Span::call_site());
                let operand = value(program, v);
                quote!(#name:#operand,)
            });
            quote!(#ty { #(#fields)* })
        }
        Value::Constant(n) => quote!(#n),
        Value::I32(n) => quote!(#n),
        Value::U64(n) => quote!(#n),
        Value::I64(n) => quote!(#n),
        Value::Bool(b) => quote!(#b),
        Value::Scalar(i) => {
            let arg = argument(i);
            quote!(self.#arg)
        }
        Value::Register(i) => TokenTree::Ident(register(i)).into(),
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

fn expression(program: &VerifiedProgram, expr: Expression, ty: &TokenStream) -> TokenStream {
    let value = |v| value(program, v);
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
                if index>=#len {return Err(Fault::OutOfBounds);}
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
            let Argument::Array(len) = program.arguments()[i] else {
                unreachable!()
            };
            let arg = argument(i);
            let index = value(index);
            quote!({
                let index = #index;
                if index >= #len {return Err(Fault::OutOfBounds);}
                let offset = <primitive::usize as TryFrom<primitive::u32>>::try_from(index)
                    .map_err(|_| Fault::OutOfBounds)?;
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
                    if code>#len {return Err(Fault::OutOfBounds);}
                    code
                })
            } else {
                quote!(Attempt::read(_tx,#reg)?)
            }
        }
        Expression::SameAt(a, b) => {
            let (a, b) = (location(a), location(b));
            quote!(#a == #b)
        }
        Expression::Read(i) => {
            let arg = argument(i);
            quote!(Attempt::read(_tx, self.#arg)?)
        }
        Expression::SameSlot(a, b) => {
            let (a, b) = (argument(a), argument(b));
            quote!(self.#a == self.#b)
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
        Expression::Less(a, b) => {
            let (a, b) = (value(a), value(b));
            quote!(#a < #b)
        }
        Expression::Equal(a, b) => {
            let (a, b) = (value(a), value(b));
            quote!(#a == #b)
        }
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
fn body(program: &VerifiedProgram) -> TokenStream {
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
    let mut code = TokenStream::new();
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
        code.extend(quote!(if METERED {
            state.charge()?;
        }));
        match op {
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
                let expr = expression(program, expr, &ty);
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
                code.extend(quote!(if !#v { return Err(Fault::WouldBlock); }));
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
                code.extend(quote!(return Err(Fault::Aborted(#v));));
            }
            Instruction::Retry => code.extend(quote!(return Err(Fault::WouldBlock);)),
        }
    }
    code
}

fn node_offset(program: &VerifiedProgram, i: usize, field: Option<u8>) -> usize {
    program.arguments()[i]
        .node_offset(field, program.values())
        .unwrap()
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
            .node_type(field, program.values())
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
            quote!(if #word > #len {return Err(Fault::OutOfBounds);})
        }
        (Instruction::ReadNode { .. }, CheckBool(j)) => {
            let word = raw(j);
            quote!(if #word > 1 {return Err(Fault::OutOfBounds);})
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
                Type::I32 => quote!(#low as primitive::i32),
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
            if high {
                quote!(let #word = ((#field) >> 32) as primitive::u32;)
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
