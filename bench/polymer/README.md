# KaSim と EffectSTM の可逆重合実験

リポジトリ直下で実行する。KaSim 4.1.3 を入れた opam switch を
`effect-kasim` とした場合の例を示す。

```sh
export PATH="$HOME/.opam/effect-kasim/bin:$PATH"
cargo +stable build --release --locked -p effect-stm --example polymer --features tl2
python3 bench/polymer/line.py > bench/polymer/line.ka
python3 bench/polymer/replicas.py > replicas.csv
target/release/examples/polymer --scale > scale.csv
```

## 独立した系の比較

[モデル生成](line.py)で257個の M を一列に配置する。prev と next は隣接関係を
固定する補助リンクで、重合度に数えない。r と l の間の結合だけを生成・切断する。
初期の重合結合は0本。分岐・環化はない。

未結合の候補が U 個、結合が B 本のとき、KaSim の総反応速度は 3U + B。
[EffectSTM](../../crates/effect-stm/examples/polymer.rs) は256候補から一様に選び、
確率3/4で生成、1/4で切断を要求する。変化があった場合に条件付けると、
各未結合候補の生成確率は 3/(3U+B)、各結合の切断確率は 1/(3U+B) となる。
逐次実行で同じ状態遷移確率になる。乱数生成器は異なり、EffectSTM は反応時刻を生成しない。

[計測](replicas.py)は各プロセスで375,000回の状態変化を確認する。
SS-STM は最大110万要求を先に生成し、試行上限到達や要求不足で失敗する。
1、2、4、8、16プロセスの各条件を3回測る。プロセス起動から最後の終了までを計時し、
モデル読み込み、乱数生成、出力を含める。各反復内では小さい並列度のシードを再利用する。
総反応数を経過秒で割った値が合計速度。total_final_bonds は全系の最終結合数の和。
汎用の規則照合や時刻更新も含む KaSim と専用実装の比較で、STM 単独の効果は分離できない。

## 共有する1系の並列更新

`--scale` は各条件5シード、100万要求で、事前生成とワーカー初期化を計時から除く。
速度は (formed + broken) × 10⁹ / elapsed_ns、上限到達率は limits / requests。
各要求は最大3試行で1試行あたり2セルの読み取りと最大2セルの更新を行う。
要求列の記憶量は要求数に比例し、各ワーカーのログは固定容量。
並行時の順序変更と上限到達による要求破棄があるため、逐次過程との分布一致は保証しない。

## 4,096・65,536・1,000,000 モノマーの比較

[大規模版](../../crates/effect-stm/examples/polymer_large.rs) では各サイズの全モノマーを
1個の固定長 SS-STM ストアに配置する。初期化と配列の取り出し用に管理スレッドだけ
256 MiB のスタックを予約する。候補数は N−1 で、剰余の偏りを棄却法で除く。
[測定スクリプト](sizes.py) は入力モデルを一時ディレクトリに生成する。
macOS では100万頂点の Kappa 初期状態を読み込むためにサブシェル内のスタック上限を広げる。

```sh
cargo +stable build --release --locked -p effect-stm --example polymer_large
(ulimit -s 65520 && PATH="$HOME/.opam/effect-kasim/bin:$PATH" python3 bench/polymer/sizes.py kasim) > kasim-sizes.csv
python3 bench/polymer/sizes.py events > events-sizes.csv
python3 bench/polymer/sizes.py scale > scale-sizes.csv
```

- `kasim` と `events` は単一プロセスの逐次実行。各サイズ3シードで初期結合なしから
  375,000反応まで測る。100万頂点では成長途中であり、定常状態の比較にはならない。
  `total_ns` は起動から終了まで（Kappa 入力ファイルの事前生成を除く）。
  `run_ns` は KaSim では初期化完了の Done を親が読み取ってからプロセス終了までの近似値、
  SS-STM では乱数列とストアの準備を終えたワーカーの処理時間。計時境界が異なる。
- `scale` は同じ1系に合計400万要求を均等配分し、5シードでスレッド数の実行順を巡回する。
  `run_ns` は最初のワーカーの処理開始から最後の終了まで。上限に達した要求は破棄する。
  反応速度は各行の `changes * 1e9 / run_ns` の中央値、並列化倍率はその1スレッド比。
  1要求の処理量は一定で、ストアと終了時の検査は O(N)、事前生成する列は要求数に比例する。

