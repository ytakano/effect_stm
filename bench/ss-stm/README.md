# SS-STM と要求委譲の比較

[Issue #36 の実装仕様](../../plan/archive/ss_stm.md)に沿って、固定長ストアの3方式をホスト上で比較した。
[呼出側の使い方](../../crates/stm-delegation/guide.md)と
[版幅の選び方](../../crates/stm-backends/guide.md#固定長の-ss-stm)も参照。
現在は[固定9負荷と本測定](../README.md)と同じく、64ビット版管理語を使う。
集計器は `ss-stm-base-64`、`ss-stm-64`、`norec-bounded-64` を検査する。
以下の保存済み32ビット測定は当時のリビジョンの集計器で再生する。

[セル別 SS-STM のログ探索と条件付き更新](pair_ro/README.md) には、後続の Issue #44 で行った
2b・pair-ro・単一 Mutex の比較と、版共有への影響をまとめた。

## 結果の読み方

2026年12月24日（JST）、[計測コード 4de1cdf](https://github.com/ytakano/effect_stm/commit/4de1cdf6bed2886890767d55c508cd6af5441e58)
の短時間の比較である。各条件3回の中央値を示す。単一ホストの結果であり、数パーセントの差から方式の順位は断定できない。

| 実行 | 集計 | ワーカー別 CSV | 計時範囲 |
|---|---|---|---|
| 通常版 | [全要求の遅延](timed.md) | [timed.csv](timed.csv) | 全要求で入力の `bind` 直前からレポートを受け取るまで。成功・失敗をともに含む |
| 同じ実行ファイルに `--no-request-clock` | [処理率](throughput.md) | [throughput.csv](throughput.csv) | 各ワーカーの開始・完了だけを計時。全要求の p99 は欠測 |
| `wait-timing` 版 | [加入後の返信待ち](wait.md) | [wait.csv](wait.csv) | 加入成功後の受付処理の復帰から、返信を消費して試行数を合算するまで。発行元の初回試行、探索、履歴更新、復号を除く |

このホストの時計源は HPET。計時方法の異なる系列で競合数と加入数が変わった。
参加状態の遷移そのものは記録していない。
例えば集中増分の `SsStm`・複数キー・Q=255 は、通常版の全要求計時で加入数が順に 0、0、130。
全要求 p99 の中央値は 2,794 ns だった。開始・完了だけを計時すると加入数の中央値は 33,066。
返信待ちを計時した回では加入数の中央値が 7,599、加入した要求の待ち p99 の中央値が 13,759 ns だった。
3回の実行系列は分けて集計した。異なる系列の p99 の差から他の処理の所要時間は求められない。

### 処理率と公平性

次の数値は[開始・完了だけを計時した系列](throughput.md)から取った。処理率の比は同じ反復番号の直接実行との比を求めてから中央値を取った。

- **集中増分**　直接実行の `SsStmBase` は毎秒279万件、`SsStm` は1,141万件成功した。
  試行上限到達率はそれぞれ 55.8419% と 0.6394%。両方式の差は実行者のバックオフとその履歴にある。
  `SsStm` に複数キーの受付を加えたとき、直接実行比は 1.016、到達率は 0.0537% だった。
  一方で Jain 指数は 0.992481 から 0.740702 に下がった。集中増分は書込先が1つであり、追加キーの効果は判別できない。
- **複数セル**　`SsStm` の3セル更新では直接、単一キー、複数キーの順に、更新成功率は
  97.6437%、99.7669%、99.8875%、成功毎秒の直接実行比は 1、0.866、0.913。
  送金でも複数キーで上限到達率が 1.3106% から 0.0475% に下がり、処理率の比は 0.927 となった。
- **読取と負荷切替**　`SsStm` の複数キーは読取混在で 0.973、負荷切替で 0.988。
  NOrec の複数キーは集中増分で 2.781、読取混在で 0.867 となり、負荷によって差の方向が変わった。
- **容量超過**　集中増分・`SsStm`・複数キーで Q=2 にすると、登録した2人の1人あたり成功毎秒は
  1,324,656、枠を超えた6人は 1,560,490。各反復で群内平均を求めてから中央値を取った。
  登録順を固定したため、ワーカー番号や OS のスケジューリングによる影響も含む。

[実験ブランチ 289d90fc](https://github.com/ytakano/effect_stm/blob/289d90fc5050aaeb35df6af650fcd59e9e3ee6a2/crates/stm-backends/src/ss_stm.rs)
での予備測定には `SsStmMultiCellDouble`（`ss-stm-multi-cell-double`）と `SsStm`（`ss-stm`）がある。
今回の対応は順に `SsStm`（`ss-stm`）と `SsStmBase`（`ss-stm-base`）。
当時の `Uniform` と `MultiKeyK3` は現在の `AdaptiveParticipation` と `MultiKeyDelegation` に対応する。
古い測定行を今回の集計に含めていない。

## 入力と集計

[比較用の固定容量モジュール](../../crates/stm-delegation/examples/compare.rs)で、8ワーカーがそれぞれ
20,000要求を処理する。上限 A=16、予算256、旧測定の管理語32ビット、`SeqCst`。
ワーカー番号と要求番号から同じ操作列を事前に作る。新しいストアと作業領域を毎回用意し、
登録、入力準備、記録領域の確保と最初の書き込みを済ませてバリアで開始をそろえる。
参加履歴は空から始める。処理中は入力参照と記録を含み、終了後の検査・整列・CSV 出力を含まない。

| 負荷 | 1ワーカーの操作 |
|---|---|
| Hot | 同じセルを毎回1増やす |
| Transfer | 初期値各100,000の2口座間で1ずつ送金。方向を交互に変更 |
| Mixed | 集中増分25%、同じセルの読取75%。開始位置をワーカーごとにずらす |
| Switch | 集中増分6,666件、読取6,667件、集中増分6,667件。切替は各自の要求番号による |
| Multi | 3セルを各1増やす。読取・書込の順を正順と逆順で交替 |

各負荷で Direct、Single、Multi の開始順を反復ごとに1つ巡回する。各実行で方式順は
`SsStmBase`、`SsStm`、`Norec` に固定した。Single と Multi は通常 Q=255。
Hot だけ追加で Q=2 を使い、番号0と1を登録し、2〜7を生存期間中ずっと直接実行にする。
各系列は (5負荷 × 3実行方法 + 2容量超過条件) × 3方式 × 3反復 = 153回、計24,480,000要求。
1回につき8人と全体の9行を記録する。

- 全体は最も早い開始から最も遅い完了まで、各ワーカーは全員の最も早い開始から自分の完了までを分母にする。
  後者の成功毎秒を xᵢ として Jain 指数を (Σxᵢ)² / (8 Σxᵢ²) とする。全員の成功数が0なら NA。
  更新成功率は成功した更新件数を更新要求数で割る。上限到達率は上限到達件数を全要求数で割り、最悪値は8人の最大を取る。
- 遅延は全標本を昇順にして0始まりの (件数−1) × 0.99 の位置を線形補間する。
  全体の p99 は8人分をまとめて求める。待ちの標本は `Member` に限る。標本がない回は NA。
  3回のうち1回でも未定義の指標は中央値も NA。CSV は回ごとの p99 を保持し、個々の遅延標本は保存しない。
- Rust 側では試行上限、競合数、失敗理由、加入と担当の件数、成功した更新から求めた各セルの最終値を検査する。
  [集計器](summarize.py)は条件・反復・ワーカーの欠損や重複、登録区分、集計値、参加に必要な競合数、
  記憶領域、p99 の範囲を検査する。CSV から p99 の元の標本列は復元できない。

## 記憶領域

[型とヒープの記録](layout.csv)と[スタック計測](stack.csv)は [別の実行例](../../crates/stm-conformance/examples/ss_stm_resources.rs)
を使った。N=1,024、Q=255、A=16。表の値はこの x86-64 ビルドのバイト数。
`Scratch` と `Tx` は R=W=16。右の2列は配列1要素を増やすモジュールの実際のログ上限による。

| ID | ストア | Scratch | Tx | Context | 委譲ワーカー（Context 込み） |
|---|---:|---:|---:|---:|---:|
| ss-stm | 8,196 | 656 | 64 | 56 | 104 |
| ss-stm-base | 8,196 | 648 | 64 | 48 | 96 |
| ss-stm-64 | 16,392 | 912 | 64 | 72 | 120 |
| ss-stm-base-64 | 16,392 | 904 | 64 | 64 | 112 |

`Runtime` は112 B、初期ヒープは132,094 B。受付欄は1セルにつき128 Bを占める。
`allocated_bytes()` と各集計表のヒープ量は `Runtime` の配列の確保容量に基づく。
アロケータの管理領域、各ワーカーの20,000件分の入力・記録バッファを除く。
直接実行の0 Bは委譲用の確保がないことを表す。初回登録で16枠を確保する。
小さな増分だけのモジュールと、同じ増分に `FixedStr<124>` 4引数・同型の返値を持つ取引も定義したモジュールを比較した。

| モジュール | 要求 / 受付候補付き要求 / 返信 | 登録後ヒープ | 登録時のスタック | worker.run | 直接実行 |
|---|---:|---:|---:|---:|---:|
| 増分だけ | 16 / 48 / 4 | 134,142 | 592 | 920 | 424 |
| 大きな取引も定義 | 528 / 560 / 132 | 142,334 | 592 | 3,624 | 424 |

返信は `Store::Reply` 単体のサイズで、失敗・試行数を含むレポートや同期用の領域は含まない。
返信欄は1枠あたり128 B と640 B、16枠で2,048 B と10,240 Bを追加で確保した。
4型すべてでこの表は同じになった。[GDB スクリプト](watermark.gdb)でマーカーの戻り番地より下を
512 KiB 塗り、次のマーカーまでに書き換わった最深位置を測った。呼出側のストア、作業領域、ハンドル、
事前に `bind` した要求を除く。どちらでも実行したのは競合しない増分である。
担当・加入・大きな取引そのものの実行や最悪時のスタック上限はこの値からは分からない。

## 再現手順

Linux 6.8.0-155-generic、Ryzen 9 5900HX（8コア、16論理 CPU）、governor は powersave、
rustc 1.99.1、Python 3.12.3、GNU GDB 15.1 で実行した。`taskset` で物理コアごとに1論理 CPU の集合を指定した。
ワーカーごとの CPU は固定していない。他のマシンでは `lscpu -e=CPU,CORE` を確認し CPU 集合を合わせる。
下記はリポジトリのルートから実行する。出力先には新しいディレクトリを使う。

```sh
set -eu
out=$(mktemp -d)
cargo +stable build --release --locked -p effect-stm-delegation --example compare
cp target/release/examples/compare "$out/compare"
cargo +stable build --release --locked -p effect-stm-delegation --example compare --features wait-timing
cp target/release/examples/compare "$out/compare-wait"
taskset -c 0,2,4,6,8,10,12,14 "$out/compare" > "$out/timed.csv"
taskset -c 0,2,4,6,8,10,12,14 "$out/compare" --no-request-clock > "$out/throughput.csv"
taskset -c 0,2,4,6,8,10,12,14 "$out/compare-wait" > "$out/wait.csv"
python3 -B bench/ss-stm/summarize.py "$out/timed.csv" > "$out/timed.md"
python3 -B bench/ss-stm/summarize.py --no-request-clock "$out/throughput.csv" > "$out/throughput.md"
python3 -B bench/ss-stm/summarize.py --wait-timing "$out/wait.csv" > "$out/wait.md"
python3 -B -m unittest discover -s bench/ss-stm

root=$PWD
cargo +stable run --release --locked -p stm-conformance --features version32 \
  --example ss_stm_resources > "$out/layout.csv"
(cd "$out" && gdb -nx -q -batch -x "$root/bench/ss-stm/watermark.gdb" \
  "$root/target/release/examples/ss_stm_resources")
printf '%s\n' "$out"
```
