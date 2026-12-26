# G3　MØD・KaSim の実行と分布照合

[評価計画](../../../plan/stochastic_graph_rewriting_evaluation.md)に沿うホスト専用の実験。
上流のバイナリを再配布せず、リポジトリの `target/g3` に取得する。
外部モデルの初期入力は [graph-eval](../graph/) と同じ合成データで、外部のコーパスは使わない。

| 依存 | 取得先と照合方法 |
|---|---|
| MØD 1.0.0.75 | [上流・GPL-3.0](https://github.com/jakobandersen/mod)、[配布元](https://anaconda.org/jakobandersen/mod)。Linux x86-64、Python 3.12、Boost 1.88。依存も含め [linux-64.lock](linux-64.lock) に URL と SHA-256 を固定 |
| KaSim c22c023 | [KappaTools v5.0](https://github.com/Kappa-Dev/KappaTools/releases/tag/v5.0) の Linux 配布物に同梱される CLI。[上流・LGPL-3.0](https://github.com/Kappa-Dev/KappaTools)。配布物と micromamba 2.10.0 の SHA-256 は [setup.sh](setup.sh) に固定 |
| 統計 | 同じ環境の SciPy 1.18.1。Clopper–Pearson はベータ分布の分位点から計算 |

## 再実行

リポジトリのルートで Linux x86-64、curl、tar、sha256sum、taskset、prlimit、Python 3、stable Cargo を使用する。
CPU 番号は HX90 の例。別の配置に変えた場合は別の記録として扱う。

```sh
set -eu
ext=bench/applications/external
py=target/g3/mod-env/bin/python
graph=bench/applications/graph/target/release/graph-eval
cpus=2,4,6,8,10,12,14
export OPENBLAS_NUM_THREADS=1 OMP_NUM_THREADS=1
sh "$ext/setup.sh"
cargo +stable build --manifest-path bench/applications/graph/Cargo.toml --release --locked
"$py" -B -m unittest discover -v -s "$ext"

out=results/applications/g3-new/graph
mkdir -p "$out/checks"
"$py" -B "$ext/rates.py" "$out/checks/rates.json"
taskset -c 2 python3 -B "$ext/pilot.py" "$out/checks/pilot-64.jsonl" --size 64 --timeout 10
taskset -c 4 python3 -B "$ext/pilot.py" "$out/checks/pilot-1024.jsonl" --size 1024 --timeout 3
taskset -c 0 python3 -B "$ext/scale.py" "$out/checks/pilot-16384.jsonl" --cpu 0
"$py" -B "$ext/collect.py" plan "$out" --graph "$graph"
taskset -c "$cpus" "$py" -B "$ext/collect.py" collect "$out"
"$py" -B "$ext/check.py" summarize "$out"
"$py" -B "$ext/check.py" verify "$out"
```

`plan` は 64 と 1,024 の予備から各外部方式について 2 回とも 350 ms 以内で終了した条件を選ぶ。
これは 1,024 軌道の標本取得費用を 1 組あたり約 358 CPU 秒相当以内に抑えるための実時間基準。
予備は初期 seed 17・23 で、実行環境によって採否が変わる。16,384 はプロセスごとにアドレス空間
2 GiB、監督開始後 3 秒で子プロセス群を打ち切る追加検査。今回の分布選定には含めない。
3 規模とも計時の本測定とは分離し、初期化・出力を含む時間で予算を調べる。
ポリマーの初期状態は根数・大きさで一意であり、予備と本番の違いは軌道の乱数に限る。

`collect` は `checks/blocks/` に 128 軌道ごとの結果を保存する。中断後は同じコマンドを実行し、
完了ファイルがない組を取り直す。途中の軌道から継続しない。
`plan` 時の graph-eval は `target/g3/snapshots/<sha256>/graph-eval` に複製し、
再開時に外部シミュレータ、実装、依存一覧とともにハッシュで確認する。
`summarize` は新規出力時だけ使い、既存ファイルへの上書きを拒否する。
`verify` は保存ブロックの欠落・余分な組、入力・方式・seed、件数、時刻・観測値を再検査し、
全軌道の JSONL、参加表、CSV、HTML が再集計とバイト単位で一致することを求める。

## 性能計測への引き渡し

性能測定用のバイナリが確定したら同じ入力・全 seed で SS-auto の標本を再実行し、最初の変化の
時刻・種類と、時刻 1・10・100 の各観測値、変化件数がすべて一致した場合にだけ測定する。
出力先は毎回新しいファイルを指定する。次の例は今回の分布照合用 ID を参照する。

```sh
out=results/applications/g3-20261226/graph
evidence="$out/checks/replay.json"
taskset -c "$cpus" "$py" -B "$ext/replay.py" "$out" --graph "$graph" --out "$evidence"
"$py" -B "$ext/replay.py" "$out" --graph "$graph" --out "$evidence" --verify
"$py" -B "$ext/rates.py" "$out/checks/rates.json" --verify
sha256sum "$evidence" "$out/eligibility.json" "$out/checks/rates.json" "$out/checks/pilot-16384.jsonl"
```

性能測定の予定表には `replay.json` と `eligibility.json` のパスと SHA-256 を記録する。
実績についても予定表に保存したハッシュと再照合し、各外部測定の
`(case,size,shape,prob,initial_seed,method)` が `eligible` 内の要素と一致することを確認する。
予備の初期 seed は別扱いとする。`--verify` は標本を再実行せず、集計を再現してから
分布の manifest・参加表・JSONL・CSV・HTML・外部実装・実行ファイルの SHA-256 と確定版の照合件数を検査する。
異なれば対応する性能比較を止める。今回の参加表の SHA-256 は
`2bc278d5a1506e3cd816bd1fd7d7838ba178fc8e1fa4526108ccca2871b89820`。
独立に保存した信頼できるハッシュが必要で、同じディレクトリ内の全ファイルを書き換える攻撃への認証機能はない。

外部の単一軌道は次の形で実行する。CPU を 1 個指定し、KaSim の子プロセスもその配置を継承する。
性能測定時には各回のプロセスを新規起動し、生成済み遷移を再利用しない。`--observe` は分布診断用。
seed は 32 ビット符号なしの範囲とし、各ツールで異なる値を使う。

```sh
python3 -B "$ext/run.py" --case chain --size 64 --shape one --prob 0 \
  --clock continuous --batch 1024 --method mod --workers 1 --seed 301 --initial-seed 42 --cpus 2
python3 -B "$ext/run.py" --case branch --size 64 --shape many --prob 0 \
  --clock continuous --batch 1024 --method kasim --workers 1 --seed 302 --initial-seed 42 --cpus 2
```

## モデルと時間の取り扱い

- [MØD Simulator](https://jakobandersen.github.io/mod/pymod/causality/Stochsim.html) は
  `DrawMassAction` と指数待ち時間を使う。根・非根・遊離のラベルと左右の辺で木を表し、
  子位置の使用状況を頂点のラベルにも保持する。根からの左右の経路は一意なので、異なる位置の
  単一の追加は異なる木を生む。同型な木と遊離ユニットは成分の個数で数える。
  結合は空き位置と遊離ユニットを含む二成分の規則、解離は逆規則で葉だけが対象。
  `simulate(time=..., advanceToEndTime=True)` を用い、観測時刻を越えるイベントがないことを検査する。
- [KaSim 規則・介入](https://tools.kappalanguage.org/docs/KaSim-manual-master/KaSim_manual.htm)
  は `up,l[,r]` サイトと `free,tree,root` 属性を使う。方向と左右を区別し、
  子を持たない非根だけが解離できる。時刻指定の `alarm` でスナップショットを出し、時刻 100 に
  `$STOP` で終了する。時刻とイベント数を出力ファイルと照合する。最初の変化の試験では
  `-u event -l 1` を使い、時刻 1 より先の最初の変化も観測する。
- 社会モデルの 3 頂点では各向きの模倣が率 1/4、唯一の張り替えが 1/12。
  性能入力では固定グラフの辺を各頂点 ID の状態間の規則に変換する。両方向と 2 種の意見の
  4 通りを生成し、各率は 1/2。動的な社会モデルは 3 頂点用の 1 辺表現から一般化していない。
  大規模入力で多重辺と自己結合を禁止する動的な接続表の規則は未検証のため、p > 0 は適用外。
- [rates.py](rates.py) は Kappa の規則左辺を時刻 0 の observable として数え、
  MØD の到達可能な反応の成分多重度とシミュレータが抽選に使った総率を照合する。
  検査は手計算 3 例、同型の長さ 2 の木が 2 本ある 2 例、両側を埋めた根、固定した環・星、全員同意見の 9 例。
  同型の木と空き位置を区別した個数は `checks/rates.json` の `matches` に保存する。
- 主指標は監督側の経過時間。MØD の `init_ns` はモデルとシミュレータの作成、`process_ns` は
  その後のシミュレーション呼び出しの累積で、遷移生成を含む。KaSim は分離できずいずれも欠測。
  `changes` は実変化、`tool_nulls` は KaSim の `[E-]` または MØD の無効反応数 0。
  外部方式に STM の試行・競合・再試行上限や抽選の棄却はないため、それらは null。
  各方式間で `input_hash` は共通。実行後の木は左右と根を保った同型類で記録し、
  内部版の ID 付き最終ハッシュとの一致は要求しない。

## 判定と今回の検査記録

`results/applications/g3-20261226/graph/` に 62,464 軌道を保存した。
小入力は各実装・各ケースで 4,096 軌道を使い、初回の変化の種類と待ち時間が 1 を超える確率を照合した。
両側正確区間の信頼度は 1 − 0.05/18。18 指標とも区間全体が理論値 ±0.05 に収まった。
SS-auto の張り替えは 517/4,096、区間 [0.111161, 0.142442] で 1/7 をわずかに下回る。
許容幅内の一致までを判定している。

64 および 1,024 は各実装・入力につき独立 1,024 軌道。意見 1 の人数または遊離数の経験累積分布を
SS-auto と比較し、時刻 1、10、100 のそれぞれで最大差 D を求めた。比較数 K = 45 とし、
両標本への DKW 不等式と Bonferroni 補正から同時信頼上限を
`min(1, D + 2 sqrt(log(4 K / 0.05) / (2 × 1024)))` とした。
全 45 比較でこの上限が 0.22 以下。最大 D は 0.057617、上限の最大値は 0.184083。
異意見間の辺数・連結成分数、木サイズ・分岐点数・最大深さも軌道ごとに保存したが、
副指標や全軌道分布の同一性は判定していない。参加条件は 15 組。
MØD 分岐は 64 でも予備の上限 10 秒に達した。16,384 の追加検査は 24 件中 21 件が時間切れで、
残る 3 件も標本取得予算を超えた。時間切れの条件で性能の大小は推定しない。

## 資源の見積もり

固定グラフの規則と初期状態の生成は頂点 N、辺 M に対し O(N+M) 個。ポリマーは
根数 S、位置数 d ≤ 2 とすると規則数 O(d 2^d)、初期木の種類 1、代表木の長さ N/(2S)。
実行後は全 N ユニットの親子関係と木を検査し、木の並べ替えと表現のハッシュ化も行う。
MØD は生成済みの化学種と遷移、イベント列を保持する。発見した成分型数を V、反応数を H、
変化数を E とするとグラフ本体の頂点総数は高々 NV、固定次数の反応と履歴は O(H+E) 件。
分岐の木の形状数は指数的に増え得る。内部の探索・同型検査用の作業領域と KaSim のコンパイル費用は
この数に含まない。外部ツールの実時間・RSS は監督側で別途測る。
n 軌道・時刻ごとの経験分布の集計は値の異なる個数を U として O(n+U log U) 時間、
O(U) 集計領域。検証はこれに加えて各組の軌道と再生成する JSONL をメモリに保持する。
