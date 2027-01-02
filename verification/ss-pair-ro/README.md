# SS-STM の条件待機・区画・版共有の有限探索

2026年12月30日に `6c69a344c8d5db90f9706cd19cba3df99c51954b` を
Stable Rust 1.99.1、Linux x86-64 で検査した。
[ss-pair-ro の区画版・待機・版共有](../../plan/archive/ss_stm.md#区画版待機版共有のログ探索)を含め、
**上限内の全探索 56,227,638 通りで反例・打ち切りともに0件**だった。

| 検査 | ケース・条件数 | 完了列数 | 検査した接頭辞数 |
|---|---:|---:|---:|
| 既存の opacity 45試験 | 2,575 | 27,906,129 | 8,034,731,313 |
| 条件分岐と版共有の区画版を追加 | 31 | 276,986 | 59,697,513 |
| SS-STM の保守前後を追加 | 54 | 3,057,248 | 1,605,181,546 |
| 既存の末尾区画回収 | 560 | 9,228,517 | 2,369,158,266 |
| SS-STM の末尾区画回収を追加 | 208 | 15,758,758 | 8,126,345,471 |
| 待機・再試行の交代位置を検査 | 208 | 32,549 | 9,884,542 |
| 保守の前後で書き込み後に交代 | 15 | 60 | 27,204 |
| 合計 | 3,651 | 56,260,247 | 20,205,025,855 |

[集計表](summary.tsv)では方式・構成ごとに数えた。最後の2種類は全探索と別に実行した。
再生、両ビルドの照合、通常試験は合計に加えていない。

## 通常試験とビルド

rustfmt、全ターゲット・全機能の Clippy、ワークスペース試験1,558件が合格した。
初回は物理コアが1つしか使えず、`stm-bench` の2件が失敗した。
4コアを使える状態で該当2件と全体を再実行し、通常は除外される時計試験1件も
CPU を固定して個別に確認した。`x86_64-unknown-none` と `aarch64-unknown-none`
ではクロスビルドが成功した。実機動作と性能は未検証。

## 探索の境界

- [opacity](../../crates/stm-conformance/tests/opacity/explore.rs) と
  [末尾回収](../../crates/stm-conformance/trim_history.md) は `SeqCst`、2ワーカー各1試行、
  途中交代は最大2回。最初の選択とワーカー終了時の強制交代は除く。
  [保守前後](../../crates/stm-conformance/tests/opacity/segmented/rebase.rs)は前後で各1回までとし、
  前半の各終端から到達可能な後半の全列を調べた。
- ケースごとに選択列の重複、完了数、交代回数の内訳を照合した。
  一方のワーカーが終了までに L ステップ実行する列では、1～L−1 の各位置に
  対応する交代が1件ずつあることを確認した。2回目も最初の交代後の相手の実行長から照合した。
- [既存の待機試験](wait-original.tsv)と[追加した待機試験](wait.tsv)は、
  生産者と消費者の両方を先行側にして各観測境界で1回交代し、保留中の要求は両者の実行後に再開した。
  追加分は36条件で消費側の試行上限 `A` を1回と2回に設定した。
  単語操作の `A=2` では読み取り競合後の成功60列と、再度競合して上限に達する30列を確認した。
  試行上限到達はトランザクションの結果として検査した。
- SS-STM の回収ではセル別32・64ビットで各5管理方式、版共有64ビットで
  Indexed、Bitmap、HierarchicalBitmap の3方式を検査した。
  版共有は値とリンクを同じ群に手動指定した。リンクが空き管理を兼ねる2方式はセル別のみ。
  版共有の自動推論、弱いメモリ順序、待機・委譲内部の全命令の交代は探索範囲外。

## 再現方法

長時間の探索は[実装計画の第9.3節](../../plan/archive/rust_stm_implementation_plan.md#93-ciと測定のコマンド仕様)
に従い、明示的に依頼された場合に限る。記録した実行順だけで合計9.72 GiBを使うため、
別途ビルド分も含めた空き容量を確保する。3つの検証用コピーを用意し、追加試験は
`crates/stm-conformance/tests/` だけに適用する。以下の準備はリポジトリのルートで行う。

```bash
set -euo pipefail
record=$PWD/verification/ss-pair-ro
work=$(mktemp -d)
for copy in source extra maintenance
do
  mkdir "$work/$copy"
  git archive 6c69a344c8d5db90f9706cd19cba3df99c51954b | tar -xf - -C "$work/$copy"
done
git -C "$work/extra" apply "$record/supplement.patch"
git -C "$work/maintenance" apply "$record/maintenance.patch"
```

各コピーで `cargo +stable test --locked -p stm-conformance` に
`--features model,version32,version64,version-groups` と表の試験を指定する。
`extra` ではさらに `stm-backends/ss-pair-ro` を有効にした。
release の行は `--release` を付け、debug の行は既定のプロファイルを使う。
フィルターは `--` の後ろに指定し、各試験は `--test-threads=1 --nocapture` で実行する。
待機の集計は標準出力に出る。実行順の記録は再実行時に上書きされる。

| コピー | 試験 | ビルド | フィルター |
|---|---|---|---|
| source | `--test opacity` | release | `exhaustive_` と `--skip exhaustive_` を別々に実行 |
| source | `--test trim_history` | release | `explore::` |
| source | `--test retry_history` | debug | 全件 |
| extra | `--test opacity` | debug、release | `exhaustive_guarded_matrix` と `exhaustive_segmented_ss_stm_grouped` |
| extra | `--test retry_history` | debug、release | `exhaustive_ss_poll_` |
| maintenance | `--test opacity` | release | `exhaustive_rebase_ss_stm` |
| maintenance | `--test trim_history` | release | `exhaustive_trim_ss_stm` |
| maintenance | `--test opacity` | debug | [追加差分](late-ss.patch)の適用後に `ss_writers_stage_updates_before_and_after_rebase` |

最後の行だけは `git -C "$work/maintenance" apply "$record/late-ss.patch"` を先に実行する。
`extra` は両ビルドで4ファイルの内容と待機72条件の全計数が一致した。
全実行後に `(cd "$work" && sha256sum -c "$record/traces.sha256")` で
[325ファイルのハッシュ](traces.sha256)を照合できる。初期像のメモリ量は実行環境に依存する。

実測時はビルドを Cargo 1回あたり1～2ジョブに制限し、`--no-run` でビルドした
試験バイナリを個別に起動した。出力先が異なる探索を最大4プロセス並行し、
各探索プロセスの仮想アドレス空間を2 GiBに制限した。
探索1プロセスの最大 RSS は17.9 MiB。作業用 cgroup の OOM と OOM kill はともに0件だった。
