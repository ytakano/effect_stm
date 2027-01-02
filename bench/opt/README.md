# SeqCst の短縮比較

[OPT6〜OPT10 の通常起動での再評価](precision.md)に、24対での採否、測定上の制約、WM1 に渡す構成を記録した。
以下は OPT1〜OPT5 の短縮比較である。

[実装計画](../../plan/archive/seq_cst_optimization.md)の OPT1〜OPT5 用。比較元は VW4 を統合した
`cf691ff3ef7b96a63188926e50ffcef112793445`（木 `7281880821ae1de54eb42ebc9247fbfc0b15a5df`）。
通常起動時の候補選定に限定する。HX90 の本測定と混ぜない。

## 測定前に固定する条件

- 固定長は標準5負荷・拡張4負荷を Global Lock、TL2、NOrec で測る。区画版は型付きリストの
  通常取引と管理要求を分ける。各版で同一の生成プログラムのハッシュ、入力、CPU 配置、試行上限を使う。
  Global Lock は版幅の影響を受けない。32・64ビットの結果を混ぜない。
- Linux の通常起動、Stable release。制御用 CPU 4、ワーカー用 CPU 0,2（物理コア別）を使い、
  ワーカー数は1と2、試行上限は1と8。予熱を除き各条件12対を取り、先に走らせる版を交互に替える。
  固定長では1回に seed 11,29 の2対を採り、6回繰り返す。処理率は各ワーカー1,000要求、
  遅延は100要求。診断は別ビルド。欠測は NA、分母ゼロと片側欠測を有効な対に含めない。
