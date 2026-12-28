# HX90 での STAMP 4アプリケーションの評価

本測定には HX90 の専用起動を使う。 通常起動での動作確認は性能結果に含めない。
[実験計画](../../plan/stamp_evaluation.md)と[予定表の生成・集計](schedule.py)を参照。

## 実行手順

リポジトリのルートで実行する。Linux x86-64、Stable Rust、Python 3.11 以上、GNU binutils、
glibc、C コンパイラ、strace、カーネルログを読める journalctl を使う。
実行スクリプトは `--release --locked -p stm-bench --features stamp` を選ぶ。

```sh
bench/stamp/run.sh plan
bench/stamp/run.sh smoke
bench/stamp/run.sh preflight
python3 -B bench/stamp/check_recording.py
```

- `plan` は予定件数、時間と容量を表示する。`smoke` は物理8コアを自動選択し、全工程を1周する208条件と7人の短時間52条件を試す。時計校正を省く動作確認用。
- `preflight` は [release 検査](audit.md)、各 CPU の校正、時計の読取対の費用、常駐の成否、実際の時計を使った12条件と TL2 診断16条件を検査する。制御用 CPU 0 と測定用 CPU 2、4、6、8、10、12、14 を使う。
- `check_recording.py` は専用の短縮プロセスにだけ glibc の割当監査と strace を適用する。全方式・全配置・全モードを含む208区間と診断16区間で、常駐から解除までの確保・再確保・解放、メモリマップ変更、ファイル入出力を検査する。常駐を禁止した場合の開始拒否も確認する。ページフォルト数は取得しない。トレースは一時ディレクトリ内で処理し、測定結果には含めない。

[HX90 の設定と復帰](../hx90.md)に従い、実験専用の起動・CPU 設定を行う。独立した基準時計が
`hpet` なら同手順の `check` と `apply` に `--expect-clocksource hpet` を付ける。
`acpi_pm` も選択可能。実行スクリプトは OS 設定や時計を変更しない。
版管理対象の変更をコミットし、出力先に空のディレクトリまたは新しいパスを指定する。

```sh
bench/stamp/run.sh run results/stamp
```

`run` は CPU 0 に固定して専用設定を確認し、事前検査と記録監査、予備、本番、再読込みによる検証と再集計を行う。
途中で終了した場合と、完了後に検証・再集計だけを行う場合には以下を使う。

```sh
bench/stamp/run.sh resume results/stamp
bench/stamp/run.sh verify results/stamp
bench/stamp/run.sh summarize results/stamp
```

