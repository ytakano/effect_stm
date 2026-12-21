//! Procedural macro entry point for the EffectSTM compiler.
#![forbid(unsafe_code)]

use proc_macro::TokenStream;

#[proc_macro]
pub fn stm_module(input: TokenStream) -> TokenStream {
    use stm_compiler::PoolPolicy::*;
    if !cfg!(feature = "explicit-layout") {
        return stm_compiler::expand_shared(input.into())
            .unwrap_or_else(|error| error.into_compile_error())
            .into();
    }
    let mut policies = Vec::<stm_compiler::Selection>::new();
    if cfg!(feature = "free-list") {
        policies.push(FreeList.into());
    }
    if cfg!(feature = "bitmap") {
        policies.push(Bitmap.into());
    }
    if cfg!(feature = "hierarchical-bitmap") {
        policies.push(HierarchicalBitmap.into());
    }
    if cfg!(feature = "worker-free-list") {
        policies.push(stm_compiler::Selection::WorkerLists);
    }
    if cfg!(feature = "indexed") {
        policies.push(Indexed.into());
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
