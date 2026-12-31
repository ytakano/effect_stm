# EffectSTM の STAMP 評価

[日本語原稿の PDF](main.pdf) と [LaTeX ソース](main.tex) を収録する。
実験の定義は [評価計画](../../plan/paper_eval.md)、
専用機での実行手順、移植と検査の範囲、各指標の分母は
[測定手順](../../bench/paper/README.md) を参照。

## 結果の読み方

HX90 で STAMP の最大入力を全8アプリに与え、336条件で本測定を各36周実施した。
7ワーカーで SS-STM が Mutex より短かったのは、取引時間の中央値で1本、p99.9で8本、
タスク完了時間の中央値で6本だった。1ワーカーの完了時間は全8本で Mutex が短かった。
取引時間とタスク完了時間は別々の実行で測っている。

本測定12,096周のうち12,065周が完了した。未完了の31周は図1の Vacation に集中し、
Multiverse が29周、NOrec が2周だった。[判定と時計検査](data/study/README.md)に
取り直し2周の経緯と反復の対応を記した。予備測定の CPPC 推定値からは、
実効周波数が CPUFreq 上下限の設定値3.2 GHzに固定されたことは確認できなかった。

| 比較 | 図と表 |
|---|---|
| 7並列の全9方式 | [図1](figures/figure1.pdf)、表5〜7、付録の表19・20 |
| 1・3・5・7並列の完了時間と仕事量 | [図2](figures/figure2.pdf)、表8〜10 |
| SS-STM と TL2 の自動版共有 | [図3](figures/figure3.pdf)、表11 |
| 直接実行、単一キーと複数キーの要求委譲 | [図4](figures/figure4.pdf)・[図5](figures/figure5.pdf)、表12・13 |
| 取引コードの特殊化と別実行での診断 | [図6](figures/figure6.pdf)・[図7](figures/figure7.pdf)、表14〜18 |

図1では取引時間の短い方式どうしを比較しやすくするため、本測定後にアプリごとに縦軸の表示範囲を調整した。
すべて0始まりの線形目盛で、単位は ns。パネル間で時間を比べるときは各縦軸の目盛を参照する。
全72条件を残し、▲は中央値が上限を超えた16条件を示す。これらは箱を省き、中央値を数値で載せた。
△を付けた30条件のうち、10条件では第3四分位数が、20条件では上ひげだけが上限を超えた。
各条件の四分位数とひげの値は [本測定の集計表](data/study/summary.csv) に収録している。

図3では、版共有による使用版語数の削減率を左に、取引時間の統合中央値の短縮率を右に示す。
どちらも同じ方式で版共有を無効にした構成を基準とする。版語の予約領域は変わらない。
右の棒は正なら短縮、負なら延長、丸と四角は変化なしを表す。SSCA2 では使用する版語が約半分に
減っても SS-STM の中央値は同じだった。K-means では版語数の削減率が0.55%で、
SS-STM の中央値は46.9%短縮した。共有対象のない3アプリを含む全8アプリの値は表11に示す。

## 原稿のビルド

リポジトリのルートで実行する。TeX Live の日本語環境、upLaTeX、jsarticle、原ノ味フォント、
dvipdfmx、float、booktabs、fancyhdr、pxjahyper などを使用する。
コミット済みの図表を使う場合、Rust や実験機は不要。

```sh
make -C paper/ja
```

出力は `paper/ja/main.pdf`、中間ファイルは `target/paper-ja/` に置く。
PDF の日時は `data/SOURCE_DATE_EPOCH` に固定する。
同じ組版環境で `make -C paper/ja check-pdf` を実行すると、同梱の原稿 PDF を上書きせずに
再ビルドした PDF とバイト単位で比較できる。TeX やフォントの版によって結果は変化する。

## 図表の再生成

Python 3.12 と Matplotlib 3.10.0 で作成した。
`PYTHON` は Matplotlib をインストールした Python の実行ファイルを指定する。
下記はリポジトリのルートから実行する例。

```sh
make -C paper/ja check PYTHON=python3
make -C paper/ja regenerate PYTHON=python3
```

`check` は元データの SHA-256、再生成した表と図の一致を検査する。
フォント、描画ライブラリの版などが異なると PDF のバイト列が変わる場合がある。
`regenerate` は図表を更新し、原稿を組み直す。図だけを更新するときは `figures`、
表だけを更新するときは `tables` を指定する。

