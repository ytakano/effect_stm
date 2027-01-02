# API の境界

## 取引を呼び出す側と実装する側

アプリケーションでは `effect_stm::stm_module!` が生成したワーカーのメソッド、または `bind(...).run(...)` を使う。どちらも同じ DSL の副作用検査と TIR から導出した命令予算の対象になる。明示レイアウトの DSL も検査を通る。

`Backend::begin` と `Attempt` はバックエンド、生成コード、参照実行、適合試験のための公開 SPI である。手書きの Rust から直接呼ぶこともできるが、その本体に DSL の副作用検査や TIR の命令予算は適用されない。

[開発ガイド](README.md) · [利用側の試験](../../crates/effect-stm/tests)

## どこで公開するか

- 利用者が import する型、マクロ、方式の選択は [effect-stm](../../crates/effect-stm/src/lib.rs) に集約する。共通の型を [effect-stm-core](../../crates/stm/src/lib.rs) に追加すると `pub use stm::*` にも影響する。`prelude`、`backends`、生成モジュールの名前衝突を確認する。
- 取引ごとに異なる引数、戻り値、ワーカーのメソッドは [生成器](../../crates/stm-compiler/src/containers/emit.rs) を変更する。展開先から見える補助名や `#[doc(hidden)]` の項目にも利用箇所がある。依存を改名した場合や利用側の feature 名が異なる場合も検査する。
- 方式間で共有する契約は [effect-stm-spi](../../crates/stm-spi/src/lib.rs) に置く。方式固有のロックや版表を利用者に操作させず、ストアの所属やハンドルの有効性は生成 API で守る。
- 通常の固定長ワーカーの取引メソッドは結果を返す。診断用の `bind` と `run` は [固定長の Report](../../crates/stm/src/containers/mod.rs) を返す実行経路を提供する。構築時、ワーカー登録時、試行時のエラーとその変換を別々に確認する。

## feature ごとの確認

[Cargo.toml](../../crates/effect-stm/Cargo.toml) の既定値は `ss-pair-ro`、`version64`、`version-groups`。既定の固定長構成はヒープ不要。機能を追加するときは次の境界を保つ。

| 構成 | 追加される機能 |
|---|---|
| `alloc` | 区画の管理。SS-STM との組み合わせでは拡張可能なストアを扱える |
| `delegation` | `alloc` と同期・非同期の要求委譲。ホスト待機への依存は不要 |
| `std` | `delegation` とホストの待機機能 |
| `--no-default-features --features alloc,tl2` | 既定の SS-STM を外した利用側での検査に使う構成 |

Cargo の feature は依存先で統合される。単独構成の確認には [独立した利用側の試験](../../crates/effect-stm/tests/standalone.rs) と [依存検査](testing.md) を使う。
