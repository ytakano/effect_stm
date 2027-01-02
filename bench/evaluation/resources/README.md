# M6-3c　ホストでの資源計測

[実装計画第7.3節](../../../plan/archive/rust_stm_implementation_plan.md#73-指標と集計規則)の
型サイズ、単一方式のリンク結果、実行中のスタック高水位を測る。
[短縮検証の結果](../../../docs/validation/resources.md)と
[RQ1 の時間測定](../codegen.md)はそれぞれ対象の ELF が異なる。

## 再生

x86_64 Linux、Stable Rust、Python 3.11 以上、cargo-expand、GNU nm・objdump・readelf、
LLD 形式のリンクマップ、Python 対応の GDB と子プロセスの追跡権限が必要。
リポジトリのルートで、他のビルドと並行せず、通常起動で実行する。
`RUSTFLAGS` と `CARGO_ENCODED_RUSTFLAGS` は解除する。収集には約 1.5 GiB とビルド用の空きが必要になる。

```sh
set -eu
tool=bench/evaluation/resources/measure.py
root="results/resources-$(date +%Y%m%d-%H%M%S)-$$"
python3 -B -m unittest discover -s bench/evaluation/resources
python3 -B "$tool" collect --out "$root"
python3 -B "$tool" verify "$root"
python3 -B "$tool" summarize "$root" --out "$root-tables"
python3 -B "$tool" summarize "$root" --out "$root-replay"
diff -ru "$root-tables" "$root-replay"
```

収集は [G05](../../README.md#証跡の収集と判定) の通常・I19・RQ1・Pool の4種類を
`g05/` に保存する。G05 の承認は行わない。計時に使うバイナリには別途、対象の SHA-256 と
レビュー記録を使って承認する。資源計測の収集中はソースを変更しない。
途中で失敗した場合はログと証跡を保持し、原因を修正して新しい出力先で取り直す。

`metadata.json` はリビジョン、ソースの SHA-256、ツールの版と収集時間を持つ。
`hashes.json` は証跡一式の SHA-256 である。検査と再集計では保存した ELF と同じ版の
GNU nm を使う。保存したプログラムは実行しない。欠落・重複、構成の取り違え、異なる
セクションやシンボル、異常終了、観測範囲の飽和は失敗とする。
入力ディレクトリへの追記・上書きは避け、表は別の新しいディレクトリに置く。

## 対象と測定範囲

| 表 | 対象と読み方 |
|---|---|
| `layout.csv` | Global Lock と版幅を選べる6方式の32・64ビット型。各型のサイズと整列、DCTL・DCOTL の writer ID 幅。適用外は空欄 |
| `slopes.csv` | Store の N=64→256、256→1024 のバイト差をそれぞれ192、768で割った値 |
| `sections.csv` | 方式・負荷・本体別の最小 ELF 全体。標準ライブラリ、起動・検査処理も含む |
| `frames.csv` | 同じ ELF の関数のアドレス、シンボル長と入口のスタック確保量の静的な推定 |
| `stack.csv` | 別ビルドのマーカーより下で変更された最深バイトまでの距離。要求と結果のバッファを別記 |
| `pool.csv` | [既存の Pool 計測](../pool.md#スタックの独立測定)で40構成の確保・解放、追加、回収を各2区間ずつ観測 |
| `rq1.csv` | TL2 の同じ負荷の生成版から手書き版を引いた符号付きバイト差。正なら生成版が大きい |

`sections.csv`、`frames.csv`、`stack.csv`、`pool.csv` の `backend` は設定上の方式名。
型サイズの照合には `measured_id` と `layout.csv` の `backend` を使う。
たとえば TL2 の実行には `tl2-bounded-64` の行が対応する。

Context はワーカー1人分。R/W は 8/4、16/8、17/8、16/16 で、同じ Scratch を重複して足さない。
Tx は N=1024。I19 の明示レイアウト用 Context は 16/16 で別記する。これらの型比較では取引を実行しない。

[固定負荷](fixed.rs)は標準5負荷を7方式、拡張4負荷を基本3方式で実行する。
1,024セル、64ビット版、SeqCst、1ワーカー、試行上限1、予算256、R/W は標準16/8、拡張17/8。
入力はソースで固定し、各10要求、ring は両位置の折返しを含む257組514要求とする。
private-inc と hot-inc はともにセル0、mixed は振替1回、list8 はキー0〜8と交換1回。
入力と初期値の作成、実行後の全応答と全セルの照合は観測区間の外に置く。

RQ1 は送金と拡張4負荷を TL2 で比較する。[M6-3b のビルド処理](../../../crates/stm-bench/build/codegen.rs)
の出力を `paired.rs` に保存し、十分な予算を要求する専用のコピー `static.rs` を作る。
両側で同じ予算検査を残し、従量経路を除く。入口に同じ `#[inline(never)]` を付け、
各取引の `run` または `run_handwritten` だけがリンクされたことを検査する。
この境界を設けた比較内で差を読む。通常のマクロや計時版の予算不足時の動作は変わらない。

[I19](batch.rs) は既存の [実行エンジン](../../../crates/stm-bench/src/controlled/measure/engines.rs)
を単一実装ごとにリンクし、9取引の選択を残す。全7方式と両 Mutex が同じゼロ初期値、
先頭 U セル、salt 17、limit 65520 で1件ずつ実行する。STM は 16/16、予算98,344、試行上限1。
Mutex に試行上限は適用せず、分割版では1区画に収まる。全体のコード量は実装ごとに1件とし、
取引別には関数長とスタック高水位を見る。Pool の上限は既存の8のまま。

## ELF とスタックの確認

各 `方式+負荷+本体/` の `build.json` と `selection.rs` が Cargo の機能と具体型を示す。
[ビルド処理](build.py)が Stable の release ライブラリを選び、プローブを `-O -Ccodegen-units=1` でリンクする。
`probe` はサイズ用、`watermark` は GDB 専用。後者にはスタックの予熱、バッファ量と条件の出力、マーカーがある。

- `sections.txt` と `link.map` を照合する。割当対象の実行可能セクションを code、
  `.relro_padding` を独立列、残る NOBITS を bss、残る書込可能領域を data、他を rodata に数える。
  TLS は各区分に含む。読取専用の表や巻き戻し情報も含み、セクション間の空白とデバッグ情報は除く。
- `symbols.txt`、マップ、`disassembly.txt` の `probe::selected`、`initialize`、`execute` と各呼出先を追う。
  G05 の展開とともに読書き、境界・算術検査、反復、CAS と間接呼出しを調べる。
  GOT 経由の呼出しは `readelf -rW` とシンボルのアドレスを照合する。
  静的な入口の値は push と rsp の固定減算を集計し、認識できた LLVM のページ確保ループを含める。
  動的な整列、red zone、戻り番地、呼出先は含めず、共有されたアドレスの関数長を重複加算しない。
- [GDB](watermark.gdb) は予熱後、マーカー入口の rsp より下512 KiB を 0xa5 で埋める。
  初期化は初期イメージからストアと作業領域を構築する区間、実行は束縛から結果記録まで。
  0バイト、末端4 KiB に達する観測、停止点・rsp の不一致を拒否する。
  呼出元の確保済み領域、書かれなかった場所、同値に戻った場所は検出できない。
  成功入力の単独実行から、競合時の最大スタックや最悪実行時間は推定しない。
