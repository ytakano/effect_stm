# EffectSTM の開発ガイド

このリポジトリ全体に適用する。作業前に [実装計画](plan/rust_stm_implementation_plan.md)
の第9節と、変更する機能の仕様を確認する。計画にある API、テスト、CLI は段階的に実装する。
完了の判断には各段階のマージ条件を使う。

## 言語とスタイル

- Rust ファイル内のコメントはすべて英語で書く。`//`、`/* ... */`、`///`、`//!`、生成する Rust コードのコメントも含む。
- Stable Rust、Edition 2024 を使う。書式は rustfmt に合わせる。
- 依存関係を変更したら、必要に応じてルートの `Cargo.lock` も更新する。

## クレートの境界

- `crates/` 以下の `stm`、`stm-spi`、`stm-backends`、`stm-workloads` はターゲット用。
  `#![no_std]` と `#![forbid(unsafe_code)]` を維持し、ヒープ割り当てを使わない。
- ユーザー向け API は `effect-stm` に集約する。既定の SS-STM は固定容量、ヒープ不要。
  `alloc` は `stm-alloc` の区画管理、`std` はさらにホスト待機と要求委譲を有効にする。
  `effect-stm-sync` は割り込みを禁止せずスピンしない。管理処理の変更には
  unwind 時に poison を記録する `try_with` またはガードの `with` を使う。
  新設3クレートでも `#![forbid(unsafe_code)]` を維持する。
- `stm` は具体的なバックエンドに依存させない。方式固有の処理は `stm-backends` に置き、
  `stm-spi` の契約を通じて利用する。各方式は単独で選択できるようにする。
- DSL の処理はビルドホストで `stm-macros` → `stm-compiler` → `stm-ir` の順に行う。
  `stm-workloads` では `stm` の `macros` 機能を明示する。
- 参照実装 `stm-reference` は `stm-conformance` の開発用依存に限定する。
  `stm-bench` と `ports/` の実行時依存に参照実装やコンパイラを含めない。
  `ports/baremetal` と `ports/awkernel` はワークスペースとは別にビルドする。

## トランザクションの実装

- 再実行する本体には検証済みの DSL 操作だけを許す。I/O や任意の Rust コールバックを持ち込まない。
- 初回の `begin` を含めて試行を数える。競合時のみ、上限内で同じ入力を使って再試行する。
- 初版の共有値は `AtomicU32` とし、値とメタデータの操作に `SeqCst` を使う。
  算術、容量、添字、版数などの検査を最初の共有値への書き込み前に完了する。
- 失敗時は未確定の書き込みを破棄し、取得した資源を解放する。変更した経路について、
  失敗理由、共有値、作業領域の再利用をテストする。共通試験と方式別試験は実装計画の第6節を参照する。

## コードレビューと sub-agent の使い方

### モデルと推論レベル

sub-agent には原則として `gpt-6.3-astra` を使う。実装の推論レベルは `medium` を基本とし、
作業の難易度と不具合の影響に応じて選ぶ。

| 推論レベル | 担当する作業 |
|---|---|
| `low` | 失敗の影響が限定的で、結果を機械的に検証できる簡単なスクリプトや定型作業 |
| `medium` | 通常の Rust 実装、単体テスト、DSL パーサー、コード生成、ベンチマークの実装・集計 |
| `high` | STM の並行制御、メモリ順序、コミット・再試行の実装、および各観点のコードレビュー |
| `xhigh` | 再現が難しい競合バグの調査や複雑な設計上の問題の分析 |

研究結果の信頼性に関わる集計スクリプトは、短くても `medium` 以上を使う。

### 実装から最終検証まで

1. 主担当が設計、仕様、作業範囲、完了条件を整理し、実装を sub-agent に依頼する。
2. 実装担当がコードとテストを作成し、変更内容と検証結果を主担当に報告する。
3. 並行制御、コミット・再試行、ログ構造、コード生成などの重要な変更では、実装担当とは別の
   `high` の sub-agent 2名に、同じ差分と関連仕様を渡す。下記の観点を1つずつ割り当て、
   ファイルを編集せずに独立して並行レビューし、指摘と根拠を返すよう依頼する。
4. 主担当が指摘をコードやテストと照合し、重複や見解の相違を整理して修正方針を決める。
5. 実装担当が必要な修正を行い、主担当は変更の影響に応じて再レビューを依頼する。
6. 主担当が最終差分を確認し、下記の「検証」に沿って検査を実施して結果を報告する。

影響が局所的でリスクの低い変更では、主担当が両方の観点を確認してよい。
sub-agent が利用できない場合は、主担当が実装と両面のレビューを行う。

### レビューの観点

コードレビューでは、変更規模にかかわらず次の両面を確認する。実装を変更した場合も完了報告前に同じ観点で差分を見直す。

- **正しさ・安全性**

  正常時と失敗時の契約、境界値、整数のオーバーフロー、panic、資源解放、テストの不足を確認する。
  STM ではメモリ順序、ロックの取得と解放、中止した試行の途中観測を含む整合性（opacity）、
  失敗時に部分的な書き込みが残らないことを確認する。

- **性能・計算量**

  変更した処理の時間・空間計算量を変更前後で比較し、入力規模と最悪時の上限を示す。
  STM ではセル数 `N`、ログ容量 `R`・`W`、ワーカー数、試行上限のうち関係する変数を明示する。
  1試行と再試行を含む1要求を分け、ログ走査、再検証、CAS、ロック保持時間への影響を確認する。
  メモリは共有ストアとワーカー別の作業領域・スタックを分け、固定長配列のコピーや追加割り当ても調べる。

主担当は指摘を重大度順に報告し、
該当ファイル・行、発生条件、影響、修正案を添える。性能については理論上の見積もりと実測値を区別する。
問題が見つからなかった観点も、確認した範囲と未検証の点を簡潔に報告する。

## 検証

リポジトリのルートで実行する。

**ドキュメントのみの更新では、ワークスペース全体のテスト（`cargo +stable test --workspace --locked`）は不要。**
計画書、README、AGENTS.md などの差分を `git diff --check` で検査し、変更した記述やリンクの整合性を確認する。
実行可能なコード例を変更した場合は、該当する例を個別に検証する。

**長時間の網羅探索は、ユーザーがその実行を明示的に依頼した場合に限り実行する。**
実装計画の第9.3節にある `stm-conformance` の `opacity` 試験では、`model` 機能が有効な場合、
通常の検証から `exhaustive_` で始まる試験を除外する。
`cargo test --all-features` などで `model` が間接的に有効になる場合も同じ扱いとする。

```sh
cargo +stable fmt --all -- --check
cargo +stable clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo +stable test --workspace --locked
cargo +stable test --locked -p stm-alloc --no-default-features
cargo +stable test --locked -p effect-stm --features std
```

ターゲット用コード、コード生成、依存関係を変更したら、次の2ターゲットも確認する。
Stable 用の各ターゲットが導入済みであることを前提とする。

```sh
for target in x86_64-unknown-none aarch64-unknown-none
do
  cargo +stable check --locked --target "$target" --no-default-features \
    -p stm-workloads -p stm-backends --features stm-backends/all-backends || exit 1
  cargo +stable check --locked --target "$target" -p effect-stm || exit 1
  cargo +stable check --locked --target "$target" -p effect-stm --no-default-features --features alloc,tl2 || exit 1
done
```

依存関係を変更したときは実装計画の第9.3節に従い、`cargo tree --edges normal,no-proc-macro`
で実行時依存も確認する。作業報告では実行した検査と未確認の項目を区別する。
