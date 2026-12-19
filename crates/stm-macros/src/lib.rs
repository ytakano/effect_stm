//! Procedural macro entry point for the EffectSTM compiler.
#![forbid(unsafe_code)]

use proc_macro::TokenStream;

#[proc_macro]
pub fn stm_module(input: TokenStream) -> TokenStream {
    stm_compiler::expand(input.into())
        .unwrap_or_else(|error| error.into_compile_error())
        .into()
}
