# EffectSTM

EffectSTM is a software transactional memory library for Rust. Define a transaction
once, then run it with one of eight backends. The compiler checks which effects
the transaction can perform and bounds the work in each attempt.

The default SS-STM store uses fixed capacity and supports `no_std` without a heap.
Optional features add growable containers, condition waiting and request delegation.

## Quick start

Use stable Rust (edition 2024). From the root of a clone, create
`quickstart/src` with `mkdir -p quickstart/src`. Save this complete file as
`quickstart/Cargo.toml`. The empty workspace keeps the example independent.

```toml
[package]
name = "quickstart"
version = "0.1.0"
edition = "2024"

[workspace]

[dependencies]
effect-stm = { path = "../crates/effect-stm" }
```

Save this as `quickstart/src/main.rs` and run `cargo +stable run` inside `quickstart`.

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

[MIT](LICENSE)
