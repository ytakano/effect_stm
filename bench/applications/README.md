# アプリケーション評価の再現

[実験計画 HTML](../../docs/application_evaluation.html) と [共通仕様](../../plan/application_evaluation.md) に対応する。
Linux x86-64 のホスト実験で、ワークスペースの実行時依存を変えない。
[Honeycomb](honeycomb/README.md)、[逐次・並列グラフ](graph/README.md)、[MØD と KaSim](external/README.md) の
各文書に入力、ライセンス、乱数の順序、メモリの内訳、個別テストを記載した。

## 準備と短縮試験

リポジトリのルートから実行する。Stable Rust、cargo-expand、GNU binutils、Git、patch、Python 3.12、
HTML 計画の生成には markdown-it-py を使う。依存取得とビルドを先に済ませる。
新しいディレクトリ名を選び、監査後は実行ファイルを再ビルドしない。

```sh
set -eu
git clone https://github.com/LIHPC-Computational-Geometry/honeycomb /tmp/upstream-honeycomb
(cd bench/applications/honeycomb && integration/build.sh /tmp/upstream-honeycomb)
bench/applications/build.sh results/applications/audit-new
bench/applications/remesh-audit.sh results/applications/audit-new/remesh
for name in graph instruments honeycomb remesh
do
  sha256sum -c "results/applications/audit-new/$name/evidence.sha256"
done
HONEYCOMB_EVAL=target/application-build/release/honeycomb-eval python3 -B bench/applications/honeycomb/check_cli.py 4
GRAPH_EVAL=target/application-build/release/graph-eval python3 -B bench/applications/graph/check.py --cpus 2,4,6,8,10,12,14 --large
python3 -B -m unittest discover -s bench -q
python3 -B -m bench.applications.plan
```

[外部比較の手順](external/README.md)で依存を取得し、分布から参加表を作る。
分布照合後の再生には **監査済みの** `graph=target/application-build/release/graph-eval` を使う。
この段階で生成した `eligibility.json` と `checks/replay.json` が必要になる。
外部比較の予備と本番は分布照合と異なる seed で行う。

## HX90 で実行

[専用起動手順](../hx90.md)に従い、制御シェルだけを CPU 0 に置き、測定の同時実行を避ける。
この評価は HPET を前提にする。起動後の設定変更、再起動、復帰操作をスクリプトから実行しない。
各段階は順番に行い、予備結果と予算、予定表を確認してから本番の `run` に進む。

```sh
set -eu
python3 -B bench/hx90_snapshot.py --expect-clocksource hpet
id=hx90-new
eligibility=results/applications/g3-new/graph/eligibility.json
python3 -B -m bench.applications.frequency "results/applications/$id-frequency.json"
for stage in smoke batch verify memory pilot
do
  python3 -B -m bench.applications.campaign "$id" "$stage" run --eligibility "$eligibility"
done
cat "results/applications/$id-batch/choice.json" "results/applications/$id-pilot/budget.json"
python3 -B -m bench.applications.campaign "$id" full plan --eligibility "$eligibility"
python3 -B -m bench.applications.campaign "$id" full run --eligibility "$eligibility"
python3 -B -m bench.applications.campaign "$id" diagnostic run --eligibility "$eligibility"
python3 -B bench/hx90_snapshot.py --expect-clocksource hpet
```

- `smoke` は短縮試験。G2 の `batch` は N=1,024、社会 2 条件とポリマー 4 条件、1・7 人、seed 2 個。
  B=1 は並列化できない逐次対照。SS 自動推論の 24 組すべてで B=64 と 1,024 の時間比を計算する。
  64 ÷ 1,024 の中央値が 1 以上なら 1,024、それ以外は 64。G3 では分布を照合した B=1,024 のままにする。
- `verify` は G2 の全条件を独立した逐次モデルで候補ごとに照合し、H1・H2 の小入力を検査する。
  不変条件違反はその場で停止し、`checks/counterexample-*.json` に保存する。
- `memory` は外部比較を独立に 2 回実行し、監督プロセスを除く子孫の VmRSS 合計と観測 CPU を約 1 ms 間隔で記録する。
  同一ページの重複と短いピークの見逃しがある。全実行で得る Linux の ru_maxrss は子孫のうち最大の単一プロセスの値。
