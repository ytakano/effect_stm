//! Inspect padded and deliberately corrupted physical images. None of these
//! helpers is emitted by the target macro. Keep the production transaction,
//! handle identity checks and attempt loop intact.
use proc_macro2::{Ident, Span, TokenStream};
use quote::quote;
use stm_ir::{Type, TypeDef};

fn scalar_check(ty: Type, offset: usize) -> Option<TokenStream> {
    let max = match ty {
        Type::Bool => 1,
        Type::I8 | Type::U8 => u32::from(u8::MAX),
        Type::I16 | Type::U16 => u32::from(u16::MAX),
        _ => return None,
    };
    Some(quote!(&& words[#offset] <= #max))
}

pub(super) fn inject(module: &stm_compiler::Module, source: TokenStream) -> TokenStream {
    let v = module.transactions[0].program.values();
    let nodes = v.definitions.iter().enumerate().map(|(i, d)| {
        let name = Ident::new(d.name(), Span::call_site());
        let cells = v.node_cells(i).unwrap();
        let checks = v
            .node_fields(v.node_type(i).unwrap())
            .unwrap()
            .filter_map(|field| {
                let j = field.word;
                match field.ty {
                    Type::NodeRef(_) => Some(quote!(&& words[#j]<=len)),
                    Type::Enum(id) => {
                        let TypeDef::Enum(e) = &v.definitions[id] else {
                            unreachable!()
                        };
                        let variants = e.variants.iter().enumerate().map(|(tag, variant)| {
                            let tag = tag as u32;
                            let mut offset = j + 1;
                            let mut checks = TokenStream::new();
                            for (_, ty) in &variant.fields {
                                checks.extend(scalar_check(*ty, offset));
                                offset += v.fixed_cells(*ty).unwrap();
                            }
                            let end = j + field.words();
                            quote!(#tag => words[#offset..#end].iter().all(|&n|n==0) #checks,)
                        });
                        Some(quote!(&& match words[#j] {#(#variants)* _=>false}))
                    }
                    ty => scalar_check(ty, j),
                }
            });
        quote! {
            impl NodeValue for #name {
                const CELLS: usize=#cells;
                fn valid(words:&[u32],len:u32)->bool {words.len()==#cells #(#checks)*}
            }
        }
    });
    super::augment(
        source,
        quote! {
            pub(crate) trait NodeValue {
                const CELLS:usize;
                fn valid(words:&[u32],len:u32)->bool;
            }
            impl NodeValue for u32 {
                const CELLS:usize=1;
                fn valid(_: &[u32], _:u32)->bool {true}
            }
            impl NodeValue for f32 {
                const CELLS:usize=1;
                fn valid(words: &[u32], _:u32)->bool {words.len()==1}
            }
            impl NodeValue for f64 {
                const CELLS:usize=2;
                fn valid(words: &[u32], _:u32)->bool {words.len()==2}
            }
            #(#nodes)*
            pub(crate) struct Image<B: ::stm::Backend,const N:usize,P=()> {
                db: Stm<B,N,P,()>,
                reservation:P,
            }
            impl<B: ::stm::Backend,const N:usize,P> ::core::ops::Deref for Image<B,N,P>{
                type Target=Stm<B,N,P,()>;
                fn deref(&self)->&Self::Target{&self.db}
            }
            impl<B: ::stm::Backend,const N:usize,P> ::core::ops::DerefMut for Image<B,N,P>{
                fn deref_mut(&mut self)->&mut Self::Target{&mut self.db}
            }
            impl<B: ::stm::Backend,const N:usize> Image<B,N> {
                pub(crate) fn blank<const L:u32,T:NodeValue>(base:usize)
                    -> Result<Image<B,N,::stm::spi::TypedArena<L,T>>,::stm::Error>{
                    Self::from_arena(base,[0;N])
                }
                pub(crate) fn from_arena<const L:u32,T:NodeValue>(base:usize, raw:[u32;N])
                    -> Result<Image<B,N,::stm::spi::TypedArena<L,T>>,::stm::Error>{
                    let reservation=::stm::spi::TypedArena::reserve(base,N,T::CELLS)?;
                    if raw[base]>L || !raw[base+1..].chunks_exact(T::CELLS).take(L as usize).all(|w|T::valid(w,L)){
                        return Err(::stm::Error::OutOfBounds);
                    }
                    Ok(Image::install(raw,reservation))
                }
                pub(crate) fn pool<const L:u32,T:NodeValue,M: ::stm::PoolPolicy>(base:usize)
                    -> Result<Image<B,N,::stm::spi::TypedPool<L,T,M>>,::stm::Error>{
                    let mut raw=[0;N];
                    let reservation=::stm::spi::Pool::initialize_with_cells(&mut raw,base,T::CELLS)?;
                    Ok(Image::install(raw,reservation))
                }
            }
            impl<B: ::stm::Backend,const N:usize,P> Image<B,N,P>{
                pub(crate) fn install(raw:[u32;N],reservation:P)->Self{
                    Self{db:Stm{store:B::init(raw),layout: ::core::marker::PhantomData,watch: ::stm::NoWait},reservation}
                }
                pub(crate) fn image(self)->[u32;N]{B::into_values(self.db.store)}
            }
            impl<B: ::stm::Backend,const N:usize,P: ::stm::spi::Reservation> Image<B,N,P>{
                fn check(&self,base:usize,len:usize)->Result<(),::stm::Error>{
                    if len==0 || base.checked_add(len).is_none_or(|end|end>N||self.reservation.overlaps(base,end)) {
                        return Err(::stm::Error::OutOfBounds);
                    }
                    Ok(())
                }
                pub(crate) fn probe(&self,slot:usize)->Result<TVar<'_,B,N>,::stm::Error>{
                    self.check(slot,1)?;
                    Ok(TVar{owner:&self.db.store,slot,record: ::core::marker::PhantomData})
                }
                pub(crate) fn probe_range<const L:usize>(&self,slot:usize)->Result<TArray<'_,B,N,L>,::stm::Error>{
                    self.check(slot,L)?;
                    Ok(TArray{owner:&self.db.store,slot,record: ::core::marker::PhantomData})
                }
                pub(crate) fn probe_arena<const L:u32>(&self,slot:usize)->Result<TArena<'_,B,N,L>,::stm::Error>{
                    if L==0 {return Err(::stm::Error::OutOfBounds);}
                    self.check(slot,L as usize+1)?;
                    Ok(TArena{owner:&self.db.store,slot,record: ::core::marker::PhantomData})
                }
            }
            impl<B: ::stm::Backend,const N:usize,const L:u32,T> Image<B,N,::stm::spi::TypedArena<L,T>>{
                pub(crate) fn nodes(&self)->TArena<'_,B,N,L,T>{
                    TArena{owner:&self.db.store,slot:self.reservation.base(),record: ::core::marker::PhantomData}
                }
            }
            impl<B: ::stm::Backend,const N:usize,const L:u32,T,M: ::stm::PoolPolicy> Image<B,N,::stm::spi::Pool<L,M,T>>{
                pub(crate) fn pool_for_worker(&self,worker:usize)->TPool<'_,B,N,L,::stm::spi::Pool<L,M,T>,T>{
                    TPool{owner:&self.db.store,slot:self.reservation.base(),worker,record: ::core::marker::PhantomData}
                }
            }
        },
    )
}
