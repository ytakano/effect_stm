//! Verify generated call sites, before inlining, for the three fixed-store STAMP pilots.
//! Usage: verify_hints trial|conditional SOURCE_ROOT
#![forbid(unsafe_code)]

use proc_macro2::{Delimiter, TokenStream, TokenTree::*};
use std::{collections::BTreeMap, env, error::Error, fs, path::Path};
use stm_compiler::{compile, generated_source};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn input(path: &Path) -> Result<TokenStream> {
    let tokens: TokenStream = fs::read_to_string(path)?.parse()?;
    let items: Vec<_> = tokens.into_iter().collect();
    let mut macros = items.windows(3).filter_map(|w| match w {
        [Ident(name), Punct(bang), Group(body)]
            if name == "stm_module" && bang.as_char() == '!' =>
        {
            Some(body.stream())
        }
        _ => None,
    });
    match (macros.next(), macros.next()) {
        (Some(body), None) => Ok(body),
        _ => Err(format!("{} requires one top-level stm_module!", path.display()).into()),
    }
}

fn modules(tokens: TokenStream) -> BTreeMap<String, TokenStream> {
    let items: Vec<_> = tokens.into_iter().collect();
    let mut found = BTreeMap::new();
    for window in items.windows(4) {
        if let [Ident(vis), Ident(keyword), Ident(name), Group(body)] = window
            && vis == "pub"
            && keyword == "mod"
            && body.delimiter() == Delimiter::Brace
        {
            assert!(
                found.insert(name.to_string(), body.stream()).is_none(),
                "duplicate module {name}"
            );
        }
    }
    found
}

fn calls(tokens: TokenStream, counts: &mut BTreeMap<String, usize>) {
    let items: Vec<_> = tokens.into_iter().collect();
    for window in items.windows(5) {
        if let [Ident(owner), Punct(a), Punct(b), Ident(method), Group(args)] = window
            && (owner == "Attempt" || owner == "Watch")
            && a.as_char() == ':'
            && b.as_char() == ':'
            && args.delimiter() == Delimiter::Parenthesis
        {
            *counts.entry(format!("{owner}::{method}")).or_default() += 1;
        }
    }
    for item in items {
        if let Group(g) = item {
            calls(g.stream(), counts);
        }
    }
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [stage, root] = args.as_slice() else {
        return Err("usage: verify_hints trial|conditional SOURCE_ROOT".into());
    };
    let conditional = match stage.as_str() {
        "trial" => false,
        "conditional" => true,
        _ => return Err("expected trial or conditional".into()),
    };
    let dir = Path::new(root).join("crates/stm-bench/src/stamp");
    println!(
        "stage,app,transaction,read_single,read_leading,write_after_single,write,commit,commit_read_only"
    );
    for (app, target, expected) in [
        ("intruder", Some("capture"), 5),
        ("labyrinth", Some("pop"), 5),
        ("vacation", None, 4),
    ] {
        let module = compile(input(&dir.join(format!("{app}.rs")))?)?;
        assert_eq!(module.transactions.len(), expected, "{app}");
        let outer = modules(generated_source(&module))
            .remove(&module.name.to_string())
            .ok_or_else(|| format!("missing generated module for {app}"))?;
        let mut bodies = modules(outer);
        let mut seen = false;
        for tx in module.transactions {
            let name = tx.name.to_string();
            let body = bodies
                .remove(&name)
                .ok_or_else(|| format!("missing {app}/{name}"))?;
            let mut counts = BTreeMap::new();
            calls(body, &mut counts);
            let count = |key: &str| counts.get(key).copied().unwrap_or_default();
            let single = count("Attempt::read_single");
            let leading = count("Attempt::read_leading");
            let paired = count("Attempt::write_after_single");
            let write = count("Attempt::write");
            let commit = count("Watch::commit");
            let ro = count("Watch::commit_read_only");
            let selected = target == Some(name.as_str());
            let read_only = tx.program.effects().write_bound() == 0;
            assert_eq!(
                (commit, ro),
                (usize::from(!read_only), usize::from(read_only)),
                "{app}/{name}"
            );
            assert_eq!(paired, usize::from(conditional && selected), "{app}/{name}");
            if selected {
                seen = true;
                let expected = if conditional {
                    (1, 0, 0, 1)
                } else {
                    (0, 1, 1, 1)
                };
                assert_eq!((single, leading, write, commit), expected, "{app}/{name}");
            }
            println!("{stage},{app},{name},{single},{leading},{paired},{write},{commit},{ro}");
        }
        assert_eq!(seen, target.is_some(), "missing target in {app}");
    }
    Ok(())
}
