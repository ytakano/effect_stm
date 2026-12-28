# 2aと2bの二択を再測定する

[測定結果](README.md) ｜ [測定前に決めた手順](protocol.md) ｜ [先の自動選択](../reproduction.md)

## 表を検査する

リポジトリのルートから実行する。同梱した表は対、中央値、診断とハッシュを含む。
実行ファイル、ビルドログや生の時系列はローカルの `results/` に保存しており、再集計には元の記録が必要になる。

```bash
(cd bench/applications/selection/two && sha256sum -c data.sha256)
python3 -B -m unittest discover -s bench/applications/selection/two -t .
```

## ソースを準備する

[HX90 の測定条件](../../../hx90.md)を満たすホストで、以下のコマンドを同じ Bash から実行する。
[先の組合せ試験](../../combination/README.md)の起点
`bd2575055cd80296212a2f55c2787bf7563ef5cb` と
[組合せの差分](../../combination/experiment.patch)から2組を作る。
展開先が作業ツリーの内側にあるため、パッチを適用するときは外側の Git リポジトリの探索を止める。
一方だけに[二択版](pick.patch)を適用し、独立に展開したファイルと照合する。

```bash
set -eu
ROOT="$PWD"
C="$ROOT/bench/applications/combination"
U="$ROOT/bench/applications/selection/two"
T="$ROOT/target/pick-new"
Q="$T/source"
P="$T/pick"
OUT="$T/tables"
K="$ROOT/results/pick-new-base"
L="$ROOT/results/pick-new-direct"
Y="$ROOT/results/pick-new-synthetic"
Z="$ROOT/results/pick-new-main"
CSET=0,2,4,6,8,10,12,14
export PYTHONDONTWRITEBYTECODE=1
mkdir -p "$ROOT/target" "$ROOT/results/applications"
mkdir "$T" "$OUT"
GIT_CEILING_DIRECTORIES="$T" python3 -B "$C/prepare.py" "$Q"
GIT_CEILING_DIRECTORIES="$T" python3 -B "$C/prepare.py" "$P"
(
    cd "$P"
    GIT_CEILING_DIRECTORIES="$T" git apply --no-index --whitespace=error - < "$U/pick.patch"
    PYTHONPATH="$P:$U" python3 -B -c 'import pick; print(pick.source())'
)
```

## 計測用のビルドと事前検査

今回の固定版の比較には、以前の測定で保存した `ss-combination-01` を再検査して使った。
これを新しく作る場合は次を実行する。元のビルド手順は構成表を作るために
関連する他の構成も生成する。今回の [direct.py](direct.py) の測定では
`ordered`、`compact`、`compact-ordered` の3つだけを使う。

```bash
(
    cd "$Q"
    export PYTHONPATH="$Q"
    taskset -c "$CSET" python3 -B "$C/build.py" "$K"
    taskset -c "$CSET" python3 -B "$C/gate.py" screen "$K" preflight
)
```

実行するドライバに対応する展開先で Python モジュールを読み込む。
固定版3本と選択試験の2本で、それぞれ STAMP の事前検査100件を通す。
合成負荷用に生成するファイルは [writes.rs](../../combination/writes.rs) の
共通の DSL 部分と [pick.rs](pick.rs) から作る。

```bash
as_direct() (
    cd "$Q"
    export PYTHONPATH="$Q"
    taskset -c "$1" python3 -B "$U/direct.py" "$K" "$L" "${@:2}"
)
as_pick() (
    cd "$P"
    export PYTHONPATH="$P"
    taskset -c 0 python3 -B "$U/pick.py" "$Y" "$@"
)
as_main() (
    cd "$P"
    export PYTHONPATH="$P"
    taskset -c "$1" python3 -B "$U/main_pick.py" "$Z" "${@:2}"
)

as_direct "$CSET" preflight
as_pick build
as_main 0 build
as_main "$CSET" preflight
```

## 測定と集計

別の実験やビルドと重ねない。6対と12対で記録を分ける。
中断したブロックは保存し、新しいディレクトリでやり直す。

```bash
as_direct 0 synthetic
as_direct 0 main
as_direct 0 synthetic --repeat
as_direct 0 main --repeat
as_pick collect
as_main 0 collect
as_pick collect --repeat
as_main 0 collect --repeat
```

