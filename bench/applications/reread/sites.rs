//! Inspect the actual benchmark DSL with the compiler from the release build.
//! Count source sites before inlining, independently of measured execution counts.
#![forbid(unsafe_code)]

use std::fs;
use stm_compiler::{compile, containers, generated_source};

fn shared_bank(body: &str) {
    let source = containers::generated_source(body.parse().unwrap())
        .unwrap()
        .to_string();
    for (name, reads) in [("read8", 8), ("increment", 1)] {
        let (_, tail) = source.split_once(&format!("pub mod {name} ")).unwrap();
        let code = tail.split("pub mod ").next().unwrap();
        let plain = code.matches("tx . read (").count();
        assert_eq!(plain, reads, "{name}");
        assert!(!code.contains("read_revisit") && !code.contains("prefetch_loop"));
        println!("short,{name},{plain},0,0,0");
    }
}

fn main() {
    println!("workload,transaction,plain,selective,position,loop_prefetch");
    for app in [
        "vacation",
        "intruder",
        "labyrinth",
        "kmeans",
        "short",
        "loops",
    ] {
        let path = match app {
            "short" => "crates/stm-workloads/src/shared/bank.rs".to_owned(),
            "loops" => "crates/stm-bench/examples/ss_search/loops.rs".to_owned(),
            _ => format!("crates/stm-bench/src/stamp/{app}.rs"),
        };
        // The outer macro closing brace is at column zero in these fixtures.
        let raw = fs::read_to_string(path).unwrap();
        let (_, tail) = raw.split_once("stm_module! {").unwrap();
        let (body, _) = tail.split_once("\n}").unwrap();
        if app == "short" {
            shared_bank(body);
            continue;
        }
        let module = compile(body.parse().unwrap()).unwrap();
        let source = generated_source(&module).to_string();
        let mut bodies = source.split("fn body ").skip(1);
        for tx in module.transactions {
            let code = bodies.next().unwrap();
            let name = tx.name.to_string();
            let count = |method: &str| {
                code.split("Attempt :: ")
                    .skip(1)
                    .filter(|s| s.split_whitespace().next() == Some(method))
                    .count()
            };
            let plain = count("read");
            let sel = count("read_revisit");
            let pos = count("read_revisit_at") + count("read_revisit_next");
            let pref = count("prefetch_loop");
            let writes = count("write_revisit");
            assert_eq!(writes, usize::from(app == "labyrinth" && name == "reserve"));
            println!("{app},{name},{plain},{sel},{pos},{pref}");
            let expected = match (app, name.as_str()) {
                ("vacation", "reserve") => (2, 0, 0),
                ("labyrinth", "reserve") => (0, 3, 1),
                ("loops", "twice") => (0, 1, 1),
                ("loops", "gather") => (0, 2, 1),
                ("loops", "single" | "early") => (0, 0, 1),
                _ => (0, 0, 0),
            };
            assert_eq!((sel, pos, pref), expected, "{app}/{name}");
        }
        assert!(bodies.next().is_none());
    }
}
