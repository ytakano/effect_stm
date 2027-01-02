# Contributing to EffectSTM

Use stable Rust with edition 2024. Clone the repository and run commands from
its root. The workspace includes host tools and target libraries. Each port
has a separate build. See the [crate map](docs/developer/crates.md) (Japanese).

## Develop a change

1. Choose a concrete issue or describe the behavior and acceptance criteria in
   the pull request. Create a topic branch from the latest `main`.
2. Start with the [developer guide](docs/developer/README.md) and
   [current specifications](docs/spec/README.md) (Japanese). Check the
   public contract and the consumers of the changed component.
3. Include focused tests. For a transaction failure, check the reason, shared
   values and reuse of the same scratch space. Document any change to the
   work or memory required by an attempt and by a complete request.
4. Follow the [documentation policy](docs/developer/documentation.md)
   (Japanese). Write crate READMEs, Rust comments and rustdoc in English. Keep detailed
   guides in Japanese and link new pages from an index.

## Verify and submit

Select checks from the [testing guide](docs/developer/testing.md) (Japanese).
For example, to verify the default public API documentation, run
`cargo +stable test --locked -p effect-stm --doc`. For Markdown changes, stage
new documents, then run `python3 scripts/check_docs.py` and
`git diff --cached --check`. Check changed examples in the relevant feature
configuration. Avoid long exhaustive searches and full measurements unless
explicitly requested.

Keep each commit focused. Open a pull request against `main` describing the
motivation, behavior, affected features, verification results and limitations.
Link the issue and mention any compatibility or migration requirements.
See [AGENTS.md](AGENTS.md) for the coding-agent workflow.

## Licensing

Please submit contributions under both the [MIT License](LICENSE-MIT) and
the [Apache License, Version 2.0](LICENSE-APACHE) so users can choose either
license. Preserve the original notices for any third-party material.