完了・中断いずれも [HX90 の設定と復帰の第6節](../hx90.md#6-ubuntu-の標準設定に戻す)に従って標準設定に戻す。
再開時には同じ実行ファイル、予定表、スクリプト、OS・CPU 配置と基準時計を使う。起動ごとに校正を取り直す。

## Issue #42 の自動版共有だけを測る

[自動推論](../../plan/ss_version_groups.md)の評価は、過去の比較全体とは別の出力先で実行する。
通常の実行手順と同じ専用起動、入力、最大8試行、2秒計測、時計検査、保存規則を使う。
以下の `OLD` には過去の `72ad07f` の本測定を保存したディレクトリを指定する。

```sh
OLD=results/stamp
OUT=results/stamp-version-groups
bench/stamp/run.sh plan --version-groups
bench/stamp/run.sh smoke --version-groups
bench/stamp/run.sh run "$OUT" --version-groups
bench/stamp/run.sh verify "$OUT" --version-groups
python3 -B bench/ss-stm/compare_stamp.py "$OLD" "$OUT" bench/ss-stm/version-groups
python3 -B bench/ss-stm/stamp_report.py bench/ss-stm/version-groups/comparison.csv \
  docs/stamp_version_groups.html 72ad07f "$(git rev-parse --short HEAD)"
```

`resume`、`preflight`、`summarize` にも同じオプションを付ける。
短縮試験は実行前の CPU マスクに物理8コアが必要で、専用起動では先頭に
`taskset -c 0,2,4,6,8,10,12,14` を付ける。計測には実装をコミットした時点の実行ファイルを使う。
後のリビジョンから再検証する場合は、当時のバイナリを `target/release/stm-bench` に置き、
再ビルドを伴わない `python3 -B bench/stamp/runner.py verify "$OUT" --version-groups` を使える。

- `stamp,version-groups` で `ss-grouped` だけを選ぶ。元の予定表の `ss` と同じ条件を抜き出し、
  一括計時256行、入力1の全件遅延128行、入力1の7人で計時影響72行、合計408組456行を測る。
  計測区間は15分12秒。委譲と TL2 診断は実行しない。記録監査は4アプリ × 4並列度 × 3モードの48区間。
- K-means は1クラスタの件数と16座標を1版にまとめる。座標は2語ずつ `u64` に格納し、
  各値が `u32::MAX / 2048` 以下で1点が1反復に1回だけ寄与することから、下位語の桁上がりはない。
  Labyrinth は候補表を8語ずつまとめる。経路の二度の走査で同じ候補と格子を読むので、
  一意な読取は最大3×216語で、ログは従来と同じ R=648、W=216 に設定する。格子はセルごとの版を使う。
- 両者は `pub shared` の生成コードから直接実行する。リセットも行単位で、
  K-means は2,091回、Labyrinth は602回。従来の明示レイアウトは2,731回と3,248回。
  Vacation と Intruder はそれぞれ在庫と断片に独立書込みがあり、元の明示レイアウトを通常の SS-STM で実行する。
  `details.backend`、`version_groups`、`grouped_words` で実際に使った方式と共有範囲を記録する。
- 比較は入力ハッシュ、1周の仕事量、並列度、計時条件と seed を合わせる。
  復元を除いた処理率にも DSL の呼出し経路や演算の変更が含まれる。過去との比較は移植全体の差として読む。

## 再読・索引の対比較

[実測結果](../../docs/local_search_optimization.html#stamp) ｜ [今回の判定条件](../applications/optimization/scope.md) ｜ [短い取引を含む採取と再集計](../applications/optimization/README.md)

後続の[セル別版の再読改善](../applications/reread/README.md)では、
`--candidate selective`、`--candidate position`、`--candidate prefetch` も使える。
各比較で効いている機能、ログの照合、再読、ループ先読みと延長検証を予約診断で調べる。
通常の計時には診断のカウンタを含めない。

以下は STAMP だけを個別に動かす例。今回の60条件を再現するときは、上の採取手順で
短い取引と STAMP の双方を含む A/A 12対の記録を確定してから追測の要否を判断する。

[最適化計画の第4節](../../plan/local_search_optimization.md#4-stamp-の-4-アプリケーションで効果と回帰を確認する)
の実験には [paired.py](paired.py) を使う。通常の STAMP 予定表とは保存先を分ける。
同じソースとツールチェーンでビルドし、実行ファイルとリンクマップを組で保存する。
[合成負荷での選定](../applications/optimization/selection.md)に合わせ、位置ヒント付きの案を使う。

```sh
cargo +stable build --release --locked -p stm-bench --bin stm-bench --target-dir target/stamp-base --features stamp,version-groups
cargo +stable build --release --locked -p stm-bench --bin stm-bench --target-dir target/stamp-read --features stamp,version-groups,stm-backends/ss-reread
cargo +stable build --release --locked -p stm-bench --bin stm-bench --target-dir target/stamp-index --features stamp,version-groups,stm-backends/ss-index
A=target/stamp-base/release/stm-bench
R=target/stamp-read/release/stm-bench
I=target/stamp-index/release/stm-bench
python3 -B bench/stamp/paired.py plan --candidate aa --pairs 24
taskset -c 0,2,4,6,8,10,12,14 python3 -B bench/stamp/paired.py smoke --candidate reread --left "$A" --right "$R"
taskset -c 0,2,4,6,8,10,12,14 python3 -B bench/stamp/paired.py smoke --candidate index --left "$A" --right "$I"
```

索引の比較では `ss-index`（両表と位置ヒント）を要求する。部分構成は合成負荷の探索に限る。
短縮試験では各実行ファイルで96条件と
Vacation・Intruder の版共有指定時の切替2件、Labyrinth 診断2件を各1周検査する。
専用起動と CPU 設定は[HX90 の手順](../hx90.md)に従い、基準時計を HPET にして以下を CPU 0 から実行する。
計測実行中は `results/applications/.measurement.lock` を子プロセスも保持し、他の実験との同時起動を防ぐ。

```sh
python3 -B bench/stamp/paired.py run results/stamp-aa --candidate aa --left "$A" --pairs 12
# A/A の精度が足りないときだけ、同じ保存先の先頭12対を残して24対まで追加する。
python3 -B bench/stamp/paired.py resume results/stamp-aa --candidate aa --left "$A" --pairs 24
# n は採否に使う A/A の対数にそろえる。
n=24
python3 -B bench/stamp/paired.py run results/stamp-reread --candidate reread --left "$A" --right "$R" --pairs "$n"
python3 -B bench/stamp/paired.py run results/stamp-index --candidate index --left "$A" --right "$I" --pairs "$n"
python3 -B bench/stamp/paired.py verify results/stamp-index --candidate index --left "$A" --right "$I" --pairs "$n"
python3 -B bench/stamp/paired.py summarize results/stamp-index --candidate index --left "$A" --right "$I" --pairs "$n"
```

- `aa` は左右に同じ現行版を使う。`reread` と `index` はそれぞれ単独の機能を有効にした右側を使う。
  両案が単独で採用基準を満たした場合のみ、両機能を有効にして `combined` を別の保存先で実行する。
  A/A と A/B はどちらも左右を別プロセスで実行する。中断時には同じ引数で `run` を `resume` に変える。
  起動時に時計を校正し、時計検査で一時的な誤差や検査間隔超過を検出した場合だけ再校正して対を1度取り直す。
- `ss` を4本、`ss-grouped` を Labyrinth と K-means に使う。各2入力・4並列度で48条件。
  処理率（`none`）と全件遅延（`all`）を別に各2秒測る。対番号を seed とし、各条件の左右の順を交互にする。
  Labyrinth と K-means は seed にかかわらず同じ入力を繰り返す。復元も同じ DSL と単位を左右で使う。
  最大24対で4,608行、計測区間は合計9,216秒。初回に5 GB上限のうち3,746,400,000バイト分の余裕を確認する。
- `manifest.gz` は24対までの予定表、実行 ID、左右の版と SHA-256、環境設定を保持する。
  HEAD に加え、Rust ソース・マニフェスト・固定入力のダイジェストをビルドに埋め込み、実行前に現在の内容と照合する。
  事前検査では実行ファイルごとに release 検査、52区間の記録監査、50件の時計付き短縮測定と2件の診断を行う。
  `preflight-*.gz` に監査・短縮試験結果を保存し、最大96組ごとに `window-*.gz` で
  各組のファイル、事前検査と前後の HX90 記録を照合する。中断などで区間を確認できない場合は、
  `resume` でその区間の記録を別名で残して取り直す。時計以外の測定失敗は `failed-*.gz` に残し、
  同じ実行 ID での再開・検証・集計を停止する。
- `paired.csv` と `paired-12.csv` または `paired-24.csv` は条件・モード・対ごとの集計。
  比は右÷左、差は右−左で、割合は0から1の値を使う。全件 p99 は復元を除く取引呼出しごとの ns。
  再探索数には期限後に完了した処理も含む。`diagnostics.json` は Labyrinth の入力1・7人の別実行。
  `reserve.m[i]` は格子の異なる i 語を変更した配線成功数で、確定した経路から再検査する。
  `rereads`、`slot_filtered`、`group_filtered`、`slot_hints`、`group_hints` は
  予熱を除いた1周で、再試行や再探索も含む全 `reserve` 中に各最適化を適用できた回数を示す。

## 比較条件

[Vacation](vacation.md)、[Intruder](intruder.md)、[Labyrinth](labyrinth.md)、[K-means](kmeans.md)
の各2入力で、全工程を固定容量に移植した。原版の入力、データ表現、取引境界、検証方法と相違点は各リンク先に記載。
4本の間で処理件数を合算した順位は付けない。

- 直接実行は Global Lock、TL2、NOrec、DCTL、DCOTL、2PLSF、Multiverse、SS-STM。
  `ss-multi` は [#36](https://github.com/ytakano/effect_stm/issues/36) の SS-STM、適応参加（旧 uniform）、複数キー委譲 K3 の組合せ。単一 Mutex を加えた10構成を両入力で実行する。
  入力1には SS-STM の単一キーと NOrec の単一・複数キー委譲を追加する。
- 一括計時2,944行と委譲遅延768行は1・3・5・7ワーカー。予備 seed 101、102 の後に本番1〜6を実施する。3通りの巡回順と各逆順を使い、予備は集計を分ける。
  計時影響936行は7ワーカーで同じ方式を個別計時なし、全件、1/8 抽出の全6順列で測る。seed は301〜306。
- 1行2秒、696組4,648行。計測区間の合計は **2時間34分56秒**。4時間は目標で、計測以外に1時間25分04秒を見込む。
  各組の前に開始からの壁時間、1行あたり実績、残り件数、検証・再集計30分から総時間を予測する。
  4時間を超える見込みは超過分を表示し、全条件を継続する。
- 出力先の **5 GB（5,000,000,000 バイト）は上限**。1行800,000バイト、共通分60,000,000バイトで初回の見積もりは3,778,400,000バイト。必要空き容量の判定に使う保守的な予約値で、実際にファイルをそのサイズに拡張する処理は行わない。出力先内の既存ファイル、失敗記録、一時ファイルと再集計の旧版を含め、書込み前に上限と空き容量を確認する。ビルド用の `target` は別。出力先には他のプロセスから書き込まない。

## 計測と読み方

1. 共有値は u32、版数は64ビット、共有操作は SeqCst。各ワーカーが CPU 固定後に作業領域・計測領域を確保する。
   同じストアで予熱を1周行い、初期値を復元し、計数とヒストグラムをクリアする。バックエンドの版と適応参加の履歴は引き継ぐ。
   全員の準備後にプロセスの仮想メモリ量と RAM、RLIMIT_MEMLOCK を照合し、`mlockall(MCL_CURRENT)` に成功した場合だけ開始する。
2. 記録は128バイト境界の各ワーカー専用メモリに置く。全応答・正常終了・返信待ち各2,048階級、保留32標本、時計検査最大256点×3読取りを事前に初期化する。
   1人あたり上限は再投入込みで 2³² 呼出し。上限超過は組の失敗。記録経路にはロックや共有集計を使わない。アプリの同期、受付終了、開始・完了通知は共有する。
3. [時計検査](../../plan/benchmark_clock.md)は全方式で共通。開始・終了と原則100 msごとに TSC を独立した CLOCK_MONOTONIC_RAW と照合する。
   行の前後に clocksource、組の前後に起動 ID とカーネルログを確認する。過去の不安定警告も記録する。抽出は seed、ワーカー番号、8呼出しのブロック番号から1位置を決める。
   遅延は bind 前から応答までを TSC で測る。委譲メンバーの返信待ちは採用標本だけ既存の Instant でも計るため、全件計時にはその費用も入る。分位点は整数 ns の階級上端（最大値で制限）で推定し、64 ns 未満は1 ns、その後は2倍ごとに32階級。標本0件は欠測。
4. STM の1呼出しは初回込み最大8試行。RetryLimit の場合だけ同じ入力で最大16,384回再投入する。
   再投入間のスピン回数は2のべき乗を基準にワーカーごとにずらし、最大2,047回。枯渇は組全体の失敗。
   取引呼出しの正常終了と、予約成立や配線成功などのアプリ上の成功は区別する。
5. 期限は各周の受付開始時と最大32回の受付確認・取引呼出しごとに調べる。最後に期限内と確認した完了分を残し、各人の対応する実測秒数で割った処理率を合計する。実行中の処理は安全に終える。
   取引応答と業務完了は別の時点で数えるため、締切直前の取引応答が業務件数に入らない場合がある。
   `elapsed_ns` は集計の終点、`finish_ns` は終了処理込み、`drained_calls` は集計外の呼出し。
6. 主処理率は再探索、周の同期、初期状態の復元を含む。復元は1ワーカーで STM は1セルずつ生成済み取引、Mutex は一括コピーで行う。特に Vacation は4,096要求ごとに147,456セルを復元する。
   `reset_ns` と復元を除く完了周の処理率 `completed_round_rate` を併記する。復元取引は遅延や試行回数に含めない。
   `eligible` は読取専用を含む呼出し時の適応参加状態、`members` は実際の加入件数。公平性は各人の処理率の Jain 指数。
7. 診断は TL2 の専用実装で各入力の1人・7人を1周ずつ実行する。SPI の begin 直前から commit・abort・開始失敗までの RAW 時間を累計し、実ログの読書き数の合計と最大を取得する。計時費用も含むため本番の処理率とは別に扱う。
   予熱を除き各行の最終状態を検査する。途中の周を毎回複製して検査する処理は計測中に行わない。

## 出力と復旧

- `manifest.gz` は版・実行ファイルとスクリプトのハッシュ、予定表、環境、監査と診断結果を含む。
  `group-*.gz` は1組分の入力ハッシュ、集計、ワーカー別件数、時計証跡。要求別データは失敗時にも保存しない。
  圧縮前の JSON に対する SHA-256 を付け、一時ファイルを同期してから置換する。
- 実行失敗は `failed-*.gz` に理由と得られた集計・時計証跡を残し、再校正後に組ごと1度取り直す。
  再失敗は停止し、`resume` で続行できる。組のタイムアウトは300秒。未完了・破損組の再測定時にも過去のファイルを保持する。
- `verify` は予定行、バイナリ、入力、時計、計数を再検査する。`summary.md` と `summary.csv` は予備・本番を分け、同じ seed の対で比や差を計算する。
  CSV には各 seed の値、欠測数、中央値と四分位点を含む。合格行だけで全組がそろうまで全体集計を作らない。
  `completion.gz` は終了時の環境と所要時間を記録する。