## 同期委譲の有無を比較する

```sh
cargo +stable build --release --locked -p effect-stm --example polymer_large --features std
python3 bench/polymer/delegation.py > delegation.csv
```

[比較スクリプト](delegation.py) は同じバイナリ、同じシードで直接実行（scale）と
同期委譲（delegated）を交互に測る。257、4,096、65,536モノマーの各条件で
1、2、4、8、16スレッドを使い、最後に2モノマーの1結合だけに16スレッドが集中する
対照実験を行う。各条件5シード、合計400万要求、初回を含め最大3試行。
単一ワーカーでは両モードの更新件数と最終結合数の一致を検査する。

速度は各行の (formed + broken) × 10⁹ / elapsed_ns の中央値。
limits は試行上限に達した要求数。同期委譲の members は他のワーカーに処理を任せた要求数、
leaders は引き受け側になった要求数、conflicts は再試行を含む競合回数の総和。
直接実行のこの3列は未計測。委譲を有効にしても、既定の
[参加判定](../../crates/stm-delegation/src/selector.rs) で競合が少なければ直接実行が続く。
速度差にはランタイムの呼び出しと統計の取得も含まれる。

## 並列実行のボトルネックを調べる

```sh
cargo +stable build --release --locked -p effect-stm --example polymer_profile
python3 bench/polymer/profile.py > profile.csv
python3 bench/polymer/profile_summary.py < profile.csv > profile-summary.csv
```

[診断用の例](../../crates/effect-stm/examples/polymer_profile.rs)は直接実行で
`bind` と `run` の報告から全競合を数える。ストアは100万セル、使用する先頭の
セル数は65,536または100万。入力の生成、ワーカー準備、結果検査は計時外。
[測定](profile.py)では各400万要求、5シード、1・2・4・8・16スレッド。
シードごとに条件の順番を変える。以下の対照条件は性能の切り分け専用である。

| モード | 各ワーカーの処理 |
|---|---|
| global / read | 全域で一様に隣接組を選ぶ。read は未結合状態を維持する |
| block | 担当する連続区間の中で一様に隣接組を選ぶ。区間境界は更新しない |
| fixed | 自分の区間の先頭の1組だけを繰り返し使う |
| local / striped | 重ならない2セル組をワーカーに連続配置または交互配置する。論理上の組番号と入力は同一 |
| local_read / striped_read | 上記と同じアドレス列で書き込みなし |

[集計](profile_summary.py)は各列の中央値を取る。要求速度は無変更・試行上限を含む。
変更速度は生成・切断だけを数える。比較には同じモードの1スレッドに対する要求速度比を使う。
各実行で経過時間を T、ワーカー数を P、各ワーカーの開始から終了までの時間の和を S とする。
`worker_ns_per_req` は S / 400万、`mean_worker_to_elapsed` は S / (P × T)。
後者が小さいほど開始のずれ・完了時刻のばらつきによる空きが大きい。
スレッドの時間はスケジューリング待ちを含む壁時計時間であり CPU 使用時間ではない。
各試行は2セルを読み、更新時に2セルを書き、最大3試行。時間と競合数の集計はワーカーごとに定数領域を使う。

## 測定記録

[実測値と解釈](results/README.md)に、各実験の CSV と測定上の制約をまとめた。

## セルの padding と false sharing（Issue #41）

```sh
python3 -B bench/polymer/padding_build.py
python3 -B bench/polymer/padding.py > padding.csv
python3 -B bench/polymer/padding_summary.py < padding.csv > padding-summary.csv
```

[ビルド](padding_build.py)は Git の HEAD から取り出した一時コピーだけを変更する。
Python 3.12 以降を使用。SS-STM の Cell を repr(C) で各サイズに整列し、
Store は128 B境界に置く。セルの幅、整列、値と版番号のオフセット、配列の先頭位置は
コンパイル時に検査する。64-shift は先頭に64 Bの余白を置く。管理スレッドのスタック予約は
全条件で1,536 MiB。配列は100万セル固定で、65,536条件では先頭の一部を使用する。

