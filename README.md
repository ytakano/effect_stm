# EffectSTM

EffectSTM is a software transactional memory library for Rust. Define a transaction
once, then run it with one of eight backends. The compiler checks which effects
the transaction can perform and bounds the work in each attempt.

The default SS-STM store uses fixed capacity and supports `no_std` without a heap.
Optional features add growable containers, condition waiting and request delegation.

## Quick start

Use stable Rust with edition 2024. For a new binary, run these commands
outside any Cargo workspace. For an existing binary, open its directory.

```sh
cargo +stable new --bin quickstart
cd quickstart
```

### Add effect-stm from crates.io

For the crates.io release, run this command in your project directory.

```sh
cargo +stable add effect-stm@0.1.0
```

Alternatively, add the same dependency to `Cargo.toml` under `[dependencies]`.

```toml
[dependencies]
effect-stm = "0.1.0"
```

### Use a local checkout

To try EffectSTM before publication or test local changes, use this command
instead of the crates.io dependency. It assumes the
[repository](https://github.com/ytakano/effect_stm) is checked out as
`effect_stm` alongside `quickstart`.

```sh
cargo +stable add --path ../effect_stm/crates/effect-stm
```

### Run a transaction

Save this counter as `src/main.rs` in your binary crate and run `cargo +stable run`.

```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod counter {
        pub shared { count: u32 = 0 }
        pub transaction increment() -> u32 {
            let n = read(count) + 1;
            write(count, n);
            n
        }
    }
}

fn main() -> Result<(), Failure> {
    let db = counter::new()?;
    let mut worker = db.worker();
    assert_eq!(worker.increment()?, 1);
    Ok(())
}
```

Share the store across threads and reuse one worker per thread. The default
policy retries conflicts for up to three attempts including the first.
This example exits silently after the first increment succeeds.

Define application transactions with `stm_module!`. Use the generated worker
methods or call the generated `bind(...).run(...)` for a detailed report.
Both paths execute the checked transaction body. Backend authors and test
tools can call the public `Backend` and `Attempt` traits directly. Handwritten
bodies using this SPI bypass DSL effect checks and the instruction budget
derived from the transaction intermediate representation (TIR).

## Coding agent skill

The [use-effect-stm skill](skills/use-effect-stm/SKILL.md) helps coding agents
write checked transactions, migrate lock-protected Rust code and test failure
paths. It includes examples for async waiting, bounded memory and `no_std`.
Before replacing a lock, [compare your workload with the Mutex and SS-STM results](skills/use-effect-stm/references/performance.md#choose-between-effectstm-and-a-mutex)
from the paper.

Copy the entire [skill directory](skills/use-effect-stm) from the same revision
as your dependency into your agent's skills directory. For Codex, run this
from the root of a clone for a first installation.

```sh
mkdir -p "${CODEX_HOME:-$HOME/.codex}/skills"
cp -R skills/use-effect-stm "${CODEX_HOME:-$HOME/.codex}/skills/"
```

In your application project, try this prompt.

> `$use-effect-stm` Replace the Mutex around inventory with a transaction
> and test that a rejected sale leaves both stock and sales unchanged.

## Documentation

- [effect-stm](crates/effect-stm/README.md) covers the application API, features and backend selection in English.
- [User guide](docs/user/README.md) (Japanese) covers transactions, errors, containers and feature selection.
- [API reference](docs/README.md#api-リファレンス) (Japanese build instructions) generates English rustdoc locally.
- [Developer guide](docs/developer/README.md) and [current specifications](docs/spec/README.md) (Japanese) cover the compiler, runtime and backends.
- [Documentation index](docs/README.md) (Japanese) includes validation, ports and research.

To contribute, see [Contributing](CONTRIBUTING.md) and the [coding-agent guidelines](AGENTS.md).

## Research

Read the [English paper](paper/en/main.pdf) or the [Japanese paper](paper/ja/main.pdf)
for the design of SS-STM and its evaluation on eight STAMP applications.
[Experiment records and reproduction instructions](docs/research/README.md) are in Japanese.

## License

You may use EffectSTM under either the [MIT License](LICENSE-MIT) or the
[Apache License, Version 2.0](LICENSE-APACHE), at your option.

Third-party code and data retain their original licenses. For the STAMP
benchmarks, see the [STAMP](bench/stamp/inputs/LICENSE),
[K-means](bench/stamp/inputs/LICENSE.kmeans) and
[MT19937](bench/stamp/inputs/LICENSE.mt19937ar) terms.
