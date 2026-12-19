//! Procedural macro entry point for the EffectSTM compiler.
#![forbid(unsafe_code)]

use proc_macro::TokenStream;

#[proc_macro]
pub fn stm_module(input: TokenStream) -> TokenStream {
    use stm_compiler::PoolPolicy::*;
    let mut policies = Vec::new();
    if cfg!(feature = "free-list") {
        policies.push(FreeList);
    }
    if cfg!(feature = "bitmap") {
        policies.push(Bitmap);
    }
    if cfg!(feature = "hierarchical-bitmap") {
        policies.push(HierarchicalBitmap);
    }
    let result = if policies.is_empty() {
        stm_compiler::expand(input.into())
    } else {
        stm_compiler::expand_for(input.into(), &policies)
    };
    result
        .unwrap_or_else(|error| error.into_compile_error())
        .into()
}
