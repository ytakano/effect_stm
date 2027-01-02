# 共有グラフ探索の検証

## 試行の境界

[DSL の仕様と例](../user/transactions.md#試行だけに使う作業領域)に従い、次の試験は共有状態、戻り値、
失敗理由、同じ作業領域での次の呼び出しを照合する。

- [主鎖と隣接サイト](../../crates/stm-conformance/tests/shared_loops.rs)では回数0、1、上限、上限超過、
  途中の `break` と `return`、中止、予算不足、競合後の再試行を調べる。
  主鎖をたどる例の上限は入口1、各反復7、戻り1の合計229,378命令である。
- [辺を切る試験](../../crates/stm-conformance/tests/shared_search.rs)では、4頂点の単純無向グラフ64通りと
  その既存辺の組合せ192通りで、仮書込み後の幅優先探索を独立に求めた推移閉包と照合する。
  別ワーカーが探索中に辺を切る試験では SS-STM と TL2 の最初の試行が競合し、
  次の試行が新しいグラフを読む。待機、委譲、領域拡張を含む経路も試す。
- [距離と成分の試験](../../crates/stm-conformance/tests/shared_components.rs)では、孤立点、閉路、完全グラフ、
  鎖、星を含む5つの8頂点グラフの各始点で最短距離と成分のラベルを調べる。
  成分の頂点数より1回少ない探索ではスタックに作業が残るため、ラベルの仮書込みは確定しない。
- [境界とログ](../../crates/stm-conformance/tests/shared_local.rs)に加え、
  [構文](../../crates/stm-compiler/tests/shared_local.rs)と[型付き中間表現](../../crates/stm-ir/tests/shared_local.rs)の
  両方で不正な入力を検査する。

```sh
cargo +stable test --locked -p stm-conformance \
  --features version-groups,version32,stm-backends/ss-pair-ro \
  --test shared_search --test shared_loops --test shared_local --test shared_components
cargo +stable test --locked -p stm-conformance --doc shared
```

## 反復と作業領域の上限

外側と内側の上限を I、J とする。ループ外、外側の本体のうち内側以外、内側の本体の各命令数を
E、B、C とすると、1試行の命令数は O(E + I(B + JC))。固定反復は展開し、動的反復は本体と
一時レジスタを再利用する。共有ストアの N セル、読取・書込ログの容量 R、W に依存する
検証や探索の実時間は方式ごとに異なる。ローカル操作はこれらのログ、ロック、CAS を増やさない。
共有セルを読む回数や位置が変われば、通常の STM 操作の費用も変わる。
開始時にロックを取得する Global Lock ではローカル初期化もロック保持時間に入る。

動的反復中に `or_else` を使うと、分岐前の書込みを退避する。各反復で1セルずつ異なる位置に
書いてから分岐する例では、退避する件数の上限は O(min(N, IJ))、全反復でコピーする件数は
O(IJ × min(N, IJ)) になり得る。退避領域の上限は `TEMP_WORDS` に含む。
`local` と `or_else` の併用は対象外である。

ローカル宣言数 D、配列の全要素数とビット集合の全語数の合計 Z、ローカル操作数 U に対し、
初期化と残件検査を含む局所処理は1試行 O(D + Z + U)。最大 A 試行ならこの部分は1要求で
O(A(D + Z + U))。条件待ちからの再投入は別途数える。ワーカー作成時はモジュールの最大領域
L 語をゼロにする。P ワーカーならその配列に合計 4PL バイトを使い、試行数には依存しない。
ワーカーの他のフィールド、パディング、呼び出し中の一時変数やスタック使用量は別である。

## 4頂点を繰り返し探索する場合の実測

[測定コード](../../crates/stm-conformance/examples/shared_search_cost.rs)は固定容量の SS-STM を使い、
同じワーカーで4頂点の閉路を毎回すべて訪れる。キューの容量とビット集合のビット数は同じ N とした。
ここでの N は探索領域の容量を表し、グラフの大きさは変えない。容量と測定項目ごとに別プロセスで実行した。

```sh
cargo +stable build --locked --release -p stm-conformance --example shared_search_cost
for n in 32 4096 32768
do
  taskset -c 4 target/release/examples/shared_search_cost reset "$n"
  taskset -c 4 target/release/examples/shared_search_cost traverse "$n"
done
```

Ryzen 9 5900HX、Linux x86-64、rustc 1.99.1、1ワーカーでの一例。計測は CPU 4 に固定した。
1,024回の予熱後、10万回の平均を15組求め、その中央値を示す。初期化は同じ大きさの独立した配列を再利用し、
キューのヘッダとビット集合のリセットを呼び、
`black_box` で書込みを観測可能にした。探索はこれらの初期化を含む取引全体と結果の検査を測った。

| 容量 | 領域（語） | Context（B） | 初期化（ns/回） | 探索（ns/回） | 予熱後ピーク（KiB） | 終了時ピーク（KiB） |
|---:|---:|---:|---:|---:|---:|---:|
| 32 | 35 | 256 | 6.10 | 40.45 | 2,104 | 2,168 |
| 4,096 | 4,226 | 17,016 | 7.43 | 41.59 | 2,100 | 2,164 |
| 32,768 | 33,794 | 135,288 | 56.08 | 89.27 | 2,236 | 2,300 |

同じ R、W でローカル領域を含まない `Context` の `size_of` は112バイトだった。
毎試行にキュー本体の全要素を消去する必要はないが、ビット集合は ⌈N/32⌉ 語を消去する。
ピークは Linux の `/proc/self/status` の `VmHWM` であり、実行ファイル、測定処理、ライブラリ等を含む。
ワーカー単体のサイズとは区別する。初期化の単独計時には呼び出しの費用も含まれるため、
2列の差から探索本体の所要時間は推定しない。この測定から競合時の性能や実機の必要スタック量は分からない。
