use super::{Definition, Trace};
use std::{fs, io, path::PathBuf};

pub(super) fn difference<const S: usize, T: std::fmt::Debug + Eq>(
    expected: &Trace<S, T>,
    actual: &Trace<S, T>,
) -> String {
    for i in 0..expected.attempts.len().max(actual.attempts.len()) {
        let (Some(a), Some(b)) = (expected.attempts.get(i), actual.attempts.get(i)) else {
            return format!("attempt={} operation=0 (missing attempt)", i + 1);
        };
        for j in 0..a.events.len().max(b.events.len()) {
            if a.events.get(j) != b.events.get(j) {
                return format!("attempt={} operation={j}", i + 1);
            }
        }
        if a != b {
            return format!(
                "attempt={} operation={} (logical sets)",
                i + 1,
                a.events.len().saturating_sub(1)
            );
        }
    }
    if expected == actual {
        return "program metadata before begin".to_string();
    }
    format!(
        "attempt={} operation=<end> (request outcome or final state)",
        expected.attempts.len()
    )
}

pub(super) fn save<const R: usize, const W: usize, const S: usize, T: std::fmt::Debug + Eq>(
    definition: &Definition,
    case: &impl std::fmt::Debug,
    expected: &Trace<S, T>,
    actual: &Trace<S, T>,
) -> io::Result<PathBuf> {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/counterexamples");
    fs::create_dir_all(&directory)?;
    let path = directory.join(format!(
        "{}-{}-{}.txt",
        std::process::id(),
        definition.name,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let source = stm_compiler::generated_source(&definition.module);
    let build = include_str!(concat!(env!("OUT_DIR"), "/build.txt"));
    let (rebuilt_hash, rebuilt_k) = definition
        .metadata_mismatch
        .unwrap_or((definition.hash, definition.k as usize));
    let text = format!(
        "first difference: {}\nR={R} W={W}\nAOT hash={} K={}\nrebuilt hash={rebuilt_hash} K={rebuilt_k}\n{case:#?}\nreference={expected:#?}\naot={actual:#?}\n{build}debug_assertions={}\ntest={}\nDSL:\n{}\nTIR:\n{:#?}\nGenerated Rust:\n{source}\n",
        difference(expected, actual),
        definition.hash,
        definition.k,
        cfg!(debug_assertions),
        std::thread::current().name().unwrap_or("differential"),
        definition.dsl,
        definition.program()
    );
    fs::write(&path, text)?;
    Ok(path)
}
