# 取引が実行されるまで

[開発ガイド](README.md) · [クレートの役割](crates.md)

## ビルドホストで取引を検証する

1. [effect-stm](../../crates/effect-stm/src/lib.rs) の `stm_module!` が、利用可能な機能に合わせて手続きマクロに入力を渡す。
2. [effect-stm-macros](../../crates/stm-macros/src/lib.rs) から [effect-stm-compiler](../../crates/stm-compiler/src/lib.rs) を呼ぶ。通常の `pub shared` は `expand_shared` から追える。`explicit-layout` を有効にした経路は `expand` または `expand_for` を通る。
3. コンパイラが型と操作を解決し、[effect-stm-ir](../../crates/stm-ir/src/lib.rs) の検証器で中間表現と資源上限を検査する。共有データの宣言と取引は [containers](../../crates/stm-ir/src/containers.rs) も参照する。
4. 検証結果からストア、引数、取引本体、呼び出し用の Rust コードを生成する。ターゲットには事前コンパイルした本体が入り、参照インタプリタはホストの差分試験で使う。

## ターゲットで要求を実行する

[カウンタの例](../../crates/effect-stm/src/lib.rs) では、共有する `db` に対しワーカーごとに `db.worker()` を作る。`worker.increment()` の呼び出しが1要求に当たる。試行回数を追うときは、生成された `bind`、`Context`、`run` を使う。

1. 要求の入力を束縛する。開始前に拒否された要求では試行を数えない。
2. [Policy と AttemptState](../../crates/stm/src/lib.rs) の規則に従い、[Backend::begin](../../crates/stm-spi/src/lib.rs) に共有ストアとワーカー専用の作業領域を渡す。開始に失敗した場合も1試行になる。
3. 生成された本体が `Attempt` を介して読み書きする。本体の失敗時は `abort`、正常終了時は `commit` で試行を終える。コミット自体も競合し得る。
4. 競合なら残りの試行枠で同じ入力を再実行する。[Report](../../crates/stm/src/dispatch.rs) には要求の結果、試行数、競合数が残る。

## 追加サービスの入口

[client](../../crates/effect-stm/src/client.rs) から構成を追う。区画の追加は [effect-stm-alloc](../../crates/stm-alloc/src/pool.rs)、条件待ちは [待機制御](../../crates/stm/src/retry.rs) と [ホストの待機ポート](../../crates/stm-host/src/wait.rs)、競合時の委譲は [effect-stm-delegation](../../crates/stm-delegation/src/runtime.rs) が担当する。固定長の直接実行にはホストランタイムを要求しない。
