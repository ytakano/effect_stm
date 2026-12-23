//! Build the private RQ1 modules from the ordinary workload declarations.
use quote::ToTokens;
use sha2::{Digest, Sha256};
use std::{fs, path::Path};
use syn::{
    ExprMethodCall, ImplItem, ImplItemFn, Item, ItemImpl, ItemMod, parse_quote, visit_mut::VisitMut,
};

#[allow(dead_code, reason = "only the padded ring and list are measured")]
#[path = "../../stm-workloads/src/shared.rs"]
mod workloads;

#[cfg(feature = "ss-stm")]
#[path = "../../stm-workloads/src/transactions.rs"]
mod explicit;

#[macro_export]
macro_rules! stm_module {
    (pub mod $name:ident $body:tt) => {
        pub fn $name() -> &'static str {
            stringify!(pub mod $name $body)
        }
    };
}

const HANDWRITTEN: &str = include_str!("../src/codegen/bodies/handwritten.rs");

// Match the entire call and fail closed on generator changes. In particular,
// the metered fallback in run() must keep calling the ordinary run_inner().
struct Redirect {
    call: ExprMethodCall,
    count: usize,
}

impl VisitMut for Redirect {
    fn visit_expr_method_call_mut(&mut self, node: &mut ExprMethodCall) {
        if *node == self.call {
            node.method = quote::format_ident!("{}_handwritten", node.method);
            self.count += 1;
        }
        syn::visit_mut::visit_expr_method_call_mut(self, node);
    }
}

fn alternate(original: &ImplItemFn, call: ExprMethodCall) -> ImplItem {
    let mut method = original.clone();
    method.sig.ident = quote::format_ident!("{}_handwritten", original.sig.ident);
    let mut redirect = Redirect { call, count: 0 };
    redirect.visit_block_mut(&mut method.block);
    assert_eq!(redirect.count, 1, "unexpected caller {}", method.sig.ident);
    ImplItem::Fn(method)
}

fn method<'a>(implementation: &'a ItemImpl, name: &str) -> &'a ImplItemFn {
    implementation
        .items
        .iter()
        .find_map(|item| match item {
            ImplItem::Fn(f) if f.sig.ident == name => Some(f),
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing generated method {name}"))
}

fn attach(module: &mut ItemMod, mut handwritten: ImplItemFn, hash: &mut Sha256) {
    let transaction = &handwritten.sig.ident;
    let (_, items) = module.content.as_mut().unwrap();
    let implementation = items
        .iter_mut()
        .find_map(|item| match item {
            Item::Impl(i) if i.trait_.is_none() => Some(i),
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing Call implementation for {transaction}"));
    hash.update(transaction.to_string());
    hash.update(method(implementation, "body").to_token_stream().to_string());
    let inner = alternate(
        method(implementation, "run_inner"),
        parse_quote!(self.body(&mut tx)),
    );
    let run = alternate(
        method(implementation, "run"),
        parse_quote!(self.run_inner::<R, W, false>(cx, policy)),
    );
    handwritten.sig.ident = parse_quote!(body_handwritten);
    implementation
        .items
        .extend([ImplItem::Fn(handwritten), inner, run]);
}

pub fn generate(out: &Path) {
    #[cfg(feature = "ss-stm")]
    generate_transfer(out);
    use workloads::{
        bank, bits, loops,
        measured::{nodes, ring},
    };
    for file in [
        "build/codegen.rs",
        "../stm-workloads/src/shared.rs",
        "../stm-workloads/src/shared/bank.rs",
        "src/codegen/bodies/handwritten.rs",
    ] {
        println!("cargo:rerun-if-changed={file}");
    }
    let mut handwritten = syn::parse_str::<ItemImpl>(HANDWRITTEN).unwrap().items;
    assert_eq!(handwritten.len(), 7);
    let mut generated = Sha256::new();
    let mut source = String::new();
    for dsl in [bank(), bits(), loops(), ring(), nodes()] {
        let tokens = stm_compiler::containers::generated_source(dsl.parse().unwrap()).unwrap();
        let mut module = syn::parse2::<ItemMod>(tokens).unwrap();
        for item in &mut module.content.as_mut().unwrap().1 {
            let Item::Mod(transaction) = item else {
                continue;
            };
            if let Some(i) = handwritten.iter().position(
                |item| matches!(item, ImplItem::Fn(f) if f.sig.ident == transaction.ident),
            ) {
                let ImplItem::Fn(body) = handwritten.remove(i) else {
                    unreachable!()
                };
                attach(transaction, body, &mut generated);
            }
        }
        module.attrs.push(parse_quote! {
            #[allow(
                dead_code, unused_imports, unused_braces,
                clippy::possible_missing_else, clippy::chunks_exact_to_as_chunks,
                clippy::needless_return, clippy::let_unit_value, clippy::identity_op,
                reason = "complete DSL expansion serialized as tokens"
            )]
        });
        source.push_str(&module.into_token_stream().to_string());
        source.push('\n');
    }
    assert!(handwritten.is_empty(), "unmatched handwritten body");
    fs::write(out.join("codegen.rs"), source).unwrap();
    for (name, hash) in [
        ("GENERATED", generated.finalize()),
        ("HANDWRITTEN", Sha256::digest(HANDWRITTEN)),
    ] {
        let hex = hash.iter().map(|b| format!("{b:02x}")).collect::<String>();
        println!("cargo:rustc-env=CODEGEN_{name}={hex}");
    }
}

#[cfg(feature = "ss-stm")]
fn generate_transfer(out: &Path) {
    println!("cargo:rerun-if-changed=../stm-workloads/src/transactions.rs");
    // Reject unsupported shapes only when the experiment includes this
    // file. Ordinary benchmark builds never depend on specialization.
    let source = match stm_compiler::joined_transfer_source(explicit::bank().parse().unwrap()) {
        Ok(Some(bank)) => quote::quote! {
            #[allow(
                dead_code, unused_imports, unused_braces,
                clippy::possible_missing_else, clippy::chunks_exact_to_as_chunks,
                clippy::needless_return, clippy::let_unit_value, clippy::identity_op,
                reason = "complete DSL expansion serialized as tokens"
            )]
            #[allow(clippy::new_without_default, reason = "generated Context uses explicit initialization")]
            #bank
        },
        Ok(None) => quote::quote! { compile_error!("ineligible bank transfer"); },
        Err(error) => error.into_compile_error(),
    };
    fs::write(out.join("join_transfer.rs"), source.to_string()).unwrap();
}
