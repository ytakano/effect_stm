# no_std で使う

固定容量の [SS-STM](getting-started.md) はアロケータを使わない。
マクロの展開と DSL の検査はビルドホストで行う。ターゲットでは初期化時にストアを作り、
同時に実行するタスクごとにワーカーを用意する。

## ターゲットに合わせる

1. 共有セルには32ビット atomic が必要である。64ビット atomic もある場合は既定の構成を使える。
   32ビット atomic のみの場合は `default-features = false, features = ["ss-pair-ro", "version32"]` を指定する。
   この場合、`counter::new()?` は `SsStm32` を使う。[版幅と更新回数](advanced/version_width.md)も確認する。
2. [資源の見積もり](resource_limits.md)に従い、共有ストア、各ワーカーのログ、
   構築・回収時のスタックを別々に確認する。動的に区画を追加する場合は
   `alloc`、実行環境のアロケータ、ネイティブの64ビット atomic が必要になる。
3. 通常のバックエンドはローカル割り込みを禁止しない。割り込みやスケジューリングの制御が
   必要な固定長ストアでは、ポートの `LocalControl` と `Controlled` を組み合わせる。
   [実行制御の前提](../../ports/baremetal/README.md)を対象の CPU と実行権限に照らして確認する。

## 待機や委譲を使う場合

- [条件待ち](retry.md#ベアメタルと-awkernel)には実行環境の待機ポートを接続する。
  イベントループで処理を戻す例は[1枠の待機](retry.md#1枠のイベントループ)を参照。
- `delegation` は `alloc` を含む。同期版で試行上限と委譲枠がともに2以上なら
  [返信を待つ関数](../../crates/stm-delegation/README.md#no_std-での利用)を指定する。
  非同期版は[Awkernel の返信ポート](../../ports/awkernel/README.md#非同期の要求委譲)を参照。

[ベアメタル](../../ports/baremetal/README.md)と[Awkernel](../../ports/awkernel/README.md)の例は、
ルートのワークスペースから独立してビルドする。