[layout.json](layout.json) は表示だけを変更する。省略した配置は予備測定の
[decision.json](data/pilot/decision.json) に従う。
`tx`（取引時間）と `task`（完了時間）でアプリIDを行ごとの配列として指定し、
各アプリを1回ずつ含める。`figures` の下では図番号をキーにする。
[axes.json](figures/axes.json) に各軸を使うアプリ、単位、目盛を記録する。

図1で `"focus": true` を指定すると、`tx` の順に横2列、縦4段で描く。
予備測定で完走した各方式の中央値を並べ、その中央値を基準値とする
（`panels.tx.medians`、Vacation は8方式、ほかは9方式）。
基準値の2倍以上で、[評価計画の目盛の条件](../../plan/paper_eval.md#図表の作成)を満たす最小の上限を選ぶ。
例えば Intruder は基準値281 nsの2倍が562 nsとなり、上限は600 nsとなる。

図3で `"version_grouping": true` を指定すると、版共有の対象があるアプリを版語数の削減率が高い順に並べる。
本測定後にこの表示に変更し、全32条件の測定値と比較対象は維持した。
左の削減率は `100 × (reserved_bytes − active_bytes) / reserved_bytes` で求める。
右の短縮率は全36周の要求を統合した取引時間の中央値を使い、`100 × (共有なし − 共有あり) / 共有なし` で求める。
表11の丸め前の比を `r`（共有なし／あり）とすると `100 × (1 − 1/r)` に等しい。
この図の注記は全32条件で36周が完了し、共有対象のないアプリで統合中央値が変わらなかったことに基づく。
別のデータがこの前提を満たさない場合や、表示精度や紙幅の制約で差を示せない場合は生成を停止する。
この設定を外すと `tx` の配置に従った4構成の箱ひげ図になる。

通常の描画では行ごとに縦軸を共有し、`height_pt`（パネル高）、`rotation`（目盛ラベルの角度）、
`legend`（図2の凡例の位置）、`axes`（各行の単位、間隔、区間数）を指定できる。
`axes` の要素が `null` の行は自動計算する。たとえば `{"unit":"µs","step":2.5,"intervals":4}` は
0から10 µsの5目盛となる。上ひげまたは図2の第3四分位数を切る設定は拒否する。
図1では `focus` を外して `"median_labels": true` を指定すると、1アプリだけの行で各方式名の下に中央値を ns で載せる。

## データの区分

| ディレクトリ | 内容 |
|---|---|
| [feasibility](data/feasibility/README.md) | 旧再投入規則での実行可能性の検査。3件の未完了を含む |
| [feasibility-v2](data/feasibility-v2/README.md) | 全方式共通の再投入待ちの変更後。1件の未完了と調査結果を含む |
| [interrupted-v3](data/interrupted-v3/README.md) | 共有 DSL の変更前。予備測定、診断と手動中断までに判定した570周 |
| [pilot](data/pilot/README.md) | 第4系列の全条件の予備測定と本測定前の決定 |
| [diagnostic](data/diagnostic/README.md) | 特殊化の診断120件。別ビルドでの処理回数 |
| [study](data/study/README.md) | 全条件の予熱と本測定の反復記録、条件別集計、対応のある比較 |

作図には [study/summary.csv](data/study/summary.csv) を使う。
各表では集計値を指定単位に換算した後、十進数で四捨五入する。比は丸める前の値で計算している。
[comparisons.csv](data/study/comparisons.csv) の速度比は、同じ反復番号で双方が完了した周に限定した
基準構成の中央値を対象構成の中央値で割る。取引時間は要求数で重み付けした統合分布の中央値を使う。
`ratio_median` は各対で求めた比の中央値であり、速度比と一致するとは限らない。
仕事量の表は [quality.csv.gz](data/study/quality.csv.gz) と
[観測記録](data/study/observations.csv.gz) の完了 ID を照合し、実験2で同じ並列度の両方式が
完了した同一反復だけを使う。格子複製率は各周で複製要求数を総要求数で割ってから中央値を取る。
図3の取引内訳では実験3の本測定に絞り、同じ2ファイルを反復IDで照合した。
K-means で1点の寄与を加える取引の割合は各周の `units / requests`、
Labyrinth の格子複製の割合は4構成・全周の `request_counts.copy_grid` の合計を総要求数で割った値である。
診断表の出所は [diagnostics.csv](data/diagnostic/diagnostics.csv)。
圧縮CSVは gzip で展開できる。要求ごとの生の時刻列は収録していない。