[測定](padding.py)は16スレッド、400万要求、各5シード。各シードでサイズ・配置・
モードの順をシャッフルし、個別プロセスで順次実行する。計時範囲は上の診断版と同じ。
[集計](padding_summary.py)は全条件の重複・欠落、local と striped の変更数と最終結合数、
独立した組での競合ゼロを確認し、各行の要求速度と変更速度の中央値を求める。
[実測結果](results/README.md#セルの-padding-実験)を参照。

## 同じ要求列を逐次実行と照合してスケジューリングを測る

```sh
cargo +stable test --locked -p effect-stm --example polymer_schedule
cargo +stable build --release --locked -p effect-stm --example polymer_schedule
python3 -B bench/polymer/test_schedule.py
python3 -B bench/polymer/schedule.py measure > schedule.csv
python3 -B bench/polymer/schedule.py summary < schedule.csv > schedule-summary.csv
```

[スケジューリング実験](../../crates/effect-stm/examples/polymer_schedule.rs) は
初期状態を未結合とし、65,536・100万モノマーで全域から一様に選んだ400万要求を使う。
[実行・集計](schedule.py)は5シード、各シードで条件をシャッフルして別プロセスで順次測る。
逐次 SS-STM を基準に各方式を1、2、4、8、16ワーカーで測る。

結合 i はセル i の右ビットとセル i+1 の左ビットに対応する。同じ結合への要求順序を保つと、
異なる結合への更新は隣接しても別ビットに作用し、STM が他方のビットを保持する。
したがって、このモデルでは各要求の戻り値と最終状態を逐次実行と照合できる。
他の結合の状態が反応の可否や反応速度に影響する場合にはこの議論は適用できない。

| モード | 要求の割り当てと順序保証 |
|---|---|
| serial | 入力順の逐次実行。振り分けなし |
| global | 全域を対象とする入力を小さな塊で巡回配分し、結合ごとの順番を待つ |
| static | 左端セルの担当領域で中央振り分け。担当先ごとに入力順を維持 |
| aligned | 中央振り分けで担当領域の境界を128 Bラインに合わせる |
| distributed | 同じ整列規則を使用。入力の連続部分を各ワーカーが担当先別に分類し、担当先ごとに入力部分の順に実行 |

領域をまたぐ結合も左端の担当が両端を更新する。前回の block で除外した境界も残る。
以前の global は結合ごとの順序を保証せず、上限到達時に要求を破棄したため、計測条件が異なる。

global は128要求単位で配り、入力順に付けた結合ごとの通し番号を atomic 変数で待つ。
前の要求が完了するまで後続は実行しない。待ちが5秒に達すると測定を失敗させる。
static は左端セル i に対して floor(i × P / N) を使う。aligned と distributed は
8 Bのセル16個が入る128 Bラインの中央のセルで同じ式を評価する。配列先頭は全方式で
128 B境界に整列する。65,536セルで今回使う各並列度では static と aligned の担当は同じ。
100万セルでも割り当てに違いが出るのは8・16ワーカーだけである。境界をまたぐ更新では隣の領域に書くため、
整列してもライン共有が完全になくなるわけではない。
distributed は P 個の入力片を同時に分類し、P × P 個のキューを作る。再連結のコピーは行わない。

全方式で最大3試行の後、上限到達時は同じ入力をその場で最大1,024回再投入する。
失敗が続いた場合は測定を中止する。要求IDと変更の有無を実行中に記録し、計時後に独立な
逐次モデルで欠落・重複・各戻り値・最終状態の全セルを照合する。逐次 SS-STM の行も同じ検査を通す。
集計時には同一サイズ・シードの全条件で結合・切断件数が一致することも検査する。

- schedule_ns は通し番号の作成や振り分け、キュー確保を含む。distributed は分類用スレッドの起動と終了も含む。
- execute_ns は取引に加え、実行スレッドの起動・終了、順番待ち、再投入、結果の記録、振り分け用領域の解放を含む。
- total_ns は両区間の和。共通の入力生成、ストア初期化、実行結果の照合と出力は含めない。
  逐次比は逐次 SS-STM の総時間中央値を各条件の総時間中央値で割る。列ごとの中央値は加算しても総時間中央値と一致しない場合がある。

要求数 M、モノマー数 N、ワーカー数 P に対し、global の事前処理は時間・空間ともに O(M+N)。
static と aligned は O(M+P)、distributed は全体 O(M+P²) で、均等な分類処理は各 O(M/P+P)。
実行負荷は最大の担当件数と順番待ちに依存する。各試行は2セルを読み、最大2セルを書き込む。
共通の入力と結果の記録には O(M)、検査には O(M+N) を要する。
