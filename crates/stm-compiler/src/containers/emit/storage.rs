//! Storage and recovery for declarative shared state.
use super::*;

fn local_ty(t: Ty, defs: &Definitions) -> TokenStream {
    match t {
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

pub(super) fn emit(m: &Module, rt: &TokenStream) -> TokenStream {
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
    for (field, decl) in store.fields().iter().zip(m.shared.as_ref().unwrap()) {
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
    let constructors = constructors(m, rt, symbols, complete, direct);
    quote! {
        const _: [(); #header] = [(); #rt::segmented::header::WORDS];
        const __FIXED:__c::Layout = __c::Layout::new(#p,#c,#d);
        const __LAYOUT:__c::Layout = __c::Layout::new(#prefix,#capacity,#width);
        const __PER_SEGMENT:__p::u32 = #selected;
        pub const CELLS:__p::usize = __LAYOUT.fixed_words();
        pub const FIXED_CELLS:__p::usize = #fixed_cells;
        pub const SEGMENTS:__p::usize = #segments;
        pub const INITIAL_SEGMENTS:__p::usize = #initial_segments;
        pub const PER_SEGMENT:__p::u32 = #per_segment;
        pub const READ_BOUND:__p::usize = #reads;
        pub const WRITE_BOUND:__p::usize = #writes;
        pub type Context<B,const R:__p::usize=READ_BOUND,const W:__p::usize=WRITE_BOUND>
            = __c::Context<B,R,W>;
        impl<S:__c::Maintain> __Db<S> {
            pub fn rebase(&mut self)->__r<(),#rt::RebaseError>{ self.0.rebase() }
        }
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
        #constructors
    }
}

fn constructors(
    m: &Module,
    rt: &TokenStream,
    symbols: bool,
    complete: bool,
    direct: Option<&Ident>,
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
        return quote! {
            pub type Stm<B>=__Db<#storage>;
            impl<B:#rt::Backend> Stm<B> {
                #new
                pub fn with_initial #generic (initial:Initial,#table)->__c::Result<Self> {
                    __r::Ok(Self(#build,#rt::NoWait))
                }
            }
            impl<B:#rt::Backend,S:__View<Storage=#storage>> __Db<S> {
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
                S::build(__LAYOUT,words,INITIAL_SEGMENTS,self.1,#key).map(|db|__Db(db,#rt::NoWait))
            }
        }
        impl<S:__c::Shared<FIXED_CELLS>,V:__View<Storage=S>> __Db<V> {
            pub fn into_values(self)->__r<Values<S::Values>,S::RecoveryError> {
                self.0.recover().map(Values::__recover)
            }
        }
        impl<S:__c::Shared<FIXED_CELLS>> __Db<S> {
            pub fn management(&self)->S::Management<'_>{self.0.management()}
        }
        impl<S:__c::Resume> __Db<S> {
            pub fn resume_growth(&mut self)->__r<#rt::__core::option::Option<S::Right<'_>>,#rt::RebaseError>{
                self.0.resume_growth()
            }
        }
    }
}
