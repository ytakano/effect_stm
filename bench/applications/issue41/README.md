# Issue #41 の直線上の結合更新を HX90 で追試する

[元の実験](https://github.com/ytakano/effect_stm/tree/d480dfbefe2ba1d81b0a138cb2fe7816f5c7c545/bench/polymer)は、固定された隣接対を一様に選び、確率 3/4 で結合、1/4 で切断を要求する。
異なる結合が同じセルを更新しても作用するビットは異なるため、同じ結合への要求順を守ると各要求の結果を逐次版に一致させられる。
[G2 の根付きポリマー](../../../plan/stochastic_graph_rewriting_evaluation.md)では遊離・葉・親子関係も後続の候補の成否に影響する。

## ビルド

リポジトリ直下で実行する。事前に上のコミットのソース一式を
`target/application-issue41/src/` に展開し、Stable Rust、rustfmt、Clippy、Python 3、各ロックファイルの Cargo 依存を用意する。
Linux の CPU 2・4・6・8 はテストでも使用する。7 人で実行する場合はさらに 10・12・14 を使う。

```sh
sh bench/applications/issue41/build.sh
out=target/application-issue41
"$out/original32" 65536 1 1 serial
"$out/current32" 1000000 4 2 aligned
"$out/current64" 1000000 7 3 distributed
```

[生成スクリプト](generate.py) は元の `crates/effect-stm/examples/polymer_schedule.rs` の
SHA-256 が `6b30827a131bb2475497f5a05d05af2f0c625b1e7e5f0710552139af6c945705` であることを検査する。
元のファイルを保持したまま、`target/application-issue41/generated/<方式>/` に各独立ワークスペースを作る。
[ビルドスクリプト](build.sh) はオフラインで書式、実行時依存、機能フラグ、Clippy、元の 3 試験を検査して
release 版を作り、生成ソースとバイナリの SHA-256 を表示する。依存と機能の記録は各ディレクトリの
`runtime.txt` と `features.txt` に残る。

| 実行ファイル | effect-stm のコード | feature | 版幅 | セル間隔 |
|---|---|---|---|---|
| original32 | 元のコミット | ss-stm | 32 bit | 8 B |
| current32 | 現在の作業ツリー | ss-stm,version32 | 32 bit | 8 B |
| current64 | 現在の作業ツリー | ss-stm,version64 | 64 bit | 16 B |

全版で既定機能を無効にし、セルごとの SS-STM を型で指定する。現行 32 bit 版では `SsStm32` を使う。
各実行でバックエンド ID、ストアサイズ、先頭の 2 セルの値と版のオフセット、128 B 境界への整列を確認する。
aligned と distributed の担当決定は常に元の 16 セル単位を使うため、64 bit 版は 256 B 単位になる。

## 計測条件

引数は `sites threads seed mode`。元と同じ 12 列の CSV をヘッダー付きで標準出力に返す。
1 回に 400 万要求を作る。比較用の規模は 65,536 と 1,000,000、seed は 1〜5。
serial は 1 人、global・static・aligned・distributed は 1・2・3・4・5・7 人に対応する。
元の 8・16 人の配置は、制御用に 1 コアを確保した HX90 の対象外。
管理スレッドは入力生成前に CPU 2、並列の分類・実行はワーカー i ごとに CPU 2(i+1) に固定し、マスクを読み戻す。

- `schedule_ns` は順番表の作成や要求の振り分けを含む。`execute_ns` は実行、順番待ち、再投入、結果の記録と作業領域の解放を含む。
  並列処理の起動・CPU 固定・終了は各区間の計時内。入力生成、ストア初期化、事後照合、出力は `total_ns` の外。
- 元の取引、抽選、同一結合の順序、チェックは共通。1 回の実行で初回を含め最大 3 試行、上限到達後は同じ入力を最大 1,024 回再投入する。
  1 試行あたり 2 セルを読み、最大 2 セルを書く。終了後に全要求の変更フラグと全セルを逐次モデルで検査する。
- M 要求・N 頂点・P 人で、振り分けに要する計算量と追加領域は global が O(M+N)、static・aligned が O(M+P)、
  distributed が O(M+P²)。入力と結果は O(M)、ログは 1 人当たり定数。共有ストアは全条件で 100 万セル、
  管理スレッドのスタック予約は 512 MiB。

## 元データと HX90 の実行記録

[最後の追試](https://github.com/ytakano/effect_stm/issues/41#issuecomment-8033173302)と
[その実測値](https://github.com/ytakano/effect_stm/blob/d480dfbefe2ba1d81b0a138cb2fe7816f5c7c545/bench/polymer/results/schedule.csv)を使う。
逐次の順序を保証しない以前の試験は含めない。
初回は GitHub CLI と tar を使って、ビルド前にソースと元の 210 回の記録を取得する。

```sh
set -eu
out=target/application-issue41
rev=d480dfbefe2ba1d81b0a138cb2fe7816f5c7c545
mkdir -p "$out/src"
gh api "repos/ytakano/effect_stm/tarball/$rev" > "$out/source.tar.gz"
tar -xzf "$out/source.tar.gz" --strip-components=1 --no-same-owner -C "$out/src"
(
    cd "$out/src"
    python3 -B bench/polymer/test_schedule.py
    python3 -B bench/polymer/schedule.py summary < bench/polymer/results/schedule.csv | cmp - bench/polymer/results/schedule-summary.csv
)
sh bench/applications/issue41/build.sh
```

[共通の計測器](../README.md)と専用起動を準備する。追試先は新しい名前を使う。

```sh
set -eu
dir=results/applications/hx90-new-issue41/line
python3 -B -m bench.applications.locality plan --root "$dir"
python3 -B -m bench.applications.locality run --root "$dir"
python3 -B -m bench.applications.locality verify --root "$dir"
```

今回の結果は `results/applications/hx90-app-02-issue41/line/` にある。
2 規模 × 25 配置 × 3 実装 × 5 シードを測定し、各シード内の順序を固定乱数で入れ替えた。
測定中断時は部分ログを残し、新しい保存先で最初から取り直す。
予定表には両リビジョンの入力、生成ソース、機能、実行ファイルの SHA-256 と CPU 配置を保存した。
`total_issue_ratio` は元報告と同じく serial の 5 回の時間中央値 ÷ 対象の中央値。
`total_paired` は同じ seed の比の中央値で、四分位点も残す。
`wall_` は同じ計算を全工程で行い、入力生成、ストア準備、逐次照合、プロセスの起動と終了も含む。
セルの使用範囲を 65,536 にしても初期化と最終照合は 100 万セルで実行する。
[結果と読み方](../../../docs/application_results.html#issue41)を参照。
