# OPT7 区画版 TL2 の参照保持

[仕様](../../../plan/archive/seq_cst_optimization.md#opt7-区画版-tl2-の参照保持)に対する
[候補](pins.patch)。比較元は `cf691ff`。通常ビルドには含めない。
[OPT4](../backends/README.md#区画版-tl2-の書戻し)との変更点は次の3点。

- 固定長はロックを取る前に書込先を検査し、書戻しには固定部のスライスを使う。参照配列を作らない。
- 区画版の更新では実際の書込数 w が4以下で W > 4 のときだけ参照の配列長 K を4にする。
  それ以外は K = W。書込なしはどちらも時計を予約せず終了する。
  呼出し先を `#[inline(never)]` で分離し、少数書込みで W 件分のフレームが残ることを避けた。
- 区画版の失敗時にも、ロックを取得したときの参照を使って旧版に戻す。
  このため区画表の引き直しがなく、取得に失敗した位置の参照も含めて配列の破棄は解放後になる。

## 正しさと費用

書込時に位置を検査し、同一セルの書込みをまとめる。ロックは整列後のログ順で取得する。
固定部の項目も数えるため w ≤ K が成立する。ロックの強い CAS が成功した位置までを
取得済みとし、旧版を同じログ項目に記録する。全ロック取得後も従来の時計予約、自己ロックを含む
読取集合の再検証を行う。予約後の失敗では時計を巻き戻さない。
取得途中の失敗、時計予約の失敗、再検証の失敗では、取得済みの先頭部分だけを復元する。
成功時は全参照の外部 `Deref` を終えてから全値、次に全ロックを書き戻す。
両経路とも表の借用を終了する前にすべての参照を解放する。
固定長の失敗では明示的に `rollback` を呼ぶ。固定長・区画版の使用済みログは返却前に空にし、
未完了の試行が破棄された場合は `Tx::drop` も同じ後始末を行う。
値、ロック、時計の順序はすべて SeqCst。

総セル N、ワーカー P、容量 R, W、1試行の読取 L 回、書込 S 回、異なる共有読取 r 件、
異なる書込 w 件とする。比較元と候補のログ走査は最大 L(W+R)+SW、整列はロック取得前に
O(w log(w+1))。ロックと時計の CAS は最大 w+1 回。再検証は最大1回で O(r log(w+1))。
成功時の値とロックの格納は計 2w 回。失敗時の復元は取得済み a ≤ w 件。
区画にある書込先 s 件について成功時のセル解決が s 回、失敗時は取得済みの区画セル数だけ減る。
区画版の配列初期化は O(K) でロック取得前、公開用の内部参照 K 件の準備はロック保持中、
破棄は O(K) で全ロック解放後。失敗時は公開用の内部参照を準備しない。
表取得の CAS は最大1回、通常の登録解除は fetch_sub 1回。1要求では初回を含む
試行上限 A を各処理量に掛ける。共有ストア O(N)、作業領域の合計 O(P(R+W)) は変わらない。
区画版のスタックは各ワーカー最大 W 件の借用と W 本の内部参照、再検証時の同時借用は
最大 W+1 本。ヒープ確保を追加しない。

## 再現手順

リポジトリのルートで実行する。検証用の [wide.patch](wide.patch) はホストの管理試験と
区画回収の履歴試験を TL2 の64ビット版にも適用する。測定用のコピーには `pins.patch` だけを適用する。

```sh
set -eu
mkdir -p results/opt2
trial=$(mktemp -d results/opt2/opt7-XXXXXXXX)
mkdir "$trial/check"
git archive cf691ff Cargo.toml Cargo.lock crates bench | tar -x -C "$trial/check"
for patch in pins wide
do
    patch -d "$trial/check" -p1 --fuzz=0 <"bench/opt/pins2/$patch.patch"
done
(
    cd "$trial/check"
    cargo +stable fmt --all -- --check
    cargo +stable clippy --locked -p stm-backends --all-targets --all-features -- -D warnings
    cargo +stable test --locked -p stm-backends --no-default-features --features tl2-bounded,version64
    cargo +stable test --locked -p stm-backends --all-features
    cargo +stable test --locked -p stm-host --features version64 --lib
    cargo +stable test --locked -p stm-conformance --features version64 \
        --test segmented --test seglist --test segmented_matrix --test rebase --test trim_history \
        --test common --test transfer --test differential
    cargo +stable test --locked --release -p stm-conformance --features model,version64 \
        --test opacity -- exhaustive_segmented_tl2 both_writers_stage_updates_before_and_after_rebase
    for target in x86_64-unknown-none aarch64-unknown-none
    do
        for width in '' ',stm-backends/version64'
        do
            cargo +stable check --locked --target "$target" --no-default-features \
                -p stm-workloads -p stm-backends --features "stm-backends/all-backends$width"
            cargo +stable build --locked --target "$target" --no-default-features \
                -p stm-backends --features "tl2-bounded$width"
        done
    done
)
```

[プローブ](pins_probe.rs)のビルドと参照数検査、スタック計測、ロック保持時間の計測は別々に行う。
[競合の注入](inject.rs)はプローブ専用コピーの stm-host に限定する。排他的な所有下で
2個目のロックを取得済みにしたセルを配置する。最終値検査前に取り外し、値とロックが不変であることも調べる。

```sh
sh bench/opt/pins2/probe.sh "$trial/probe"
src=$PWD/bench/opt/pins2
for name in base pins
do
    (
        cd "$trial/probe/$name"
        gdb -q -nx -batch -x "$src/stack.gdb" target/release/examples/pins_probe
        cat stack.csv
    )
done
python3 -B bench/opt/pins2/hold.py "$trial/probe" "$trial/hold" --cpu 14
cat "$trial/hold/summary.csv"
```

## 測定範囲

1ワーカー、固定部14セル、区画は2セルずつ5区画、(R,W)=(14,10)。
セル14を読んでから先頭 w 個の区画セルを降順で書き、1回だけコミットする。
失敗条件は昇順の2個目が使用中の場合。実際の `replace_pair` の DSL 実行時間とは別の SPI 試験。
計数時だけ独自の `SegmentGuard` でセル解決数と最大同時借用数を数える。
スタックと保持時間には stm-host の `Guard` と `AtomicRef` を使う。

スタックは Linux x86-64 の release ビルドで `begin` からコミット結果の返却までを囲む。
GDB でマーカー入口の戻り番地から下の 512 KiB を 0xa5 で埋め、最も深い変化位置を記録する。
書かなかった予約領域や同じ値の書込みは検出できない。測った経路での書込範囲であり、
すべての入力に対する上限を与えない。

保持時間は別の `Observer` 付き経路で、最初のロック CAS 成功の直後から最後の解放または
復元の直後までを計る。成功時は CAS が w+1 回、格納が 2w 回、競合時は各1回であることを検査する。
各条件で予熱100件の後に1,001件を測定し、501番目と951番目を p50、p95 とする。
実行順を交互にした12組について各分位点の中央値を使う。時計の連続読取を対照に含める。

## 参照数とスタックの実測

矢印は比較元から候補への変化。セル解決回数と最大同時借用数は両幅で一致した。
成功時は再検証中に1件を追加で借り、競合時は取得に失敗した位置も復元完了まで保持する。
参照数の減少と同時借用数の増加を分けて示す。

| w | 結果 | セル解決回数 | 最大同時借用数 | スタック32ビット（バイト） | スタック64ビット（バイト） |
|---:|---|---:|---:|---:|---:|
| 4 | 成功 | 14 → 10 | 4 → 5 | 1,168 → 608 | 1,184 → 624 |
| 4 | 途中競合 | 8 → 7 | 1 → 2 | 896 → 496 | 904 → 536 |
| 10 | 成功 | 32 → 22 | 10 → 11 | 1,168 → 848 | 1,184 → 864 |
| 10 | 途中競合 | 14 → 13 | 1 → 2 | 896 → 688 | 904 → 728 |

プローブの実行ファイルの SHA-256 は比較元が
`0c756764147ce20c89660974c155c3dc309deefd818cb2b06dc37510032ab7c1`、
候補が `bea5810c072a617025f214b28b9d53ee2ccc740eca766ad4b44f05168a7f0ee3`。

## 区画版のコードサイズ

[区画版ドライバー](../segmented/README.md) 全体の `size -A driver` の `.text` は
比較元 921,795 バイト、候補 931,507 バイト（1.011倍）。`nm -C -S --radix=d driver`
で通常操作の `Tx<14, 14, 10, … Guard …>` に対応する `commit`、`commit_segmented` の2特殊化、
`reserve_and_validate` のうち独立したシンボルの長さを足すと、32ビット版では
2,193 → 4,976 バイト、64ビット版では 3,880 → 4,840 バイトとなる。
呼出し先を含む全経路の長さはこの合計からは求められない。
`pins.patch` の SHA-256 は `477c2c3c4fde546ab8d1179760c0a4c49f8b489b14fa1aa976c0eaa75f88e517`。
ドライバーの SHA-256 は比較元が
`1b2f4ab7f6534896077b10bc0a1855b1ce37f59b7a1140716d95a1b0623c64aa`、
候補が `b41f4af508bc830d11b5bc121096eba653dc8f31b16c1756b1b7b7d03c775f67`。

## 検証結果

両幅を有効にした TL2 単独33件、全機能168件、ホスト41件、共通5件、送金8件、差分93件、
保守9件、区画7件、区画リスト7件、区画管理14件、回収履歴12件に合格した。
追加の単体試験では W=10、w=2,4,5,10 の各条件で、先頭の次から最後までのすべての位置に
競合を入れた。失敗理由、値とロックの復元、時計の不変性、参照の生存期間、
同じ作業領域での成功を確認した。ホストでは両幅で旧表を借用中の論理回収と
解放後の同番号再利用、公開失敗を検査した。
rustfmt、バックエンドの Clippy、両ベアメタルターゲットの両幅の検査と TL2 単独ビルドも通った。

区画版の有限探索は SeqCst、2ワーカー、22セル、各1試行、再試行なし。
実行可能なワーカー間の切替えは最大2回、終了に伴う交代は除外した。
中止・実行中を含む接頭辞を検査し、13ケースで各幅213,311通り、打切り・反例はなかった。
`target/stm-segmented-opacity/tl2-bounded{,-64}.txt` を保存済みの比較元の同名ファイルと
`cmp` で照合し一致した。保守を挟む試験では、保守前後で2人とも書込みを準備してから
競合する場合を各幅4通り、1,804接頭辞ずつ確認した。保守前後の全組合せは探索していない。

## 保持時間と単独比較

CPU 14 で各幅の p50 の中央値は比較元、候補とも w=4 で1,816 ns、w=10 で1,886 ns。
競合時は両方とも1,397 ns で時計を連続して読んだ区間と同じだった。
p95 は w=4 で1,956 ns、w=10 で2,374 ns（候補の64ビットだけ2,339.5 ns）、競合時は1,467 ns。
観測処理と HPET の読取を含むため保持時間の短縮は判別できない。
計時と独立した GDB の送金プローブは32ビット368→384バイト、64ビット400→384バイト。
固定長のストア、作業領域の型サイズは変わらず、通常版の生成された run 69個の合計は272,177→272,138バイト。

[通常起動での比較](../precision.md) で得た区画 TL2 の replace_pair の処理率比を示す。
角括弧は24対から求めた信頼区間である。

| 幅 | ワーカー | 試行上限1 | 試行上限8 |
|---|---:|---:|---:|
| 32 | 1 | 1.037 [1.012, 1.055] | 1.027 [1.009, 1.045] |
| 32 | 2 | 1.227 [1.205, 1.252] | 1.225 [1.194, 1.248] |
| 64 | 1 | 1.108 [1.071, 1.133] | 1.080 [1.052, 1.110] |
| 64 | 2 | 1.255 [1.202, 1.281] | 1.311 [1.260, 1.340] |

32ビット・1ワーカーの上限8で区間全体が目標の1.05を下回ったため採用しない。
通常操作の成功 p99 は全40条件で許容域内。管理 p99 は全58条件で中央値が許容域内だが、
7条件で区間が上限をまたいだ。固定長の処理率は216条件のうち7条件で区間全体が0.97を下回った。
