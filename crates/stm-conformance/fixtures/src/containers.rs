//! Expose physical images only on private conformance copies.
use proc_macro2::TokenStream;
use quote::quote;

pub(super) fn inject(input: TokenStream) -> syn::Result<TokenStream> {
    let module = stm_compiler::containers::generated_source(input)?;
    Ok(super::augment(
        module,
        quote! {
            pub(crate) const LAYOUT:__c::Layout=__LAYOUT;
            pub(crate) const TOTAL:usize=__TOTAL;
            impl<B: ::stm::Backend> Stm<B> {
                pub(crate) fn into_values(self)->[u32;TOTAL]{self.0.into_values()}
            }
        },
    ))
}
