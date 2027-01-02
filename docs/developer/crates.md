# クレートの役割と依存方向

[開発ガイド](README.md) · [ワークスペース定義](../../Cargo.toml)

表のパッケージ名から英語 README を開ける。実装の詳細や検証手順は各 README から日本語のガイドを参照する。

## パッケージ名と依存名

アプリ向けの入口は `effect-stm`、その構成要素のパッケージ名は `effect-stm-*` とする。
ワークロード、検証、計測用の非公開パッケージは `stm-*` のまま使う。

- Cargo の `-p` にはパッケージ名を指定する。複数のパッケージを選ぶときは、例えば
  `-p stm-workloads -p effect-stm-backends --features effect-stm-backends/all-backends` とする。
- ルートの `[workspace.dependencies]` では `package` でパッケージ名を指定し、既存のディレクトリ名と依存名を維持する。
  例えば `crates/stm` の `effect-stm-core` は依存名が `stm`、`crates/stm-backends` の `effect-stm-backends` は `stm-backends`。
  依存先の feature を指定するときはこの名前を使う（例 `-p stm-conformance --features stm-backends/ss-pair-ro`）。
- Rust のライブラリ名は各パッケージの `[lib].name` で指定できる。上の2例はそれぞれ `stm::`、`stm_backends::` で参照する。

## crates.io への公開設定

ルートの `[workspace.package]` では `publish = false` とし、公開対象の `effect-stm` とその依存パッケージだけが
`publish = ["crates-io"]` を指定する。各パッケージに英語の `description` を書き、版、ライセンス、リポジトリはルートから継承する。
公開対象への依存には `[workspace.dependencies]` で開発用の `path` と配布用の `version` を併記する。
版を上げるときは、生成コードが必要とするランタイムや SPI の最低バージョンも確認する。

`keywords` には各クレートの用途や方式名を入れ、`categories` は
[crates.io の一覧](https://crates.io/category_slugs)から選ぶ。
ターゲット側で `alloc` なしで動く構成がある場合は `no-std::no-alloc` も指定する。
`effect-stm-alloc` と `effect-stm-delegation` は `no_std` でもアロケータを必要とする。

ライセンスは `MIT OR Apache-2.0`。公開対象の各ディレクトリには、ルートの
[LICENSE](../../LICENSE)、[LICENSE-MIT](../../LICENSE-MIT)、[LICENSE-APACHE](../../LICENSE-APACHE)
への相対シンボリックリンクを置く。配布用アーカイブには選択条件の案内と両方の本文が
通常ファイルとして収録されていることを確認する。

配布するテストがクレート外の入力を使う場合も、クレート内の相対シンボリックリンクを経由して参照する。
`effect-stm-compiler` の `tests/fixtures/` にはワークロードの DSL 入力を、
`effect-stm` の `tests/support/` には非同期委譲の検査用コードを同梱する。

初回公開前でも、以下のように依存先をまとめて指定すると、Cargo が配布用アーカイブを作成し、展開してビルドする。
リポジトリのルートで実行する。未コミットの変更を含めて確認する場合は、この dry-run に `--allow-dirty` を付ける。

```sh
cargo +stable publish --dry-run --locked --registry crates-io -p effect-stm -p 'effect-stm-*'
```

## ターゲット

| パッケージ | 責務と依存の制約 |
|---|---|
| [effect-stm](../../crates/effect-stm/README.md) | 利用者の入口。共通 API と方式、任意のサービスを組み合わせる |
| [effect-stm-core](../../crates/stm/README.md) | Policy、生成コードの共通処理、待機と委譲の抽象化。具体的な方式に依存しない |
| [effect-stm-spi](../../crates/stm-spi/README.md) | Backend、Attempt、Fault、ログ、診断の契約 |
| [effect-stm-backends](../../crates/stm-backends/README.md) | SPI を実装する方式群。方式ごとに独立した feature を持つ |
| [stm-workloads](../../crates/stm-workloads/README.md) | 共通の取引定義。`effect-stm-core` の `macros` を明示する |
| [effect-stm-sync](../../crates/effect-stm-sync/README.md) | 管理用の TryMutex。割り込みを禁止せず、スピンもしない |
| [effect-stm-alloc](../../crates/stm-alloc/README.md) | 区画の所有、追加と回収、拡張ログの管理 |
| [effect-stm-delegation](../../crates/stm-delegation/README.md) | ワーカーの登録、要求と返信の受け渡し。`no_std + alloc` でも動く |
| [effect-stm-host](../../crates/stm-host/README.md) | `std` で使う待機ポートと区画 API |

`effect-stm-core`、`effect-stm-spi`、`effect-stm-backends`、`stm-workloads` は `no_std`、ヒープ不要を維持する。ターゲットの共通処理では `#![forbid(unsafe_code)]` を維持する。任意の機能で必要になるアロケータや64ビット atomic の条件は、その構成で検査する。

## ビルド・検証・計測ホスト

- ビルド時の依存は [effect-stm-macros](../../crates/stm-macros/README.md) → [effect-stm-compiler](../../crates/stm-compiler/README.md) → [effect-stm-ir](../../crates/stm-ir/README.md) の順。構文解析や中間表現をターゲットの実行時依存に加えない。
- [stm-conformance](../../crates/stm-conformance/README.md) が統合試験を持つ。[stm-fixtures](../../crates/stm-conformance/fixtures/README.md) は試験用の構成、[stm-reference](../../crates/stm-reference/README.md) は独立した逐次評価器。後者の利用は `stm-conformance` の開発用依存に限る。
- [stm-bench](../../crates/stm-bench/README.md) が入力、実行、記録、検査、集計を扱い、[stm-bench-clock](../../crates/stm-bench-clock/README.md) が時計を検査する。
- [baremetal](../../ports/baremetal) と [awkernel](../../ports/awkernel) はルートのワークスペースから除外して個別にビルドする。計測と移植の実行時依存は [依存検査](testing.md) で確認する。
