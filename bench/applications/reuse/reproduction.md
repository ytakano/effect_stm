# 既読版の自動利用を再現する

[結果](README.md) ｜ [事前に決めた条件](protocol.md) ｜ [保存データの検査値](data.sha256)

Bash でリポジトリのルートから実行する。計時は1組ずつ行い、ビルドや検査とも重ねない。
`results/` の実行ファイル、変換した操作列、アプリの実行記録は各自の作業用。
[保存した集計と対ごとの値](data/)の検査にはこれらを必要としない。
検査は Python 3 と Git を使い、後続の比較に使ったドライバを一時ディレクトリに復元する。

## 保存した結果を検査する

```bash
(cd bench/applications/reuse && sha256sum -c data.sha256)
python3 -B -m unittest discover -s bench/applications/reuse -t .
python3 -B bench/applications/reuse/confirm.py check bench/applications/reuse/data/confirm
python3 -B bench/applications/reuse/extra.py check bench/applications/reuse/data/extra
python3 -B bench/applications/reuse/short_layout.py check bench/applications/reuse/data/short-layout
python3 -B bench/applications/reuse/first_probe.py check bench/applications/reuse/data/first-probes
python3 -B bench/applications/reuse/figure.py --check
```

## 実験用ソースの準備

Stable Rust、Python 3、Git、tar、taskset、flock を用いる。
新しい作業ディレクトリに、2b導入後のリビジョンと[実験用の差分](experiment.patch)を重ねる。
生成済みの DSL と同じ SPI を使う。通常のワークスペースには適用しない。

```bash
set -eu
ROOT="$PWD"
U="$ROOT/bench/applications/reuse"
G="$ROOT/bench/applications/selection/graph"
T="$ROOT/target/reuse-new"
S="$T/source"
D="$ROOT/results/reuse-new"
SC="$ROOT/results/reuse-screen-new"
REV=fe755e9254117379533d88bfa51a15bb031aa9a5
export PYTHONDONTWRITEBYTECODE=1
mkdir -p "$ROOT/target" "$ROOT/results/applications"
mkdir "$T" "$S" "$D"
git archive "$REV" | tar -x -C "$S"
(cd "$S" && GIT_CEILING_DIRECTORIES="$T" git apply --no-index --whitespace=error - < "$U/experiment.patch")
(cd "$S" && PYTHONPATH="$S:$U" python3 -B -m unittest test_screen)
```

## 1ワーカーの計時

