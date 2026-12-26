#![forbid(unsafe_code)]

mod model;
mod radio;
mod routing;
mod run;

use model::Config;
use std::collections::{BTreeMap, BTreeSet};

fn parse(mut args: impl Iterator<Item = String>) -> Result<Config, String> {
    let mut opts = BTreeMap::new();
    let mut flags = BTreeSet::new();
    while let Some(arg) = args.next() {
        if matches!(arg.as_str(), "--verify" | "--diagnostic") {
            if !flags.insert(arg) || flags.len() > 1 {
                return Err("use at most one of --verify and --diagnostic".into());
            }
        } else {
            let value = args
                .next()
                .ok_or_else(|| format!("missing value for {arg}"))?;
            if opts.insert(arg.clone(), value).is_some() {
                return Err(format!("duplicate option {arg}"));
            }
        }
    }
    let mut take = |key: &str| opts.remove(key).ok_or_else(|| format!("missing {key}"));
    let config = Config {
        case: take("--case")?,
        shape: take("--shape")?,
        size: take("--size")?.parse().map_err(|_| "invalid --size")?,
        width: take("--width")?.parse().map_err(|_| "invalid --width")?,
        choices: take("--choices")?
            .parse()
            .map_err(|_| "invalid --choices")?,
        rounds: take("--rounds")?.parse().map_err(|_| "invalid --rounds")?,
        method: take("--method")?,
        cpus: take("--cpus")?
            .split(',')
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map_err(|_| "invalid --cpus")?,
        seed: take("--seed")?.parse().map_err(|_| "invalid --seed")?,
        initial_seed: take("--initial-seed")?
            .parse()
            .map_err(|_| "invalid --initial-seed")?,
        verify: flags.contains("--verify"),
        diagnostic: flags.contains("--diagnostic"),
    };
    if let Some(key) = opts.keys().next() {
        return Err(format!("unknown option {key}"));
    }
    let c = &config;
    if !matches!(c.cpus.len(), 1 | 3 | 5 | 7)
        || c.cpus.iter().collect::<BTreeSet<_>>().len() != c.cpus.len()
    {
        return Err("expected 1, 3, 5 or 7 distinct CPUs".into());
    }
    match c.method.as_str() {
        "seq" if c.cpus.len() == 1 => (),
        "scan" if c.case == "radio" => (),
        "direct" | "ss-auto" | "ss-cell" | "ss-identity" | "tl2" => (),
        _ => return Err("unknown or incompatible method".into()),
    }
    let valid = match c.case.as_str() {
        "radio" => {
            c.size == 8192
                && c.shape == "ring"
                && matches!(c.choices, 4 | 16 | 32)
                && matches!(c.width, 8 | 32 | 64 | 128)
                && (1..=256).contains(&c.rounds)
        }
        "routing" => {
            c.size == 512
                && matches!(c.shape.as_str(), "tight" | "loose")
                && c.choices == 1
                && matches!(c.width, 8 | 16 | 32 | 64 | 128)
                && (1..=4096).contains(&c.rounds)
        }
        _ => false,
    };
    if !valid {
        return Err("invalid local search dimensions, shape or rounds".into());
    }
    Ok(config)
}

fn main() -> Result<(), String> {
    let config = parse(std::env::args().skip(1))?;
    run::pin(config.cpus[0]);
    // The generated stores and their initializers contain large fixed arrays.
    let result = std::thread::Builder::new()
        .stack_size(if cfg!(debug_assertions) { 512 } else { 256 } * 1024 * 1024)
        .spawn(move || run::run(&config))
        .map_err(|e| e.to_string())?
        .join()
        .map_err(|_| "local search aborted")?;
    #[cfg(feature = "counts")]
    let result = model::with_counts(result);
    println!("{result}");
    Ok(())
}