再集計だけを行うときは、元と同じ展開先、測定ディレクトリ、ビルド成果物を使い、
上で定義した関数を使って未使用の出力先に書く。元の作業場所とパスが違うとビルド記録が一致しない。
入力、構成と計測順序の検査を含む。再測定で時間や記録のハッシュは変わる。

```bash
as_direct 0 export --out "$OUT/direct"
as_pick export --out "$OUT/pick"
as_main 0 export --out "$OUT/main"
```

## 検査とサイズの確認

```bash
(
    cd "$Q"
    PYTHONPATH="$Q" python3 -B "$U/test_direct.py"
)
(
    cd "$P"
    PYTHONPATH="$P" python3 -B "$U/test_pick.py"
    PYTHONPATH="$P" python3 -B "$U/test_main_pick.py"
)
rustfmt +stable --edition 2024 --check "$U/pick.rs" "$Y/pick.rs"
```

次の短いプログラムで、合成負荷に使ったライブラリの `size_of` を表示できる。
出力順は選択の有効化、セル数、読取容量、書込容量、共有ストア、作業領域、試行状態。
末尾3項目の単位はバイトで、実行時のスタック使用量は含まない。

```bash
(
cd "$P"
for side in ordered pick
do
    deps="target/pick/${Y##*/}/$side/release/deps"
    set -- "$deps"/libstm-*.rlib "$deps"/libstm_backends-*.rlib
    test "$#" = 2
    rustc +stable --edition 2024 -D warnings -O -L "dependency=$deps" \
        --extern stm="$1" --extern stm_backends="$2" -o "$OUT/size-$side" - <<'RS'
#![forbid(unsafe_code)]
use stm::Backend;
use stm_backends::{SS_PICK, SsStm};
fn sizes<B: Backend, const N: usize, const R: usize, const W: usize>() {
    println!(
        "{SS_PICK},{N},{R},{W},{},{},{}",
        size_of::<B::Store<N>>(),
        size_of::<B::Scratch<R, W>>(),
        size_of::<B::Tx<'static, N, R, W>>()
    );
}
fn main() {
    sizes::<SsStm, 192, 128, 64>();
    sizes::<SsStm, 2048, 648, 216>();
}
RS
    "$OUT/size-$side"
done
)
```

## 初版で重複位置を変える

[感度試験](sensitivity.py)は上で作った選択試験のリリースライブラリを照合し、
別の[入力と逐次検査](sensitivity.rs)を使って実行ファイルだけを作り直す。
生成元と診断の変更を検出するため、元のファイルも保存しておく。

```bash
I="$ROOT/results/pick-new-sensitivity"
as_sweep() (
    cd "$P"
    export PYTHONPATH="$P"
    taskset -c 0 python3 -B "$U/sensitivity.py" "$Y" "$I" "$@"
)
as_sweep build
as_sweep collect
as_sweep collect --repeat
as_sweep export --out "$OUT/sensitivity"
```

## 重複位置を判断に使う追試

新たに展開し、[初版の差分](pick.patch)の上に[判定を変えた差分](early.patch)を重ねる。
機能名が同じため、[追試専用のドライバ](early.py)がソース、差分、ドライバの検査値を記録する。
合成負荷の初版と追試はそれぞれ別の2b固定と対にする。

```bash
X="$T/early"
YY="$ROOT/results/pick-new-early"
II="$ROOT/results/pick-new-early-sensitivity"
ZZ="$ROOT/results/pick-new-early-main"
GIT_CEILING_DIRECTORIES="$T" python3 -B "$C/prepare.py" "$X"
(
    cd "$X"
    for patch in pick early
    do
        GIT_CEILING_DIRECTORIES="$T" git apply --no-index --whitespace=error - < "$U/$patch.patch"
    done
    PYTHONPATH="$X:$U" python3 -B -c 'import early; print(early.source())'
)
early_pick() (
    cd "$X"
    PYTHONPATH="$X" taskset -c 0 python3 -B "$U/early.py" pick "$YY" "$@"
)
early_sweep() (
    cd "$X"
    PYTHONPATH="$X" taskset -c 0 python3 -B "$U/early.py" sensitivity "$YY" "$II" "$@"
)
early_main() (
    cd "$X"
    PYTHONPATH="$X" taskset -c "$1" python3 -B "$U/early.py" main "$ZZ" "${@:2}"
)
early_pick build
early_sweep build
early_pick collect
early_sweep collect
early_pick collect --repeat
early_sweep collect --repeat
early_pick export --out "$OUT/early"
early_sweep export --out "$OUT/early-sensitivity"
```

