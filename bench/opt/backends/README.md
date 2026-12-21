# OPT4 の整列、区画版 TL2、偽共有

[比較元と採用条件](../README.md)に従い、VW4 の別々のコピーで調べる。共有値と STM のメタデータは
すべて `SeqCst` のまま。パッチは再現用で、通常のビルドには含めない。

## 再現方法

リポジトリのルートから実行する。測定用の `base` と各コピーには同じ VW4 を使う。
[通常版の G05 と対比較](../README.md)で両候補、[型付きリストの比較](../segmented/README.md)で
pins を評価する。履歴検査用コードは測定用バイナリを作った後で追加する。

```sh
set -eu
mkdir -p results/opt
trial=$(mktemp -d results/opt/backends-XXXXXXXX)
for name in base sort pins layout
do
    mkdir "$trial/$name"
    git archive cf691ff Cargo.toml Cargo.lock crates bench | tar -x -C "$trial/$name"
done
for name in sort pins
do
    patch -d "$trial/$name" -p1 --fuzz=0 <"bench/opt/backends/$name.patch"
    (
        cd "$trial/$name"
        cargo +stable test --locked -p stm-spi -p stm-backends --all-features
        cargo +stable test --locked -p stm-backends --features all-backends
        cargo +stable test --locked -p stm-host --features version64 --lib
        cargo +stable test --locked -p stm-conformance --features version64 \
            --test segmented --test seglist --test segmented_matrix --test rebase --test trim_history \
            --test common --test transfer --test differential --test legacy --test loops
    )
done
(
    cd "$trial/pins"
    cargo +stable test --locked -p stm-conformance --features model,version64 \
        --test opacity exhaustive_segmented_tl2
)
mkdir "$trial/layout/crates/stm-backends/tests"
cp bench/opt/backends/layout.rs "$trial/layout/crates/stm-backends/tests/opt_layout.rs"
cargo +stable test --release --locked --manifest-path "$trial/layout/Cargo.toml" \
    -p stm-backends --features all-backends,version64 --test opt_layout -- --nocapture
```

## 少数書込みの整列

[sort.patch](sort.patch) は `Log::sorted_write_metadata` の使用中の書込みが 0・1 件なら比較せず、
2 件ならセル番号を1回比較して逆順のときだけ項目全体を交換する。3件以上は従来の
`sort_unstable_by_key` を使う。値とメタデータはセル番号に対応したまま昇順になる。
上書き、満杯、リセット後の再利用、2件の両順序、3件での通常経路を試験する。
対象は TL2 の transfer。DCTL・DCOTL、2PLSF、Multiverse も同じ整列を使う。

TL2 は整列を終えてから最初のロックを取得する。ロック保持中の作業量は変わらない。
2件の整列は定数時間で、交換用の一時領域は高々1項目。使用件数を w とすると一般の整列は
従来と同じ最悪 O(w log w)。共有ストアとワーカー別のログに増分はない。

## 区画版 TL2 の書戻し

[pins.patch](pins.patch) は TL2 のロック取得時に得た参照を、同じ試行内の公開完了まで保持する。
[SegmentGuard](../../../crates/stm-spi/src/segmented.rs) は、表の借用中は同じ位置に同じセルを返し、
複数の借用が共存できる。整列した書込ログは W 件以下で、ロック取得のたびに同じ位置の参照を保存する。
取得後はログの順序・長さを変更しない。版予約と再検証の後、従来の
[`lookup`](../../../crates/stm-backends/src/layout.rs) が全参照の `Deref` を済ませる。
全値を書いてから全ロックに新版を公開する。固定長はストアのスライスを直接参照する。

途中失敗時は一時参照を破棄しても表の借用が続く。取得済みの先頭部分だけを従来の
`rollback` で旧版に復元し、予約済みの時計は戻さない。2個目のロックの競合、再利用、
同一値への更新で古くなった読取、版枯渇、公開前の全参照の保持と公開中の外部アクセス禁止を検査する。
管理要求の公開失敗、旧表利用中の末尾回収、同じ区画番号への再追加は host と conformance で調べる。

型付きリストの `replace_pair` は容量 (R,W)=(14,10) で2区画にまたがる4セルを書く。
成功時、区画にある異なる書込先 s 件について、ロック保持中の公開準備で
`SegmentGuard::cell` が s 回減る。SPI の直接試験で読取を伴わない4件の書込みを1試行で実行すると、
本体4回、ロック取得4回、公開0回で合計8回。読取やその再検証の参照は別に数える。
ホストの `AtomicRef` はロック取得から公開後まで保持するため同時借用期間が延びる。
区画版では両版ともスタックに最大 W 件の借用と W 本の内部参照を準備し、初期化は O(W)。
候補は借用配列の準備をロック取得前に移す。再検証でさらに1本借りるので同時借用は最大 W+1 本。
失敗するとロック復元前に配列を破棄する。部分取得時にも保持中の破棄検査は最大 O(W)、
A 回の試行で O(AW) になり得る。
固定長でもソース上は W 件の空の配列を用意するため、
最適化による除去や実際のスタック差は型サイズからは決まらない。