- `pilot` は 2 反復、`full` は独立の 6 反復。上限は 1 起動組 120 秒、各プロセスの仮想アドレス空間 12 GiB。
  段階別の seed、CPU、巡回順と逆順は [matrix.py](matrix.py) で固定した。実行は毎回新しいプロセスで始める。
  予算の seconds は予備 2 点の中央値、slow_pair_seconds は遅い方を本番件数に乗じた総和で、検査などの管理費を除く。
  留保した 128² irregular は同規模の jitter で代用し、JSONL 量は予備の平均行サイズから推定する。
  予備で時計・記録・不変条件・対応状況に問題があれば本番に進まない。上限到達・品質未達・初期達成は有効な終了理由。
- `diagnostic` は別の 2 反復。TSC をワーカーごとに HPET 基準で校正し、保存した全トレースとコア間の整合性を再検査する。
  校正やトレースが不適合なら遅延は欠測。主測定に要求ごとの計時を加えない。
- 印刷用の計画と実行ログは別ファイル。記録の `metadata.binding` に実行物、コードと依存、リビジョンを、
  `checks/before-*.json` と `after-*.json` に専用起動・割込み等を保存する。
  制御用の環境検査を除き計時中に他のコマンドを動かさない。

## 中断と検証

同じ実行 ID で同じ `run` コマンドを再実行すると、完了済みの対象を再検証し、未完了の組だけ先頭から実行する。
途中までの記録は `checks/interrupted-*.jsonl` に退避する。破損行、不変条件違反、実装・環境変更は自動で補わない。
前後の環境証跡の欠落や時計故障があれば当該測定を採用せず、元の記録を残して新しい ID で取り直す。
進行状況は `manifest.json` の count と `runs.jsonl` の行数、`checks/final.json` の有無で確認できる。

長い連続実行が難しい場合は、`run` に `--segment-seconds 180` を付ける。指定時間を過ぎた後、
同じ入力・反復を使う比較組が完了した境界で停止する。区間ごとの前後の環境、先頭と次の行番号、
そこまでの実績のハッシュを保存する。終了コード 75 の場合だけ同じコマンドを繰り返す。
この設定は 1 件ごとの 120 秒の打切りを変更しない。

```sh
id=hx90-app-02
for stage in smoke batch verify memory pilot full diagnostic
do
  python3 -B -m bench.applications.campaign "$id" "$stage" replay
done
dir="results/applications/$id-full/graph"
python3 -B -m bench.applications.runner verify "$dir"
python3 -B -m bench.applications.runner summarize "$dir" --out /tmp/graph-replay
cmp "$dir/summary.csv" /tmp/graph-replay/summary.csv
cmp "$dir/report.html" /tmp/graph-replay/report.html
```

`replay` は予定、行順、累積結果、証拠のハッシュを照合し、生成した全 CSV と HTML をバイト単位で比較する。
診断の再検査には app-measure が必要。G3 の参加判定は別途 [分布検査](external/README.md)を再実行する。
対照比・1 人比・セル別比の定義は各 HTML にある。NA は欠測または適用外。未完了・初期達成の各観測点も
`samples.csv` に保存する。`summary.csv` の prob は 2 倍した整数値、時間は各列の接尾辞の単位で、
倍率の四分位点は線形補間（inclusive）を使う。

## 保存結果を開く

今回の [総合結果 HTML](../../docs/application_results.html) はネットワークなしで図・表を表示できる。
[検証記録](verification.md)に測定リビジョンと確認範囲を記載した。
下表はローカルの `results/applications/` を起点とする。元記録はリポジトリの既定どおり Git 管理外。
ブランチだけを取得した場合は、総合結果 HTML と計画を閲覧できる。再集計には元記録を同じ相対パスへ置く。

