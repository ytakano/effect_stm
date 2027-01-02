# EffectSTM 利用ガイド

EffectSTM は、一つのストアの複数の値を一つの取引で読み書きする Rust ライブラリである。
たとえば送金では、出金と入金が両方成功したときだけ残高を変更できる。
アプリケーションには `effect-stm` を追加する。既定の構成は固定容量で、ヒープを使わない。

コーディングエージェントに取引の作成や既存のロックからの移行を依頼する場合は、
[use-effect-stm スキル](../../skills/use-effect-stm/SKILL.md)（英語）を利用できる。
[導入手順と呼び出し例](../../README.md#coding-agent-skill)（英語）と
[使用例の検証方法](../../verification/skills/README.md)を参照する。

## 初めて使う

1. [最小構成](getting-started.md)でカウンタを実行し、二つのストアが独立していることを確かめる。
2. [取引の仕組み](concepts.md)でワーカーの使い方と再実行の範囲を確認する。
3. [送金](shared.md#送金と実行時初期化)で実行時に残高を与え、失敗時の残高を確認する。

## 目的から探す

| やりたいこと | 読むページ |
|---|---|
| 型、配列、比較、版共有を設定する | [共有状態](shared.md) |
| 試行回数を変える、反復で値を引き継ぐ | [取引](transactions.md) |
| キュー、辞書、グラフを扱う | [コンテナとノード](containers.md) |
| 空のキューへの追加を待つ、別のキューも試す | [条件待ち](retry.md)、[代替分岐](or_else.md) |
| 必要に応じてノードを増やす | [区画の追加と回復](growth.md) |
| 競合した要求を別のワーカーに任せる | [同期委譲](growth.md#動的ストアで要求を委譲する)、[非同期委譲とキャンセル](async_delegation.md) |
| 失敗の理由を調べる、確定値を回収する | [エラーと対処](errors.md) |
| メモリや試行数を見積もる | [資源の上限](resource_limits.md) |
| ビルド構成を選ぶ | [Cargo の機能](features.md)、[バックエンド](backends.md)、[no_std](no_std.md) |

## 設定を細かく制御する

[明示レイアウト](advanced/typed_layout.md)では領域の配置や空き管理を指定できる。
長い取引だけが大容量のログを必要とする場合は[ワーカーごとのログ拡張](advanced/ss_growing_logs.md)を検討する。
長時間運用では[版幅と更新回数](advanced/version_width.md)を確認し、
[全利用者を止めて版を初期化する手順](advanced/rebase.md)を決めておく。