両候補で TL2 の1試行の本体が読取 L 回、書込 S 回なら、ログの探索は最大 L(W+R)+SW 件。
異なる共有読取 r ≤ R 件、書込 w ≤ W 件の更新では、強い CAS はロック w 回と時計1回まで、
再検証は1巡で自己ロック判定を含め O(r log(w+1))。成功時は値とロックを各 w 回格納し、
失敗時の復元は最大 w 回。試行上限 A の1要求ではこれらの上限を初回込みで A 倍する。
区画版のホストには別に各試行で表への登録 CAS が最大1回、通常の登録解除に fetch_sub が1回ある。
区画を含む総セル数を N とすると、P ワーカーで共有ストアは O(N)、ログの合計は O(P(R+W))。ヒープ割り当てを追加しない。
処理量の上限から実時間やロック保持時間の短縮は判断できない。

## 偽共有とサイズの事前検査

[layout.rs](layout.rs) は x86-64 Linux の release で、[private-inc の入力](../../../crates/stm-bench/src/input.rs)
に合わせて N=1024 のセル 0 と 32 を使う。各方式の `cell_offsets` と型サイズを取得する。
比較元のストアには密な配列と共有語1個が隙間なく入ることを検査し、配列の外にある共有語の位置を求める。
64バイトのキャッシュラインに対し、型のアラインメントを満たすすべての開始位置で、
両セルがロックを含め互いに別のラインにあり、共有語もどちらのセルとも重ならないことを確認した。

| 方式 | 値の位置 0 / 32（バイト） | セルのロック位置 0 / 32 | 共有語の位置 |
|---|---:|---:|---:|
| Global Lock、NOrec 両幅 | 0 / 128 | なし | 4096 |
| TL2 32 | 0 / 256 | 4 / 260 | 8192 |
| TL2 64 | 8 / 520 | 0 / 512 | 16384 |

共有語だけを1ラインに分ける配置と、さらに各セルも1ラインに分ける配置の型を試作した。
下表はストアの `size_of`（バイト）。ワーカー別の Scratch は両案とも増分ゼロ。
(R,W)=(8,4),(16,8),(17,8) の順に TL2 64 は304、592、616バイト、他は208、400、416バイト。

| 方式 | VW4（N=64 / 256 / 1024） | 共有語だけ分離 | 全セルも分離 |
|---|---:|---:|---:|
| Global Lock、NOrec 32 | 260 / 1028 / 4100 | 320 / 1088 / 4160 | 4160 / 16448 / 65600 |
| NOrec 64 | 264 / 1032 / 4104 | 320 / 1088 / 4160 | 同上 |
| TL2 32 | 516 / 2052 / 8196 | 576 / 2112 / 8256 | 同上 |
| TL2 64 | 1032 / 4104 / 16392 | 1088 / 4160 / 16448 | 同上 |

N=64 で共有語だけを分離すると、TL2 の64ビット版を除く各方式で増加が10%を超える。
全セルの分離はすべての N・方式で上限を超える。TL2 の64ビット版も対象の偽共有は
既存配置で生じないため、両案とも時間測定には進めなかった。
共通時計など同じ語へのアクセスによる競合は配置の変更後も残る。別の入力や CPU の配置は未評価。

## TL2 のロック保持時間

[hold.rs](hold.rs) は [version_cost](../../../crates/stm-conformance/examples/version_cost.rs) と同じく、
通常版とは別の release ビルドで `model::Observer` を使う。1ワーカーが読取なしで書き込む。
固定長は N=1024、(R,W)=(16,8)、書込順 1,0。区画版は固定部14セル、公開済み2区画各2セル、
(R,W)=(14,10)、書込順 16,17,14,15。最初のロックの CAS 成功直後から最後のロックの
解放直後までを計る。整列は測定区間の前に終わる。書込数 w に対し、成功した CAS が時計を含む w+1 回、
その後の格納が 2w 回であることと最終値を検査する。

上の手順で展開した3構成を使い、制御用の空区間も含めて再測定できる。

```sh
for name in base sort pins
do
    cp bench/opt/backends/hold.rs "$trial/$name/crates/stm-conformance/examples/"
    (cd "$trial/$name" && cargo +stable build --release --locked --target-dir target-test \
        -p stm-conformance --features version64 --example hold)
done
python3 - "$trial" <<'PY'
import csv, itertools, statistics, subprocess, sys
from collections import defaultdict
from pathlib import Path
rows = defaultdict(list)
for i, order in enumerate(list(itertools.permutations(["base", "sort", "pins"])) * 2):
    for name in order:
        exe = Path(sys.argv[1]) / name / "target-test/release/examples/hold"
        report = subprocess.check_output(["taskset", "-c", "14", exe], text=True)
        (Path(sys.argv[1]) / f"{i:02}-{name}.csv").write_text(report)
        for row in csv.DictReader(report.splitlines()):
            rows[row["layout"], row["backend"], name].append(
                (int(row["p50_ns"]), int(row["p95_ns"]), int(row["max_ns"])))
assert len(rows) == 15
for key, records in sorted(rows.items()):
    assert len(records) == 12
    p50, p95, peaks = zip(*records)
    print(*key, statistics.median(p50), statistics.median(p95), max(peaks))
PY
```

