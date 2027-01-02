# 取引の失敗を調べる

まずどの操作が失敗したかを確認する。

1. 固定容量の直接実行で `worker` のメソッドが返す `Failure` は下表で確認する。
   失敗した試行の仮書込みは破棄され、ワーカーは再利用できる。
2. 競合が疑われる場合は[生成された `bind` と `run`](transactions.md#試行上限の変更と実行結果の確認)で
   `report.result`、`attempts`、`conflicts`、`reasons` を調べる。上限を増やす前に、
   同じセルへの更新が集中していないか確認する。条件待ちの終了理由は[待機の上限](retry.md#終了理由と上限)で調べる。
3. 既定の SS-STM の拡張や委譲では、構築時の `client::SetupError` と実行時の
   `client::ExecutionError` を分けて扱う。[区画追加の失敗](growth.md#追加上限を指定して実行報告を受け取る)で
   回復に必要な権利が返ったら、再公開か取消しを済ませてからストアを回収する。

## 状態の回収と失敗理由

全ワーカーが終了して借用がなくなったら `db.into_values()` でストアを消費する。
単一の値も宣言名を持つ。コンテナは回収した `Values` を借用する読取り専用イテレータで走査する。
拡張版は `Result` を返す。未処理の予約は `GrowthError::InProgress` となるため、消費する前に解決しておく。
回収時に失敗してもストアの所有権は戻らない。

| 取引結果の `Failure` | 発生条件と呼出し側の対応 |
|---|---|
| `Empty`、`Missing`、`Limit` | 空からの取出し、対象なし、走査上限。データや探索条件を確認する |
| `Full` | 各宣言の上限に達した。取り出して空きを作るか宣言容量を再検討する |
| `StillReferenced` | 解放対象に向かう辺が残っている。ルートと参照欄を確認する |
| `PoolExhausted` | 公開済みノードの不足。拡張可能な場合は `shortage` と追加上限を確認する |
| `Stm(Fault::WouldBlock)` | 通常の `run` で `retry()` または偽の `check` が取引全体の終了理由になった。待機対応ストアの受付停止中にも0試行で返る |
| `Stm(Fault::Aborted(code))` | 明示中止。アプリケーションのコードを確認する |
| `Stm(Fault::OutOfBounds)`、`Stm(Fault::Arithmetic)` | 動的添字、変換、演算の失敗。入力を確認する |
| `Stm(Fault::Budget)`、`Stm(Fault::ReadFull)`、`Stm(Fault::WriteFull)` | 命令予算、読取ログ、書込ログの不足。生成定数を確認する |
| `RetryLimit { last }` | 競合で試行上限に達した。最後の理由と `reasons` を確認する |
| `Stm(Fault::WriterIdExhausted)` | DCTL・DCOTL の ID 発行不能。発行済みの作業領域を再利用する。版の保守では復旧できない |
| `Stm(Fault::VersionExhausted)`、`Stm(Fault::GenerationExhausted)` | 版またはノード世代の枯渇。版の保守でノード世代は巻き戻らない |
| `Invalid`、`Poisoned`、`Stm(Fault::InvalidRef)` | 所属、内部状態、ホスト管理状態を確認する |

`std` の既定の SS-STM で条件を待つには、`builder().waiters(n).build()` と
[`worker.wait()` または `worker.wait_async()`](retry.md) を使う。
独自ポートやイベントループで待つ場合は、共有する前に `with_waiters(port)` を呼び、`bind` で取引を束縛する。
通常の `run` による更新も通知される。固定長版では[実際に読んだセルに応じて起床先を絞る](retry.md#どの更新で起きるか)。
空や満杯のエラーで待つには、操作前に
`check` で対応する条件を明示する。同じ試行で別の処理を試すには [`or_else`](or_else.md) を使う。
区画の自動拡張は待機とは別に設定する。
