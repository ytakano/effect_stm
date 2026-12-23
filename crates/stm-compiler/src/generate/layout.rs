//! Typed initialization, recovery and region capabilities. Physical addresses
//! are computed here or derived from a checked logical index within a region.
use super::policy_marker;
use crate::layout::{Field, Kind, Layout};
use proc_macro2::{Ident, Span, TokenStream};
use quote::{format_ident, quote};
use stm_ir::{Type, TypeDef, Values};

fn ident(name: &str) -> Ident {
    Ident::new(name, Span::call_site())
}

fn element(values: &Values, ty: Type, init: bool, rt: &TokenStream) -> TokenStream {
    match ty {
        Type::Struct(i) | Type::Enum(i) => {
            let name = ident(values.definitions[i].name());
            let name = if init && values.definitions.has_refs(i) {
                format_ident!("{name}Init")
            } else {
                name
            };
            quote!(self::#name)
        }
        Type::NodeRef(_) => quote!(#rt::__core::option::Option<#rt::__core::primitive::u32>),
        t if t.is_scalar() => {
            let name = super::scalar_ident(t);
            quote!(#rt::__core::primitive::#name)
        }
        _ => unreachable!("validated element"),
    }
}

// Init images replace node references with optional integer indices.
// Only the remaining fields determine whether the image can implement Eq.
fn image_is_total(v: &Values, ty: Type) -> bool {
    if let Type::Struct(i) = ty
        && v.definitions.has_refs(i)
    {
        return v
            .definitions
            .structure(i)
            .unwrap()
            .fields
            .iter()
            .all(|(_, t)| {
                matches!(t, Type::NodeRef(_))
                    || v.definitions.comparison(*t) == stm_ir::Comparison::Total
            });
    }
    v.definitions.comparison(ty) == stm_ir::Comparison::Total
}

fn image_traits(rt: &TokenStream, total: bool) -> TokenStream {
    let eq = total.then(|| quote!(, #rt::__core::cmp::Eq));
    quote!(#rt::__core::cmp::PartialEq #eq)
}

pub(super) fn declarations<'a>(
    v: &'a Values,
    rt: &'a TokenStream,
) -> impl Iterator<Item = TokenStream> + 'a {
    v.definitions.iter().enumerate().map(move |(i, def)| {
        if !v.definitions.is_node(i) {
            return super::declaration(&v.definitions, i, rt);
        }
        let name = ident(def.name());
        let (witness, init) = if v.definitions.has_refs(i) {
            (quote!(pub enum #name {}), format_ident!("{name}Init"))
        } else {
            (quote!(), name)
        };
        let fields = v
            .definitions
            .structure(i)
            .unwrap()
            .fields
            .iter()
            .map(|(n, t)| {
                let field = ident(n);
                let ty = element(v, *t, true, rt);
                quote!(pub #field: #ty,)
            });
        // Init images use optional indices instead of DSL references.
        let traits = if v.definitions.has_refs(i) {
            image_traits(rt, image_is_total(v, Type::Struct(i)))
        } else {
            super::comparison_traits(rt, v.definitions.comparison(Type::Struct(i)))
        };
        quote! {
            #witness
            #[derive(#rt::__core::marker::Copy, #rt::__core::clone::Clone, #rt::__core::fmt::Debug,
                #traits)]
            pub struct #init { #(#fields)* }
        }
    })
}

// These methods live in a private module. Neither the value type nor a
// handle implements a public conversion to or from an untyped slice.
pub(super) fn codecs(v: &Values, rt: &TokenStream) -> TokenStream {
    let scalars = crate::SCALARS.map(|(ty, _)| {
        let ty = ident(ty);
        quote! {
            impl Image for p::#ty {
                fn put(self, out: &mut [p::u32], _: p::u32) -> Result<(), #rt::Error> {
                    #rt::containers::Codec::encode(self,out);
                    Result::Ok(())
                }
                fn get(input: &[p::u32]) -> Self {
                    #rt::containers::Codec::decode(input).expect("valid scalar encoding")
                }
            }
        }
    });
    let records = v.definitions.iter().enumerate().map(|(i, d)| {
        let name = ident(d.name());
        let name = if v.definitions.has_refs(i) {
            format_ident!("{name}Init")
        } else {
            name
        };
        let (put, get) = match d {
            TypeDef::Enum(_) => (
                quote!(EnumValue::encode(self, out);),
                quote!(EnumValue::decode(input).expect("valid enum encoding")),
            ),
            TypeDef::Struct(d) => {
                let mut pos = 0usize;
                let mut encode = TokenStream::new();
                let mut decode = TokenStream::new();
                for (field, ty) in &d.fields {
                    let field = ident(field);
                    let start = pos;
                    pos += match ty {
                        Type::NodeRef(_) => 1,
                        _ => v.fixed_cells(*ty).unwrap(),
                    };
                    encode.extend(quote!(Image::put(self.#field, &mut out[#start..#pos], _len)?;));
                    decode.extend(quote!(#field:Image::get(&input[#start..#pos]),));
                }
                (encode, quote!(Self { #decode }))
            }
        };
        quote! {
            impl Image for super::#name {
                fn put(self, out: &mut [p::u32], _len:p::u32) -> Result<(), #rt::Error> {
                    #put
                    Result::Ok(())
                }
                fn get(input: &[p::u32]) -> Self { #get }
            }
        }
    });
    quote! {
        use #rt::__core::{primitive as p, option::Option, result::Result};
        pub trait Image: #rt::__core::marker::Sized {
            fn put(self, out:&mut [p::u32], len:p::u32) -> Result<(), #rt::Error>;
            fn get(input:&[p::u32]) -> Self;
        }
        impl Image for Option<p::u32> {
            fn put(self, out:&mut [p::u32], len:p::u32) -> Result<(), #rt::Error> {
                out[0]=match self {
                    Option::None => 0,
                    Option::Some(i) if i<len => i+1,
                    _=>return Result::Err(#rt::Error::OutOfBounds),
                };
                Result::Ok(())
            }
            fn get(input:&[p::u32])->Self { input[0].checked_sub(1) }
        }
        #(#scalars)*
        #(#records)*
    }
}

pub(super) fn storage(
    layouts: &[Layout],
    values: &Values,
    segmented: bool,
    seal: &Ident,
    rt: &TokenStream,
) -> TokenStream {
    let p = quote!(#rt::__core::primitive);
    let result = quote!(#rt::__core::result::Result);
    let marker = quote!(#rt::__core::marker::PhantomData);
    let named = layouts.iter().map(|l| named_layout(l, values, seal, rt));
    let owned = segmented.then(|| segmented_owner(values, rt));
    let region = region(false, rt);
    let controls = super::waiter_controls(rt, quote!(self.watch));
    let rebase = super::rebase_method(
        rt,
        quote!(self.watch),
        quote!(<B as #rt::Rebase>::rebase::<{N}>(&mut self.store)),
    );
    quote! {
        pub struct Stm<B:#rt::Backend, const N:#p::usize=0, P=(), D=Fixed<#p::u32,{N}>, H=#rt::NoWait> {
            store: B::Store<{N}>,
            layout: #marker<fn()->(P,D)>,
            watch: H,
        }
        impl<B:#rt::Backend,const N:#p::usize,P,D> Stm<B,{N},P,D> {
            /// Attach a dedicated port. Panics if its storage is invalid or busy.
            pub fn with_waiters<const Q:#p::usize,T:#rt::spi::WaitPort<{Q}>>(
                self,port:T
            ) -> Stm<B,{N},P,D,#rt::WaitRegistry<T,{Q}>> {
                self.try_with_waiters(port).expect("invalid or busy wait port")
            }
            /// Consume this store and attach a port with preallocated storage.
            pub fn try_with_waiters<const Q:#p::usize,T:#rt::spi::WaitPort<{Q}>>(
                self,port:T
            ) -> #rt::__core::result::Result<Stm<B,{N},P,D,#rt::WaitRegistry<T,{Q}>>, #rt::WaitInitError> {
                #rt::__core::result::Result::Ok(Stm{store:self.store,layout:self.layout,watch:#rt::WaitRegistry::try_with_cells(port,#rt::__core::option::Option::Some(N))?})
            }
        }
        impl<B:#rt::Backend,const N:#p::usize,P,D,const __Q:#p::usize,__Port:#rt::spi::WaitPort<{__Q}>>
            Stm<B,{N},P,D,#rt::WaitRegistry<__Port,{__Q}>> {
            #controls
        }
        impl<B:#rt::Rebase,const N:#p::usize,P,D,H:#rt::Notify> Stm<B,{N},P,D,H> {
            #rebase
        }
        pub trait Build<B:#rt::Backend>: #seal::Sealed {
            type Store;
            type Error;
            fn build(self) -> #result<Self::Store,Self::Error>;
        }
        impl<B:#rt::Backend> Stm<B> {
            pub fn with_layout<D:Build<B>>(layout:D) -> #result<D::Store,D::Error> {
                layout.build()
            }
        }
        pub struct Layout;
        pub struct Fixed<T,const L:#p::usize>([T;L]);
        impl Layout {
            pub fn fixed<T,const L:#p::usize>(initial:[T;L])->Fixed<T,{L}>{Fixed(initial)}
        }
        impl<const L:#p::usize> #seal::Sealed for Fixed<#p::u32,{L}> {}
        impl<B:#rt::Backend,const L:#p::usize> Build<B> for Fixed<#p::u32,{L}> {
            type Store=Stm<B,{L}>;
            type Error=#rt::Error;
            fn build(self)->#result<Self::Store,Self::Error>{
                if L==0 || L>#p::u32::MAX as #p::usize {
                    return #result::Err(#rt::Error::OutOfBounds);
                }
                #result::Ok(Stm{store:B::init(self.0),layout:#marker,watch:#rt::NoWait})
            }
        }
        impl<B:#rt::Backend,const N:#p::usize,H> Stm<B,{N},(),Fixed<#p::u32,{N}>,H> {
            pub fn values(&self)->Region<'_, B,{N},{N},#p::u32>{
                Region{owner:&self.store,slot:0,stride:1,record:#marker}
            }
            pub fn into_values(self)->[#p::u32;N]{B::into_values(self.store)}
        }
        pub struct TVar<'s,B:#rt::Backend,const N:#p::usize,T=#p::u32> {
            owner: &'s B::Store<{N}>, slot:#p::usize, record:#marker<T>,
        }
        pub struct TArray<'s,B:#rt::Backend,const N:#p::usize,const L:#p::usize,T=#p::u32> {
            owner: &'s B::Store<{N}>, slot:#p::usize, record:#marker<T>,
        }
        pub struct TArena<'s,B:#rt::Backend,const N:#p::usize,const L:#p::u32,T=#p::u32> {
            owner: &'s B::Store<{N}>, slot:#p::usize, record:#marker<T>,
        }
        pub struct TPool<'s,B:#rt::Backend,const N:#p::usize,const L:#p::u32,P,T=#p::u32> {
            owner:&'s B::Store<{N}>, slot:#p::usize, worker:#p::usize, record:#marker<(P,T)>,
        }
        #[derive(#rt::__core::marker::Copy, #rt::__core::clone::Clone, #rt::__core::fmt::Debug,
            #rt::__core::cmp::PartialEq, #rt::__core::cmp::Eq)]
        pub struct ArenaInit<T,const L:#p::usize>{
            pub root:#rt::__core::option::Option<#p::u32>,
            pub nodes:[T;L],
        }
        #region
        #owned
        #(#named)*
    }
}

