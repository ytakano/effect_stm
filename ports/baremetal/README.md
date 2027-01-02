# ベアメタル向けの送金ライブラリ

[実装](src/lib.rs)は `no_std` で、`pub shared` に2口座の残高を宣言します。
初期残高は `[1000, 500]` です。送金額100の引き落としを仮記録して `abort(1)` で中止し、
同じストアと `Context<B>` を使って送金をやり直します。各要求は1試行に制限しています。

| feature | 呼び出し |
|---|---|
| `ss-stm`（既定） | `stm_baremetal::ss_stm()` |
| `global-try` | `stm_baremetal::global()` |
| `tl2-bounded` | `stm_baremetal::tl2()` |
| `norec-bounded` | `stm_baremetal::norec()` |

各関数は構築と束縛に成功すると `Trial` を返します。`cancelled.result` で明示中止、
`repeated.result` で送金成功時の残高900、`balances` で最終残高 `[900, 600]` を確認できます。

## 実行制御と起動試験

[Cortex-M55・x86_64・AArch64 の起動手順と結果](boards/README.md)に、独立した QEMU 試験をまとめています。
[共通制御](src/control.rs)を使う場合は、ボードが `CpuLocal`、IRQ をマスクする場合は
さらに `IrqPort` を実装します。`effect_stm::Controlled<B, C>` の `C` に
`DeferPreemption<P>`、`MaskLocalIrq<P>`、`DeferAndMask<P>` を指定します。
通常の `B` は無制御です。[利用例](boards/src/tasks.rs)ではタスクを起動 CPU に固定しています。

ポートは CPU ごとに `LocalState` を1個持ち、深さの変更は同一 CPU のフォアグラウンドに限定します。
ISR は `request()` で通知します。ディスパッチャは例外復帰時と抑制解除後に `take_ready()` を再検査し、
外側の禁止状態も尊重します。複数通知は合流します。深さが `u32::MAX` に達すると
その制御は解除されないため、ネストをこの上限未満に制限してください。

## 独立ビルド

リポジトリのルートで実行します。ホスト試験と、各ターゲット用のライブラリ生成を分けています。

既定の `version64` および版幅指定のない構成では、Global Lock を除く各方式で
64ビット atomic が必要です。共有値は32ビットのままです。
32ビット版だけを選ぶには、例えば `--no-default-features --features ss-stm,version32` を指定します。
上表の関数は両幅を有効にした場合に64ビット版を使います。

```sh
set -eu
manifest=ports/baremetal/Cargo.toml
for feature in ss-stm global-try tl2-bounded norec-bounded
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

このディレクトリの `Cargo.lock` を使います。STM の直接依存は [`effect-stm`](../../crates/effect-stm/README.md) だけです。
固定容量では実行時に `stm`、選択した方式の `stm-backends`、`stm-spi` を使い、
アロケータは不要です。`explicit-layout` は使いません。
起動処理とパニック処理を含む最小バイナリへのリンク、リンクマップの検査、
両ターゲットでの実行確認は[移植計画の M7-1](../../plan/rust_stm_implementation_plan.md#8-no_stdとawkernelへの移植)で行います。

## 1枠の待機と割り込み通知

[固定容量の例](src/events.rs)では、1個の `AtomicU32` に生産者と消費者の実行要求を記録します。
`Events` は消費者専用の1枠と読取先4バケット分の登録領域を持ちます。
ボード側で `static EVENTS: Events = Events::new();` と配置し、`db.with_waiters(&EVENTS)` で
1ストアに取り付けられます。[ホスト用の入口](examples/wait.rs)は次のコマンドで動きます。

```sh
cargo +stable run --locked --manifest-path ports/baremetal/Cargo.toml --all-features --example wait
cargo +stable test --locked --manifest-path ports/baremetal/Cargo.toml --all-features --all-targets
```

ボードや QEMU の起動コードから既定の `stm_baremetal::wait_ss_stm()` を1回呼び、
`true` を確認します。空キューを読んだ消費者は `WaitPoll::Pending` を保持して制御を返します。
例は割り込みを模擬して `signal_from_isr()` を呼び、次のディスパッチで生産者が42を書き込みます。
更新通知を受けた消費者は `resume()` で42を取得します。成功時は初回、登録後、起床後の計3試行です。
ホスト試験では別スレッドの生産者からの通知、外部イベントと更新通知の同時到着、
満杯時の `WaiterFull` と解放後の枠の再利用も検査します。

- ISR はデバイス側の処理と `signal_from_isr()` だけを行います。通知は合流するため、
  個々の入力を保存する必要があればデバイス側のキューを用意します。
- 単一のディスパッチャが実際の実行状態を `dispatch` に渡します。ISR 内、外側の割り込み禁止が
  残る場合、ロック保持中はイベントを消費せずにエラーを返します。復帰後に改めて取り出します。
  両ビットが立っていたら両タスクを実行し、消費者の登録がない時点の遅延通知は無視します。
- 空なら他タスクへ制御を返します。ボードで CPU を休止する場合は通知を保持するスケジューラの
  アイドル処理に接続します。イベント取得後に無条件に休止するとその間の通知を失います。
  実機の割り込み制御、CPU 間通知、WFE/SEV などはこの例の範囲外です。
