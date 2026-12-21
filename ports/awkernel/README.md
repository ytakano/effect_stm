# Awkernel 向けアダプタ

[タスク用の同期アダプタ](src/lib.rs)は `no_std` で動作します。`pub shared` に64口座を宣言し、
各口座の初期残高を1000としています。調停側で `bank::Stm::<B>::new()` を一度呼び、
タスクごとに `Worker::<B>::new(policy)` で読取ログ8件、書込ログ4件の作業領域を用意します。

`worker.transfer(&db, from, to, amount)` の返す `Report` に、送金後の送金元残高または失敗理由、
試行数、競合数が入ります。呼び出し中に待機や出力は行いません。タスクの切替や通知は
呼び出しが戻ってから行います。全タスクの終了後に `db.into_values().balances` で残高を回収します。
ホスト試験では同一口座、残高不足、送金先の範囲違反で中止した後、2個のワーカーから順に
送金して全口座を照合します。

## 独立ビルド

リポジトリのルートで実行します。`global-try`（既定）、`tl2-bounded`、`norec-bounded` は、
それぞれ `stm_awkernel` から `GlobalLock`、`Tl2`、`Norec` を公開します。

```sh
set -eu
manifest=ports/awkernel/Cargo.toml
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

このディレクトリの `Cargo.lock` を使います。通常依存は `stm` の `macros`、選択した方式の
`stm-backends`、`stm-spi` です。`explicit-layout` は使いません。
Awkernel でのタスク生成、計時、QEMU での競合やプリエンプションの検査は M7 で行います。

初期構成と検査項目は[実装計画の第8節](../../plan/rust_stm_implementation_plan.md#8-no_stdとawkernelへの移植)を参照してください。
実機評価にはLinux用のHX90とは別に、[Awkernel専用のx86マシン](../../plan/rust_stm_implementation_plan.md#awkernel専用のx86マシン)を用意します。
移植後は固定長メモリプールとタスク間メッセージキューを候補に、[Awkernelの実機能への適用評価（RQ3）](../../plan/rust_stm_implementation_plan.md#77-awkernelの実機能への適用評価)を行う予定です。
[リアルタイム性の本測定](../../plan/rust_stm_implementation_plan.md#710-リアルタイム性の評価)では、実機で周期タスクの優先度と競合条件を変え、応答時間、期限内成功率、締切超過率を比較します。
