//! Count generated single-read call sites before inlining or execution.
#![forbid(unsafe_code)]

use proc_macro2::{Delimiter, TokenStream, TokenTree::*};
use std::{collections::BTreeMap, env, error::Error, fmt::Write, fs};
use stm_compiler::{compile, containers, generated_source};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn modules(tokens: TokenStream) -> BTreeMap<String, TokenStream> {
    let items: Vec<_> = tokens.into_iter().collect();
    let mut modules = BTreeMap::new();
    for window in items.windows(4) {
        if let [Ident(vis), Ident(keyword), Ident(name), Group(body)] = window
            && vis == "pub"
            && keyword == "mod"
            && body.delimiter() == Delimiter::Brace
        {
            modules.insert(name.to_string(), body.stream());
        }
    }
    modules
}

fn calls(tokens: TokenStream) -> usize {
    let items: Vec<_> = tokens.into_iter().collect();
    let mut count = 0;
    for window in items.windows(3) {
        // Both Attempt::read_single(...) and tx.read_single(...) are emitted.
        if let [Punct(p), Ident(method), Group(args)] = window
            && matches!(p.as_char(), ':' | '.')
            && method == "read_single"
            && args.delimiter() == Delimiter::Parenthesis
        {
            count += 1;
        }
    }
    for item in items {
        if let Group(group) = item {
            count += calls(group.stream());
        }
    }
    count
}

fn inspect(input: TokenStream, path: &str, csv: &mut String) -> Result<()> {
    let store = containers::has_shared(&input) || containers::has_store(&input);
    let (name, transactions, generated) = if store {
        let m = containers::compile(input.clone())?;
        let names: Vec<_> = m.transactions.into_iter().map(|tx| tx.name).collect();
        (m.name, names, containers::generated_source(input)?)
    } else {
        let m = compile(input)?;
        let generated = generated_source(&m);
        let names = m.transactions.into_iter().map(|tx| tx.name).collect();
        (m.name, names, generated)
    };
    let root = modules(generated)
        .remove(&name.to_string())
        .ok_or_else(|| format!("missing generated module {name}"))?;
    let mut bodies = modules(root);
    for tx in transactions {
        let body = bodies
            .remove(&tx.to_string())
            .ok_or_else(|| format!("missing generated transaction {name}::{tx}"))?;
        writeln!(csv, "\"{path}\",{name},{tx},{}", calls(body))?;
    }
    Ok(())
}

fn main() -> Result<()> {
    let mut csv = String::from("source,module,transaction,read_single\n");
    let mut paths = env::args().skip(1).peekable();
    if paths.peek().is_none() {
        return Err("usage: single_sites FILE.rs ...".into());
    }
    for path in paths {
        let input: TokenStream = fs::read_to_string(&path)?.parse()?;
        let items: Vec<_> = input.into_iter().collect();
        let mut found = false;
        for window in items.windows(3) {
            if let [Ident(name), Punct(bang), Group(body)] = window
                && name == "stm_module"
                && bang.as_char() == '!'
            {
                inspect(body.stream(), &path.replace('"', "\"\""), &mut csv)
                    .map_err(|e| format!("{path}: {e}"))?;
                found = true;
            }
        }
        if !found {
            return Err(format!("{path}: no top-level stm_module! invocation").into());
        }
    }
    print!("{csv}");
    Ok(())
}
