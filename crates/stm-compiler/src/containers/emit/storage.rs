//! Storage and recovery for declarative shared state.
mod client;

use super::super::Facade;
use super::*;

fn local_ty(t: Ty, defs: &Definitions) -> TokenStream {
    match t {
        Ty::Array(item, n) => {
            let item = local_ty(Ty::Value(item), defs);
            let n = n as usize;
            quote!([#item; #n])
        }
        Ty::Value(Type::Struct(i) | Type::Enum(i)) => {
            let name = ident(defs[i].name());
            quote!(self::#name)
        }
        _ => ty(t, defs),
    }
}

fn view(
    name: &Ident,
    field: stm_ir::containers::Field,
    defs: &Definitions,
    rt: &TokenStream,
) -> TokenStream {
    let base = field.base as usize;
    let layout = if field.shared.unwrap().initial.is_some() {
        quote!(__LAYOUT)
    } else {
        quote!(__FIXED)
    };
    let (item, cursor) = match field.kind {
        Kind::Tree(k, v, ..) => {
            let key = local_ty(k, defs);
            let value = local_ty(v.unwrap_or(Ty::Unit), defs);
            let entries = quote!(__c::entries::<#key,#value>(&self.__image,#layout,#base));
            if v.is_some() {
                (quote!((#key,#value)), entries)
            } else {
                (key, quote!(#entries.map(|(key,())| key)))
            }
        }
        kind => {
            let (t, sequence) = match kind {
                Kind::RingQueue(t, n) | Kind::RingDeque(t, n) => {
                    let n = n as usize;
                    (t, quote!(__c::Sequence::Ring(#n)))
                }
                Kind::VecDeque(t, n) => {
                    let n = n as usize;
                    (t, quote!(__c::Sequence::Blocks(#n)))
                }
                Kind::List(t) => (t, quote!(__c::Sequence::List)),
                _ => unreachable!(),
            };
            let item = local_ty(t, defs);
            (
                item,
                quote!(__c::sequence(&self.__image,#layout,#base,#sequence)),
            )
        }
    };
    quote! {
        pub fn #name(&self) -> impl #rt::__core::iter::ExactSizeIterator<Item=#item> + '_ {
            #cursor
        }
    }
}

pub(super) fn emit(
    m: &Module,
    rt: &TokenStream,
    api: Api,
    parameters: &[Vec<Ident>],
    grouping: Option<bool>,
    local_words: usize,
) -> TokenStream {
    let context = local::context(rt, local_words);
    let store = &m.store;
    let shape = store.shared_layout().unwrap();
    let hosted = shape.growable.is_some();
    let defs = store.definitions();
    let (p, c, d) = shape.fixed;
    let (p, c, d) = (p as usize, c as usize, d as usize);
    let (prefix, capacity, width) = store.layout();
    let (prefix, capacity, width) = (prefix as usize, capacity as usize, width as usize);
    let segments = shape.segments as usize;
    let initial_segments = shape.initial_segments as usize;
    let per_segment = shape.per_segment;
    let selected = if hosted { per_segment } else { shape.fixed.1 };
    let header = stm_ir::SEGMENTED_HEADER_WORDS as usize;
    let fixed_cells = if hosted {
        quote!(__LAYOUT.prefix + #header)
    } else {
        quote!(__FIXED.fixed_words())
    };
    let reads = m
        .transactions
        .iter()
        .map(|t| t.bounds.reads)
        .max()
        .unwrap_or(0) as usize;
    let writes = m
        .transactions
        .iter()
        .map(|t| t.bounds.writes)
        .max()
        .unwrap_or(0) as usize;
    let mut fields = vec![];
    let mut defaults = vec![];
    let mut encode = vec![];
    let mut decode = vec![];
    let mut views = vec![];
    let mut direct = None;
    let mut symbols = m
        .transactions
        .iter()
        .any(|t| t.args.contains(&Ty::SymbolId));
    for (index, (field, decl)) in store
        .fields()
        .iter()
        .zip(m.shared.as_ref().unwrap())
        .enumerate()
    {
        // Roots start at zero. Neither roots nor pools cross the public value ABI.
        match field.kind {
            Kind::Root(_) => continue,
            Kind::Pool(..) => {
                let pool = nodes::pool(store, index);
                encode.push(quote!(#pool.initialize(&mut __words);));
                continue;
            }
            _ => {}
        }
        let name = &decl.name;
        symbols |= matches!(
            field.kind,
            Kind::Value(Ty::SymbolId, _)
                | Kind::RingQueue(Ty::SymbolId, _)
                | Kind::RingDeque(Ty::SymbolId, _)
                | Kind::VecDeque(Ty::SymbolId, _)
                | Kind::List(Ty::SymbolId)
                | Kind::Tree(Ty::SymbolId, ..)
                | Kind::Tree(_, Some(Ty::SymbolId), ..)
        );
        let Kind::Value(t, n) = field.kind else {
            views.push(view(name, *field, defs, rt));
            continue;
        };
        let value = local_ty(t, defs);
        let base = field.base as usize;
        let width = t.words(defs).unwrap() as usize;
        let end = base + field.header as usize;
        if let Some(default) = &decl.default {
            defaults.push(quote!(#name:#default));
        }
        if let Some(n) = n {
            let n = n as usize;
            fields.push(quote!(pub #name:[#value;#n]));
            // A sole u32 array is already the complete fixed image. Every
            // bit pattern is valid and no pool header needs initialization.
            if store.fields().len() == 1 && t == Ty::Value(Type::U32) {
                direct = Some(name);
                decode.push(quote!(#name:__image));
                continue;
            }
            encode.push(quote! {
                for (value,words) in self.#name.iter().zip(__words[#base..#end].chunks_exact_mut(#width)) {
                    if !__c::Codec::valid(value,__symbols) { return __r::Err(__c::Failure::Invalid); }
                    __c::Codec::encode(*value,words);
                }
            });
            decode.push(quote!(#name:#rt::__core::array::from_fn(|i|__c::Image::decode(&__image,#base+i*#width))));
        } else {
            fields.push(quote!(pub #name:#value));
            encode.push(quote! {
                if !__c::Codec::valid(&self.#name,__symbols) { return __r::Err(__c::Failure::Invalid); }
                __c::Codec::encode(self.#name,&mut __words[#base..#end]);
            });
            decode.push(quote!(#name:__c::Image::decode(&__image,#base)));
        }
    }
    let complete = fields.len() == defaults.len();
    let default_impl = complete.then(|| {
        quote! {
            impl #rt::__core::default::Default for Initial {
                fn default()->Self { Self { #(#defaults,)* } }
            }
        }
    });
    let initialize = (c != 0).then(|| {
        quote! {
            __FIXED.initialize(&mut __words[..__FIXED.fixed_words()]);
        }
    });
    let generic = hosted.then(|| quote!(<__I:__c::Image>));
    let param = hosted.then(|| quote!(<__I>));
    let image_type = if hosted {
        quote!(__I)
    } else {
        quote!([__p::u32; FIXED_CELLS])
    };
    let retain = (!views.is_empty()).then(|| quote!(__image:#image_type,));
    let image = (!views.is_empty()).then(|| quote!(__image,));
    let encoder = direct.is_none().then(|| {
        quote! {
            impl Initial {
                fn __encode(&self,__symbols:__p::u64)->__c::Result<[__p::u32;FIXED_CELLS]> {
                    let mut __words = [0;FIXED_CELLS];
                    #initialize
                    #(#encode)*
                    __r::Ok(__words)
                }
            }
        }
    });
    let worker = (!hosted && api != Api::Core).then(|| worker(m, rt, parameters));
    let grouped = grouping.map(|has_pairs| {
        if has_pairs {
            quote!(#rt::__GroupedBackend<__VersionGroups>)
        } else {
            quote!(#rt::__UngroupedBackend)
        }
    });
    let default_layout = match api {
        Api::WorkerWithDefault(facade) if !hosted || facade != Facade::Fixed => {
            let backend = grouped.as_ref().map_or_else(
                || quote!(#rt::__DefaultBackend),
                |backend| quote!(#rt::__select_default_backend!(#backend)),
            );
            let db = if hosted {
                quote!(__Db<__Storage<__SelectedBackend>>)
            } else {
                quote!(Stm<__SelectedBackend>)
            };
            quote! {
                type __SelectedBackend = #backend;
                impl #rt::__DefaultLayout for Initial {
                    type Store = #db;
                }
            }
        }
        _ => TokenStream::new(),
    };
    let client = match api {
        Api::WorkerWithDefault(facade) if facade == Facade::Std || facade == Facade::Alloc => {
            client::emit(
                m,
                rt,
                facade,
                parameters,
                symbols,
                complete,
                grouped.as_ref(),
            )
        }
        _ => TokenStream::new(),
    };
    let constructors = constructors(m, rt, api, symbols, complete, direct, grouped.as_ref());
    quote! {
        const _: [(); #header] = [(); #rt::segmented::header::WORDS];
        const __FIXED:__c::Layout = __c::Layout::new(#p,#c,#d);
        const __LAYOUT:__c::Layout = __c::Layout::new(#prefix,#capacity,#width);
        const __PER_SEGMENT:__p::u32 = #selected;
        pub const CELLS:__p::usize = __LAYOUT.fixed_words();
        pub const FIXED_CELLS:__p::usize = #fixed_cells;
        const _: () = #rt::__core::assert!(
            FIXED_CELLS <= (__p::isize::MAX as __p::usize) / 4,
            "fixed shared image exceeds the target's maximum array size"
        );
        pub const SEGMENTS:__p::usize = #segments;
        pub const INITIAL_SEGMENTS:__p::usize = #initial_segments;
        pub const PER_SEGMENT:__p::u32 = #per_segment;
        pub const READ_BOUND:__p::usize = #reads;
        pub const WRITE_BOUND:__p::usize = #writes;
        #context
        pub struct Initial { #(#fields,)* }
        #default_impl
        #encoder
        pub struct Values #generic { #(#fields,)* #retain }
        impl #generic Values #param {
            fn __recover(__image:#image_type) -> Self {
                Self { #(#decode,)* #image }
            }
            #(#views)*
        }
        #default_layout
        #constructors
        #worker
        #client
    }
}

fn arguments(names: &[Ident]) -> Vec<Ident> {
    // A prelude variant in a parameter pattern would resolve to the
    // constructor. Only these names need a reserved positional alias.
    names
        .iter()
        .enumerate()
        .map(|(i, arg)| match arg.to_string().as_str() {
            "Some" | "None" | "Ok" | "Err" => format_ident!("__a{i}"),
            _ => arg.clone(),
        })
        .collect()
}

fn worker(m: &Module, rt: &TokenStream, parameters: &[Vec<Ident>]) -> TokenStream {
    let defs = m.store.definitions();
    debug_assert_eq!(m.transactions.len(), parameters.len());
    let methods = m.transactions.iter().zip(parameters).map(|(tx, names)| {
        let name = &tx.name;
        let args = arguments(names);
        let inputs = tx.args.iter().map(|&t| local_ty(t, defs));
        let output = local_ty(tx.output, defs);
        let branch = (!tx.branch_writes.is_empty()).then(|| {
            quote! {
                where for<'t> B::Tx<'t,FIXED_CELLS,READ_BOUND,WRITE_BOUND>: #rt::BranchWrites
            }
        });
        quote! {
            #[allow(clippy::too_many_arguments,non_snake_case,bindings_with_variant_name,
                reason="preserve the DSL signature")]
            pub fn #name(&mut self, #(#args: #inputs),*) -> __c::Result<#output> #branch {
                let __call = self::#name::bind(self.db, #(#args),*)?;
                let __policy = self.policy.unwrap_or(
                    #rt::__WORKER_POLICY.with_instruction_budget(self::#name::K)
                );
                __call.run(&mut self.cx, __policy).result
            }
        }
    });
    quote! {
        /// A fixed store and one reusable transaction context.
        pub struct __Worker<'a, B: #rt::Backend> {
            db: &'a Stm<B>,
            cx: Context<B>,
            policy: #rt::__core::option::Option<#rt::Policy>,
        }

        impl<B: #rt::Backend> Stm<B> {
            /// Allow three attempts per request and each transaction's verified instruction bound.
            pub fn worker(&self) -> __Worker<'_, B> {
                __Worker { db: self, cx: Context::new(), policy: #rt::__core::option::Option::None }
            }

            /// Apply both limits of this policy to every transaction on the worker.
            pub fn worker_with(&self, policy: #rt::Policy) -> __Worker<'_, B> {
                __Worker { db: self, cx: Context::new(), policy: #rt::__core::option::Option::Some(policy) }
            }
        }

        impl<B: #rt::Backend> __Worker<'_, B> {
            #(#methods)*
        }
    }
}

fn constructors(
    m: &Module,
    rt: &TokenStream,
    api: Api,
    symbols: bool,
    complete: bool,
    direct: Option<&Ident>,
    grouped: Option<&TokenStream>,
) -> TokenStream {
    let shape = m.store.shared_layout().unwrap();
    let generic = symbols.then(|| quote!(<const __N:__p::usize>));
    let table = symbols.then(|| quote!(__table:&__c::Symbols<'_,__N>));
    let key = if symbols {
        quote!(__table.key())
    } else {
        quote!(0)
    };
    let pass = symbols.then(|| quote!(__table));
    let default = quote!(<Initial as #rt::__core::default::Default>::default());
    let Some((_, _, width)) = shape.growable else {
        let (p, c, d) = shape.fixed;
        let (p, c, d) = (p as usize, c as usize, d as usize);
        let words = match direct {
            Some(name) => quote!(initial.#name),
            None => quote!(initial.__encode(#key)?),
        };
        let (storage, build) = if symbols {
            (
                quote!(__c::Fixed<B,FIXED_CELLS>),
                quote!(__c::Fixed::from_words(__FIXED,#words,#key)),
            )
        } else {
            (
                quote!(__c::Static<B,FIXED_CELLS,#p,#c,#d>),
                quote!(__c::Static::from_words(#words)),
            )
        };
        let new = complete.then(|| {
            quote! {
                pub fn new #generic (#table)->__c::Result<Self> {
                    Self::with_initial(#default,#pass)
                }
            }
        });
        let shortcuts = matches!(api, Api::WorkerWithDefault(_)).then(|| {
            // Cargo can unify the host macro feature independently of this
            // facade. Let the target crate decide whether to expose the API.
            let grouped = grouped.map(|backend| {
                let new = complete.then(|| quote! {
                    /// Construct a fixed store with automatically inferred version groups.
                    pub fn new_grouped #generic (#table) -> __c::Result<Self> {
                        Self::new(#pass)
                    }
                });
                quote! {
                    #rt::__with_version_groups! {
                        impl #rt::__VersionGroupLayout for Initial {
                            type Store = Stm<#backend>;
                        }
                        impl Stm<#backend> {
                            #new
                            /// Initialize a fixed store with automatically inferred version groups.
                            pub fn with_initial_grouped #generic (initial: Initial, #table) -> __c::Result<Self> {
                                Self::with_initial(initial, #pass)
                            }
                        }
                    }
                }
            });
            let db = quote!(Stm<__SelectedBackend>);
            let new = complete.then(|| {
                quote! {
                    pub fn new #generic (#table) -> __c::Result<#db> {
                        Stm::new(#pass)
                    }
                    /// Use one version per word with the configured SS-STM width.
                    pub fn new_ungrouped #generic (#table) -> __c::Result<Stm<#rt::__DefaultBackend>> {
                        Stm::new(#pass)
                    }
                }
            });
            quote! {
                #grouped
                #new
                pub fn with_initial #generic (initial: Initial, #table) -> __c::Result<#db> {
                    Stm::with_initial(initial, #pass)
                }
                /// Initialize a store with one version per word.
                pub fn with_initial_ungrouped #generic (initial: Initial, #table)
                    -> __c::Result<Stm<#rt::__DefaultBackend>>
                {
                    Stm::with_initial(initial, #pass)
                }
            }
        });
        let default_storage = (matches!(api, Api::WorkerWithDefault(Facade::Std | Facade::Alloc)))
            .then(|| {
                quote! {
                    type __Storage<B> = #storage;
                }
            });
        return quote! {
            #default_storage
            pub type Stm<B>=__Db<#storage>;
            #shortcuts
            impl<B:#rt::Backend> Stm<B> {
                #new
                pub fn with_initial #generic (initial:Initial,#table)->__c::Result<Self> {
                    __r::Ok(Self(#build,#rt::NoWait))
                }
            }
            impl<B:#rt::Backend,S:__View<Storage=#storage>> __Database<S> {
                pub fn into_values(self)->Values { Values::__recover(self.0.into_values()) }
            }
        };
    };
    let width = width as usize;
    let new = complete.then(|| {
        quote! {
            pub fn new #generic (self,#table)->__r<__Db<S>,S::InitError> {
                self.with_initial(#default,#pass)
            }
        }
    });
    quote! {
        pub struct Stm<B>(#rt::__core::marker::PhantomData<fn()->B>);
        pub struct __Builder<S,T>(#rt::__core::marker::PhantomData<fn()->S>,T);
        impl<B:#rt::Backend> Stm<B> {
            pub fn hosted<F>(_host:F)->__Builder<F::Store,()>
            where F:__c::Factory<B,FIXED_CELLS,SEGMENTS,PER_SEGMENT,#width>,
                  F::Store:__c::Shared<FIXED_CELLS,Factory=F>
            { __Builder(#rt::__core::marker::PhantomData,()) }
        }
        impl<S:__c::Shared<FIXED_CELLS>,T> __Builder<S,T> {
            pub fn initial_bytes(&self)->#rt::__core::option::Option<__p::u64> {
                S::budget_for(INITIAL_SEGMENTS)
            }
            pub fn maximum_bytes(&self)->#rt::__core::option::Option<__p::u64> {
                S::budget_for(SEGMENTS)
            }
            pub fn growth_bounds(&self)->#rt::__core::option::Option<S::Bounds> {
                S::growth_bounds()
            }
            pub fn trim_bounds(&self,published:__p::usize)->#rt::__core::option::Option<S::Bounds> {
                S::trim_bounds(published)
            }
            pub fn budget(self,bytes:__p::u64)->__Builder<S,__p::u64> {
                __Builder(self.0,bytes)
            }
        }
        impl<S:__c::Shared<FIXED_CELLS>> __Builder<S,__p::u64> {
            #new
            pub fn with_initial #generic (self,initial:Initial,#table)->__r<__Db<S>,S::InitError> {
                let words=initial.__encode(#key).map_err(|_|S::INVALID)?;
                S::build(__LAYOUT,words,INITIAL_SEGMENTS,self.1,#key).map(|db|__Store(db,#rt::NoWait))
            }
        }
        impl<S:__c::Shared<FIXED_CELLS>,V:__View<Storage=S>> __Database<V> {
            pub fn into_values(self)->__r<Values<S::Values>,S::RecoveryError> {
                self.0.recover().map(Values::__recover)
            }
        }
    }
}
