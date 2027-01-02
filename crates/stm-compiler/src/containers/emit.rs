//! Generate only fixed calls selected by checked instruction variants.
mod dispatch;
#[cfg(feature = "version-groups")]
mod groups;
mod local;
mod logs;
mod nodes;
mod storage;
use super::{
    Api, Binary, CheckedModule, Kind, Method, Module, Operation, Step, Store, Transaction, Ty,
};
use crate::generate::WordAccess;
use proc_macro2::{Ident, Span, TokenStream};
use quote::{format_ident, quote};
use stm_ir::{Definitions, Type, TypeDef, containers::scalar_words};

fn ident(name: &str) -> Ident {
    Ident::new(name, Span::call_site())
}

fn ty(t: Ty, defs: &Definitions) -> TokenStream {
    match t {
        Ty::Array(item, n) => {
            let item = ty(Ty::Value(item), defs);
            let n = n as usize;
            quote!([#item; #n])
        }
        Ty::Value(t) if t.is_scalar() => {
            let name = crate::generate::scalar_ident(t);
            quote!(__p::#name)
        }
        Ty::Ref(_) | Ty::Value(Type::NodeRef(_)) => quote!(__p::u32),
        Ty::SymbolId => quote!(__c::SymbolId),
        Ty::FixedStr(n) => {
            let n = n as usize;
            quote!(__c::FixedStr<#n>)
        }
        Ty::Value(Type::Struct(i) | Type::Enum(i)) | Ty::Node(_, i) => {
            let name = ident(defs[i].name());
            quote!(super::#name)
        }
        Ty::Unit => quote!(()),
        _ => unreachable!(),
    }
}

fn codec(i: usize, defs: &Definitions, rt: &TokenStream) -> TokenStream {
    let def = &defs[i];
    let name = ident(def.name());
    if defs.has_refs(i) {
        return nodes::record(i, defs, rt);
    }
    let decl = crate::generate::declaration(defs, i, rt);
    let words = Ty::Value(match def {
        TypeDef::Struct(_) => Type::Struct(i),
        TypeDef::Enum(_) => Type::Enum(i),
    })
    .words(defs)
    .unwrap() as usize;
    let methods = codec_methods(i, defs, words);
    quote! {
        #decl
        impl __c::Codec for #name {
            const WORDS:__p::usize=#words;
            #methods
        }
    }
}

// Node reservations use the same representation through a private trait.
// Only the store DSL exposes Codec implementations for its generated types.
pub(crate) fn codec_methods(i: usize, defs: &Definitions, words: usize) -> TokenStream {
    let (t, variants) = match &defs[i] {
        TypeDef::Struct(s) => (Type::Struct(i), std::slice::from_ref(s)),
        TypeDef::Enum(e) => (Type::Enum(i), e.variants.as_slice()),
    };
    let tagged = matches!(t, Type::Enum(_));
    let mut enc = vec![];
    let mut dec = vec![];
    for (tag, v) in variants.iter().enumerate() {
        let tag = tag as u32;
        let variant = ident(&v.name);
        let constructor = if tagged {
            quote!(Self::#variant)
        } else {
            quote!(Self)
        };
        let mut offset = usize::from(tagged);
        let mut bindings = vec![];
        let mut reads = vec![];
        let mut writes = vec![];
        for (j, (field, t)) in v.fields.iter().enumerate() {
            let f = ident(field);
            let local = format_ident!("__field{j}");
            let start = offset;
            offset += scalar_words(*t) as usize;
            let ty = ty(Ty::Value(*t), defs);
            bindings.push(quote!(#f:#local));
            writes.push(quote!(__c::Codec::encode(#local,&mut __out[#start..#offset]);));
            reads.push(quote!(#f:<#ty as __c::Codec>::decode(&__input[#start..#offset])?));
        }
        let store_tag = tagged.then(|| quote!(__out[0]=#tag;));
        let check_padding = (offset < words).then(|| {
            quote! {
                if __input[#offset..].iter().any(|&w|w!=0) {return __r::Err(__c::Failure::Invalid);}
            }
        });
        let padding = (offset < words).then(|| quote!(__out[#offset..].fill(0);));
        enc.push(quote!(#constructor {#(#bindings),*} => {#store_tag #(#writes)* #padding}));
        let decode = quote!({#check_padding __r::Ok(#constructor {#(#reads),*})});
        dec.push(if tagged {
            quote!(#tag=>#decode,)
        } else {
            decode
        });
    }
    let decode = if tagged {
        quote!(match __input[0]{#(#dec)* _=>__r::Err(__c::Failure::Invalid)})
    } else {
        quote!(#(#dec)*)
    };
    quote! {
        fn encode(self,__out:&mut [__p::u32]) {
            if __out.len()!=#words {return;}
            match self {#(#enc),*}
        }
        fn decode(__input:&[__p::u32])->__c::Result<Self>{
            if __input.len()!=#words {return __r::Err(__c::Failure::Invalid);}
            #decode
        }
    }
}

pub(super) fn module(mut checked: CheckedModule, rt: TokenStream, api: Api) -> TokenStream {
    let m = &checked.module;
    let name = &m.name;
    let defs = m.store.definitions();
    let codecs = (0..defs.len()).map(|i| codec(i, defs, &rt));
    let header = stm_ir::SEGMENTED_HEADER_WORDS as usize;
    let (p, n, d) = m.store.layout();
    let (p, n, d) = (p as usize, n as usize, d as usize);
    let shared = m.shared.is_some();
    let local_words = m
        .transactions
        .iter()
        .map(|tx| tx.local_words as usize)
        .max()
        .unwrap_or(0);
    let txs = m
        .transactions
        .iter()
        .zip(checked.arithmetic)
        .map(|(tx, arithmetic)| {
            transaction(tx, &m.store, &rt, arithmetic, shared, local_words != 0)
        })
        .collect::<TokenStream>();
    let controls = crate::generate::waiter_controls(&rt, quote!(self.1));
    let rebase = crate::generate::rebase_method(
        &rt,
        quote!(self.1),
        quote!(__c::Maintain::rebase(&mut self.0)),
    );
    let management = crate::generate::waiting_management(&rt, quote!(self.1), quote!(self.0));
    // Keep bind's single type parameter, including explicit storage types.
    // Only a generated constructor pairs the storage with its notification policy.
    let database = quote! {
        #[doc(hidden)]
        pub trait __View {
            type Storage: __c::Storage;
            type Hook;
        }
        impl<S:__c::Storage> __View for S {
            type Storage=S;
            type Hook=#rt::NoWait;
        }
        #[doc(hidden)]
        pub struct __Waiting<S,P,const Q:__p::usize>(#rt::__core::marker::PhantomData<(S,P)>);
        impl<S:__c::Storage,P:#rt::spi::WaitPort<{Q}>,const Q:__p::usize> __View for __Waiting<S,P,{Q}> {
            type Storage=S;
            type Hook=#rt::WaitRegistry<P,{Q}>;
        }
        #[doc(hidden)]
        pub struct __Store<S:__View,H>(S::Storage,H);
        pub type __Db<S>=__Store<S,#rt::NoWait>;
        #[doc(hidden)]
        pub type __Database<S>=__Store<S,<S as __View>::Hook>;
        impl<S:__c::Storage> __Db<S> {
            /// Attach a dedicated port. Panics if its storage is invalid or busy.
            pub fn with_waiters<const Q:__p::usize,P:#rt::spi::WaitPort<{Q}>>(
                self,port:P
            ) -> __Database<__Waiting<S,P,{Q}>> {
                self.try_with_waiters(port).expect("invalid or busy wait port")
            }
            /// Consume this store and attach a port with preallocated storage.
            pub fn try_with_waiters<const Q:__p::usize,P:#rt::spi::WaitPort<{Q}>>(
                self,port:P
            ) -> #rt::__core::result::Result<__Database<__Waiting<S,P,{Q}>>, #rt::WaitInitError> {
                #rt::__core::result::Result::Ok(__Store(self.0,#rt::WaitRegistry::try_with_cells(port, S::FIXED_CELLS)?))
            }
        }
        impl<S:__c::Storage,const __Q:__p::usize,__Port:#rt::spi::WaitPort<{__Q}>>
            __Database<__Waiting<S,__Port,{__Q}>> {
            #controls
            #management
        }
        impl<S:__View> __Database<S> where S::Storage:__c::Maintain,S::Hook:#rt::Notify {
            #rebase
        }
        impl<S:__c::Managed> __Db<S> {
            pub fn management(&self)->S::Management<'_>{self.0.management()}
        }
        impl<S:__c::Resume> __Db<S>{
            pub fn resume_growth(&mut self)->#rt::retry::ResumeResult<S::Right<'_>>{
                self.0.resume_growth()
            }
        }
    };
    if m.shared.is_some() {
        #[cfg(feature = "version-groups")]
        let (groups, grouping) = {
            let (marker, has_pairs) = groups::emit(m, &rt);
            (marker, Some(has_pairs))
        };
        #[cfg(not(feature = "version-groups"))]
        let (groups, grouping) = (TokenStream::new(), None);
        // A parameter pattern named LOCAL_WORDS would match the generated
        // constant. Keep existing worker signatures when it is absent.
        if local_words != 0 {
            for arg in checked.parameter_names.iter_mut().flatten() {
                if arg == "LOCAL_WORDS" {
                    *arg = ident("__local_words");
                }
            }
        }
        let dispatch = dispatch::store(m, &rt, api);
        let api = storage::emit(m, &rt, api, &checked.parameter_names, grouping, local_words);
        return quote! {
            pub mod #name {
                use #rt::containers as __c;
                use #rt::__core::iter::Iterator as _;
                use #rt::__core::{primitive as __p,result::Result as __r};
                pub use __c::{SymbolId,FixedStr};
                #(#codecs)*
                #database
                #api
                #groups
                #dispatch
                #txs
            }
        };
    }
    quote! {
        pub mod #name {
            use #rt::containers as __c;
            use #rt::__core::iter::Iterator as _;
            use #rt::__core::{primitive as __p,result::Result as __r};
            pub use __c::{Context,SymbolId,FixedStr};
            #(#codecs)*
            const _: [(); #header] = [(); #rt::segmented::header::WORDS];
            const __LAYOUT:__c::Layout=__c::Layout::new(#p,#n,#d);
            const __TOTAL:__p::usize=__LAYOUT.words();
            #database
            pub type Stm<B>=__Db<__c::Fixed<B,__TOTAL>>;
            impl<B:#rt::Backend> #rt::__core::default::Default for Stm<B> {
                fn default()->Self{Self::new()}
            }
            impl<B:#rt::Backend> Stm<B> {
                pub fn new()->Self {Self(__c::Fixed::new(__LAYOUT),#rt::NoWait)}
                pub fn with_symbols<const N:__p::usize>(table:&__c::Symbols<'_,N>)->Self{
                    Self(__c::Fixed::new(__LAYOUT).with_symbols(table.key()),#rt::NoWait)
                }
                pub fn segmented<const S:__p::usize,const L:__p::u32,F>(
                    _host:F,published:__p::usize,budget:__p::u64,
                )->__c::Result<__Db<F::Store>>
                where F:__c::Factory<B,{#p+#header},S,L,#d> {
                    __r::Ok(__Store(<F::Store as __c::Managed>::empty(__LAYOUT,published,budget,0)?,#rt::NoWait))
                }
                pub fn segmented_with_symbols<const S:__p::usize,const L:__p::u32,F,const N:__p::usize>(
                    _host:F,published:__p::usize,budget:__p::u64,table:&__c::Symbols<'_,N>,
                )->__c::Result<__Db<F::Store>>
                where F:__c::Factory<B,{#p+#header},S,L,#d> {
                    __r::Ok(__Store(<F::Store as __c::Managed>::empty(__LAYOUT,published,budget,table.key())?,#rt::NoWait))
                }
            }
            #txs
        }
    }
}

fn container(store: &Store, field: usize) -> TokenStream {
    let field = store.fields()[field];
    let base = field.base as usize;
    let value = |t| ty(t, store.definitions());
    let limit = field.shared.filter(|_| field.node != 0).map(|d| {
        let n = d.capacity;
        quote!(,#n)
    });
    match field.kind {
        Kind::RingQueue(t, c) | Kind::RingDeque(t, c) | Kind::VecDeque(t, c) => {
            let name = if matches!(field.kind, Kind::VecDeque(..)) {
                quote!(Deque)
            } else {
                quote!(Ring)
            };
            let buffer = t.array_words(store.definitions()).map(|n| n as usize);
            let params = if let Some(index) = field.index_capacity() {
                let index = index as usize;
                let buffer = buffer.unwrap_or(64);
                quote!(,#buffer,#index)
            } else {
                buffer.map(|n| quote!(,#n)).unwrap_or_default()
            };
            let t = value(t);
            let c = c as usize;
            quote!(__c::#name::<#t,#c #limit #params>::new(#base))
        }
        Kind::List(t) => {
            let t = value(t);
            quote!(__c::List::<#t #limit>::new(#base))
        }
        Kind::Tree(k, v, f, h) => {
            let (k, v, f, h) = (
                value(k),
                value(v.unwrap_or(Ty::Unit)),
                f as usize,
                h as usize,
            );
            quote!(__c::Tree::<#k,#v,#f,#h #limit>::new(#base))
        }
        Kind::Var | Kind::Value(..) | Kind::Pool(..) | Kind::Root(_) => unreachable!(),
    }
}

fn reg(i: usize) -> Ident {
    format_ident!("_r{i}")
}
fn arg(i: usize) -> Ident {
    format_ident!("_a{i}")
}

fn select(store: &Store, field: usize) -> TokenStream {
    if !store
        .shared_layout()
        .is_some_and(|plan| plan.growable.is_some())
    {
        return TokenStream::new();
    }
    if store.fields()[field].shared.unwrap().initial.is_some() {
        quote!(tx.select(super::__LAYOUT,super::__PER_SEGMENT);)
    } else {
        quote!(tx.select(super::__FIXED,super::__FIXED.capacity as __p::u32);)
    }
}

fn value_location(store: &Store, op: Operation) -> (usize, Ty) {
    let field = store.fields()[op.field];
    let Kind::Value(item, _) = field.kind else {
        unreachable!()
    };
    let defs = store.definitions();
    let (offset, target) = match op.method {
        Method::ReadField(i) | Method::WriteField(i) => {
            let Ty::Value(Type::Struct(id)) = item else {
                unreachable!()
            };
            let fields = &defs.structure(id).unwrap().fields;
            let offset = fields[..i]
                .iter()
                .map(|(_, t)| scalar_words(*t) as usize)
                .sum::<usize>();
            (offset, Ty::Value(fields[i].1))
        }
        _ => (0, item),
    };
    (field.base as usize + offset, target)
}

fn value_access(
    store: &Store,
    op: Operation,
    args: &[TokenStream],
    access: WordAccess,
) -> TokenStream {
    let Kind::Value(item, count) = store.fields()[op.field].kind else {
        unreachable!()
    };
    let defs = store.definitions();
    let width = item.words(defs).unwrap() as usize;
    let (base, target) = value_location(store, op);
    let slot = if count.is_some() {
        let r = &args[0];
        quote!(#base + (#r as __p::usize) * #width)
    } else {
        quote!(#base)
    };
    let t = ty(target, defs);
    if matches!(op.method, Method::Write | Method::WriteField(_)) {
        let value = args.last().unwrap();
        if target == super::WORD {
            let write = access.write();
            quote!(tx.#write(#slot,#value)?)
        } else {
            let high = (target == Ty::Value(Type::F64)).then(|| quote!(tx.tick()?;));
            quote!({#high tx.store::<#t>(#slot,#value)?})
        }
    } else if target == super::WORD {
        let read = access.read();
        quote!(tx.#read(#slot)?)
    } else {
        quote!(tx.load::<#t>(#slot)?)
    }
}

fn call(
    store: &Store,
    op: Operation,
    operands: &[usize],
    access: WordAccess,
    rt: &TokenStream,
) -> TokenStream {
    use Method::*;
    let mut args = operands
        .iter()
        .map(|&r| {
            let id = reg(r);
            quote!(#id)
        })
        .collect::<Vec<_>>();
    let field = store.fields()[op.field];
    let base = field.base as usize;
    if matches!(field.kind, Kind::Value(..)) {
        return value_access(store, op, &args, access);
    }
    if matches!(field.kind, Kind::Pool(..) | Kind::Root(_)) {
        return nodes::call(store, op, &args);
    }
    let region = select(store, op.field);
    let method = ident(match op.method {
        DequeRead { inner, .. } | DequeWrite { inner, .. } => {
            let (target, stride, offset) = store.deque_target(op).unwrap();
            let offset = offset as usize;
            let src = container(store, op.field);
            let outer = &args[0];
            let inner = if inner {
                let Kind::RingDeque(Ty::Array(_, len), _) = field.shared.unwrap().kind else {
                    unreachable!()
                };
                let index = &args[1];
                let len = len as usize;
                let stride = stride as usize;
                quote!(#rt::__core::option::Option::Some((#index,#len,#stride)))
            } else {
                quote!(#rt::__core::option::Option::None)
            };
            let write = matches!(op.method, DequeWrite { .. });
            let method = if target == super::WORD {
                let method = ident(if write {
                    "write_word_at"
                } else {
                    "read_word_at"
                });
                quote!(#method)
            } else {
                let method = ident(if write { "write_at" } else { "read_at" });
                let width = target.words(store.definitions()).unwrap() as usize;
                let target = ty(target, store.definitions());
                quote!(#method::<#target,#width,_>)
            };
            let value = write.then(|| {
                let value = args.last().unwrap();
                quote!(,#value)
            });
            return quote!({
                #region
                #src.#method(tx,#outer,#inner,#offset #value)?
            });
        }
        ReadField(_) | WriteField(_) | Alloc | Free | Null | IsNull | SameRef | NodeRead(_)
        | NodeWrite(_) => unreachable!(),
        Read => {
            let read = access.read();
            return quote!(tx.#read(#base)?);
        }
        Write => return quote!(tx.write(#base,#(#args),*)?),
        Len => "len",
        PushBack => "push_back",
        PushFront => "push_front",
        PopBack => "pop_back",
        PopFront => "pop_front",
        PeekBack => "peek_back",
        PeekFront => "peek_front",
        Contains => "contains",
        At => "at",
        Get => "get",
        Range => "range",
        RangeAt => "range_at",
        Remove => "remove",
        Insert => {
            if matches!(field.kind, Kind::Tree(_, None, ..)) {
                args.push(quote!(()));
            }
            "insert"
        }
        MoveTo(d) => {
            let dst = container(store, d);
            if field.shared.is_some() && !store.relinks(op.field, d) {
                let src = container(store, op.field);
                let take = if matches!(field.kind, Kind::List(_)) {
                    let index = &args[0];
                    let limit = op.limit.unwrap();
                    quote!(#src.remove(tx,#index,#limit)?)
                } else {
                    quote!(#src.pop_front(tx)?)
                };
                let destination = select(store, d);
                return quote!({
                    #region
                    let __item=#take;
                    #destination
                    #dst.push_back(tx,__item)?
                });
            }
            args.insert(0, quote!(&#dst));
            if field.shared.is_some() {
                "relink"
            } else {
                "move_to"
            }
        }
    });
    if let Some(limit) = op.limit {
        args.push(quote!(#limit));
    }
    let src = container(store, op.field);
    quote!({#region #src.#method(tx,#(#args),*)?})
}

#[derive(Clone, Copy, Default)]
struct Targets<'a> {
    helper: Option<&'a syn::Lifetime>,
    retry: Option<&'a syn::Lifetime>,
    variables: &'a [Ty],
    // A helper changes the return type. A match changes only its own yields.
    return_ty: Option<Ty>,
    yield_ty: Option<Ty>,
    level: usize,
}

impl Targets<'_> {
    fn retry(self) -> TokenStream {
        if let Some(label) = self.retry {
            quote!(break #label)
        } else {
            quote!(return __r::Err(__exit::Retry))
        }
    }
}

struct Metadata<'a> {
    access: WordAccess,
    inputs: &'a [Ty],
    arithmetic: std::vec::IntoIter<Ty>,
    branch_writes: std::slice::Iter<'a, u32>,
    scratch: &'a [stm_ir::containers::Local],
}

fn step(
    store: &Store,
    pc: usize,
    s: &Step,
    rt: &TokenStream,
    targets: Targets<'_>,
    metadata: &mut Metadata<'_>,
) -> TokenStream {
    let dst = reg(pc);
    let level = targets.level;
    let result_charge =
        |output: Option<Ty>| match output.and_then(|t| t.array_words(store.definitions())) {
            Some(n) => quote!(tx.ticks(#n)?;),
            None => quote!(tx.tick()?;),
        };
    let failure = |code: Option<usize>| match code {
        Some(r) => {
            let r = reg(r);
            quote!(return __r::Err(__exit::Failure(__c::Failure::Stm(#rt::Fault::Aborted(#r)))))
        }
        None => targets.retry(),
    };
    let value = match *s {
        Step::Param(i) => {
            let a = arg(i);
            let charge = metadata.inputs[i]
                .array_words(store.definitions())
                .map(|n| quote!(tx.ticks(#n)?;));
            return quote!(#charge let #dst=self.#a;);
        }
        Step::LocalDecl(ref locals) => return local::declare(locals, store.definitions()),
        Step::LocalFill { local, value } => {
            let name = local::view(local);
            let value = reg(value);
            let item = ty(metadata.scratch[local].element(), store.definitions());
            return quote! {
                #[allow(unused_mut, reason="a DSL array may only be read")]
                let mut #name = __c::TypedLocalArray::<#item>::filled(#name, #value)?;
            };
        }
        Step::LocalInit {
            local,
            ty: item,
            value,
        } => {
            let name = local::variable(local);
            let value = reg(value);
            let t = ty(item, store.definitions());
            let charge = local::transfer(item, store.definitions());
            return quote! {
                #charge
                #[allow(unused_mut, reason="a DSL variable may only be read")]
                let mut #name: #t = #value;
            };
        }
        Step::LocalTransfer { ty, .. } => return local::transfer(ty, store.definitions()),
        Step::LocalRead { local, field } => {
            let (place, charge) =
                local::target(local, field, targets.variables, store.definitions());
            return quote!(#charge let #dst = #place;);
        }
        Step::LocalWrite {
            local,
            field,
            value,
        } => {
            let (place, charge) =
                local::target(local, field, targets.variables, store.definitions());
            let value = reg(value);
            return quote!(#charge #place = #value;);
        }
        Step::LocalSet {
            local,
            index,
            value,
        } => {
            let name = local::view(local);
            let index = reg(index);
            let value = reg(value);
            let ticks = metadata.scratch[local]
                .element()
                .words(store.definitions())
                .expect("verified element width");
            return quote!(tx.ticks(#ticks)?; #name.set(#index, #value)?;);
        }
        Step::LocalOp {
            local,
            method,
            operand,
        } => {
            let ticks = metadata.scratch[local]
                .ticks(method, store.definitions())
                .expect("verified local operation");
            let op = local::operation(local, metadata.scratch[local], method, operand);
            return quote!(tx.ticks(#ticks)?; let #dst = #op;);
        }
        Step::ArrayRepeat { ty: item, value } => {
            let Ty::Array(_, n) = item else {
                unreachable!("verified array")
            };
            let n = n as usize;
            let value = reg(value);
            let charge = result_charge(Some(item));
            return quote!(#charge let #dst = [#value; #n];);
        }
        Step::ArrayLiteral {
            ty: item,
            ref values,
        } => {
            let values = values.iter().copied().map(reg);
            let charge = result_charge(Some(item));
            return quote!(#charge let #dst = [#(#values),*];);
        }
        Step::Literal(v) => crate::generate::literal(v, quote!(__p)),
        Step::Call(op, ref operands) => {
            let ordinary = call(store, op, operands, WordAccess::Ordinary, rt);
            if matches!(metadata.access, WordAccess::Ordinary) {
                ordinary
            } else {
                let fast = call(store, op, operands, metadata.access, rt);
                quote!({
                    if <<S::Storage as __c::Storage>::Backend as #rt::Backend>::SINGLE_WORD_HINT {
                        #fast
                    } else {
                        #ordinary
                    }
                })
            }
        }
        Step::Index { field, index } => {
            let Kind::Value(_, Some(n)) = store.fields()[field].kind else {
                unreachable!()
            };
            let i = reg(index);
            quote!({
                if #i >= #n {return __r::Err(__exit::Failure(__c::Failure::Stm(#rt::Fault::OutOfBounds)));}
                #i
            })
        }
        Step::Cast(r, t) => {
            let r = reg(r);
            let t = ty(t, store.definitions());
            quote!(<#t as #rt::__core::convert::TryFrom<_>>::try_from(#r).map_err(|_|__c::Failure::Stm(#rt::Fault::Arithmetic))?)
        }
        Step::Neg(r) => {
            let r = reg(r);
            match metadata.arithmetic.next().expect("verified negation") {
                t @ Ty::Value(f) if f.is_float() => {
                    crate::generate::float_neg(f, &ty(t, store.definitions()), quote!(#r))
                }
                _ => quote!(#r.checked_neg().ok_or(__c::Failure::Stm(#rt::Fault::Arithmetic))?),
            }
        }
        Step::Construct {
            ty: t,
            tag,
            ref fields,
        } => {
            let constructor = ty(t, store.definitions());
            let (path, def) = match t {
                Ty::Value(Type::Struct(id)) | Ty::Node(_, id) => {
                    (constructor, store.definitions().structure(id).unwrap())
                }
                Ty::Value(Type::Enum(id)) => {
                    let def = &store.definitions().enumeration(id).unwrap().variants[tag];
                    let variant = ident(&def.name);
                    (quote!(#constructor::#variant), def)
                }
                _ => unreachable!(),
            };
            let fields = def.fields.iter().zip(fields).map(|((name, _), r)| {
                let field = ident(name);
                let r = reg(*r);
                quote!(#field:#r)
            });
            quote!(#path {#(#fields),*})
        }
        Step::If {
            condition,
            ref body,
        } => {
            let test = reg(condition);
            let inner = body
                .iter()
                .enumerate()
                .map(|(i, s)| step(store, pc + i, s, rt, targets, metadata));
            return quote!(tx.tick()?; if #test {#(#inner)*});
        }
        Step::Repeat {
            count,
            limit,
            ref body,
        } => {
            let end = reg(count);
            let inner = body
                .iter()
                .enumerate()
                .map(|(i, s)| step(store, pc + 1 + i, s, rt, targets, metadata));
            return quote! {
                tx.tick()?;
                if #end > #limit {
                    return __r::Err(__exit::Failure(__c::Failure::Stm(#rt::Fault::OutOfBounds)));
                }
                for #dst in 0..#end {
                    tx.tick()?;
                    #(#inner)*
                }
            };
        }
        Step::BreakIf(condition) => {
            let test = reg(condition);
            return quote!(tx.tick()?; if #test { break; });
        }
        Step::Break => return quote!(tx.tick()?; break;),
        Step::Inline { ref body, output } => {
            let label = syn::Lifetime::new(&format!("'_helper{level}"), Span::call_site());
            let t = ty(output, store.definitions());
            let variables = local::value_types(body);
            let inner_targets = Targets {
                helper: Some(&label),
                return_ty: Some(output),
                variables: &variables,
                level: level + 1,
                ..targets
            };
            let inner = body
                .iter()
                .enumerate()
                .map(|(i, s)| step(store, pc + i, s, rt, inner_targets, metadata));
            return quote!(tx.tick()?;let #dst:#t=#label:{#(#inner)*};);
        }
        Step::OrElse {
            ref left,
            ref right,
            output,
        } => {
            let size = *metadata.branch_writes.next().expect("verified or_else") as usize;
            let (save, restore) =
                local::snapshot(left, right, targets.variables, store.definitions());
            let selected = syn::Lifetime::new(&format!("'_selected{level}"), Span::call_site());
            let retry = syn::Lifetime::new(&format!("'_retry{level}"), Span::call_site());
            let inner = Targets {
                retry: Some(&retry),
                level: level + 1,
                ..targets
            };
            // Each block falls through to restore only on a retry. A direct
            // Yield selects the whole choice, unlike a nested match's Yield.
            let mut arm = |steps: &[Step]| {
                let code = steps.iter().enumerate().map(|(i, s)| {
                    if let Step::Yield(r) = s {
                        let r = reg(*r);
                        let charge = result_charge(output);
                        quote!(#charge break #selected #r;)
                    } else {
                        step(store, pc + i, s, rt, inner, metadata)
                    }
                });
                quote!(#retry: { #(#code)* } tx.restore_branch(&__branch)?; #restore)
            };
            let left = arm(left);
            let right = arm(right);
            let propagate = targets.retry();
            let body = quote! {
                #save
                let mut __saved=[0u32;#size];
                let __branch=tx.save_branch(&mut __saved)?;
                #left
                #right
                #propagate;
            };
            return if let Some(output) = output {
                let t = ty(output, store.definitions());
                quote!(tx.tick()?;let #dst:#t=#selected:{#body}; tx.select_branch();)
            } else {
                quote!(tx.tick()?; {#body})
            };
        }
        Step::Not(r) => {
            let r = reg(r);
            quote!(!#r)
        }
        Step::Project(r, ref field) => {
            let r = reg(r);
            let f = ident(field);
            quote!(#r.#f)
        }
        Step::Binary(op, a, b) => {
            use Binary::*;
            let (a, b) = (reg(a), reg(b));
            let result = metadata
                .arithmetic
                .next()
                .expect("verified binary operation");
            match (op, result) {
                (Add | Sub | Mul | Div, Ty::Value(f)) if f.is_float() => {
                    let expr = match op {
                        Add => quote!(#a + #b),
                        Sub => quote!(#a - #b),
                        Mul => quote!(#a * #b),
                        _ => quote!(#a / #b),
                    };
                    crate::generate::float_binary(f, &ty(result, store.definitions()), expr)
                }
                (BitAnd, _) => quote!(#a & #b),
                (BitOr, _) => quote!(#a | #b),
                (BitXor, _) => quote!(#a ^ #b),
                (Eq | Ne | Lt | Gt | Le | Ge, _) => {
                    crate::generate::comparison(op.compare_op().unwrap(), quote!(#a), quote!(#b))
                }
                _ => {
                    let method = ident(match op {
                        Shl => "checked_shl",
                        Shr => "checked_shr",
                        Add => "checked_add",
                        Sub => "checked_sub",
                        Mul => "checked_mul",
                        Div => "checked_div",
                        Rem => "checked_rem",
                        _ => unreachable!(),
                    });
                    quote!(#a.#method(#b).ok_or(__c::Failure::Stm(#rt::Fault::Arithmetic))?)
                }
            }
        }
        Step::Match {
            subject,
            id,
            ref arms,
            output,
        } => {
            let subject = reg(subject);
            let def = store.definitions().enumeration(id).unwrap();
            let name = ident(&def.name);
            let targets = Targets {
                yield_ty: output,
                ..targets
            };
            let cases = def.variants.iter().zip(arms).map(|(v, arm)| {
                let variant = ident(&v.name);
                let fields = v.fields.iter().enumerate().map(|(i, (field, _))| {
                    let field = ident(field);
                    let binding = reg(pc + i);
                    quote!(#field: #binding)
                });
                let base = pc + v.fields.len();
                let body = arm
                    .iter()
                    .enumerate()
                    .map(|(i, s)| step(store, base + i, s, rt, targets, metadata));
                quote!(super::#name::#variant { #(#fields),* } => { #(#body)* })
            });
            let dispatch = quote!(match #subject { #(#cases),* });
            if output.is_none() {
                return quote!(tx.tick()?; #dispatch);
            }
            dispatch
        }
        Step::Yield(r) => {
            let r = reg(r);
            let charge = result_charge(targets.yield_ty);
            return quote!(#charge #r);
        }
        Step::Guard(cond, code) => {
            let cond = reg(cond);
            let f = failure(code);
            return quote!(tx.tick()?;if #cond {#f;});
        }
        Step::Check(cond) => {
            let cond = reg(cond);
            let f = failure(None);
            return quote!(tx.tick()?;if !#cond {#f;});
        }
        Step::Abort(r) => {
            let f = failure(Some(r));
            return quote!(tx.tick()?;#f;);
        }
        Step::Retry => {
            let f = failure(None);
            return quote!(tx.tick()?;#f;);
        }
        Step::Return(r) => {
            let r = reg(r);
            let charge = result_charge(targets.return_ty);
            if let Some(label) = targets.helper {
                return quote!(#charge break #label #r;);
            }
            return quote!(#charge return __r::Ok(#r););
        }
    };
    quote!(tx.tick()?;let #dst=#value;)
}

// A direct access is known from the verified layout. Never evaluate an
// array index or inspect a container to obtain speculative addresses.
fn direct_words(store: &Store, op: Operation) -> Option<core::ops::Range<usize>> {
    let field = store.fields()[op.field];
    let (base, width) = match field.kind {
        Kind::Var => (field.base as usize, 1),
        Kind::Value(_, None) => {
            let (base, ty) = value_location(store, op);
            (base, ty.words(store.definitions())? as usize)
        }
        _ => return None,
    };
    Some(base..base + width)
}

fn unique_write(store: &Store, code: &[Step], slot: &mut Option<usize>) -> bool {
    code.iter().all(|step| match step {
        Step::If { body, .. } | Step::Repeat { body, .. } | Step::Inline { body, .. } => {
            unique_write(store, body, slot)
        }
        Step::OrElse { left, right, .. } => {
            unique_write(store, left, slot) && unique_write(store, right, slot)
        }
        Step::Match { arms, .. } => arms.iter().all(|arm| unique_write(store, arm, slot)),
        Step::Call(op, _) if matches!(op.method, Method::DequeWrite { .. }) => false,
        Step::Call(op, _) if matches!(op.method, Method::Write | Method::WriteField(_)) => {
            direct_words(store, *op).is_some_and(|words| {
                words.len() == 1 && *slot.get_or_insert(words.start) == words.start
            })
        }
        _ => true,
    })
}

fn attempt_hooks(tx: &Transaction, store: &Store, rt: &TokenStream) -> (TokenStream, TokenStream) {
    use crate::generate::READ_PREFIX;
    let mut slots = Vec::new();
    for step in &tx.code {
        match step {
            Step::Call(op, _) if matches!(op.method, Method::Read | Method::ReadField(_)) => {
                let Some(words) = direct_words(store, *op) else {
                    break;
                };
                slots.extend(words.take(READ_PREFIX - slots.len()));
                if slots.len() == READ_PREFIX {
                    break;
                }
            }
            Step::Param(_)
            | Step::Literal(_)
            | Step::Binary(..)
            | Step::Not(_)
            | Step::Neg(_)
            | Step::Cast(..)
            | Step::Construct { .. }
            | Step::Project(..) => (),
            _ => break,
        }
    }
    let backend = quote!(<<S::Storage as __c::Storage>::Backend as #rt::Backend>);
    let fixed = quote!(<S::Storage as __c::Storage>::FIXED_CELLS.is_some());
    let hints = (slots.len() >= 2).then(|| {
        quote! {
            if #backend::PREFETCH_READS && #fixed {
                #rt::Attempt::prefetch_reads(&mut attempt, &[#(#slots),*]);
            }
        }
    });
    let mut slot = None;
    let eligible = tx.bounds.ticks <= 256
        && match tx.bounds.writes {
            0 => false,
            1 => {
                unique_write(store, &tx.code, &mut slot) && slot.is_some_and(|i| slots.contains(&i))
            }
            _ => true,
        };
    let ordinary = quote!(retries.finish(policy, result, shortage));
    let finish = if eligible {
        quote! {
            if #backend::RETRY_BACKOFF && #fixed && policy.instruction_budget() >= K {
                retries.finish_with_backoff(policy,result,shortage,cx)
            } else {
                #ordinary
            }
        }
    } else {
        ordinary
    };
    (quote!(#hints), finish)
}

fn word_setup(step: &Step) -> bool {
    matches!(
        step,
        Step::Param(_)
            | Step::Literal(_)
            | Step::Binary(..)
            | Step::Not(_)
            | Step::Neg(_)
            | Step::Cast(..)
            | Step::Index { .. }
    )
}

// A guard may end the attempt. One non-nested branch can skip the only
// write. Reject all other branches, loops and nested calls.
fn word_access(tx: &Transaction, store: &Store, shared: bool) -> WordAccess {
    let mut found = false;
    let mut conditional = false;
    // The log bound is capped at the store size. Count actual operations
    // so repeated writes to a one-cell store still disable the write hint.
    let mut writes = 0usize;
    for (index, step) in tx.code.iter().enumerate() {
        match step {
            Step::Call(op, _) => {
                if !matches!(
                    store.fields()[op.field].kind,
                    Kind::Var | Kind::Value(super::WORD, _)
                ) {
                    return WordAccess::Ordinary;
                }
                match op.method {
                    Method::Read if !found => found = true,
                    Method::Write if found && !conditional => writes += 1,
                    _ => return WordAccess::Ordinary,
                }
            }
            _ if word_setup(step) => {}
            Step::Check(_) if shared && found => {}
            Step::If { body, .. }
                if shared && found && matches!(body.as_slice(), [Step::Retry]) => {}
            Step::If { body, .. } if shared && found && writes == 0 => {
                let mut effects = body.iter().filter(|step| !word_setup(step));
                let (Some(Step::Call(op, _)), None) = (effects.next(), effects.next()) else {
                    return WordAccess::Ordinary;
                };
                if !matches!(op.method, Method::Write)
                    || !matches!(store.fields()[op.field].kind, Kind::Value(super::WORD, _))
                {
                    return WordAccess::Ordinary;
                }
                conditional = true;
                writes = 1;
            }
            Step::Return(_) if found && index + 1 == tx.code.len() => {}
            _ => return WordAccess::Ordinary,
        }
    }
    if !found {
        WordAccess::Ordinary
    } else if shared && writes == 1 {
        // The two indices can differ. The backend checks the actual slots.
        WordAccess::Pair
    } else {
        WordAccess::Single
    }
}

fn transaction(
    tx: &Transaction,
    store: &Store,
    rt: &TokenStream,
    arithmetic: Vec<Ty>,
    shared: bool,
    local_context: bool,
) -> TokenStream {
    let name = &tx.name;
    let args = (0..tx.args.len()).map(arg).collect::<Vec<_>>();
    let types = tx
        .args
        .iter()
        .map(|&t| ty(t, store.definitions()))
        .collect::<Vec<_>>();
    let output = ty(tx.output, store.definitions());
    // A shared module's private dispatch table can rebuild the original call.
    // Neither the table nor the fields are visible outside the DSL module.
    let scope = if shared {
        quote!(pub(super))
    } else {
        TokenStream::new()
    };
    // Walk verified operations in emission order, including the canonical
    // variant order of a match regardless of the source order of its arms.
    let mut metadata = Metadata {
        access: word_access(tx, store, shared),
        inputs: &tx.args,
        arithmetic: arithmetic.into_iter(),
        branch_writes: tx.branch_writes.iter(),
        scratch: match tx.code.get(tx.args.len()) {
            Some(Step::LocalDecl(locals)) => locals,
            _ => &[],
        },
    };
    let variables = local::value_types(&tx.code);
    let targets = Targets {
        variables: &variables,
        return_ty: Some(tx.output),
        ..Targets::default()
    };
    let body = tx
        .code
        .iter()
        .enumerate()
        .map(|(i, s)| step(store, i, s, rt, targets, &mut metadata))
        .collect::<TokenStream>();
    debug_assert!(metadata.arithmetic.next().is_none());
    debug_assert!(metadata.branch_writes.next().is_none());
    let k = tx.bounds.ticks;
    let reads = tx.bounds.reads;
    let writes = tx.bounds.writes;
    let backend = quote!(<<S::Storage as __c::Storage>::Backend as #rt::Backend>);
    let ordinary = quote!(#rt::retry::Watch::commit(&self.db.1,attempt));
    let (begin_read_only, commit) = if shared && writes == 0 {
        (
            quote! {
                if #backend::READ_ONLY_HINT && <S::Storage as __c::Storage>::FIXED_CELLS.is_some() {
                    #rt::Attempt::begin_read_only(&mut attempt,
                        READ_BOUND as __p::usize <= R && !#rt::retry::Admission::record_reads(&self.db.1));
                }
            },
            quote! {
                (if #backend::READ_ONLY_HINT {
                    #rt::retry::Watch::commit_read_only(&self.db.1,attempt)
                } else {
                    #ordinary
                })
            },
        )
    } else {
        (TokenStream::new(), ordinary)
    };
    let temp = tx.bounds.temp_words;
    let hash = tx.program_hash(store);
    let (hints, finish) = attempt_hooks(tx, store, rt);
    // Backoff covers only short updates. The final report includes every
    // conflict, even for read-only or metered calls and failed starts.
    let record_conflicts = cfg!(feature = "conflict-diagnostic").then(|| {
        quote! {
            if report.conflicts != 0 && <S::Storage as __c::Storage>::FIXED_CELLS.is_some() {
                #backend::record_conflicts::<R, W>(cx.scratch(), report.reasons);
            }
        }
    });
    let local_words = tx.local_words as usize;
    let local_bound = local_context.then(|| quote!(pub const LOCAL_WORDS:__p::usize=#local_words;));
    let parts = local_context.then(|| quote!(let super::Context { __cx: cx, __words } = cx;));
    let words = (local_words != 0).then(|| quote!(, __words: &mut [__p::u32]));
    let invoke = local::invoke(metadata.scratch, store.definitions());
    let context = quote!(super::Context<<S::Storage as __c::Storage>::Backend,R,W>);
    let report = quote!(__c::Report<#output>);
    let attempt = quote!(<S::Storage as __c::Storage>::Tx<'t, R, W>);
    let choice = !tx.branch_writes.is_empty();
    let branch = choice.then(|| quote!(+ #rt::BranchWrites));
    let run_bound = choice.then(|| quote!(, for<'t> #attempt:#rt::BranchWrites));
    let growth_bound = choice.then(|| quote!(where for<'t> S::Tx<'t,R,W>:#rt::BranchWrites));
    let watch = quote!(where for<'t> S::Hook:#rt::retry::Watch<#attempt> #run_bound);
    let poll = crate::generate::poll_method(
        rt,
        quote!(super::Context<S::Backend,R,W>),
        report.clone(),
        quote!(S::Tx<'t, R, W>),
        branch.clone(),
        quote!(&self.db.1),
    );
    let closed = quote! {
        if #rt::retry::Admission::closed(&self.db.1) {
            return __c::Report {
                result:__r::Err(__c::Failure::Stm(#rt::Fault::WouldBlock)),
                attempts:0, conflicts:0, reasons:[0;5], shortage:#rt::__core::option::Option::None,
            };
        }
    };
    quote! {
        pub mod #name {
            use super::{__c,__p,__r};
            use #rt::spi::BodyExit as __exit;
            use __c::Storage as _;
            #[allow(unused_imports)]
            use #rt::__core::cmp as __cmp;
            pub const K:__p::u32=#k;
            pub const READ_BOUND:__p::u32=#reads;
            pub const WRITE_BOUND:__p::u32=#writes;
            pub const TEMP_WORDS:__p::u32=#temp;
            #local_bound
            pub const PROGRAM_HASH:__p::u64=#hash;
            pub struct Call<'a,S:super::__View>{
                #scope db:&'a super::__Database<S>,#(#scope #args:#types),*
            }
            #[allow(clippy::too_many_arguments,reason="bind preserves the positional DSL signature")]
            pub fn bind<'a,S:super::__View>(db:&'a super::__Database<S>,#(#args:#types),*)-> __c::Result<Call<'a,S>> {
                if db.0.layout()!=super::__LAYOUT #(|| !__c::Codec::valid(&#args,db.0.symbols()))* {
                    return __r::Err(__c::Failure::Invalid);
                }
                __r::Ok(Call{db,#(#args),*})
            }
            impl<S:super::__View> Call<'_,S> {
                #[allow(unreachable_code, reason="an inlined DSL helper may abort or retry on every path")]
                fn body<A:#rt::Attempt #branch,const M:__p::bool>(&self,tx:&mut __c::Tx<'_,A,M> #words)->__r<#output,__exit<__c::Failure>>{#body}
                fn run_inner<const R:__p::usize,const W:__p::usize,const M:__p::bool>(
                    &self,cx:&mut #context,policy:#rt::Policy
                )->#rt::retry::Request<#report, <S::Hook as #rt::retry::Admission>::Dependency> #watch {
                    use #rt::__core::option::Option::{None,Some};
                    #parts
                    let db=&self.db.0;
                    let mut retries=<__c::Retries as #rt::__core::default::Default>::default();
                    loop {
                        let mut shortage=None;
                        let mut retry=None;
                        let result=match db.begin(cx) {
                            __r::Err(e)=>__r::Err(e),
                            __r::Ok(mut attempt)=>{
                                let before=#rt::retry::Watch::reads(&self.db.1,&attempt);
                                #begin_read_only
                                #hints
                                let mut tx=__c::Tx::<_,M>::begin(&mut attempt,db,policy);
                                match #invoke {
                                    __r::Ok(value)=>#commit.map(|()|value).map_err(__c::Failure::Stm),
                                    __r::Err(exit)=>{
                                        if exit==__exit::Failure(__c::Failure::PoolExhausted){shortage=tx.shortage(db.owner_id());}
                                        if let __exit::Retry=exit {
                                            retry=Some(#rt::retry::Watch::dependency(&self.db.1,&attempt,before));
                                        }
                                        #rt::Attempt::abort(attempt);
                                        __r::Err(exit.into_error(__c::Failure::Stm(#rt::Fault::WouldBlock)))
                                    }
                                }
                            }
                        };
                        if let Some(report)=#finish {
                            #record_conflicts
                            return #rt::retry::Request{report,retry};
                        }
                    }
                }
                #[doc(hidden)]
                pub fn run_metered<const R:__p::usize,const W:__p::usize>(&self,cx:&mut #context,policy:#rt::Policy)->#report #watch {
                    #closed
                    self.run_inner::<R,W,true>(cx,policy).report
                }
                pub fn run<const R:__p::usize,const W:__p::usize>(&self,cx:&mut #context,policy:#rt::Policy)->#report #watch {
                    #closed
                    self.request(cx,policy).report
                }
                #scope fn request<const R:__p::usize,const W:__p::usize>(&self,cx:&mut #context,policy:#rt::Policy)->#rt::retry::Request<#report, <S::Hook as #rt::retry::Admission>::Dependency> #watch {
                    if policy.instruction_budget()>=K {
                        self.run_inner::<R,W,false>(cx,policy)
                    } else {
                        self.run_inner::<R,W,true>(cx,policy)
                    }
                }
            }
            impl<'s,S:__c::Storage,const __Q:__p::usize,__Port:#rt::spi::WaitPort<{__Q}>>
                Call<'s,super::__Waiting<S,__Port,{__Q}>> {
                #poll
            }
            impl<'a,S:__c::Storage+#rt::segmented::Grow,
                const R:__p::usize,const W:__p::usize,const MR:__p::usize,const MW:__p::usize>
                #rt::segmented::GrowthCall<super::Context<S::Backend,R,W>,MR,MW> for Call<'a,S>
            #growth_bound
            {
                type Manager=S::Manager<MR,MW>;
                type Output=S::Output<'a,__c::Report<#output>>;
                fn submit(self,cx:&mut super::Context<S::Backend,R,W>,policy:#rt::Policy,
                    manager:&mut Self::Manager,growth:#rt::segmented::GrowthPolicy)->Self::Output{
                    self.db.0.grow::<_,MR,MW>(||self.run(cx,policy),manager,growth)
                }
            }
            impl<'a,S:__c::Storage,const __Q:__p::usize,__Port:#rt::spi::WaitPort<{__Q}>,
                const R:__p::usize,const W:__p::usize,const MR:__p::usize,const MW:__p::usize>
                #rt::segmented::GrowthCall<super::Context<S::Backend,R,W>,MR,MW>
                for Call<'a,super::__Waiting<S,__Port,{__Q}>>
            where S:#rt::segmented::WaitGrow<#rt::WaitRegistry<__Port,{__Q}>>,
                for<'t> S::Tx<'t,R,W>:#rt::AttemptLog #branch
            {
                type Manager=S::Manager<MR,MW>;
                type Output=S::Output<'a,__c::Report<#output>>;
                fn submit(self,cx:&mut super::Context<S::Backend,R,W>,policy:#rt::Policy,
                    manager:&mut Self::Manager,growth:#rt::segmented::GrowthPolicy)->Self::Output{
                    self.db.0.wait_grow::<_,MR,MW>(&self.db.1,||self.run(cx,policy),manager,growth)
                }
            }
        }
    }
}

#[test]
fn version_groups_require_the_feature_and_a_shared_module() {
    let shared = super::generated_source(quote! {
        pub mod m {
            pub shared { a: u32, b: u32 }
            pub transaction put() -> u32 { write(a, 1); write(b, 2); 0 }
        }
    })
    .unwrap()
    .to_string();
    let explicit = super::generated_source(quote! {
        pub mod m {
            pub store { a: Var<u32>, b: Var<u32> }
            pub transaction put() -> u32 { write(a, 1); write(b, 2); 0 }
        }
    })
    .unwrap()
    .to_string();
    for marker in ["__VersionGroups", "spi :: VersionGroups", "const FAMILIES"] {
        assert_eq!(shared.contains(marker), cfg!(feature = "version-groups"));
        assert!(!explicit.contains(marker));
    }
}

#[test]
fn grouped_constructors_follow_the_facade_and_initialization_contract() {
    fn output(fields: TokenStream, api: Api) -> String {
        super::expand(
            quote! {
                pub mod m {
                    pub shared { #fields }
                    pub transaction put() -> u32 { write(a, 1); write(b, 2); 0 }
                }
            },
            quote!(::renamed),
            api,
        )
        .unwrap()
        .to_string()
        .replace(' ', "")
    }

    let fields = quote!(a: u32 = 0, b: u32 = 1);
    for api in [Api::Core, Api::Worker] {
        let s = output(fields.clone(), api);
        assert!(!s.contains("new_grouped"));
        assert!(!s.contains("new_ungrouped"));
        assert!(!s.contains("__DefaultLayout"));
        assert!(!s.contains("with_initial_grouped"));
    }

    let visible = cfg!(feature = "version-groups");
    let facade = Api::WorkerWithDefault(super::Facade::Fixed);
    let s = output(fields, facade);
    assert_eq!(s.contains("::renamed::__with_version_groups!"), visible);
    assert_eq!(
        s.contains("impl::renamed::__VersionGroupLayoutforInitial{typeStore=Stm<::renamed::__GroupedBackend<__VersionGroups>>;"),
        visible
    );
    assert_eq!(s.contains("pubfnnew_grouped("), visible);
    assert!(s.contains("pubfnnew_ungrouped("));
    assert!(s.contains("pubfnwith_initial_ungrouped("));
    assert!(s.contains("impl::renamed::__DefaultLayoutforInitial"));
    assert_eq!(s.contains("::renamed::__select_default_backend!"), visible);
    assert_eq!(s.contains("pubfnwith_initial_grouped("), visible);

    let s = output(quote!(a: u32, b: u32), facade);
    assert!(!s.contains("pubfnnew_grouped("));
    assert_eq!(s.contains("pubfnwith_initial_grouped("), visible);

    let growable = quote!(a: u32, b: u32, #[growable] q: List<u32, 3>);
    let s = output(growable.clone(), facade);
    assert!(!s.contains("__with_version_groups"));
    assert!(!s.contains("with_initial_grouped"));

    for facade in [super::Facade::Alloc, super::Facade::Std] {
        let api = Api::WorkerWithDefault(facade);
        let s = output(growable.clone(), api);
        assert_eq!(s.contains("::renamed::__with_version_groups!"), visible);
        assert_eq!(s.contains("pubfnversion_groups("), visible);
        assert!(s.contains("pubfnwithout_version_groups("));
        assert!(!s.contains("pubfnnew_ungrouped("));
        assert!(s.contains("pubfnwith_initial_ungrouped("));
        assert_eq!(s.contains("pubfnwith_initial_grouped("), visible);
        assert!(!s.contains("pubfnnew_grouped("));
        let s = output(
            quote!(a: u32 = 1, b: u32 = 2, #[growable] q: List<u32, 3>),
            api,
        );
        assert_eq!(s.contains("pubfnnew_grouped("), visible);
        assert_eq!(s.matches("pubstruct__GrowingWorker<").count(), 1);
    }
}
