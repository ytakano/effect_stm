//! Physical-image fixtures for conformance tests only. Recompile the same DSL
//! and put each probe inside its own private copy of the generated module.
//! The shipped macros and workloads have no test flag or access hook.
#![forbid(unsafe_code)]
use proc_macro2::{Group, TokenStream, TokenTree};
use quote::quote;
use stm_compiler::{PoolPolicy::*, Selection};
mod containers;
mod fixed;
mod segmented;

#[proc_macro]
pub fn stm_module(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    expand(input.into())
        .unwrap_or_else(|err| err.into_compile_error())
        .into()
}

fn expand(tokens: TokenStream) -> syn::Result<TokenStream> {
    let module = if stm_compiler::containers::has_store(&tokens) {
        containers::inject(tokens)?
    } else {
        let policies = [
            FreeList.into(),
            Bitmap.into(),
            HierarchicalBitmap.into(),
            Selection::WorkerLists,
            Indexed.into(),
        ];
        let (module, source) = stm_compiler::generated_source_for(tokens, &policies)?;
        let is_segmented = module
            .transactions
            .iter()
            .flat_map(|tx| tx.program.arguments())
            .any(|a| a.is_segmented());
        let source = fixed::inject(&module, source);
        if is_segmented {
            segmented::inject(&module, source)
        } else {
            source
        }
    };
    Ok(quote!(#[cfg(test)] #module))
}

fn augment(module: TokenStream, helpers: TokenStream) -> TokenStream {
    let mut items: Vec<_> = module.into_iter().collect();
    let Some(TokenTree::Group(body)) = items.pop() else {
        panic!("expected a module body")
    };
    let mut contents = body.stream();
    contents.extend(helpers);
    items.push(TokenTree::Group(Group::new(body.delimiter(), contents)));
    items.into_iter().collect()
}
