# DSL を拡張する

[開発ガイド](README.md) · [API の境界](api_boundaries.md)

## 変更する経路を選ぶ

構文の受理例と拒否例、式の評価順、エラーの優先順位、各経路の命令数と必要容量を先に決める。構文だけの変更で既存の中間表現に変換できる場合も、生成結果と資源上限を確認する。

| 作業 | 共有宣言・コンテナ | 明示的なレイアウトを使う取引など |
|---|---|---|
| 解析・型検査 | [containers](../../crates/stm-compiler/src/containers.rs)、[shared](../../crates/stm-compiler/src/containers/shared.rs) | [compile_module](../../crates/stm-compiler/src/lib.rs) |
| 中間表現と検証 | [Step と Operation](../../crates/stm-ir/src/containers.rs) | [検証器](../../crates/stm-ir/src/lib.rs)、[ハッシュ](../../crates/stm-ir/src/hash.rs) |
| Rust の生成 | [emit](../../crates/stm-compiler/src/containers/emit.rs) | [generate](../../crates/stm-compiler/src/generate.rs) |
| 独立した逐次評価 | [コンテナのモデル](../../crates/stm-reference/src/containers.rs) | [参照インタプリタ](../../crates/stm-reference/src/lib.rs) |

1. パーサーは許可する構文だけを受理する。任意の Rust 式、外部関数やマクロを再実行する本体に埋め込まない。誤った型やスコープはソース位置を添えて拒否する。
2. 検証器には不正な中間表現を直接渡す試験も加える。分岐、反復、ローカル変数、配列、複数語の読書きを考慮し、上限計算のオーバーフローを拒否する。正規化やハッシュに影響する場合は [互換性試験](../../crates/stm-conformance/tests/legacy.rs) を確認する。
3. 生成器と参照実装にそれぞれ意味を実装する。生成する Rust のコメントも英語にする。実行時に必要な処理はターゲットの依存制約を守る。
4. 同じ定義と入力を使い、結果、失敗理由、最終状態を照合する。物理ログや競合を扱わないコンテナのモデルでは、それらを [統合試験](../../crates/stm-conformance/tests/shared.rs) で別に検査する。

## 回帰試験

[コンパイラ](../../crates/stm-compiler/tests)・[中間表現](../../crates/stm-ir/tests)・[生成コード](../../crates/stm-conformance/tests) の該当スイートに例を追加する。命令予算が変わる経路は必要数の直前・一致・直後で試す。差分があれば最初に異なる操作と、その直前の状態、入力、予算、競合の指定を保存して縮小する。[検証手順](testing.md) で対象を選び、利用者向けの構文例と仕様を同期する。