CPU 14、各回100件の予熱後に1,001件を計測し、昇順の501番目と951番目を p50 と p95 にした。
3構成の全6順列を2巡した。表は12回の p50 の中央値 / p95 の中央値 / 全回の最大値（ns）。

| 測定区間 | VW4 | sort | pins |
|---|---:|---:|---:|
| 時計の連続読取 | 1467 / 1955.5 / 10153735 | 1467 / 1956 / 12153878 | 1467 / 1956 / 8022988 |
| 固定長 32 | 1467 / 1956 / 12033329 | 1467 / 1956 / 4471719 | 1467 / 1955.5 / 4218820 |
| 固定長 64 | 1467 / 1956 / 4169163 | 1467 / 1956 / 11159533 | 1467 / 1956 / 15010076 |
| 区画 32 | 1467 / 1956 / 8844332 | 1467 / 1956 / 8701714 | 1467 / 1956 / 6667839 |
| 区画 64 | 1467 / 1956 / 6000077 | 1467 / 1956 / 11034096 | 1467 / 1956 / 14021319 |

時計を連続して読んだ空区間と p50 が一致し、p95 も差は最大0.5 ns だった。
計測処理と並行する検証作業の影響を含み、この環境では保持時間の差を判別できない。
空区間の差引きや、最大値からの上限推定は行っていない。

## 単独比較

以下は別コアで検証も動いた初回の短縮結果。両候補の固定長比較は各54,432行の対と4,536行の集計、
区画版の比較は1,184行の集計を保存データから再生成して一致を確認した。

| 候補 | パッチの SHA-256 | 固定長の通常版 ELF の SHA-256 |
|---|---|---|
| sort | `fbe107b3281dfdd637dcea503839fd0e85ca76bce84e63493c9f5759571d87e0` | `23d191f702a5de14ed45198eaa6921f52cff70a32650c5e4ff3c1546dbcde772` |
| pins | `2ff410f06d4f9b9adcc263dae765c9221c6ee387d65eb0347be0fe7b4f0eafa0` | `c734ea073cadb7366d03083e87b3776aa4c558c78b87fd48c9cb69a48c59ebee` |

- sort の TL2 送金は8条件すべてで目標未達。1ワーカー・試行上限1の処理率比は
  32ビットで1.002 [0.870, 1.013]、64ビットで1.018 [0.971, 1.057] だった。
- pins の区画版 TL2 では `replace_pair` の8条件すべてで処理率比が1.05以上。
  1ワーカー・試行上限1で32ビットは1.098、64ビットは1.104、成功時の p99 比は両幅とも0.897。
  一方、32ビット・1ワーカーの `sum` では試行上限1で0.933、8で0.967と0.97を下回った。
  固定長の全方式を含む比較でも216条件中36条件で下限割れを観測した。
  変更が及ばない方式の変動も含むため、特定の処理の効果とは断定できない。

両候補の固定長のストア、Scratch、Context、Tx のサイズは比較元と同じ。
TL2 の送金プローブのスタック書込範囲（32 / 64ビット、バイト）は VW4 が368 / 400、
sort が360 / 392、pins が384 / 384。固定長の run 69個の合計は順に272,177、272,177、272,138バイト、
SPI の抽出範囲は42,619、43,327、43,144バイト。

区画版ドライバーの TL2 の `Tx<14,14,10,…Guard…>::commit` で、
`nm -C -S` による関数長は pins で32ビットが2,193→3,053、64ビットが3,880→3,303バイト。
`objdump -dC` の入口の push と rsp 減算は536→392、824→392バイト。
32ビットでは復元処理のインライン化も伴う。関数単体の静的な比較であり、
区画版全体のコードサイズやスタック高水位はここから判定できない。

両候補とも方式別、共通、送金、差分、区画、保守、回収の各試験、Clippy と
両ターゲットの両幅の検査を通過した。固定長の sort は[候補用の探索](../README.md#候補の分離と履歴検査)
で23,204件、pins は区画版 TL2 で各幅213,311件を検査し、打切り・失敗はなく、
出力は対応する VW4 の履歴と一致した。

区画版の初回集計では処理率を測ったときの成功率だけを集計した。
[OPT5 の再集計](../segmented/README.md#opt5-の集計)では同じ保存データから
遅延測定時の成功率も抽出し、120行を加えた1,304行を使う。
