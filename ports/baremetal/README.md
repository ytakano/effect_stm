# ベアメタル向けの送金ライブラリ

[実装](src/lib.rs)は `no_std` で、`pub shared` に2口座の残高を宣言します。
初期残高は `[1000, 500]` です。送金額100の引き落としを仮記録して `abort(1)` で中止し、
同じストアと `Context<B>` を使って送金をやり直します。各要求は1試行に制限しています。

| feature | 呼び出し |
|---|---|
| `global-try`（既定） | `stm_baremetal::global()` |
| `tl2-bounded` | `stm_baremetal::tl2()` |
| `norec-bounded` | `stm_baremetal::norec()` |

各関数は構築と束縛に成功すると `Trial` を返します。`cancelled.result` で明示中止、
`repeated.result` で送金成功時の残高900、`balances` で最終残高 `[900, 600]` を確認できます。

## 独立ビルド

リポジトリのルートで実行します。ホスト試験と、各ターゲット用のライブラリ生成を分けています。

```sh
set -eu
manifest=ports/baremetal/Cargo.toml
for feature in global-try tl2-bounded norec-bounded
do
  cargo +stable test --locked --manifest-path "$manifest" --no-default-features --features "$feature"
  for target in x86_64-unknown-none aarch64-unknown-none
  do
    cargo +stable build --release --locked --manifest-path "$manifest" --target "$target" \
      --no-default-features --features "$feature"
    cargo +stable tree --locked --manifest-path "$manifest" --target "$target" \
      --no-default-features --features "$feature" --edges normal,no-proc-macro --format '{p} [{f}]'
  done
done
```

このディレクトリの `Cargo.lock` を使います。通常依存には `stm` の `macros`、
選択した方式の `stm-backends`、`stm-spi` が現れます。`explicit-layout` は使いません。
起動処理とパニック処理を含む最小バイナリへのリンク、リンクマップの検査、
両ターゲットでの実行確認は[移植計画の M7-1](../../plan/rust_stm_implementation_plan.md#8-no_stdとawkernelへの移植)で行います。
