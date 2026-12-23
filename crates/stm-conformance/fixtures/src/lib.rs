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

/// Expose the unmodified body on a private test copy, so conformance checks
/// can observe the exit reason before the non-waiting API maps it to a fault.
#[proc_macro]
pub fn body_fixture(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    fn expose(tokens: TokenStream) -> TokenStream {
        let mut items = tokens.into_iter().peekable();
        let mut out = TokenStream::new();
        while let Some(item) = items.next() {
            match item {
                TokenTree::Group(g) => {
                    let group = Group::new(g.delimiter(), expose(g.stream()));
                    out.extend([TokenTree::Group(group)]);
                }
                TokenTree::Ident(ref id)
                    if id == "fn"
                        && matches!(items.peek(), Some(TokenTree::Ident(name)) if name == "body") =>
                {
                    out.extend(quote!(pub(crate) fn));
                }
                _ => out.extend([item]),
            }
        }
        out
    }
    let input = input.into();
    let generated = if stm_compiler::containers::has_store(&input)
        || stm_compiler::containers::has_shared(&input)
    {
        stm_compiler::containers::generated_source(input)
    } else {
        stm_compiler::generated_source_for(input, &[FreeList]).map(|(_, t)| t)
    };
    let module = expose(generated.unwrap_or_else(|e| e.into_compile_error()));
    quote!(#[cfg(test)] #module).into()
}