fn region(segmented: bool, rt: &TokenStream) -> TokenStream {
    let p = quote!(#rt::__core::primitive);
    let result = quote!(#rt::__core::result::Result);
    let marker = quote!(#rt::__core::marker::PhantomData);
    let (name, params, args, owner, var, array, var_init, arr_init) = if segmented {
        (
            quote!(SegRegion),
            quote!(O),
            quote!(O),
            quote!(O),
            quote!(SegHandle<'s, O, SegVar<T>>),
            quote!(SegHandle<'s, O, SegArray<{ K }, T>>),
            quote!(SegHandle),
            quote!(SegHandle),
        )
    } else {
        (
            quote!(Region),
            quote!(B:#rt::Backend,const N:#p::usize),
            quote!(B, { N }),
            quote!(B::Store<{ N }>),
            quote!(TVar<'s, B, { N }, T>),
            quote!(TArray<'s, B, { N }, { K }, T>),
            quote!(TVar),
            quote!(TArray),
        )
    };
    let full = if segmented {
        quote!(SegHandle<'s, O, SegArray<{ L }, T>>)
    } else {
        quote!(TArray<'s, B, { N }, { L }, T>)
    };
    quote! {
        pub struct #name<'s,#params,const L:#p::usize,T>{
            owner:&'s #owner, slot:#p::usize, stride:#p::usize, record:#marker<T>,
        }
        impl<'s,#params,const L:#p::usize,T> #name<'s,#args,{L},T>{
            pub fn at(&self,index:#p::usize)->#result<#var,#rt::Error>{
                if index>=L { return #result::Err(#rt::Error::OutOfBounds); }
                // The concrete layout checked the entire region, including its last word.
                #result::Ok(#var_init{owner:self.owner,slot:self.slot+index*self.stride,record:#marker})
            }
            pub fn slice<const K:#p::usize>(&self,start:#p::usize)->#result<#array,#rt::Error>{
                if K==0 || K>L || start>L-K {return #result::Err(#rt::Error::OutOfBounds);}
                #result::Ok(#arr_init{owner:self.owner,slot:self.slot+start*self.stride,record:#marker})
            }
            pub fn array(&self)->#full{
                #arr_init{owner:self.owner,slot:self.slot,record:#marker}
            }
        }
    }
}

fn segmented_owner(values: &Values, rt: &TokenStream) -> TokenStream {
    let p = quote!(#rt::__core::primitive);
    let marker = quote!(#rt::__core::marker::PhantomData);
    let seg = quote!(#rt::segmented);
    let nodes = values.definitions.iter().enumerate().map(|(i, d)| {
        let name = ident(d.name());
        let cells = values.node_cells(i).unwrap();
        quote!(impl #seg::NodeCells for #name { const CELLS:#p::usize=#cells; })
    });
    let region = region(true, rt);
    let header = stm_ir::SEGMENTED_HEADER_WORDS as usize;
    let controls = super::waiter_controls(rt, quote!(self.watch));
    let rebase = super::rebase_method(
        rt,
        quote!(self.watch),
        quote!(#seg::Maintain::rebase(&mut self.owner)),
    );
    let management = super::waiting_management(rt, quote!(self.watch), quote!(self.owner));
    quote! {
        const _: [(); #header] = [(); #seg::header::WORDS];
        #(#nodes)*
        // Fix the hook in the original type name so UFCS resolves ordinary
        // management and growth rights before normalizing their loan types.
        #[doc(hidden)]
        pub struct SegNodes<O,D,H> { owner:O, layout:#marker<fn()->D>, watch:H }
        pub type Segmented<O,D>=SegNodes<O,D,#rt::NoWait>;
        impl<O,D> Segmented<O,D> {
            /// Attach a dedicated port. Panics if its storage is invalid or busy.
            pub fn with_waiters<const Q:#p::usize,P:#rt::spi::WaitPort<{Q}>>(
                self,port:P
            ) -> SegNodes<O,D,#rt::WaitRegistry<P,{Q}>> {
                self.try_with_waiters(port).expect("invalid or busy wait port")
            }
            /// Consume this store and attach a port with preallocated storage.
            pub fn try_with_waiters<const Q:#p::usize,P:#rt::spi::WaitPort<{Q}>>(
                self,port:P
            ) -> #rt::__core::result::Result<SegNodes<O,D,#rt::WaitRegistry<P,{Q}>>, #rt::WaitInitError> {
                #rt::__core::result::Result::Ok(SegNodes{owner:self.owner,layout:self.layout,watch:#rt::WaitRegistry::try_new(port)?})
            }
        }
        impl<S,D,const __Q:#p::usize,__Port:#rt::spi::WaitPort<{__Q}>>
            SegNodes<S,D,#rt::WaitRegistry<__Port,{__Q}>> {
            #controls
            #management
        }
        impl<S:#seg::Maintain,D,H:#rt::Notify> SegNodes<S,D,H> {
            #rebase
        }
        impl<O:#seg::Managed,D> Segmented<O,D>{
            pub fn management(&self)->O::Management<'_>{self.owner.management()}
        }
        impl<O:#seg::Maintain,D> Segmented<O,D>{
            pub fn resume_growth(&mut self)->#rt::retry::ResumeResult<O::Right<'_>>{
                self.owner.resume_growth()
            }
        }
        pub struct SegHandle<'s,O,T>{owner:&'s O,slot:#p::usize,record:#marker<T>}
        pub struct SegVar<T>(#marker<T>);
        pub struct SegArray<const L:#p::usize,T>(#marker<T>);
        #region
    }
}

fn named_layout(layout: &Layout, v: &Values, seal: &Ident, rt: &TokenStream) -> TokenStream {
    let name = &layout.name;
    let store = format_ident!("{name}Store");
    let n = layout.words;
    let p = quote!(#rt::__core::primitive);
    let marker = quote!(#rt::__core::marker::PhantomData);
    let result = quote!(#rt::__core::result::Result);
    let seg = quote!(#rt::segmented);
    let image = quote!(#seal::Image);
    let traits = image_traits(
        rt,
        layout
            .fields
            .iter()
            .filter(|f| matches!(f.kind, Kind::Fixed | Kind::Arena))
            .all(|f| image_is_total(v, f.ty)),
    );
    let mut fields = TokenStream::new();
    let mut params = TokenStream::new();
    let mut arguments = TokenStream::new();
    let mut init = TokenStream::new();
    let mut recover = TokenStream::new();
    let mut single = None;
    let mut methods = TokenStream::new();
    let mut reservation = quote!(());
    let mut factory = None;
    let segmented = layout
        .fields
        .iter()
        .any(|f| matches!(f.kind, Kind::Segmented(..)));
    for Field {
        name: field,
        len,
        ty,
        offset,
        cells,
        kind,
        ..
    } in &layout.fields
    {
        let length = *len as usize;
        let data = element(v, *ty, true, rt);
        let node = element(v, *ty, false, rt);
        match *kind {
            Kind::Fixed | Kind::Arena => {
                let arena = matches!(kind, Kind::Arena);
                let start = offset + usize::from(arena);
                let end = start + length * cells;
                let (ty, source, root) = if arena {
                    reservation = quote!(#rt::spi::TypedArena<#len,#node>);
                    methods.extend(quote! {
                        pub fn #field(&self)->TArena<'_,B,#n,#len,#node>{
                            TArena{owner:&self.store,slot:#offset,record:#marker}
                        }
                    });
                    init.extend(quote! {
                        #image::put(input.#field.root,&mut raw[#offset..#start],#len)?;
                    });
                    (
                        quote!(ArenaInit<#data,#length>),
                        quote!(input.#field.nodes),
                        Some(quote!(#image::get(&raw[#offset..#start]))),
                    )
                } else {
                    let (region, owner) = if segmented {
                        (
                            quote!(SegRegion<'_,O,#length,#data>),
                            quote!(SegRegion{owner:&self.owner,slot:#offset,stride:#cells,record:#marker}),
                        )
                    } else {
                        (
                            quote!(Region<'_,B,#n,#length,#data>),
                            quote!(Region{owner:&self.store,slot:#offset,stride:#cells,record:#marker}),
                        )
                    };
                    methods.extend(quote! {
                        pub fn #field(&self)->#region{#owner}
                    });
                    (quote!([#data;#length]), quote!(input.#field), None)
                };
                fields.extend(quote!(pub #field:#ty,));
                params.extend(quote!(#field:#ty,));
                arguments.extend(quote!(#field,));
                // Only arena references can fail, and no segmented layout has an arena.
                let check = if segmented {
                    quote!(.expect("Fixed has no references"))
                } else {
                    quote!(?)
                };
                init.extend(quote! {
                    for (out,value) in raw[#start..#end].chunks_exact_mut(#cells).zip(#source.iter().copied()) {
                        #image::put(value,out,#len)#check;
                    }
                });
                let array = quote!(#rt::__core::array::from_fn(|i|{
                    let start=#start+i*#cells;
                    #image::get(&raw[start..start+#cells])
                }));
                let content = match root {
                    Some(root) => quote!(ArenaInit{root:#root,nodes:#array}),
                    None => array,
                };
                if !arena && layout.fields.len() == 1 {
                    single = Some((ty, content));
                } else {
                    recover.extend(quote!(#field:#content,));
                }
            }
            Kind::Pool(policy) => {
                let policy = policy_marker(policy, rt);
                reservation = quote!(#rt::spi::Pool<#len,#policy,#node>);
                init.extend(quote! {
                    <#reservation>::initialize_with_cells(&mut raw,#offset,#cells)?;
                });
                let handle = quote!(TPool<'_,B,#n,#len,#reservation,#node>);
                methods.extend(quote! {
                    pub fn #field(&self)->#handle{self.pool_for_worker(0)}
                    pub fn pool_for_worker(&self,worker:#p::usize)->#handle{
                        TPool{owner:&self.store,slot:#offset,worker,record:#marker}
                    }
                });
            }
            Kind::Segmented(s, policy) => {
                let policy = policy_marker(policy, rt);
                let shape = quote!(#rt::SegmentedPool<#s,#len,#policy,#node>);
                factory = Some((
                    quote!(#seg::Factory<B,#n,#s,#len,#node,#policy>),
                    shape.clone(),
                    *offset,
                ));
                methods.extend(quote! {
                    pub fn #field(&self)->SegHandle<'_,O,#shape>{self.pool_for_worker(0)}
                    pub fn pool_for_worker(&self,worker:#p::usize)->SegHandle<'_,O,#shape>{
                        SegHandle{owner:&self.owner,slot:worker,record:#marker}
                    }
                });
            }
        }
    }
    if let Some((factory, shape, base)) = factory {
        let with_fixed = if fields.is_empty() {
            quote!(let raw=[0u32;#n];)
        } else {
            quote! {
                use #rt::__core::iter::Iterator as _;
                let mut raw=[0u32;#n];
                #init
            }
        };
        let result_name = format_ident!("{name}Values");
        let extraction = (!fields.is_empty()).then(|| {
            quote! {
                #[derive(#rt::__core::clone::Clone, #rt::__core::fmt::Debug,
                    #traits)]
                pub struct #result_name { #fields }
                impl<O:#seg::Recover<#n>,H> SegNodes<O,self::#name,H>{
                    pub fn into_values(self)->#result<self::#result_name,O::Error>{
                        let raw=self.owner.into_prefix()?;
                        #result::Ok(self::#result_name { #recover })
                    }
                }
            }
        });
        quote! {
            #extraction
            pub struct #name {
                #fields
                __initial_segments:#p::usize,
                __byte_budget:#p::u64,
            }
            impl #name {
                #[allow(clippy::too_many_arguments, reason="one initializer per named fixed region")]
                pub fn new(#params)->Self{
                    Self{#arguments __initial_segments:0,__byte_budget:#p::u64::MAX}
                }
                #[must_use]
                pub fn initial_segments(mut self,n:#p::usize)->Self{self.__initial_segments=n;self}
                #[must_use]
                pub fn byte_budget(mut self,n:#p::u64)->Self{self.__byte_budget=n;self}
            }
            pub type #store<O>=Segmented<O,self::#name>;
            impl<F> #seal::Sealed for #seg::Hosted<self::#name,F>{}
            impl<B:#rt::spi::SegmentedBackend,F:#factory> #seg::Plan<B,F> for self::#name {
                type Owner=F::Owner;
            }
            impl<B:#rt::spi::SegmentedBackend,F:#factory> Build<B> for #seg::Hosted<self::#name,F>{
                type Store=self::#store<F::Owner>;
                type Error=F::Error;
                fn build(self)->#result<Self::Store,Self::Error>{
                    let input=&self.0;
                    #with_fixed
                    let owner=self.1.build(raw,input.__initial_segments,input.__byte_budget)?;
                    if #rt::PoolOwner::header_base(&owner) != #base {
                        return #result::Err(F::INVALID_SHAPE);
                    }
                    #result::Ok(SegNodes{owner,layout:#marker,watch:#rt::NoWait})
                }
            }
            impl<O:#rt::PoolOwner<Pool=#shape>,H> SegNodes<O,self::#name,H>{#methods}
        }
    } else {
        let empty = fields.is_empty().then(|| {
            quote! {
                impl #name { pub fn empty()->Self{Self{}} }
            }
        });
        let prepare = (!fields.is_empty()).then(|| {
            quote! {
                use #rt::__core::iter::Iterator as _;
                let input=&self;
            }
        });
        let read = if fields.is_empty() {
            // A pool-only layout has no user-owned fields to recover.
            quote!()
        } else {
            let (ty, value) =
                single.unwrap_or_else(|| (quote!(self::#name), quote!(self::#name { #recover })));
            quote! {
                pub fn into_values(self)->#ty{
                    let raw=B::into_values(self.store);
                    #value
                }
            }
        };
        quote! {
            #[derive(#rt::__core::clone::Clone, #rt::__core::fmt::Debug,
                #traits)]
            pub struct #name { #fields }
            #empty
            pub type #store<B,H=#rt::NoWait>=Stm<B,#n,#reservation,self::#name,H>;
            impl #seal::Sealed for #name{}
            impl<B:#rt::Backend> Build<B> for self::#name{
                type Store=self::#store<B>;
                type Error=#rt::Error;
                fn build(self)->#result<Self::Store,Self::Error>{
                    #prepare
                    let mut raw=[0u32;#n];
                    #init
                    #result::Ok(Stm{store:B::init(raw),layout:#marker,watch:#rt::NoWait})
                }
            }
            impl<B:#rt::Backend,H> Stm<B,#n,#reservation,self::#name,H>{
                #methods
                #read
            }
        }
    }
}