| 保存先 | 内容 |
|---|---|
| `hx90-app-02-full/{honeycomb,remesh,graph,external}/` | 全 13,302 起動組。予定表、実績、環境、全点と集計 CSV、個別 HTML。Honeycomb の走査別品質曲線を含む |
| `g3-20261226/graph/` | 分布・多重度・遷移率の判定と入力別の標本、参加表 |
| `hx90-app-02-issue41/line/` | [#41 の元の実装と現行 2 版](issue41/README.md)、750 回 |
| `hx90-app-02-flow/{verify,pilot,full}/` | [1 軌道の処理を分ける追加実験](flow/README.md)、全件照合 372・予備 744・実測 2,232 回 |
| `hx90-app-02-summary/` | `runs.csv` に 18 組の照合、`comparisons.csv` に時間比・処理率と資源差、`widths.csv` に段階幅、`throughput.csv` に独立軌道の処理率比、`cdf.csv` と `waiting.csv` に分布 |
| `hx90-app-02-evidence.tar.xz` | 使用した記録・監査資料・検査ログのアーカイブ。外部バイナリ、ターゲットディレクトリ、上流ツール一式は含まない |

`bash bench/applications/replay.sh` で、今回の計画・報告・両追試の CSV と HTML を一括照合する。
外部検査には当時の G3 環境と実行ファイル、時計の再検査には計測器が必要。
元記録と `hx90-app-02-summary/SHA256SUMS` がある測定環境では次のコマンドで集計とアーカイブを照合できる。

```sh
set -eu
sha256sum -c --quiet bench/applications/hx90-app-02.sha256
python3 -B -m bench.applications.overview --verify
python3 -B -m bench.applications.bundle --verify
```

[固定した入力と詳細表のハッシュ](hx90-app-02.sha256)で、他の測定に今回の所見が付くのを防ぐ。
`overview` は観測記録から比較・分布・図を作り、今回の実行に対応した日本語の所見と組み合わせる。
`bundle` は初回だけ `--verify` を外して実行し、既存のアーカイブや `hx90-app-02-summary/SHA256SUMS` を上書きしない。
`--verify` で各ファイルとアーカイブ内の全項目を読み直す。機器名やビルド時の絶対パスなど、ホスト固有の情報を記録している。
別の実行 ID を使う場合、対象別の HTML・CSV を再生成するコマンドは前節の `campaign ... replay` と `runner summarize` を使う。

### 測定用バイナリがない場合

このブランチを別の空の作業場所に展開し、リポジトリ直下の `results/applications/` に
`hx90-app-02-evidence.tar.xz` を置く。次の手順は Linux の Python 3.12 標準ライブラリで動く。
まず[アーカイブのハッシュ](hx90-app-02-archive.sha256)を照合し、元ファイルがあれば上書きを止める。

```sh
set -eu
sha256sum --check bench/applications/hx90-app-02-archive.sha256
tar --no-same-owner --keep-old-files -xJf results/applications/hx90-app-02-evidence.tar.xz
sha256sum --check --quiet bench/applications/hx90-app-02.sha256
python3 -B -S -m bench.applications.overview --verify
```

総合 HTML と 6 つの総合 CSV を一時ディレクトリで再生成し、保存済みのファイルとバイト単位で照合する。
各ツールによる遷移率の再計算と TSC からの遅延の再計算は、前述の一括照合で行う。

### CSV の読み方

- 各集計の `limit_runs` は試行上限を 1 件以上含む実行数、`limit_requests` は中断までの該当要求数の合計。
  通常の `retry_limits` 列は時間集計と同じ母集団の中央値で、途中で停止した G2 は含まない。
- 群 RSS の診断は `observed_processes_min`・`observed_processes_max` で各実行中の最大観測プロセス数の範囲、
  `rss_observations` で RSS のある実行数を確認できる。軌道ごとに複数のプロセスを使う方式もある。
- SS 自動を基準とした比較 CSV の `*_delta` は自動 − 対照。時間・RSS の倍率は対照 ÷ 自動、
  処理率は自動 ÷ 対照。独立軌道の処理率比は同じ方式の同時起動時 ÷ 1 本ずつ実行したとき。
  各比は同じ初期状態と反復を使った組から求める。メモリ専用実行から時間比を作らない。

## 時計の負荷と実行環境の追加検査

次の検査は他の実行を止め、専用起動とビルドの完了後に実行する。CPPC の入力は本測定の予備と同じ分岐。
空の区間は監査した graph-eval のリンクマップにある計測器を使う。追加の出力先は新しい名前にする。

```sh
set -eu
python3 -B -m bench.applications.cppc results/applications/hx90-new-cppc.json
python3 -B -m bench.applications.overhead --link-map results/applications/audit-new/graph/link.map \
    --output results/applications/hx90-new-empty.json
python3 -B -m bench.applications.overhead --verify --output results/applications/hx90-new-empty.json
```
