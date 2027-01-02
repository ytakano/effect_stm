# ワーカー別ログの検証記録

[設計](../../plan/archive/ss_growing_logs.md)の段階1〜9を実装し、[比較](ss_growing_logs_bench.md)を実施した。
使用条件と各上限は[利用手順](../user/advanced/ss_growing_logs.md)にまとめた。

## 実装と検査の対応

| 段階 | 対応する検査 | 主な確認内容 |
|---|---|---|
| 1 | [格納](../../crates/stm-alloc/src/logs.rs) | 初期0件、末尾の端数、倍増、ピーク予算、表と各ブロックでの確保失敗、復元と再利用。100万件・50万件の上限については必要な拡張回数を計算 |
| 2・6 | [バックエンド](../../crates/stm-backends/src/growing/tests.rs) | 再読取と再書込、同じ版の別セル、分岐復元、後から観測する代表、部分取得の巻戻し、版枯渇、公開と解放の順序 |
| 2・3・6 | [参照モデル](../../crates/stm-conformance/tests/shared_model/growing.rs)、[履歴](../../crates/stm-conformance/tests/opacity/growing.rs) | 258語を2ブロックにまたがって操作。通常予算と逐次計測、固定版・参照実行の照合、中止を含む途中観測をセル別・版共有で検査 |
| 3・4 | [生成ワーカー](../../crates/effect-stm/tests/growing_logs.rs)、[区画の固定](../../crates/stm-alloc/src/lib.rs) | 初期容量、片側と両側の不足、命令予算、作業領域、世代読取と区画追加の別集計。4,096ブロックのグラフで局所更新と512頂点の走査、回収・再追加を同じワーカーで実行 |
| 5・比較 | [計測例](../../crates/stm-bench/examples/ss_growing_logs.rs)、[全80条件](ss_growing_logs_results.tsv) | 返り値、確定数、最終状態、再利用時の追加確保ゼロ。別実行で再検査数とスタック高水位を測定 |
| 7・9 | [委譲アダプター](../../crates/effect-stm/src/logs/delegation.rs)、[明示ポート](../../crates/effect-stm/tests/growing_ports.rs) | 発行元と担当者の容量差、担当者による拡張の禁止、初回競合の合算、異なるストアの拒否、同期・非同期の手動再投入 |
| 8 | [生成ワーカー](../../crates/effect-stm/tests/growing_logs.rs) | 条件登録と再確認、起床後のログ不足、予算による失敗と登録枠の再利用、ログ確保直後の取消・保守開始 |
| 9 | [同期](../../crates/stm-delegation/src/runtime/tests.rs)、[poison](../../crates/stm-delegation/src/tests.rs)、[非同期](../../crates/stm-delegation/src/handoff/tests.rs) | 未開始返却、残りの試行、受付終了、返信の前後での放棄、poison 時の再送禁止、登録 ID 回収 |

## 設計から具体化した点

- [新方式](../../crates/stm-backends/src/growing.rs)は版共有とセル別を共通化した。
  固定版の配列・探索の特殊化はそのまま残し、新方式は通常読取で検証し、未消費の先読みを持たない。
  論理セルと物理版の列を組で確保する。整列するのはロック候補だけで、仮書込みの順序は保つ。
- [区画の参照表](../../crates/stm-alloc/src/lib.rs)はスナップショットが有効な間だけ保持する。
  公開数33で宣言上限全体をスタックに取る問題をレビューで検出した。公開数に合わせた段階選択と
  8,192区画の構築時検査を加えた。最大の一時配列2本の合計256 KiBは64ビット環境での型サイズの計算値。
  スタック全体の上限は移植先で別途検査する。
- [発行元](../../crates/effect-stm/src/logs.rs)は取引の引数、検証済み上限と発行先を一体で扱う。
  束縛時と実行直前にストアを照合し、外部の呼出し型から引数だけを取り出して再利用できないようにした。
  参加判定と残り試行の処理は既存ランタイムで行う。ログ拡張と再投入の処理は生成ワーカーが持ち、
  待機と区画拡張は既存の `RetryWait` と `WaitGrowStep` を使う。
- ホストの同期 API も内部で非同期委譲を使う。明示ポート版は1投入単位で、
  追加と再投入は呼出し側が行う。借用型の同期委譲では実バックエンドの容量検査と
  ランタイムの強制加入を分けて検査した。非同期では実バックエンドで加入を強制した。
  条件待機と強制加入の全組合せを同時に網羅したものではない。

## 検査範囲

Stable Rust とルートのロックファイルで対象テストと Clippy、rustfmt を実行した。
`effect-stm` は `std` のライブラリ・統合試験、既定機能を外した
`delegation,ss-stm,version64` の生成ワーカーと明示ポートを検査した。
`alloc,ss-stm,version32` と `alloc,tl2` ではテストのビルドを確認した。
`x86_64-unknown-none` と `aarch64-unknown-none` では既定、`alloc` 追加、
`delegation` 追加、既定なしの `alloc,tl2` をビルド検査し、委譲構成の実行時依存に
コンパイラと参照実装が含まれないことを確認した。

長時間の網羅探索、ベアメタル実機での実行、KappaWeave の実反応や100万件の走査は行っていない。
非同期の安全性と性能の評価では、強制した順序の試験と、委譲先を指定しない短縮比較とを区別した。
