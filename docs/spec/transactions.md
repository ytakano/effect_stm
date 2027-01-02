# 取引の実行と失敗

[仕様一覧](README.md) · [共有状態の利用例](../user/shared.md)

## 要求と試行

1. 初期値から `Stm<B>` を構築し、各ワーカーが `Context<B>` を持つ。取引の `bind` はストアと入力を固定し、ハンドル等の所属を検査する。束縛時の拒否では試行を始めない。
2. 束縛した要求の `run` は初回から `begin` を数える。開始失敗も1試行。前の試行のログを消去し、局所状態と命令予算を初期化して[生成本体](dsl/README.md)を実行する。区画版では[区画表の世代](../../crates/stm-alloc/src/pool.rs)を開始時に共有読取するため、本体の実行前に読取枠を1件使う。この読取は再検証の対象で、[条件待機の依存先](../../crates/stm-compiler/src/containers/emit.rs)からは除く。
3. 本体が値を返した場合にだけ `commit` する。確定成功で初めて呼出し側にその値を渡す。本体の失敗では `abort` し、開始・確定の失敗を含めて[資源を解放](spi.md)してから結果を集計する。
4. `Fault::Conflict` だけが同一要求内で再試行できる。上限 A に達していれば `RetryLimit { last }` に最後の理由を残す。枠があれば同じ入力で先頭からやり直す。前の読取結果や計算途中の値を引き継がない。

[Policy と AttemptState](../../crates/stm/src/lib.rs) の `max_attempts(A)` は0を拒否し、命令予算の初期値を256にする。`with_instruction_budget` は0も受理する。予算が静的上限 `K` 以上なら逐次課金を省ける。下回っても短い実行経路は成功し得る。予算を超える命令は実行前に失敗する。予算は STM 内部の走査や実時間を制限しない。

標準の直接実行用 `worker()` は初回を含め3試行、取引ごとの `K` を使う。委譲を使う標準ワーカーはモジュール内の最大 `K` を使う。通常の固定長 `Stm<B>` では上限を `worker_with(policy)` で指定できる。個別の報告が必要なら `bind` と `run` を使う。[固定長の報告](../../crates/stm/src/containers/mod.rs)の `attempts` と `conflicts` は上限に達した最後の競合も含む。受付停止等の実行前拒否では0試行になり得る。

## 終了理由

| 理由 | 判定と復帰 |
|---|---|
| `Conflict` | 開始、読取、書込ロック、時計予約、検証を `Begin`、`Read`、`WriteLock`、`ClockReservation`、`Validation` で区別する |
| `Aborted(code)`、`Arithmetic`、`OutOfBounds` | 明示中止、検査付き演算の失敗、範囲外アクセス。実行した経路で判定する |
| `Budget`、`ReadFull`、`WriteFull` | 命令予算または新しいログ項目を置く容量が不足した。生成上限とワーカーの設定を確認する |
| `WouldBlock` | 通常実行では条件未成立を表す。明示レイアウトの固定 Pool 枯渇も同じ結果になり得る。内部の `BodyExit::Retry` だけが条件待機を求める |
| `VersionExhausted`、`WriterIdExhausted` | 版等の発行上限、または書き手 ID の枯渇。排他保守で回復できる対象は[方式別](backends/README.md)に決まる |
| `InvalidRef`、`GenerationExhausted` | 参照不正またはノード世代の枯渇。版の保守後も効力を保つ |

`pub shared` の直接実行は `containers::Failure` で STM の失敗と[コンテナ固有の失敗](containers/README.md)を区別する。明示レイアウトのハンドル API は `Error` を使う。拡張・待機・委譲の外側の処理が成功しても、最後の利用者取引の結果は別に調べる。

## 再投入と費用

[条件の再確認](waiting/README.md)、[区画の追加](containers/README.md)、[ログ拡張](backends/ss_stm.md)では直前の要求を終了してから新しい要求を開始する。追加の各上限が U、X、G で全体を通じて消費される場合、利用者試行数は最大 A × (1 + U + X + G)。管理取引は別に数える。[委譲](delegation/README.md)は同じ要求の残り枠を使う。試行間でログの物理領域を使い回すため、容量を A 倍確保する必要はない。

[共通試験](../../crates/stm-conformance/tests/common.rs)と[本体の終了理由の試験](../../crates/stm-conformance/tests/body_exit.rs)では、失敗理由と試行数に加え、部分更新が残らず同じ作業領域を再利用できることを確認する。
