//! Raw SPI owners for physical-image and scripted segmented tests only.
//! Forward to the same binding checks, generated Call and attempt bodies
//! used by the typed layout. Do not expose the owner of an application store.
use proc_macro2::{Ident, Span, TokenStream};
use quote::{format_ident, quote};
use stm_ir::{Argument, Type};

pub(super) fn inject(module: &stm_compiler::Module, source: TokenStream) -> TokenStream {
    let bindings = module.transactions.iter().filter_map(|tx| {
        let program = &tx.program;
        let args = program.arguments();
        if !args.iter().any(|arg| arg.is_segmented()) {
            return None;
        }
        let name = &tx.name;
        let value_type = |ty| match ty {
            Type::U8 => quote!(u8),
            Type::I8 => quote!(i8),
            Type::U16 => quote!(u16),
            Type::I16 => quote!(i16),
            Type::U32 => quote!(u32),
            Type::I32 => quote!(i32),
            Type::U64 => quote!(u64),
            Type::I64 => quote!(i64),
            Type::F32 => quote!(f32),
            Type::F64 => quote!(f64),
            Type::Bool => quote!(bool),
            Type::Struct(id) | Type::Enum(id) => {
                let id = Ident::new(program.values().definitions[id].name(), Span::call_site());
                quote!(super::#id)
            }
            _ => unreachable!("verified transaction input"),
        };
        let params = args.iter().enumerate().map(|(i, arg)| {
            let param = format_ident!("arg{i}");
            let ty = match *arg {
                Argument::SegmentedPool(..) => quote!(super::SegHandle<'s, O, O::Pool>),
                Argument::Var(t) => {
                    let ty = value_type(t);
                    quote!(super::SegHandle<'s, O, super::SegVar<#ty>>)
                }
                Argument::Array(len, t) => {
                    let ty = value_type(t);
                    let len = len as usize;
                    quote!(super::SegHandle<'s, O, super::SegArray<#len,#ty>>)
                }
                _ => value_type(arg.value_type().expect("one segmented reservation")),
            };
            quote!(#param: #ty)
        });
        let inputs = (0..args.len()).map(|i| format_ident!("arg{i}"));
        Some(quote! {
            pub(crate) fn #name<'s, O: ::stm::PoolOwner>(owner: &'s O, #(#params),*)
                -> Result<super::#name::Call<'s, O>, ::stm::Error>
            where O::Pool: super::#name::selected::Shape {
                super::#name::bind_owner(owner, #(#inputs),*)
            }
        })
    });
    super::augment(
        source,
        quote! {
            pub(crate) mod fixture {
                use core::marker::PhantomData;
                pub(crate) fn pool<O: ::stm::PoolOwner>(owner: &O) -> super::SegHandle<'_, O, O::Pool> {
                    pool_for_worker(owner, 0)
                }
                pub(crate) fn pool_for_worker<O: ::stm::PoolOwner>(
                    owner: &O, worker: usize
                ) -> super::SegHandle<'_, O, O::Pool> {
                    super::SegHandle { owner, slot: worker, record: PhantomData }
                }
                // The typed cross-region fixture has exactly one user word.
                pub(crate) fn prefix<O: ::stm::PoolOwner>(owner: &O) -> super::SegRegion<'_, O, 1, u32> {
                    assert_eq!(owner.header_base(), 1);
                    super::SegRegion { owner, slot: 0, stride: 1, record: PhantomData }
                }
                #(#bindings)*
            }
        },
    )
}
