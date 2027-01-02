# バックエンド SPI

[仕様一覧](README.md) · [トレイト定義](../../crates/stm-spi/src/lib.rs) · [外部方式の試験](../../crates/stm-conformance/tests/backend.rs)

## 必須契約

`Backend` は方式識別子 `ID` と3種類の関連型を定義する。実装は[整合性と公開順](memory_model.md)を守る信頼境界に含まれる。

| 型 | 所有と寿命 |
|---|---|
| `Store<N>` | `init` が N 語から構築する。共有可能で、空でも別のストアをアドレスで識別できる大きさを持つ。`into_values` が消費して確定値をスロット順に返す |
| `Scratch<R,W>` | ワーカーが排他的に使い回す。異なる共有読取 R 件、書込 W 件を保持できる。どちらも0を許す |
| `Tx<'a,N,R,W>` | `begin` がストアを共有借用し、作業領域を排他借用して返す。複製できず、`Attempt` を実装する |

`read` は仮書込みに当たれば読取枠を使わない。共有読取は同じ番号の再読で新しい枠を消費しない。`write` は既存項目を上書きしても先行する共有読取を残す。新規項目で容量を超えたときだけ対応する `ReadFull`、`WriteFull`、不正な番号には `OutOfBounds` を返す。[共通ログ](../../crates/stm-spi/src/log.rs)は実装に利用できる。

`commit` と `abort` はガードを消費する。未完了のガードを破棄したときも中止と同じ解放を一度だけ行う。開始失敗は実装側で後始末を終えてから返す。強制終了やガードの意図的なリークでの復旧は保証しない。

## 追加機能の境界

- [AttemptLog と AttemptAccess](../../crates/stm-spi/src/attempt_log.rs) は有効な件数と任意のセル列挙を提供する。読取は挿入順、書込は現在の仮書込みだけを列挙し、各位置を定数時間で取得する。不明な番号があれば[通知](waiting/README.md)の対象を安全に広げる。
- 同ファイルの `BranchWrites` は分岐入口の書込値列を保存し、復元時に値を戻して後続の項目を捨てる。保存先が短いときは変更せず `None`、復元列が長すぎるときは変更せず `false`。読取、登録、診断は残す。`select_branch` は枝の採用を表し、試行は継続する。
- [SegmentedBackend と SegmentGuard](../../crates/stm-spi/src/segmented.rs) は固定部の直後から区画を同じログで扱う。表の借用中は同じ位置が同じセルを指し、異なる位置は別セルを指す。再借用と解放は有界で待機・確保・失敗を伴わない。STM 資源の解放後に表を返す。旧表の借用中に同一位置を新しい実体に付け替えない。
- [GrowingBackend と LogStorage](../../crates/stm-spi/src/growing.rs) は試行の外でログを拡張する。試行中の添字アクセスは定数時間で、割当も待機もなく位置が安定する。R・W は初期保証で、現在容量は `log_capacity` で得る。
- `Rebase` と `SegmentedRebase` は排他保守用。`LocalControl` は[固定長の実行制御](backends/execution_control.md)用。[WaitPort](../../crates/stm-spi/src/wait.rs) は起床先と登録領域を提供する。

## 最適化と計測

先読みは値を公開せず、無効な番号や重複で失敗せず、容量を使わない。単語アクセスや再読位置のヒントが外れても通常アクセスの契約を守る。読取専用でログを省けるのは検証済みの上限が収まり、後から依存やログを調べる必要がない場合に限る。省略した試行では書込みを拒否する。

`last_conflict_slot` は解放後に参照でき、次の開始で無効になる。検証の代用には使えない。診断対応方式は開始失敗と中止を含めて計数し、`take_counters` で累計を返してリセットする。未計測の `None` と計測済みの `Some(0)` を区別し、走査や特殊化の内訳はリセット前に読む。[ログ列挙の適合試験](../../crates/stm-conformance/tests/attempt_access.rs)も参照。
