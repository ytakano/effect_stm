# 論文用の STAMP 評価

[測定仕様](../../plan/archive/paper_eval.md)の8アプリ・336条件を第4系列、
K-means の部分再測定と版共有の比較を第5系列、実験2の5方式比較を第6系列として保存する。
変更時の[レビューと計算量の見積り](review.md)を併記した。
短い動作確認、全条件での最大規模の予備測定、特殊化の診断、本測定の順に実行する。
[従来の4アプリ](../stamp/README.md)の予定表、バイナリ、測定値は使わない。
[原稿と公表用データ](../../paper/ja/)から図表だけを作り直す際には実験機は不要。
[採用条件](../../paper/ja/data/selection.csv)は第4系列253条件、第5系列39条件、第6系列160条件。
このうち論文は404条件、要求委譲の別資料は48条件を扱う。予定表と CSV は測定仕様の番号を使う。
[出典の選択と検査](publication.py)では同じ実験の同じアプリについて比較する行を一つの系列から取り出す。
集計表、反復記録、診断値の参照方法は[データの区分](../../paper/ja/README.md#データの区分)を参照。

[適応的な要求委譲の評価](delegation.md)では、7ワーカーの SS-STM で直接実行、単一キー委譲、複数キー委譲を比べた。
実際に委譲が生じたアプリについて、競合率、取引時間、タスク完了時間を示す。

[短縮 K-means での版共有の比較](vg-rlar/README.md)では、512 点の入力で
セル別、旧 VG、RLAR、新 VG を SS-STM と TL2 で比較した。
この系列のバイナリ、測定記録、再集計手順は論文用の 8 アプリの系列と分けている。

## 入力と環境

各移植の入力生成、seed、共有データ、取引境界、固定容量、原版との差と検査範囲を以下に示す。

| [Bayes](bayes.md) | [Genome](genome.md) | [Intruder](intruder.md) | [K-means](kmeans.md) |
|---|---|---|---|
| [Labyrinth](labyrinth.md) | [SSCA2](ssca2.md) | [Vacation](vacation.md) | [Yada](yada.md) |

リポジトリのルートで実行する。Python 3.11以降、Linux/glibc、Cコンパイラ、binutils、strace、
systemd のカーネルログへのアクセス、Rust・Cargo 1.99.1（LLVM 23.1.1）が必要。
インターネットから取得するのは初回の原版アーカイブと未取得のビルド依存だけ。
[原版](https://github.com/kozyraki/stamp/tree/9222e2707e598448d90112991a3a90544469d4b4)
のアーカイブと展開後の8ファイルを [inputs.py](inputs.py) の SHA-256 と照合する。
生成入力を含むアプリごとのハッシュはさらに各周で照合する。

```sh
python3 -B -m bench.paper.inputs
sh bench/paper/build.sh
sh bench/paper/build.sh diagnostic
python3 -B -m unittest discover -s bench
```

ビルド前に対象ソースをコミットする。各ビルドの実行ファイル、リンクマップ、リビジョン、Cargo の機能・
実行時依存の一覧は `target/paper/` の個別ディレクトリに保存する。
通常版と診断版はそれぞれ `current-normal` と `current-diagnostic` から参照する。
収集中に再ビルドしない。実行ファイルを変更したら新しい系列を用意する。

[HX90 の専用起動・設定手順](../hx90.md)に従い、SMTを無効にし、CPU 0だけを使う制御シェル、
偶数番号の8個の物理コア、3.2 GHzの周波数上下限、HPET、十分な常駐可能量を確認する。
`mlockall(MCL_CURRENT)` が失敗すれば計測に入らない。設定値とは別に、予備測定ではワーカーごとに
プロセス実行前後の CPPC の delivered と reference の差分比を公称周波数に換算する。
この値は準備・検証を含む期間の推定値で、TSC の時間換算には使わない。
実験中は他の作業と定期監視を止める。各セッションの前後でカーネルログと環境を記録する。
終了後の復帰手順は [HX90 手順の第6節](../hx90.md#6-ubuntu-の標準設定に戻す)を参照。

## 実験2の5方式比較（第6系列）

8アプリすべてで SS-STM、TL2、DCTL、DCOTL、Mutex を各1・3・5・7並列で測る。
第5系列と同じ通常版 `current-vg-normal` と第4系列と同じ8入力を使う。
実行ファイルは第5系列の手順で用意する。診断ビルドと取引ごとの計時は使わない。
監査、実行、再開、予備測定の確定では `--scaling` を指定する。
再集計と最終化では保存した予定表から対象を判定する。

```sh
set -eu
python3 -B -m bench.paper.inputs
python3 -B bench/hx90.py check --expect-clocksource hpet
python3 -B - <<'PY'
import json
from pathlib import Path
from bench.paper.inputs import digest
expected = json.loads(Path("paper/ja/data/kmeans/pilot/decision.json").read_bytes())["build"]
if digest(Path("target/paper/current-vg-normal/paper")) != expected:
    raise SystemExit("Use the same normal executable as the full K-means study.")
PY
mkdir -p results
run=$(mktemp -d results/paper-scaling-XXXXXXXX)
out="$run/publication"
python3 -B -m bench.paper.audit "$run" --scaling
python3 -B -m bench.paper.runner smoke "$run" --scaling --limit 11
python3 -B -m bench.paper.runner smoke "$run" --scaling
python3 -B -m bench.paper.report smoke "$run" "$run/smoke-report"
python3 -B -m bench.paper.report smoke "$run" "$run/smoke-report" --check
python3 -B -m bench.paper.runner pilot "$run" --scaling
python3 -B -m bench.paper.runner freeze "$run" --scaling
python3 -B -m bench.paper.report pilot "$run" "$out/pilot"
python3 -B -m bench.paper.report pilot "$run" "$out/pilot" --check
python3 -B -m bench.paper.runner study "$run" --scaling --progress 160
python3 -B -m bench.paper.report study "$run" "$out/study"
python3 -B -m bench.paper.report study "$run" "$out/study" --check
```

予備測定は最大入力の全160条件を1周ずつ実行する。本測定では同じアプリの20条件を
続けて実行し、各条件が各位置に1回か2回現れるようにする。3周の予熱と36周の本測定で
判定は計6,240件となる。`summary.csv` には160条件の分布を収録する。
`comparisons.csv` の `scaling` 160件では、同じ方式の1並列を基準にする。
`tl2_over_ss`、`dctl_over_ss`、`dcotl_over_ss`、`mutex_over_ss` は各32件で、
同じ並列度の各方式を基準、SS-STM を対象とする。速度比が1を上回ると SS-STM の方が早い。
予備と本測定の検算後は下記の共通の最終化手順で、段階を `smoke`、`pilot`、`study` に限る。

## 第5系列の実行

第4系列のデータを保持したまま、専用起動で下記を実行する。
測定用の Rust ソースをコミットしてから両ビルドを作る。
時計の検査、再開、打切り、保存と最終化には下記の共通手順を使う。
収集時は再開や調査記録の追加でも `--kmeans` を指定する。
再集計と最終化では保存した予定表の種別を読み取る。

```sh
set -eu
python3 -B -m bench.paper.inputs
cargo +stable test --locked -p stm-bench --bin paper --features vg-diagnostic
sh bench/paper/build.sh vg-normal
sh bench/paper/build.sh vg-diagnostic
python3 -B bench/hx90.py check --expect-clocksource hpet
mkdir -p results
run=$(mktemp -d results/paper-kmeans-XXXXXXXX)
out="$run/publication"
python3 -B -m bench.paper.audit "$run" --kmeans
python3 -B -m bench.paper.audit "$run" --kmeans --diagnostic
python3 -B -m bench.paper.runner smoke "$run" --kmeans
python3 -B -m bench.paper.report smoke "$run" "$run/smoke-report"
python3 -B -m bench.paper.report smoke "$run" "$run/smoke-report" --check
python3 -B -m bench.paper.runner pilot "$run" --kmeans
python3 -B -m bench.paper.runner freeze "$run" --kmeans
for stage in pilot diagnostic study
do
    if [ "$stage" != pilot ]; then
        python3 -B -m bench.paper.runner "$stage" "$run" --kmeans --progress 20
    fi
    python3 -B -m bench.paper.report "$stage" "$run" "$out/$stage"
    python3 -B -m bench.paper.report "$stage" "$run" "$out/$stage" --check
    python3 -B -m bench.paper.check_kmeans "$stage" "$run" "$out/$stage"
done
```

[独立検算](check_kmeans.py)は、最終化の前に各段階の反復記録と一時度数を読み直す。
集計処理とは別の実装で、度数の累積和から順位に対応する階級を求め、
分位点、総和から求めた平均、診断内訳、完走した反復同士の比較を CSV と照合する。
時間、競合中止数、試行数で比の向きと分母を区別し、分母がゼロのときの空欄も検査する。
時計の証拠と実行ファイルの一致検査には引き続き `report --check` を使う。

通常版の固有の実行条件は49通り、診断版は16通りである。監査では実行条件が同じものを
1回ずつ検査する。通常版の本測定は55条件を独立に測る。予定表の `figure` 列で1・2・4・5は
第4系列と同じ構成である。3・8は7・1並列の取引計測、9・10は7・1並列のタスク計測である。
各 STM の版共有4構成を連続実行し、36周の各実行位置に各構成が9回現れるようにする。
診断は9・10の構成を各1周測る。通常版で診断機能が無効であることを依存先まで検査する。

[検査処理](kmeans_checks.py)で入力、各反復の所属変更数、最終件数、誤差、要求数と版の構成を調べる。
診断の `conflict_*` 5列の合計をワーカー別に全競合中止数と照合する。
TL2 では時計 CAS の試行数が検証開始数と時計予約失敗数の和になることも検査する。
`lock_cas_attempts` は時計分を除いたロックの CAS 試行数である。
既読版の再検証数は TL2 でロック取得時に保存した版との照合も含む。

`comparisons.csv` の `rlar_over_vg` は RLAR が基準、VG が対象。
完走した反復の共通集合から、時間比は基準÷対象、競合中止数と試行数の
`*_target_over_reference_*` は対象÷基準を求める。比の計算では分母ゼロを除き、
減少・同値・増加の件数にはゼロ同士も含める。`conflict_reduction` は対応する全反復を合計し、
両側で同じ完了数を確認した上で（基準の中止数－対象の中止数）÷基準の中止数を求めた値である。

## 全8アプリの検査、短縮実行、再開

```sh
python3 -B bench/hx90.py check --expect-clocksource hpet
mkdir -p results
run=$(mktemp -d results/paper-XXXXXXXX)
python3 -B -m bench.paper.audit "$run"
python3 -B -m bench.paper.audit "$run" --diagnostic
python3 -B -m bench.paper.runner smoke "$run" --limit 10
python3 -B -m bench.paper.runner smoke "$run"
python3 -B -m bench.paper.report smoke "$run" "$run/smoke-report"
python3 -B -m bench.paper.report smoke "$run" "$run/smoke-report" --check
```

以降も同じ `run` を使う。
[audit.py](audit.py) は実行時依存、リンクマップ、シンボルと逆アセンブルの整合、
各アプリの構成、取引入口への直接呼出し、TSC の前後のフェンスを調べる。
同じ実行条件をまとめた通常288、診断120の短縮実行で、常駐開始から解除までを
[glibc のフック](../evaluation/recording.c)と strace で検査する。HPET 読取りを
ptrace で止めないよう対象システムコールだけを追跡する。
常駐上限を0にした失敗試験も行う。ヒストグラム、計数、時計検査領域は各ワーカーの所有物で、
完了通知の後に回収する。監査実行の時間は使用しない。実行時検査は短縮入力で通った経路を対象とし、
アプリ本体のロックや委譲待ちと、記録用の同期を区別する。

`--limit` は新たに判定する予定数を指定する。再開は同一コマンドからこの指定を外す。
コントローラは予定表、入力、CPU、バイナリ、実行スクリプトを再確認し、保存済みの測定の
時計検査を再生してから再校正する。異常終了で最後のセッションの終了記録が欠けても、
反復直後の検査に合格し確定したファイルは保持する。度数と恒久記録を分離する途中で停止した場合は
`pending/` の判定から同じ記録を復旧する。順序に穴がある場合、改変、異なる条件、
未解決の失敗を検出した場合は停止する。記録を上書きして続きを作らない。

## 最大規模の測定

以下は新しい専用ディレクトリを出力先にする例。公開済みの論文用データは上書きしない。

```sh
out="$run/publication"
python3 -B -m bench.paper.runner pilot "$run"
python3 -B -m bench.paper.runner freeze "$run"
python3 -B -m bench.paper.report pilot "$run" "$out/pilot"
python3 -B -m bench.paper.report pilot "$run" "$out/pilot" --check
python3 -B -m bench.paper.runner diagnostic "$run"
python3 -B -m bench.paper.report diagnostic "$run" "$out/diagnostic"
python3 -B -m bench.paper.report diagnostic "$run" "$out/diagnostic" --check
python3 -B -m bench.paper.runner study "$run" --progress 50
python3 -B -m bench.paper.report study "$run" "$out/study"
python3 -B -m bench.paper.report study "$run" "$out/study" --check
```

[schedule.py](schedule.py) の順序生成は Python の MT19937 を使用する。予備は101、本測定は42。
予熱3周に続け、予定表の図番号ごとに18組の順列・逆順列で36周を独立に実行する。
特殊化では `figure=6` が7並列、`figure=7` が1並列の測定を指す。
[論文の図5](../../paper/ja/figures/figure7.pdf)では、各並列度で求めた Base からの短縮量を並べている。
`freeze` は予備336件の判定と予定順を検査し、入力、予定表のハッシュ、時間制限と
初期配置を確定する。アプリ・モードごとに、未完了も含め時計検査に合格した全条件の経過時間の
最大値を10倍して秒単位で切り上げ、最低300秒とする。図1・2の配置には完了した条件の
中央値の中央値を使う。アプリごとの採用数と未完了IDを保存し、1件も完了がない場合は配置を決めずに停止する。
予熱込みの見積りは各周の壁時間と反復記録・一時ヒストグラムのバイト数の合計を39倍した値。
校正、取り直しや集計の追加時間を含まない。診断120件は完了時間モードの別ビルドで実行し、
各構成の計数だけを用いる。診断実行の経過時間は性能比較には使わない。

再投入前の待ちは第1回が1,024～2,047回、第2回が2,048～4,095回、以後4,096～8,191回の
`spin_loop`。各区間の下限を b とし、発行元番号を上位16ビット、当該失敗を含む
累積呼出し数を下位48ビットにした値を種に、SplitMix64 の初出力を b で割った余りを加える。
方式によらず最大1,024呼出し、各1,024試行。上限到達と時間切れは未完了とし、
分布に含めない。予備、予熱、本測定のいずれでも未完了を補充しない。予熱は各条件3回だけ実行し、
未完了のときは3周完走できなかった条件と不足数を明記する。本測定の36回と区別する。
検査に合格した外れ値は残す。
時計の許容差超過等は元記録を残し、環境の確認と再校正を経て同じ予定を最大3回取り直す。
200 msを超える照合間隔、計測領域不足、未完了に重なった時計異常、固定した設定の変化などでは
自動で続行せず、保存した記録を使って調査する。

照合間隔の超過または未完了と重なった時計不合格では、時計記録、該当する要求範囲、実行環境と
警告履歴を調べる。検査漏れや時計異常を確認して復旧した場合だけ、停止した最後の実行番号を
`--review`、調査結果と復旧の根拠を `--diagnosis` で同じ runner コマンドに指定する。
この操作は元の時計記録をバイナリで再検査して同じ理由の棄却を確認し、元記録のハッシュ付き
調査結果を追記して終了する。再開時は両オプションを外す。環境と記録を再検査し、再校正してから
同じ測定を行う。取り直し上限は変わらない。計測領域不足や固定設定の変化はこの手順の対象外。
調査結果は `clock-reviews.csv` に出力し、環境異常に重なった未完了も明記する。

## 保存形式と利用範囲

- `environment.json` はビルド、実験条件、監査結果とセッション前後の要約。
  `clocks.csv` はCPU別の校正周波数と時計読取り費用、`frequency.csv` は予備の CPPC と温度。
  `decision.json` は本測定前の決定。時刻は UTC、時間は特記がない限り ns、比率は百分率に変換する前の値。
- `observations.csv.gz` の `id` は予定ID、`index` は予定順、`ordinal` は無効になった測定も含む
  実行順（両方とも0起点）。`excluded` にそれ以前の無効理由を残す。`clock_points` は
  全CPUの採用点数、`wide_reads` は幅超過数、`max_gap_ns` は同一CPUの採用点間隔の最大値。
  `max_cpu_points` はCPUごとの最大採用点数、`min_margin_ns` は校正点から最初の点、隣接点間、
  開始点からの各時計照合で許容差から絶対誤差を引いた残りの最小値。
  `quality.csv.gz` は完了した周の結果検査と処理量。いずれも予熱は `warm-` で始まる。
- `summary.csv` は条件ごとの完了数と統合分布。`partial_` は未完了の計数だけを集めた列。
  本測定の `completion_rate` は完了数を36で割る。`warm_` は予熱3回の成否と除外理由。
  `n` は取引では全完了要求、完了時間では反復数。ひげは `lower` と `upper`。
  `p999` は99.9パーセンタイル。空欄は該当なし、分母ゼロ、または欠測。
  `limit_rate` は一度以上上限に達した要求数 `hit_limit` を `requests` で割る。
  `limits` は延べ回数、`limit_begin/read/write/validation/clock` は上限で終了した呼出しの
  最後の競合理由。全試行の中止理由は K-means の版共有の診断で別途 `conflict_*` に記録する。
  `max_calls` は1要求の最大呼出し数。
- 委譲の `active`、`eligible`、`leaders`、`members` はそれぞれ参加中、委譲可能、担当、加入の
  呼出し数で、率の分母は `calls`。`alternate_rate` は追加キーでの加入数を追加キーでの
  加入CAS数で割る。`group_size` は担当者を含む組サイズの平均。
  返信待ちの平均 `mean_wait_ns` は取引モードの `wait_ns / waits`。
  [委譲の取引計測](delegation.md#取引時間)で[加入した呼出し](../../crates/stm-delegation/src/lib.rs#L855)では、加入直後から返信受領までを
  `std::time::Instant` で計時する。2回の読取りは取引時間の TSC 計時区間にも含む。
  `instant_median` は連続読取り4,096対の中央値である。[第4系列](../../paper/ja/data/study/clocks.csv)は
  24校正すべてが1,466 ns、[第5系列](../../paper/ja/data/kmeans/study/clocks.csv)は88校正中87件で
  1,466 ns、1件で1,467 nsだった。委譲の取引計測で K-means を実行したセッションでは全CPUで1,466 nsだった。
  返信待ちにも取引時間にもこの値を差し引く補正はしていない。
  [完了時間の測定](../../crates/stm-bench/src/paper/main.rs#L292)では返信待ちの個別計時を止める。
- `comparisons.csv` は双方が完了した反復の共通集合での比較。速度比は `reference_ns / target_ns`。
  取引時間ではそれぞれの要求を統合して中央値を計算する。反復間の変動は各対の中央値の比を使い、
  `ratio_q1/median/q3` と、対象の方が短い・等しい・長い対の件数を別に記録する。
  `diagnostics.csv` は別実行の試行数、PF・RO・RW の計数、版の再検証、ログ探索と登録。
  `single_reads_per_attempt` と `single_writes_per_attempt` は各高速経路を通った回数を全試行数で割る。
  `read_hit_rate` と `write_hit_rate` は単一語向けの関数が呼ばれた回数を分母にする。
  RO は SS-STM で確定時、TL2 で開始時に数えるため、中止した試行の扱いが異なる。
- 専用機に残すセッション情報、校正、時計検査の各読取り、反復別判定と計数は
  `$run/<stage>/` 以下にある。要求1件ごとの時間列は保存しない。記録を検査して公表用ファイルが
  固まった後だけ次を実行する。再集計とのバイト一致を確認し、恒久記録と公表ファイルの
  SHA-256 を保存した上で参照済みの一時度数だけを削除する。以降は集計の再実行を禁止し、
  `--verify` で整合性を検査できる。図表の再生成には公表用の集計値と反復記録を使う。
  [委譲の反復ごとの延長率](delegation.md#出典と図表の再生成)は、完了時間の本測定で
  同じアプリ・同じ反復番号の Direct と Single、Multi を対応付けて求める。

```sh
python3 -B -m bench.paper.finalize smoke "$run" "$run/smoke-report"
for stage in pilot diagnostic study
do
    python3 -B -m bench.paper.finalize "$stage" "$run" "$out/$stage" || exit 1
    python3 -B -m bench.paper.finalize "$stage" "$run" "$out/$stage" --verify || exit 1
done
```

## 再開しない本測定の保存

バイナリ変更などで旧系列を打ち切る場合だけ、測定時と同じ実行ファイルで次を実行する。
出力先は専用ディレクトリとし、説明用の `README.md` だけ併置できる。
出力途中で停止したら同じコマンドを再実行する。系列を識別する `environment.json` と
既存の表が再計算結果と一致する場合だけ、不足ファイルを追加する。別系列には新しい出力先を使う。
`study` の先頭から1件以上、全件未満の判定が連続し、
未確定の判定、未解決の失敗、取り直し待ちの環境異常がない場合に限る。

```sh
retired="$run/interrupted"
python3 -B -m bench.paper.report study "$run" "$retired" --interrupted
python3 -B -m bench.paper.report study "$run" "$retired" --interrupted --check
python3 -B -m bench.paper.finalize study "$run" "$retired" --interrupted
python3 -B -m bench.paper.finalize study "$run" "$retired" --interrupted --verify
```

`environment.json` の `stage` は `interrupted`、`decided` と `planned` は予熱込みの判定数と予定数。
反復ごとの記録、環境、時計、予備測定での決定を保存し、`summary.csv` と `comparisons.csv` は作らない。
この系列は論文の本結果に含めない。`finalize` は再検算が一致してから一時度数を削除し、
以後は測定の再開も再集計もできない。削除の再実行や検査にも `--interrupted` を指定する。