上で説明したサイズを追試でも確認する場合は、同じコマンドの `cd "$P"` を
`cd "$X"` に、`Y` を `YY` に替える。

[合成負荷の目安](protocol.md#重複した位置を考慮する追試)を満たした場合の主条件は次の手順になる。
ビルドと事前検査、実測の順を守り、他の測定とビルドの時間を重ねない。

```bash
early_main 0 build
early_main "$CSET" preflight
early_main 0 collect
early_main 0 collect --repeat
early_main 0 export --out "$OUT/early-main"
```

## 追加した試験を検査する

```bash
(
    cd "$P"
    PYTHONPATH="$P" python3 -B "$U/test_sensitivity.py"
)
(
    cd "$X"
    PYTHONPATH="$X" python3 -B "$U/test_early.py"
)
rustfmt +stable --edition 2024 --check "$U/sensitivity.rs" "$I/pick.rs" "$YY/pick.rs" "$II/pick.rs"
```

[競合試験の追加](race.patch)は計時用のツリーを変えないよう、別の場所で
初版と追試のコードにそれぞれ適用する。既存の競合試験と新しい短い履歴を含め、
長時間の網羅探索は除く。

```bash
for policy in pick early
do
    tree="$T/race-$policy"
    GIT_CEILING_DIRECTORIES="$T" python3 -B "$C/prepare.py" "$tree"
    (
        cd "$tree"
        GIT_CEILING_DIRECTORIES="$T" git apply --no-index --whitespace=error - < "$U/pick.patch"
        if [ "$policy" = early ]
        then
            GIT_CEILING_DIRECTORIES="$T" git apply --no-index --whitespace=error - < "$U/early.patch"
        fi
        GIT_CEILING_DIRECTORIES="$T" git apply --no-index --whitespace=error - < "$U/race.patch"
        cargo +stable test --locked -p stm-conformance \
            --features model,version32,version-groups,stm-backends/ss-pick \
            --test opacity -- --skip exhaustive_
    )
done
```

## 同じ試作のコード配置を変える

[配置試験](relink.py)では、2本の合成負荷それぞれで、元のソース、ライブラリと診断を照合する。
`--shuffle-sections` に対応したリンカーが必要になる。
1〜5の各 seed で両方式を再リンクする。前の実行ファイルと同じハッシュになる場合や、
診断結果が変わった場合は拒否する。5通りの各6対を独立の表に保存する。

```bash
RL="$ROOT/results/pick-new-early-layout"
as_layout() (
    cd "$X"
    PYTHONPATH="$X" taskset -c 0 python3 -B "$U/relink.py" "$YY" "$II" "$RL" "$@"
)
(cd "$X" && PYTHONPATH="$X" python3 -B "$U/test_relink.py")
as_layout build
as_layout collect
as_layout export --out "$OUT/relink"
```

## 実行ファイルのサイズ

GNU binutils の `size` と `nm` で、元の配置の `.text` と、
診断を切った192セル用の `read_revisit_at` の大きさをバイト単位で確認する。
同じコンパイラでもバージョンやオプションが変わると関数がインライン化されて
単独のシンボルが存在しないことがある。

```bash
for run in "$Y" "$I" "$YY" "$II"
do
    for side in ordered pick
    do
        echo "$run $side"
        size -A "$run/$side" | awk '$1 == ".text" {print $2}'
        nm -S -C -t d "$run/$side" | awk '/History, \(\)> as stm_spi::Attempt>::read_revisit_at$/ {print $2 + 0}'
    done
done
for side in ordered pick
do
    size -A "$Z/target/$side/release/stm-bench" | awk '$1 == ".text" {print $2}'
done
```

再リンクしたものはプログラム、方式、seed、シンボルのアドレスとサイズを表示する。
アドレスは実行ファイル上の値である。

```bash
for suite in pick sensitivity
do
    for side in ordered pick
    do
        for seed in 1 2 3 4 5
        do
            nm -S -C -t d "$RL/$seed-$suite/$side" |
                awk -v s="$suite" -v v="$side" -v n="$seed" \
                    '/History, \(\)> as stm_spi::Attempt>::read_revisit_at$/ {print s, v, n, $1+0, $2+0}'
        done
    done
done
```