[前回の原版の採取と変換](../selection/graph/reproduction.md#ソースと記録を用意する)で
`encode.py` の出力までを使う。既存の出力があれば、そのディレクトリを `GI` に指定する。
新しく採取する場合は、GCC、glibc と STAMP のローカルリポジトリを用意する。

```bash
STAMP_REPO="${STAMP_REPO:-$ROOT/target/stamp-dev/original}"
GI="$D/graph/formats"
taskset -c 6 python3 -B "$G/capture.py" "$STAMP_REPO" "$D/graph"
taskset -c 6 python3 -B "$G/profile_access.py" "$D/graph" "$D/graph/tables"
taskset -c 6 python3 -B "$G/encode.py" "$D/graph" "$GI"
```

[ビルド処理](probe.py)は各構成用に独立した Cargo 出力先を用意して
`stm/macros,stm/explicit-layout,stm-backends/version64` と各機能を指定する。
[合成負荷](probe.rs)と[再生コード](../selection/graph/replay.rs)は rustc で最適化し、
後者では取り除いた二択の実験用フラグを偽とし、設定の報告に今回の構成名を加える。
シードを指定したときは LLD の `--shuffle-sections=.text.*` を使う。

```bash
taskset -c 4,6 python3 -B "$U/probe.py" build "$S" "$T/normal"
taskset -c 8,10 python3 -B "$U/probe.py" build "$S" "$T/layout17" --seed 17
taskset -c 12,14 python3 -B "$U/probe.py" build "$S" "$T/layout43" --seed 43
for layout in normal layout17 layout43
do
    flock -n "$ROOT/results/applications/.measurement.lock" \
        taskset -c 6 python3 -B "$U/measure.py" run "$T/$layout" "$GI" "$D/$layout"
    python3 -B "$U/measure.py" check "$D/$layout"
done
```

[計測と再検査](measure.py)で、1配置につき診断130行、計時1,300行、中央値130行を作る。
ビルド時に記録した各実行ファイル、測定用コード、前回の入力一覧と8本の入力のハッシュを照合する。
同じ方式の配置間で依存ライブラリが一致したかは次の手順で確認できる。

```bash
for mode in ordered always capacity prefix
do
    for dependency in 'libstm-*.rlib' 'libstm_spi-*.rlib' 'libstm_backends-*.rlib' 'libstm_macros-*.so'
    do
        for layout in normal layout17 layout43
        do
            sha256sum "$T/$layout/target-$mode/release/deps"/$dependency
        done | awk 'NR==1 {first=$1} $1!=first {exit 1} END {if(NR!=3) exit 1}'
    done
done
```

## 読取り中の検証を分けた追加実験

[追加差分](phase.patch)は実験用ソースと、このディレクトリにある1ワーカー用のコードに適用する。
それぞれの実験のドライバとそのハッシュが異なるため、別のディレクトリを使う。

```bash
PH="$T/phase"
PS="$PH/bench/applications/reuse"
mkdir "$PH"
git archive "$REV" | tar -x -C "$PH"
mkdir "$PS"
cp "$U"/{probe.py,measure.py,probe.rs,test_probe.py,test_measure.py} "$PS/"
(
    cd "$PH"
    export GIT_CEILING_DIRECTORIES="$T"
    git apply --no-index --whitespace=error - < "$U/experiment.patch"
    git apply --no-index --whitespace=error - < "$U/phase.patch"
    python3 -B -m unittest bench.applications.reuse.test_probe bench.applications.reuse.test_measure
)
taskset -c 2 python3 -B "$PS/probe.py" build "$PH" "$T/phase-normal"
taskset -c 4 python3 -B "$PS/probe.py" build "$PH" "$T/phase-layout17" --seed 17
taskset -c 6 python3 -B "$PS/probe.py" build "$PH" "$T/phase-layout43" --seed 43
for layout in normal layout17 layout43
do
    flock -n "$ROOT/results/applications/.measurement.lock" \
        taskset -c 6 python3 -B "$PS/measure.py" run "$T/phase-$layout" "$GI" "$D/phase/$layout"
    python3 -B "$PS/measure.py" check "$D/phase/$layout"
    python3 -B "$PS/measure.py" check "$U/data/phase/$layout"
done
```

計測をせず同梱データを再検査するときは、上の `git apply` までを実行し、
3配置について最後の `check "$U/data/phase/$layout"` だけを実行できる。
[測定設計](protocol.md#追加の切り分け)の追加3構成で使う機能は順に
`ss-read-phase`、`ss-reuse-match`、`ss-reuse-plain`。
事前の試作と同じ出力形式を使う。表の `reuse_min` は初版のしきい値で、追加3構成では参照しない。

## STAMP の単独診断

[診断用ドライバ](activity.py)は同じリビジョンと実験用の差分からさらに
[診断専用の差分](activity.patch)を適用する。GNU patch と Cargo を使う。
`CARGO_PROFILE_RELEASE_OPT_LEVEL=1` で計数ありの構成を作り、計時には使用しない。
各アプリの両入力に対してウォームアップ中の状態を捨て、1ワーカーで1周だけ実行する。
追加実験では `--phase` を使い、別の出力先に `phase.patch` の `crates/` 以下の部分も重ねる。
全要求の計数を回収し、アプリの完了と検査、入力、試行、再利用、再検証、ロック取得回数を照合する。

```bash
AD="$T/activity"
CARGO_BUILD_JOBS=2 python3 -B "$U/activity.py" "$AD" build
python3 -B "$U/activity.py" "$AD" run
python3 -B "$U/activity.py" "$AD" verify --out "$D/activity.csv"
PAD="$T/phase-activity"
CARGO_BUILD_JOBS=2 python3 -B "$U/activity.py" "$PAD" build --phase
python3 -B "$U/activity.py" "$PAD" run --phase
python3 -B "$U/activity.py" "$PAD" verify --phase --out "$D/phase/activity.csv"
```

## 合成の追試と別入力

同じビルドを使い、追加実験の比較を完了してから実行する。
[合成負荷の追試](confirm.py)では各配置の実行順をブロック単位で変える。
[6入力の追加再生](extra.py)では、以前の[操作数の表](../selection/graph/data/sensitivity.csv)
に記録されている SHA-256 に一致する元記録だけを使う。既に採取済みなら
`sensitivity.py` を省き、`prepare` の入力をその6ファイルのディレクトリに変更する。

```bash
python3 -B "$G/sensitivity.py" "$STAMP_REPO" "$D/other-traces"
python3 -B "$U/extra.py" prepare "$D/other-traces" "$T/extra-inputs"
taskset -c 6 python3 -B "$U/confirm.py" run \
    "$T/phase-normal" "$T/phase-layout17" "$T/phase-layout43" "$D/confirm" \
    --phase "$PH" --reference "$D/phase"
taskset -c 6 python3 -B "$U/extra.py" run \
    "$T/phase-normal" "$T/phase-layout17" "$T/phase-layout43" "$T/extra-inputs" "$D/extra" \
    --reference "$D/phase"
python3 -B "$U/confirm.py" check "$D/confirm" --reference "$D/phase"
python3 -B "$U/extra.py" check "$D/extra" --reference "$D/phase"
```

両ドライバは計時中にアプリ測定用のロックを取得する。
`--reference` で指定した追加実験の記録とビルドのハッシュが異なれば中止する。
省略時は同梱の追加実験を照合先に使う。

## STAMP の選別

前のセクションで作った `S` と `PH` を使う。初回の計時には
[Vacation のシード照合の修正](../selection/vacation.patch)も適用する。
STAMP の処理率と p99 の両方で、同じ入力とシードを比較する。
`GIT_CEILING_DIRECTORIES` は差分を適用するサブシェルのみに設定する。
ビルド情報にある Git のリビジョンは外側のチェックアウトに由来する。
実行したソースはアーカイブとソースのハッシュで確認する。

事前検査と計時には[既存の HX90 の設定](../reread/README.md)を用いる。
CPU 0 が制御、2〜14 の偶数番号がワーカー。両方の実験を同時には動かさない。
どちらも `build` で4組の実行ファイルを作り、`preflight` で各100件を検査する。
初回の `test_screen` は上記の準備手順で、追加実験用は以下で実施する。

```bash
export REUSE_ROOT="$ROOT"
(
    cd "$S"
    GIT_CEILING_DIRECTORIES="$T" git apply --no-index --whitespace=error - < "$G/../vacation.patch"
)
(
    cd "$PH"
    cp "$U"/{screen.py,test_screen.py} "$PS/"
    export GIT_CEILING_DIRECTORIES="$T"
    git apply --no-index --whitespace=error - < "$G/../vacation.patch"
    git apply --no-index --whitespace=error - < "$U/phase-screen.patch"
    PYTHONPATH="$PH" python3 -B -m unittest bench.applications.reuse.test_screen
)
PC="$ROOT/results/reuse-phase-screen-new"
screen_initial() (
    cd "$S"
    PYTHONPATH="$S" taskset -c 0 python3 -B "$U/screen.py" "$SC" "$@"
)
screen_phase() (
    cd "$PH"
    PYTHONPATH="$PH" taskset -c 0 python3 -B -m bench.applications.reuse.screen "$PC" "$@"
)
screen_initial build
screen_initial preflight
for stage in vacation main guard
do
    for mode in ordered-aa always capacity prefix
    do
        screen_initial quick "$mode" "$stage" "$stage-$mode"
    done
done
```

最初の試行では、Vacation もシードに依存することを照合処理が考慮しておらず、
シードが変わった時点で対照の記録を中止した。
当該ディレクトリは未完了のまま保存し、シード別の入力照合を有効にした。
実行ファイルとビルド時の記録は同じものを使い、事前検査から新しい出力先でやり直した。
先に完了していた主条件の4比較も[別の表](data/preliminary/)に残し、再実行した主条件とは混ぜていない。

### 初回の追試

以下は保存結果に対応する12対の一覧。短い取引5条件では
同じ2b同士でも処理率や p99 に差が出たため、全構成を再確認した。
再計測で別の条件が[再確認の対象](protocol.md#進める条件)になった場合は同じ要領で追加する。
再確認用の出力先は6対の結果と別にする。

```bash
short_cases=(
    --only short:hot-inc:-:ss-grouped:1
    --only short:private-inc:-:ss-grouped:1
    --only short:private-inc:-:ss-grouped:7
    --only short:read8:-:ss-grouped:1
    --only short:read8:-:ss-grouped:7
)
screen_initial quick always vacation retry-vacation-always --pairs 12
screen_initial quick capacity vacation retry-vacation-capacity --pairs 12
screen_initial quick ordered-aa vacation retry-vacation-ordered-aa --pairs 12
screen_initial quick prefix vacation retry-vacation-prefix --pairs 12
screen_initial quick always guard retry-guard-always --pairs 12 "${short_cases[@]}"
screen_initial quick capacity guard retry-guard-capacity --pairs 12 "${short_cases[@]}"
screen_initial quick ordered-aa guard retry-guard-ordered-aa --pairs 12 "${short_cases[@]}" \
    --only stamp:kmeans:0:ss:3 \
    --only stamp:labyrinth:0:ss-grouped:3
screen_initial quick prefix guard retry-guard-prefix --pairs 12 "${short_cases[@]}" \
    --only stamp:kmeans:0:ss:3 \
    --only stamp:labyrinth:0:ss-grouped:3
screen_initial export \
    main-ordered-aa main-always main-capacity \
    main-prefix vacation-ordered-aa vacation-always \
    vacation-capacity vacation-prefix guard-ordered-aa \
    guard-always guard-capacity guard-prefix \
    retry-vacation-always retry-vacation-capacity retry-vacation-ordered-aa \
    retry-vacation-prefix retry-guard-always retry-guard-capacity \
    retry-guard-ordered-aa retry-guard-prefix \
    --out "$D/screen"
python3 -B "$U/timing.py" "$SC" "$D/screen" "$D/screen/timing.csv"
```

### 追加実験の選別

追加実験では phase、matched、plain を各々その実験の2bと比較する。
主条件と Vacation ではさらに phase と matched を直接比べる。
再確認に使う比較は、計測した全ブロックを `export` に渡して得られる
`decisions.csv` の `recheck` と、対照の逆側の振れ、事前に指定した比較から決める。

```bash
screen_phase build
screen_phase preflight
for stage in main vacation guard
do
    for mode in ordered-aa phase matched plain
    do
        screen_phase quick "$mode" "$stage" "$stage-$mode"
    done
done
screen_phase quick phase-matched main main-phase-matched
screen_phase quick phase-matched vacation vacation-phase-matched
```

追加実験で行った12対の再測定と集計は次のとおり。上で定義した `short_cases` を使う。

```bash
screen_phase quick matched vacation retry-vacation-matched --pairs 12
screen_phase quick ordered-aa vacation retry-vacation-ordered-aa --pairs 12
screen_phase quick phase vacation retry-vacation-phase --pairs 12
screen_phase quick phase-matched vacation retry-vacation-phase-matched --pairs 12
screen_phase quick matched main retry-main-matched --pairs 12
screen_phase quick ordered-aa main retry-main-ordered-aa --pairs 12
screen_phase quick phase main retry-main-phase --pairs 12
screen_phase quick phase-matched main retry-main-phase-matched --pairs 12
screen_phase quick matched guard retry-guard-matched --pairs 12 "${short_cases[@]}"
screen_phase quick ordered-aa guard retry-guard-ordered-aa --pairs 12 "${short_cases[@]}"
screen_phase quick phase guard retry-guard-phase --pairs 12 "${short_cases[@]}"
screen_phase quick plain guard retry-guard-plain --pairs 12 "${short_cases[@]}"
screen_phase export \
    main-ordered-aa main-phase main-matched \
    main-plain vacation-ordered-aa vacation-phase \
    vacation-matched vacation-plain guard-ordered-aa \
    guard-phase guard-matched guard-plain \
    main-phase-matched vacation-phase-matched retry-vacation-matched \
    retry-vacation-ordered-aa retry-vacation-phase retry-vacation-phase-matched \
    retry-main-matched retry-main-ordered-aa retry-main-phase \
    retry-main-phase-matched retry-guard-matched retry-guard-ordered-aa \
    retry-guard-phase retry-guard-plain \
    --out "$D/phase/screen"
python3 -B "$U/timing.py" "$PC" "$D/phase/screen" "$D/phase/screen/timing.csv"
```

出力表の `speed` は右の処理率を左の処理率で割った値。
`p99` は右の時間を左の時間で割った値で、1未満なら短縮を表す。
`success` と `limit` はそれぞれ割合の差。100倍するとパーセントポイントになる。
`timing.csv` の周回時間は[追加集計](protocol.md#stamp-の追加確認)の定義に従う。

## 選別後の確認

[全条件用の差分](matrix.patch)を追加の計測用ソースに適用する。Rust の変更はない。
初回の選別と同一の実行ファイルを用い、選別の対と追加の対は別々の出力先で管理する。
再ビルドはせず、実行前の動作検査は全て実施し直す。

```bash
MAT="$T/phase-matrix"
MC="$ROOT/results/reuse-matrix-new"
mkdir "$MAT" "$MC"
(cd "$PH" && tar -cf - --exclude=target .) | tar -xf - -C "$MAT"
cp -a "$PC/bin" "$PC/source.json" "$PC/source.tar.gz" "$MC/"
(
    cd "$MAT"
    GIT_CEILING_DIRECTORIES="$T" git apply --no-index --whitespace=error - < "$U/matrix.patch"
    PYTHONPATH="$MAT" python3 -B -m unittest bench.applications.reuse.test_screen
)
matrix_run() (
    cd "$MAT"
    PYTHONPATH="$MAT" taskset -c 0 python3 -B -m bench.applications.reuse.screen "$MC" "$@"
)
matrix_run preflight
matrix_run quick ordered-aa matrix-short short-ordered-aa --pairs 12
matrix_run quick matched matrix-short short-matched --pairs 12
matrix_run export short-ordered-aa short-matched --out "$D/matrix-short"
```

セル別の hot-inc と版共有の private-inc で目安を外れたため、短い12条件を独立に測り直した。
同じ4構成で実行直前の検査を共有し、比較を実行する順を逆にした。
[初回の表](data/matrix/)と[再測定の表](data/matrix-repeat/)は別に検査する。

```bash
matrix_run quick matched matrix-short recheck-matched --pairs 12
matrix_run quick ordered-aa matrix-short recheck-ordered-aa --pairs 12
matrix_run export recheck-ordered-aa recheck-matched --out "$D/matrix-repeat"
```

## 単一ワーカーの配置を変える

先にビルドした追加実験用のソース `PH` と出力先 `PC` を使う。
最終リンク時に同じ引数とオブジェクトを使い、指定した2シードで関数配置を変える。
この手順では Python 3.11 以降、cc と Rust の同梱 LLD が必要。
リンクするオブジェクトの検査値と、生成したバイナリの検査値を保存する。

```bash
SL="$T/short-layout"
mkdir "$SL"
cat > "$SL/cc" <<'PY'
#!/usr/bin/env python3
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys

args = sys.argv[1:]
if "-o" not in args:
    os.execvp("cc", ["cc", *args])
out = args.index("-o") + 1
if not Path(args[out]).name.startswith("ss_search"):
    os.execvp("cc", ["cc", *args])
if "-fuse-ld=lld" not in args or not any(x.endswith(".o") for x in args):
    raise SystemExit("expected object files and LLD")
base = Path(__file__).resolve().parent
def digest(path):
    with Path(path).open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()

objects = [s for s in args if s.endswith(".o")]
inputs = [digest(s) for s in objects]
variant = os.environ["REUSE_VARIANT"]
linked = {}
for seed in (17, 43):
    target = base / f"layout{seed}" / "bin" / variant / "ss_search"
    target.parent.mkdir(parents=True)
    command = args.copy()
    command[out] = str(target)
    subprocess.run(["cc", *command, f"-Wl,--shuffle-sections=.text.*={seed}"], check=True)
    linked[f"layout{seed}"] = digest(target)
subprocess.run(["cc", *args], check=True)
linked["normal"] = digest(args[out])
if inputs != [digest(s) for s in objects]:
    raise SystemExit("changed linker input")
record = dict(variant=variant, objects=inputs, linked=linked)
(base / f"{variant}.json").write_text(json.dumps(record, indent=2) + "\n")
PY
chmod 755 "$SL/cc"
(
    cd "$PH"
    for variant in ordered phase matched
    do
        case "$variant" in
            ordered) feature=ss-ordered ;;
            phase) feature=ss-read-phase ;;
            matched) feature=ss-reuse-match ;;
        esac
        target="target/${PC##*/}/$variant"
        mkdir -p "$SL/original/bin/$variant" "$SL/normal/bin/$variant"
        cp "$PC/bin/$variant/ss_search" "$SL/original/bin/$variant/"
        REUSE_VARIANT="$variant" taskset -c 2 cargo +stable rustc --release --locked -p stm-bench \
            --target-dir "$target" --features "explicit-layout,version-groups,stm-backends/$feature" \
            --example ss_search -- -C linker="$SL/cc"
        cp "$target/release/examples/ss_search" "$SL/normal/bin/$variant/"
    done
)
for variant in ordered phase matched
do
    cmp "$SL/original/bin/$variant/ss_search" "$SL/normal/bin/$variant/ss_search"
done
(
    cd "$PH"
    PYTHONPATH="$PH:$U" python3 -B -m unittest test_short_layout
    PYTHONPATH="$PH" taskset -c 0 python3 -B "$U/short_layout.py" run "$SL" "$D/short-layout"
)
cp "$SL"/{ordered,phase,matched}.json "$D/short-layout/"
python3 -B "$U/short_layout.py" check "$D/short-layout"
```

[追加診断](short_layout.py)では正常に完了した4実行を一組にする。
生記録 `raw.jsonl` は手元に保存し、保存した CSV と検査値だけでも再計算できる。
[配置の確認方法](verification.md#短い取引の命令列)の `PC` を
`$SL/normal`、`$SL/layout17`、`$SL/layout43` に差し替えるときは3構成から
選ぶため、ループの対象から `plain` を除く。

## ログが空のときの追加案

[バックエンドの変更](first.patch)と[短い取引の比較用の変更](first-layout.patch)を、
追加実験の選別に使った `PH` の複製に適用する。機能名は matched と同じなので、
バイナリを分けて保存する。2bと matched は先の計測と同一の実行ファイルを使う。
この2方式の各配置のハッシュは先の記録と、first は追加リンク時の記録と照合する。

```bash
FS="$T/first-source"
FSP="$FS/bench/applications/reuse"
FX="$T/first-short"
FB="$T/first-probes"
mkdir "$FS" "$FX" "$FX/first"
(cd "$PH" && tar -cf - --exclude=target .) | tar -xf - -C "$FS"
cp "$U"/{short_layout.py,test_short_layout.py} "$FSP/"
(
    cd "$FS"
    export GIT_CEILING_DIRECTORIES="$T"
    git apply --no-index --whitespace=error - < "$U/first.patch"
    git apply --no-index --whitespace=error - < "$U/first-layout.patch"
    PYTHONPATH="$FS:$FSP:$U" python3 -B -m unittest test_short_layout
    cargo +stable test --locked -p stm-backends --no-default-features \
        --features ss-reuse-match,version32,version64 --lib
)
cp -a "$SL"/{original,normal,layout17,layout43} "$FX/"
cp "$SL/cc" "$FX/first/"
(
    SL="$FX/first"
    cd "$FS"
    variant=matched
    target=target/short-first
    flags=explicit-layout,version-groups,stm-backends/ss-reuse-match
    mkdir -p "$SL/original/bin/$variant" "$SL/normal/bin/$variant"
    taskset -c 10 cargo +stable build --release --locked -p stm-bench --target-dir "$target" \
        --features "$flags" --example ss_search
    cp "$target/release/examples/ss_search" "$SL/original/bin/$variant/"
    REUSE_VARIANT="$variant" taskset -c 10 cargo +stable rustc --release --locked -p stm-bench \
        --target-dir "$target" --features "$flags" --example ss_search -- -C linker="$SL/cc"
    cp "$target/release/examples/ss_search" "$SL/normal/bin/$variant/"
    cmp "$SL/original/bin/$variant/ss_search" "$SL/normal/bin/$variant/ss_search"
)
taskset -c 0,10 python3 -B "$U/first_probe.py" build "$FS" "$FB" --reference "$D/phase"
```

[比較用ドライバ](first_probe.py)は実験用の `ss_stm.rs` の検査値を固定する。
全配置で旧方式のバイナリが first として使われていないことも確認する。
計時の前後でソース、バイナリ、入力の組を照合する。全ての計時で診断用の収集を無効にする。

```bash
python3 -B - "$U" "$FX" "$FS" "$D" <<'PY'
from pathlib import Path
from hashlib import sha256
import json,sys
u,fx,fs,v=map(Path,sys.argv[1:])
h=lambda p: sha256(p.read_bytes()).hexdigest()
old=json.loads((v/'short-layout/provenance.json').read_bytes())['binaries']
new=json.loads((fx/'first/matched.json').read_bytes())
assert len(new['objects']) and new['variant']=='matched'
assert set(new['linked'])=={'normal','layout17','layout43'}
assert len(set(new['linked'].values()))==3
assert {d for layout in old.values() for d in layout.values()}.isdisjoint(set(new['linked'].values()))
for name,variants in old.items():
 for key in ('ordered','matched'):
  assert h(fx/name/'bin'/key/'ss_search')==variants[key]
 assert h(fx/'first'/name/'bin/matched/ss_search')==new['linked']['normal' if name=='original' else name]
print('All 12 short binaries matched. No reuse of a previous binary as first.')
identity = dict(backend=h(fs/'crates/stm-backends/src/ss_stm.rs'), patch=h(u/'first.patch'),
                driver=h(fs/'bench/applications/reuse/short_layout.py'),driver_patch=h(u/'first-layout.patch'),
                link=h(fx/'first/matched.json'))
print(identity)
(v/'first-source.json').write_text(json.dumps(identity,indent=2)+'\n')
PY
(
    cd "$FS"
    PYTHONPATH="$FS:$U" taskset -c 0 python3 -B "$FSP/short_layout.py" run "$FX" "$D/first"
)
cp "$FX/first/matched.json" "$D/first/"
cp "$D/first-source.json" "$D/first/source.json"
PYTHONPATH="$U:$ROOT" python3 -B "$FSP/short_layout.py" check "$D/first"
taskset -c 6 python3 -B "$U/first_probe.py" run "$FS" "$FB" \
    "$T/phase-normal" "$T/phase-layout17" "$T/phase-layout43" "$GI" "$D/first-probes" \
    --reference "$D/phase"
python3 -B "$U/first_probe.py" check "$D/first-probes" --reference "$D/phase"
```

短い取引は `$D/first`、DSL と操作列は `$D/first-probes` に保存する。
後者の `speed` と `matched_speed` はそれぞれ2bと matched に対する速度比。
どちらも同一ブロックで測った基準の処理時間を、比較する方式の処理時間で割る。

容量を大きくした8回の初読で低下があったため、同じ実行ファイルを別の出力先で再確認した。

```bash
taskset -c 6 python3 -B "$U/first_probe.py" run "$FS" "$FB" \
    "$T/phase-normal" "$T/phase-layout17" "$T/phase-layout43" "$GI" "$D/first-repeat" \
    --reference "$D/phase"
python3 -B "$U/first_probe.py" check "$D/first-repeat" --reference "$D/phase"
```

## 単一読取りの静的選択

[単一読取りを選ぶ差分](single.patch)は first からの変更を記録している。
通常読取りから空ログの判定を外し、ヒントを渡す呼出しに移す。
短い取引と合成・再生のドライバもそれぞれ別のディレクトリに用意する。
[合成と再生のドライバの差分](single-probes.patch)を適用するのは、
手元の `U` からコピーした2ファイル。変更した本番コード6ファイルの検査値を固定する。

```bash
SO="$T/single-source"
SOP="$SO/bench/applications/reuse"
SDB="$T/single-drivers"
SDP="$SDB/bench/applications/reuse"
SX="$T/single-short"
SB="$T/single-probes"
mkdir "$SO" "$SX" "$SX/single"
mkdir -p "$SDP"
(cd "$FS" && tar -cf - --exclude=target .) | tar -xf - -C "$SO"
(
    cd "$SO"
    export GIT_CEILING_DIRECTORIES="$T"
    git apply --no-index --whitespace=error - < "$U/single.patch"
    git apply --no-index --whitespace=error - < "$U/single-layout.patch"
    PYTHONPATH="$SO:$SOP:$U" python3 -B -m unittest test_short_layout
    cargo +stable test --locked -p stm-compiler --lib
    cargo +stable test --locked -p stm-backends --no-default-features \
        --features ss-reuse-match,version32,version64 --lib
)
cp "$U"/{first_probe.py,test_first_probe.py} "$SDP/"
(cd "$SDB" && GIT_CEILING_DIRECTORIES="$T" git apply --no-index --whitespace=error - < "$U/single-probes.patch")
PYTHONPATH="$U:$ROOT" python3 -B "$SDP/test_first_probe.py"
cp -a "$SL"/{original,normal,layout17,layout43} "$SX/"
cp "$SL/cc" "$SX/single/"
(
    SL="$SX/single"
    cd "$SO"
    variant=matched
    target=target/short-single
    flags=explicit-layout,version-groups,stm-backends/ss-reuse-match
    mkdir -p "$SL/original/bin/$variant" "$SL/normal/bin/$variant"
    taskset -c 10 cargo +stable build --release --locked -p stm-bench --target-dir "$target" \
        --features "$flags" --example ss_search
    cp "$target/release/examples/ss_search" "$SL/original/bin/$variant/"
    REUSE_VARIANT="$variant" taskset -c 10 cargo +stable rustc --release --locked -p stm-bench \
        --target-dir "$target" --features "$flags" --example ss_search -- -C linker="$SL/cc"
    cp "$target/release/examples/ss_search" "$SL/normal/bin/$variant/"
    cmp "$SL/original/bin/$variant/ss_search" "$SL/normal/bin/$variant/ss_search"
)
PYTHONPATH="$U:$ROOT" taskset -c 2,4 python3 -B "$SDP/first_probe.py" build \
    "$SO" "$SB" --reference "$D/phase"
```

[短い取引のドライバの差分](single-layout.patch)は比較する追加案とビルドのパスを
`single` に変更する。事前に2bと matched の実行ファイルに変更がなく、first と single が
異なるビルドであることを確認する。

```bash
python3 -B - "$SB" "$D" <<'PY'
from pathlib import Path
import json,sys
base,out=map(Path,sys.argv[1:])
info=json.loads((base/"normal/build.json").read_bytes())
(out/"single-prod.json").write_text(json.dumps(info["production"],indent=2)+"\n")
PY
python3 -B - "$U" "$SX" "$SO" "$D" <<'PY'
from pathlib import Path
from hashlib import sha256
import json,sys
u,fx,fs,v=map(Path,sys.argv[1:])
h=lambda p: sha256(p.read_bytes()).hexdigest()
old=json.loads((v/'short-layout/provenance.json').read_bytes())['binaries']
new=json.loads((fx/'single/matched.json').read_bytes())
assert len(new['objects']) and new['variant']=='matched'
assert set(new['linked'])=={'normal','layout17','layout43'}
assert len(set(new['linked'].values()))==3
assert {d for layout in old.values() for d in layout.values()}.isdisjoint(set(new['linked'].values()))
prev=json.loads((v/'first/matched.json').read_bytes())
assert set(prev['linked'].values()).isdisjoint(new['linked'].values())
for name,variants in old.items():
 for key in ('ordered','matched'):
  assert h(fx/name/'bin'/key/'ss_search')==variants[key]
 assert h(fx/'single'/name/'bin/matched/ss_search')==new['linked']['normal' if name=='original' else name]
print('All 12 short binaries matched. No reuse of a previous binary as single.')
identity = dict(backend=h(fs/'crates/stm-backends/src/ss_stm.rs'), patch=h(u/'single.patch'),
                driver=h(fs/'bench/applications/reuse/short_layout.py'),driver_patch=h(u/'single-layout.patch'),
                production=json.loads((v/'single-prod.json').read_bytes()), probe_patch=h(u/'single-probes.patch'),link=h(fx/'single/matched.json'))
assert all(h(fs/k)==value for k,value in identity["production"].items())
print(identity["backend"])
(v/'single-source.json').write_text(json.dumps(identity,indent=2)+'\n')
PY
(
    cd "$SO"
    PYTHONPATH="$SO:$U" taskset -c 0 python3 -B "$SOP/short_layout.py" run "$SX" "$D/single"
)
cp "$SX/single/matched.json" "$D/single/"
cp "$D/single-source.json" "$D/single/source.json"
PYTHONPATH="$U:$ROOT" python3 -B "$SOP/short_layout.py" check "$D/single"
(
    export PYTHONPATH="$U:$ROOT"
    taskset -c 6 python3 -B "$SDP/first_probe.py" run "$SO" "$SB" \
        "$T/phase-normal" "$T/phase-layout17" "$T/phase-layout43" "$GI" "$D/single-probes" \
        --reference "$D/phase"
    python3 -B "$SDP/first_probe.py" check "$D/single-probes" --reference "$D/phase"
)
```

仮書込みを挟む条件などで matched 比の低下があったため、全26条件の8ブロックを再測定した。

```bash
(
    export PYTHONPATH="$U:$ROOT"
    taskset -c 6 python3 -B "$SDP/first_probe.py" run "$SO" "$SB" \
        "$T/phase-normal" "$T/phase-layout17" "$T/phase-layout43" "$GI" "$D/single-repeat" \
        --reference "$D/phase"
    python3 -B "$SDP/first_probe.py" check "$D/single-repeat" --reference "$D/phase"
)
```

## 静的選択の短時間選別

静的選択のある同じソースから、対照を含む4つの構成をビルドする。
この実験の `matched` が single である。短い更新の単独比較に使用したものとバイナリを照合する。
主条件、Vacation と過去の回帰条件で、同じ2b同士と2b対 single を各6対測る。
12対はブロックを別に作り、最初の6対と区別する。

```bash
SFC="$ROOT/results/reuse-single-screen-new"
screen_single() (
    cd "$SO"
    PYTHONPATH="$SO" taskset -c 0 python3 -B -m bench.applications.reuse.screen "$SFC" "$@"
)
screen_single build
screen_single preflight
cmp "$SFC/bin/matched/ss_search" "$SX/single/normal/bin/matched/ss_search"
for stage in main vacation guard;do
  for name in ordered-aa matched;do
    screen_single quick "$name" "$stage" "$stage-$name"
  done
done
screen_single export main-ordered-aa main-matched vacation-ordered-aa vacation-matched guard-ordered-aa guard-matched --out "$D/single-six"
short_cases=(
    --only short:hot-inc:-:ss-grouped:1
    --only short:private-inc:-:ss-grouped:1
    --only short:private-inc:-:ss-grouped:7
    --only short:read8:-:ss-grouped:1
    --only short:read8:-:ss-grouped:7
)
for stage in main vacation; do
  for name in matched ordered-aa; do
    screen_single quick "$name" "$stage" "retry-$stage-$name" --pairs 12
  done
done
for name in matched ordered-aa;do
  screen_single quick "$name" guard "retry-guard-$name" --pairs 12 "${short_cases[@]}"
done
screen_single export main-ordered-aa main-matched vacation-ordered-aa vacation-matched guard-ordered-aa guard-matched \
    retry-main-matched retry-main-ordered-aa retry-vacation-matched retry-vacation-ordered-aa \
    retry-guard-matched retry-guard-ordered-aa --out "$D/single/screen"
python3 -B "$U/timing.py" "$SFC" "$D/single/screen" "$D/single/screen/timing.csv"
```

### 同じ4構成での短い取引の確認

```bash
SMA="$T/single-matrix"
SMC="$ROOT/results/reuse-single-matrix-new"
mkdir "$SMA"
(cd "$SO" && tar -cf - --exclude=target .) | tar -xf - -C "$SMA"
(
    cd "$SMA"
    GIT_CEILING_DIRECTORIES="$T" git apply --no-index --whitespace=error - < "$U/matrix.patch"
    PYTHONPATH="$SMA" python3 -B -m unittest bench.applications.reuse.test_screen
)
matrix_single() (
    cd "$SMA"
    PYTHONPATH="$SMA" taskset -c 0 python3 -B -m bench.applications.reuse.screen "$SMC" "$@"
)
mkdir "$SMC"
cp -a "$SFC/bin" "$SFC/source.json" "$SFC/source.tar.gz" "$SMC/"
matrix_single preflight
matrix_single quick ordered-aa matrix-short short-ordered-aa --pairs 12
matrix_single quick matched matrix-short short-matched --pairs 12
matrix_single export short-ordered-aa short-matched --out "$D/single/matrix"
```

判定の再現性を確かめるため、同じ12条件を順序を入れ替えて測定した。

```bash
matrix_single quick matched matrix-short recheck-matched --pairs 12
matrix_single quick ordered-aa matrix-short recheck-ordered-aa --pairs 12
matrix_single export recheck-ordered-aa recheck-matched --out "$D/single/matrix-repeat"
```

### コンパイラ変更前後の2bと single

[比較する3方式を切り替える差分](cross.patch)を、静的選択の短い取引に使ったドライバに重ねる。
実験中に収集した `ordered` と `matched` の検査値を使って、通常配置と配置17、43の全てを確認する。
旧2bの元のバイナリと通常の再リンク品、各配置を変えたバイナリはそのまま使う。

```bash
CR="$T/cross-drivers"
CRP="$CR/bench/applications/reuse"
mkdir -p "$CRP"
cp "$SOP"/{short_layout.py,test_short_layout.py} "$CRP/"
(cd "$CR" && GIT_CEILING_DIRECTORIES="$T" git apply --no-index --whitespace=error - < "$U/cross.patch")
(cd "$SO" && PYTHONPATH="$SO:$U" taskset -c 0 python3 -B "$CRP/test_short_layout.py")
(
    cd "$SO"
    link="$SX/generated"
    mkdir "$link"
    cp "$SL/cc" "$link/cc"
    variant=ordered
    target="target/${SFC##*/}/$variant"
    mkdir -p "$link/original/bin/$variant" "$link/normal/bin/$variant"
    cp "$SFC/bin/$variant/ss_search" "$link/original/bin/$variant/"
    REUSE_VARIANT="$variant" taskset -c 2 cargo +stable rustc --release --locked -p stm-bench \
        --target-dir "$target" --features "explicit-layout,version-groups,stm-backends/ss-ordered" \
        --example ss_search -- -C linker="$link/cc"
    cp "$target/release/examples/ss_search" "$link/normal/bin/$variant/"
    cmp "$link/original/bin/$variant/ss_search" "$link/normal/bin/$variant/ss_search"
)
cmp "$SX/single/normal/bin/matched/ss_search" "$SFC/bin/matched/ss_search"
python3 -B - "$D" "$SX" "$SFC" <<'PY'
from pathlib import Path
from hashlib import sha256
import json,sys
d,x,s=map(Path,sys.argv[1:])
read=lambda p:json.loads(p.read_bytes())
digest=lambda p:sha256(p.read_bytes()).hexdigest()
builds={'ordered': read(d/'short-layout/ordered.json'), 'generated':read(x/'generated/ordered.json'), 'single':read(d/'single/matched.json')}
allhash=[]
for name,record in builds.items():
 sub=x if name=='ordered' else x/name
 variant=record['variant']
 assert set(record['linked'])=={'normal','layout17','layout43'}
 for layout,h in record['linked'].items():
  assert h==digest(sub/layout/'bin'/variant/'ss_search')
  allhash.append(h)
 assert record['linked']['normal']==digest(sub/'original/bin'/variant/'ss_search')
 if name!='ordered':
  assert record['linked']['normal']==digest(s/'bin'/variant/'ss_search')
assert len(set(allhash))==9
print('Verified three variants on all layouts before timing.')
PY
for engine in ss-grouped ss;do
    (cd "$SO" && PYTHONPATH="$SO:$U" taskset -c 0 python3 -B "$CRP/short_layout.py" run \
        "$SX" "$D/single/$engine" --engine "$engine")
    PYTHONPATH="$U:$ROOT" python3 -B "$CRP/short_layout.py" check "$D/single/$engine" --engine "$engine"
done
cp "$SX/generated/ordered.json" "$D/single/generated.json"
```

両方の方式で同じ実行ファイルを使い、版共有、セル別の順に独立に測った。
CSV は方式ごとに分けて保存し、`provenance.json` の `settings.engine` と対応させる。
2つの方式をまたいで同じブロックとして比を計算しない。

### 同じファイル内容の2組の計測

[独立の4実行を選ぶ差分](copies.patch)を上の比較用ドライバに適用する。
選別と短い取引の12条件で使った両ディレクトリをそのまま参照する。
記録したハッシュと同じバイト列で、別々のファイルであることを起動前と完了後に確認する。
出力ディレクトリに使う `DC` はまだ存在しない場所を指定する。

```bash
DR="$T/copy-drivers"
DRP="$DR/bench/applications/reuse"
DC="$D/single/copies"
mkdir -p "$DRP"
cp "$CRP"/{short_layout.py,test_short_layout.py} "$DRP/"
(cd "$DR" && GIT_CEILING_DIRECTORIES="$T" git apply --no-index --whitespace=error - < "$U/copies.patch")
(cd "$SO" && PYTHONPATH="$SO:$U" taskset -c 0 python3 -B "$DRP/test_short_layout.py")
python3 -B - "$D" "$SFC" "$SMC" <<'PY'
from pathlib import Path
import csv,sys,hashlib
d, s, m = map(Path,sys.argv[1:])
stats=set()
lengths=set()
for name,root in (("screen", s), ("matrix", m)):
 records={r["variant"]:r for r in csv.DictReader((d/"single"/name/"binaries.csv").open())}
 for kind in ("matched","ordered"):
  path=(root/"bin"/kind/"ss_search").resolve()
  info=path.stat()
  stats.add((info.st_dev,info.st_ino))
  lengths.add(len(bytes(path)))
  assert records[kind]["short"]==hashlib.sha256(path.read_bytes()).hexdigest()
assert len(lengths)==1 and len(stats)==4
print("Four separate copies have equal path lengths and match the two original study records.")
PY
copy_identities() {
python3 -B - "$SFC" "$SMC" "$DC" "$T/copy-files.json" <<'PY'
import sys,hashlib,json
from pathlib import Path
s,m,out,saved=map(Path,sys.argv[1:])
slots={}
for label,root in (("screen",s),("matrix",m)):
 for variant,binary in (("ordered","ordered"),("single","matched")):
  path=(root/"bin"/binary/"ss_search").resolve()
  tag=label+"-"+variant
  st=path.stat()
  slots[tag]=dict(device=st.st_dev, inode=st.st_ino, path_bytes=len(bytes(path)),
                  sha256=hashlib.sha256(path.read_bytes()).hexdigest())
if not saved.exists():
 assert not out.exists()
 saved.write_text(json.dumps(slots,indent=2)+"\n")
else:
 assert json.loads(saved.read_bytes())==slots
 for engine in ("ss-grouped","ss"):
  record=json.loads((out/engine/"provenance.json").read_bytes())
  assert record["settings"]["engine"]==engine and record["binaries"]==slots
 print("All eight study-to-file labels cross-checked.")
PY
}
copy_identities
for engine in ss-grouped ss;do
    (cd "$SO" && PYTHONPATH="$SO:$U" taskset -c 0 python3 -B "$DRP/short_layout.py" run \
        "$SFC" "$SMC" "$DC/$engine" --engine "$engine")
    PYTHONPATH="$U:$ROOT" python3 -B "$DRP/short_layout.py" check "$DC/$engine" --engine "$engine"
done
copy_identities
cp "$T/copy-files.json" "$DC/files.json"
```

### 事前に新しく作った8組

16ファイルを全て測定前に作り、2組ずつ計測する。コピーには GNU coreutils の `cp` を使う。
`screen` と `matrix` は各回の前と後の組を表す。同じバイナリ2組での診断と同じ
集計コードを使う。速度比は左と右のファイルがどの組かを揃えてから集計する。

```bash
EXC="$T/new-copies"
EXD="$D/single/new-copies"
mkdir "$EXC" "$EXD"
for number in 0 1 2 3 4 5 6 7; do
    dest="$EXC/set-$number/bin"
    mkdir -p "$dest/ordered" "$dest/matched"
    order=(ordered matched)
    if ((number % 2)); then order=(matched ordered); fi
    for name in "${order[@]}"; do
        cp --reflink=never "$SFC/bin/$name/ss_search" "$dest/$name/"
        cmp "$SFC/bin/$name/ss_search" "$dest/$name/ss_search"
    done
done
python3 -B - "$EXC" <<'PY'
from pathlib import Path
from hashlib import sha256
import sys,json
d=Path(sys.argv[1])
files={}
for i in range(8):
 for label,v in (("ordered","ordered"),("single","matched")):
  p=(d/f"set-{i}/bin"/v/"ss_search").resolve()
  s=p.stat()
  files[f"{i}-{label}"]=dict(device=s.st_dev,inode=s.st_ino,path_bytes=len(bytes(p)),sha256=sha256(p.read_bytes()).hexdigest())
assert len({(s["device"],s["inode"]) for s in files.values()})==16
assert len({s["path_bytes"] for s in files.values()})==1
(d/"files.json").write_text(json.dumps(files,indent=2)+"\n")
PY
cp "$EXC/files.json" "$EXD/"
for i in 0 1 2 3; do
    first="$EXC/set-$((2*i))"
    second="$EXC/set-$((2*i+1))"
    order=(ss-grouped ss)
    if ((i % 2)); then order=(ss ss-grouped); fi
    for engine in "${order[@]}"; do
        echo "$i" "$engine";date -u
        (cd "$SO" && REUSE_ROOT="$ROOT" PYTHONPATH="$SO:$U" taskset -c 0 python3 -B "$DRP/short_layout.py" run \
            "$first" "$second" "$EXD/$i/$engine" --engine "$engine")
        PYTHONPATH="$U:$ROOT" python3 -B "$DRP/short_layout.py" check "$EXD/$i/$engine" --engine "$engine"
    done
done
date -u
python3 -B - "$EXD" "$EXC" "$SFC" <<'PY'
from pathlib import Path
import json,sys,hashlib
out,d,root=map(Path,sys.argv[1:])
slots=json.loads((d/"files.json").read_bytes())
read=lambda p: hashlib.sha256(p.read_bytes()).hexdigest()
assert json.loads((out/"files.json").read_bytes())==slots
for i in range(4):
 expected={}
 for index,role in enumerate(("screen","matrix"), start=2*i):
  for label,v in (("ordered","ordered"),("single","matched")):
   p=(d/f"set-{index}/bin"/v/"ss_search").resolve()
   s=p.stat()
   slot=slots[f"{index}-{label}"]
   assert slot==dict(device=s.st_dev,inode=s.st_ino,path_bytes=len(bytes(p)),sha256=read(p))
   assert read(root/"bin"/v/"ss_search")==slot["sha256"]
   expected[f"{role}-{label}"]=slot
 for engine in ("ss-grouped","ss"):
  record=json.loads((out/str(i)/engine/"provenance.json").read_bytes())
  assert record["binaries"]==expected and record["settings"]["engine"]==engine
print("Matched each file to its source and each result to its four files.")
PY
python3 -B - "$EXD" <<'PY'
from pathlib import Path
from csv import DictReader
from statistics import median
import sys
d=Path(sys.argv[1])
for engine in ("ss-grouped","ss"):
    for case in ("hot-inc","private-inc","read8"):
        ab,aa,bb=[],[],[]
        for i in range(4):
            with (d/str(i)/engine/"medians.csv").open() as f:
                r={(v["left"],v["right"]):float(v["speed"]) for v in DictReader(f) if v["case"]==case}
            for key in ("screen","matrix"):
                ab.append(r[key+"-ordered",key+"-single"])
            aa.append(r["screen-ordered","matrix-ordered"])
            bb.append(r["screen-single","matrix-single"])
        fmt=lambda v:" ".join(f"{100*(x-1):+.2f}" for x in v)
        print(engine,case,fmt(ab),"|",fmt((min(ab),median(ab),max(ab))),sum(x<.97 for x in ab),"|",fmt(aa),"|",fmt(bb))
PY
```

末尾の出力は、版管理方式、負荷、各組の2b比の変化率、最小・中央値・最大と3%超の低下件数、
2b同士、single 同士を比較した変化率の順。

### STAMP の3条件の確認

同じ `SMC` の実行ファイルを使う。対象は Labyrinth 入力1と Vacation の両入力の3条件。
各実行を2秒、各比較を12対として、処理率と STM 呼出時間を分ける。
これは全48条件を使う正式な評価の一部を独立に計時した結果である。

```bash
for name in ordered-aa matched; do
    matrix_single quick "$name" matrix-stamp "focus-$name" --pairs 12 \
        --only stamp:labyrinth:1:ss:7 \
        --only stamp:vacation:0:ss:7 \
        --only stamp:vacation:1:ss:7
done
matrix_single export focus-ordered-aa focus-matched --out "$D/single/focus"
PYTHONPATH="$ROOT" python3 -B "$U/timing.py" --matrix "$SMC" "$D/single/focus" "$D/single/focus/timing.csv"
```

### 完了周と復元の追加分析

[計時の実装](../../../crates/stm-bench/src/stamp/measure.rs)では、計時前の初期化を捨てた後、
ワーカー0が完了した周を数えてから[復元処理](../../../crates/stm-bench/src/stamp.rs)を行う。
復元時間を一括で記録した後で次の周が始まる。
期限内の最後のチェックポイントまでで完了周 C が2以上、累積復元時間が S なら、
記録された復元1回の平均時間は S/C 以上 S/(C−1) 以下になる。
左の最小値を右の最大値で割ると速度比の下限、左の最大値を右の最小値で割ると上限になる。
12対で各端の中央値を取り、復元時間が速くなったと確定できる対を数える。
復元を除いた完了周については観測された時間から平均を直接比べる。

```bash
python3 -B "$U/focus.py" "$D/single/focus"
```

引数を省くと[保存した3条件](data/single/focus/)を再集計する。
`reset_low`、`reset_high` は復元速度比の下限と上限の中央値で、
`reset_low_wins` は下限が1を超えた対数。
`round_low` と `round_high` は復元を除く完了周の速度比を並べた3番目と10番目。