- [第7.3節](../../plan/archive/rust_stm_implementation_plan.md#73-指標と集計規則)に従い対から比・差を計算し、
  条件別に中央値と四分位範囲を示す。遅延標本を反復間で連結しない。
  各負荷の判定には同じ方式・幅・並列度・試行上限で全操作の有効処理率と成功率、成功時の
  再試行込み p99 を使う。操作別・終了理由別の値は別記する。
- 採用には対象条件の処理率比が **1.05 以上**、それ以外も **0.97 以上**、
  全条件で成功率差が **−0.01 以上**、p99 比が **1.05 以下**であることを求める。
  ストア・作業領域・コード・スタックは各 **1.10 倍以下**。型サイズは N=64,256,1024、
  (R,W)=(8,4),(16,8),(17,8) で比較する。静的フレームと実測高水位を区別する。
  正しさ・資源・処理率・遅延のどれかが不合格ならそこで候補を落とせる。
  必須の対や資源の証拠が不足したまま採用しない。
- 各候補は VW4 に単独適用する。合格候補は併用時も同じ基準で評価し、依存する変更は
  前提をそろえた比較も行う。全候補が不採用なら実行経路を VW4 に保つ。

| 段階 | 候補 | 主対象 |
|---|---|---|
| OPT2 | ビットマスク、固定長索引、配列配置 | read8、array-sum8、list8 |
| OPT3 | 一意な読取・読取専用・添字検査の特殊化 | array-sum8 |
| OPT3 | 一意な書込・昇順性・容量検査・インライン化 | transfer、独立試験の fill8 |
| OPT4 | 少数書込の整列 | TL2 の transfer |
| OPT4 | 区画の参照解決と書戻し | 区画をまたぐ replace_pair |
| OPT4 | 偽共有の軽減 | 2ワーカーの private-inc |

測定に進む前に、公開 SPI と診断値を維持できるか、資源の下限が上限を超えないか、
現行の機械語ですでに同等の処理が行われていないかを確認する。

## 比較元を保存する

[BENCH の手順](../README.md#証跡の収集と判定)に従い VW4 で通常版と診断版を別々に確認する。
[両幅の短縮試験](../../docs/user/advanced/version_width.md#同じ実行ファイルでの短縮試験)を行い、実行ファイル、
同じディレクトリの `stm-bench.<SHA-256>.g05.json`、証跡ディレクトリ、設定、入力と結果を保存する。
証跡の絶対パスを維持する。実装比較では生成器やバイナリ自体の差を認めるため、
幅だけを比較する `version_width.py` と分けている。

リポジトリのルートで Python 3.11 以上を使う。以下の環境変数には各版の両幅に対応した通常版を指定する。
現行の比較スクリプトは形式8と `--features version32` を使う。VW4 当時の結果の再生には
当時のスクリプトと `--features version64` の実行ファイルを使う。出力先は未使用のものを選ぶ。

```sh
python3 -B bench/opt/run.py "$base" "$candidate" --control-cpu 4 --worker-cpus 0,2 --out results/opt/pair
python3 -B bench/opt/run.py --summarize results/opt/pair --out results/opt/replay
diff results/opt/{pair,replay}/summary.csv
diff results/opt/{pair,replay}/paired.csv
```

`paired.csv` の base と candidate は各版の絶対値、value は候補÷比較元の比か候補−比較元の差。
成功率差はパーセントポイント、遅延差は ns。`summary.csv` の target と guard は行別の閾値検査。
採用には対象負荷、全条件の有効な対数、[資源計測](resources/README.md)と
[区画版](segmented/README.md)も照合する。両版とも既定の全条件と G05 承認を満たすときだけ閾値判定を表示する。
予熱、部分実行、同じ版同士の動作確認は採否に使わない。

## OPT1 で確認した箇所

通常起動の x86_64 Linux、rustc 1.99.1、通常版 ELF の SHA-256 は
`da4ec3b4ec66765f485ae9edda32adfdf53532104e0e5617cffc6adf9ec19d62`、
診断版は `2495e4116418b02710dd0e62215fb4758512c6eb81aaf8db99fc9e64ff1f8938`。
各幅で通常版120・280・96行と診断版120・96行を再検査し、除外はなかった。
下表は診断版の paired.csv で1ワーカー、試行上限1、seed 11、全操作の件数を
1,000要求で割った値。両幅で一致した。走査には検証中の探索も含む。

| 負荷 | TL2 走査 / CAS / 検証 | NOrec 走査 / CAS / 検証 |
|---|---:|---:|
| private-inc、hot-inc、bit-flip | 2 / 2 / 1 | 0 / 1 / 0 |
| transfer | 8 / 3 / 1 | 2 / 1 / 0 |
| read8、array-sum8 | 28 / 0 / 0 | 28 / 0 / 0 |
| mixed | 26 / 0.3 / 0.1 | 25.4 / 0.1 / 0 |
| ring | 6.5 / 2.5 / 1 | 2.5 / 1 / 0 |
| list8 | 52.635 / 0.4 / 0.1 | 51.435 / 0.1 / 0 |

通常版で TL2 の sum8 は 0x24cfb0 の予算分岐から静的経路に入り、0x24d01f〜0x24d20e で
read (0x202270) を8回呼ぶ。連続添字でも通常のログ探索が残る。read8 の8引数は別名を許す。
transfer は TL2 で整列・ロック取得・自己ロックの版の照合を含み、NOrec と検証費用が異なる。
通常の診断版で保持時間を返すのは Global Lock のみ。他方式の単独書込は
[version_cost](../../docs/user/advanced/version_width.md#時間と上限)で別に測る。

送金プローブのスタック書込みの観測値は初期化8,224〜69,760バイト、実行312〜480バイト。
いずれも最大は Multiverse の64ビット型。実行1回で触れた範囲であり最悪時の保証はない。

## 候補の分離と履歴検査

不採用の経路は通常ビルドに入れない。再現用パッチは **VW4 専用**。
リポジトリのルートから実験ごとに新しいコピーを作る。Git は親ディレクトリの HEAD を
検出することがあるため、実験の識別には比較元の SHA、パッチのハッシュ、バイナリのハッシュを併記する。
測定用バイナリを構築してから履歴検査を加える。

```sh
mkdir -p results/opt
candidate=$(mktemp -d results/opt/trial-XXXXXXXX)
git archive cf691ff Cargo.toml Cargo.lock crates bench | tar -x -C "$candidate"
patch -d "$candidate" -p1 <bench/opt/log/mask.patch
sha256sum bench/opt/log/mask.patch
# 各候補で通常版の G05 を確認し、上記の対比較を行う。
cat bench/opt/screen.rs >>"$candidate/crates/stm-conformance/tests/opacity/extensions.rs"
cargo +stable test --locked --manifest-path "$candidate/Cargo.toml" \
  -p stm-conformance --features model,version64 --test opacity opt_screen
```

[候補用の有限探索](screen.rs)は既存のスケジューラと接頭辞の判定器を用いる。
2ワーカー、各1試行、実行可能なワーカー間の割込み最大2回で、C05〜C07、順序反転、中止、
読取専用と破棄、sum8 と fill8 を Global Lock と TL2・NOrec の両幅で探索する。
`target/stm-opacity/opt-*.txt` から先頭の `opt-` を除くと
[全探索](../../crates/stm-conformance/README.md#版幅ごとの回帰試験)で対応するファイル名になる。
区画版や保守前後を含む全探索の対象は採用構成とする。

## OPT5 の再集計と採否

[ログの配置と探索](log/README.md)、[静的解析と生成器](codegen/README.md)、
[整列、区画の参照、偽共有](backends/README.md)の各候補を別々に調べた。
測定に進めたのはマスク、配列読取、少数書込の整列、区画版 TL2 の参照保持の4件。
配列読取はバックエンドをそろえた比較も行い、区画の参照保持は固定長への影響も調べた。

[判定用の記録](evidence.csv)には比較ごとに両バイナリと集計表の SHA-256 を併記する。
`run` は別コアの検証作業と重なった初回、`confirm` はこの作業のビルドと検査を止めてから、
同じ条件で全比較を順に取り直したもの。両系列の対は混ぜない。通常起動での短縮試験には
スケジューリング、クロックと共有キャッシュの変動が残る。1つの条件で基準を外れた場合でも、
その値だけから実装による悪化量を推定することはできない。

保存したデータを上記手順で再集計し、固定長は対と集計の双方、
[区画版](segmented/README.md#opt5-の集計)は集計の再現を確認する。
その後、以下のコマンドで判定に用いる件数を出す。引数には各再集計のディレクトリを指定する。

```sh
python3 -B bench/opt/decision.py mask "$mask"
python3 -B bench/opt/decision.py ordered "$ordered"
python3 -B bench/opt/decision.py ordered "$generator"
python3 -B bench/opt/decision.py sort "$sort"
python3 -B bench/opt/decision.py pins-fixed "$pins_fixed"
python3 -B bench/opt/decision.py pins-segmented "$pins"
python3 -B -m unittest bench.opt.test_run bench.opt.segmented.test_run bench.opt.test_decision
```

候補名は対象条件を選ぶ引数で、バイナリからは推定しない。採否に使う前に
出力の `base_sha256`、`candidate_sha256`、`summary_sha256` の組を記録と照合する。
固定長の比較元には VW4 の通常版を使う。`generator` 行だけは OPT3 の対照版を使い、候補は
`ordered` と共通。区画版の `pins` 行は型付きリストのドライバー同士を比較する。
再ビルドや新規測定の際はその回の証跡を使う。

`target_met` は目標達成数、他の列は許容幅を超えた条件数で、分母はそれぞれの対象条件数。
`0/0` は対象負荷を持たない影響確認、`NA` は適用外を表す。判定用の条件に欠測があれば採用を見送る。
固定長では全操作の処理率、処理率測定と遅延測定それぞれの成功率、成功時 p99 を調べる。
区画版の通常操作は全方式の40条件、管理操作の p99 は別に58条件を調べる。
固定長の成功率差はパーセントポイント、区画版は割合なので下限をそれぞれ −1、−0.01 とする。
固定長は丸め前の分数で判定したフラグを、区画版は丸め前の中央値 `median_exact` を使う。

### VW4 と同じ構成の回帰検査

[版幅ごとの回帰試験](../../crates/stm-conformance/README.md#版幅ごとの回帰試験)で
保守・区画の公開と回収・失敗後の再利用を検査した。差分試験は debug と release で各93件合格。
有限探索は測定に使うソースのコピーで次のように行った。

```sh
cargo +stable test --release --locked -p stm-conformance --features model,version64 \
  --test opacity -- --test-threads=10
```

122件合格。手動で履歴を1行ずつ再生する38件は既定で対象外。
各幅の共通6方式について、履歴から設定行を除いて実行順と終了結果を照合した。
固定長・DSL 拡張51組で2,512,974件、区画6組で1,322,180件、保守前後12組で4,936,264件。
合計69組、各幅8,771,418件が一致し、打切り・失敗は0件。
探索範囲は VW4 と同じであり、任意の割込み回数や弱いメモリ順序に対する保証は含まない。

Stable で各方式単独と全方式を `version64` の有無ごとにテストし、
`x86_64-unknown-none` と `aarch64-unknown-none` にビルドした。
`thumbv7em-none-eabi` では32ビットが通り、64ビットは atomic 幅の要件で拒否された。
`cargo tree --edges normal,no-proc-macro` でターゲットとベンチの実行時依存も確認した。

### 再測定の結果と WM1 への引継ぎ

初回・再測定とも判定用の各条件で12対そろった。以下は再測定の件数。
成功率の2列は処理率測定と遅延測定でそれぞれ1ポイントを超えて低下した条件、
p99 の2列は成功時と管理操作でそれぞれ5%を超えて増えた条件を示す。

| 比較 | 処理率の目標達成 | 対象外の下限割れ | 成功率低下（処理率） | 成功率低下（遅延） | 成功 p99 超過 | 管理 p99 超過 |
|---|---:|---:|---:|---:|---:|---:|
| マスク | 61/72 | 30/144 | 17/216 | 5/216 | 13/216 | 適用外 |
| 配列読取 | 18/24 | 65/192 | 20/216 | 11/216 | 11/216 | 適用外 |
| 配列読取の生成器だけ | 24/24 | 23/192 | 13/216 | 8/216 | 15/216 | 適用外 |
| 少数書込の整列 | 0/8 | 53/208 | 17/216 | 6/216 | 14/216 | 適用外 |
| 参照保持の固定長への影響 | 適用外 | 61/216 | 15/216 | 4/216 | 8/216 | 適用外 |
| 区画版の参照保持 | 8/8 | 4/32 | 4/40 | 1/40 | 0/40 | 3/58 |

- マスクは TL2 の `read8`（1ワーカー・試行上限1）が両幅とも初回の未達から再測定で達成に変わった。
  対象の全条件では改善がそろわず、診断版の `list8` にも未対応。
- 配列読取は生成器だけを変えると対象の全条件で達成した。最大読取番号を管理する変更まで含めると6条件で未達。
  整列は初回も再測定も対象の8条件すべてで未達だった。
- 区画版 TL2 の `replace_pair` では処理率比の中央値が各条件で1.133〜1.308。
  再測定の通常操作の下限割れ4件はすべて Global Lock と NOrec で、変更の因果関係は特定できない。
  TL2 の64ビット版でも管理操作の予約と末尾回収の p99 比がそれぞれ1.175、1.060となった。
  保持時間は時計の連続読取と差を判別できず、区画版のスタック高水位も未測定。

**採用は0件。** 単独で条件を満たした候補がないため、併用試験の対象はない。
固定長・区画版とも VW4 の線形探索、生成規則、`SeqCst`、再検証・時計・再試行の規則を維持する。
WM1 の参照先は冒頭のリビジョンの `crates`（Git の木 `4e708b53c61e89857b04880b2540d9f4c119664a`）、
Cargo.lock の SHA-256 は `cf591b1574eba720ac09019c0d675948827cd0edf30cee64c238120bf4ed3752`、
保存した通常版・診断版の generator_id は `aea5b32a0e6245c44436986257ad46b55cf7c58129902034faa25c2bb554948d`。
ビルド条件は [VW4 の手順](../../docs/user/advanced/version_width.md)を使う。
測定した履歴、バイナリ、G05 の証跡はローカルの `results/opt/` と `results/vw/` に保存した。
