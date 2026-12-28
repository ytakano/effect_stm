# 自動選択の測定と再集計

[結果](README.md) ｜ [選別手順](protocol.md) ｜ [検証](verification.md) ｜ [可視化](../../../docs/reread_selection.html)

## 同梱データを確認する

リポジトリのルートから実行する。表示用 JSON と元の CSV を照合する。
表を更新する場合は、新しい全ファイルについてマニフェストを作成し、
`view.py` を引数なしで実行する。見出しと本文の数値は手動で元の表と照合する。

```bash
(cd bench/applications/selection && sha256sum -c data.sha256)
python3 -B bench/applications/selection/view.py --check
python3 -B -m unittest discover -s bench/applications/selection -t .
```

同梱するのは各対の表、集計値、診断、実行ファイルと証跡のハッシュ。
各ワーカーの時系列、ビルド一式、時計の記録、生成した実行ファイルはローカルの
`results/` 以下に残す。生記録からの再集計にはそれらが必要になる。

## 再測定の準備

[HX90 の測定条件](../../hx90.md)を満たす Linux ホストを使う。
今回の Stable Rust は 1.99.1、LLVM 23.1.1。Python 3.11 以降、Git、GNU tar、
taskset、binutils、GDB と、配置試験には `--shuffle-sections` 対応のリンカーを使う。
リポジトリのルートから同じ Bash で順番に実行する。別の測定やビルドとは重ねない。
以下の例は新しいディレクトリに出力する。保存済みの記録を上書きしない。

[prepare.py](prepare.py) は `c4c60d87aaddba22d948ddf0071cff8a09513f67` を
`git archive` で取り出し、該当する版までの差分を順番に適用する。
`--verify` で Cargo のマニフェスト、ロックファイル、`bench` と `crates` のファイルを照合する。
実験用の作業ディレクトリをこのリポジトリ直下の `target` 内に置く。
ソース記録の `origin.revision` はビルド時の外側のチェックアウトを示す。
差分の起点は各出力の `base_revision` で確認できる。連続版にはホストでの入力検査を
直す [vacation.patch](vacation.patch) も適用する。この修正は実行ファイルに含まれない。

```bash
set -eu
A="$PWD/bench/applications/selection"
T="$PWD/target/selection-new"
DIR="$PWD/results"
OUT="$PWD/target/selection-tables-new"
export PYTHONDONTWRITEBYTECODE=1
mkdir -p "$DIR/applications" "$PWD/target"
mkdir "$T" "$OUT"
for impl in loops straight guarded bounded contiguous range
do
    python3 -B "$A/prepare.py" "$impl" "$T/$impl"
    python3 -B "$A/prepare.py" "$impl" "$T/$impl" --verify
done
selection_root() {
    printf '%s/ss-selection-new-%s\n' "$DIR" "$1"
}
selection_enter() {
    impl=$1
    D=$(selection_root "$impl")
    cd "$T/$impl"
    export PYTHONPATH="$PWD:$A"
}
selection_python() {
    taskset -c 0 python3 -B -u "$@"
}
selection_run() {
    selection_python "$A/run.py" "$D" "$@"
}
selection_extra() {
    selection_python "$A/extra.py" "$(selection_root straight)" \
        "$(selection_root guarded)" "$D" --policy "$impl" "$@"
}
```

## 試作5版のビルドと短時間測定

実際の開発では前の版を調べてから次の版を追加した。ここでは確定した差分で再現する。
`ordered`、`static`、`adaptive` の順に対照、静的版、適応版を表す。
1版だけを試すときは、`selection_extra` を使う追加試験に限って
`straight` と `guarded` の事前検査と `prefix` のビルドも必要になる。

```bash
for impl in loops straight guarded bounded contiguous
do
    selection_enter "$impl"
    selection_run build
    if [ "$impl" = loops ]; then
        probe=patterns
        selection_run pattern-build
    else
        probe=challenge
        selection_run challenge-build "$impl"
        selection_python - "$D" "$impl" <<'PY'
from pathlib import Path
import sys, mixed, prefix
root, policy = Path(sys.argv[1]), sys.argv[2]
if policy == "contiguous":
    policy = "bounded"
prefix.build(root, "adaptive", policy)
prefix.diagnose(root, "adaptive")
if policy == "bounded":
    for v in ("ordered", "static", "adaptive"):
        mixed.build(root, v)
PY
    fi
    selection_run preflight
    for v in static adaptive static-adaptive
    do
        selection_run loops "$v" "loops/$v"
        selection_run "$probe" "$v" "$probe/$v"
    done
    case "$impl" in
        bounded|contiguous)
            selection_extra prefix
            selection_extra mixed
            ;;
    esac
    for v in ordered-aa static adaptive static-adaptive
    do
        selection_run quick "$v" main "main/$v"
    done
    for v in static adaptive static-adaptive
    do
        selection_run loops "$v" "repeat-loops/$v" --pairs 12
        selection_run "$probe" "$v" "repeat-$probe/$v" --pairs 12
    done
    case "$impl" in
        bounded|contiguous)
            selection_extra prefix --repeat
            selection_extra mixed --repeat
            ;;
    esac
done
```

`prefix` 比較の `bounded` は停止条件の判定規則を指す。`contiguous` は同じ規則で
初回の連続読取りを高速化した版で、出力の `*_implementation` に区別が残る。
各比較の先行側は対のたびに左右を入れ替える。別の比較同士や、初回と再確認の標本を合算しない。

## 取引単体と更新順の追加試験

[実アプリの読取り](applications.md)には `contiguous` のライブラリを使う。
[更新順](range.md)は `range` の独立した4構成。`layout.py` は [配置への感度](layout.md)だけを調べる。

```bash
selection_enter contiguous
for action in build collect
do
    selection_python "$A/transactions.py" "$D" "$action"
done
selection_python "$A/transactions.py" "$D" collect --repeat
selection_python "$A/stops.py" "$D" build
selection_python "$A/stops.py" "$D" collect
selection_python "$A/stops.py" "$D" collect --repeat
selection_enter range
for action in build probe collect
do
    selection_python "$A/range_results.py" "$D" "$action"
done
selection_python "$A/range_results.py" "$D" collect --repeat
selection_python "$A/layout.py" "$D" build
selection_python "$A/layout.py" "$D" collect
```

配置を変える試験では既存のライブラリとビルド情報を確認し、実験ごとに5通りを新規リンクする。
4構成×5通りで各16件の診断を元の記録と照合する。各配置につき6対を取り、各条件の5本の
中央値を [summary.csv](data/range/layout/summary.csv) にまとめる。

## 回帰11条件と Vacation

初回の主条件は上で採取済み。採用時に2bが苦手だった条件も含める。次のブロックでは
初回の記録を再検査し、再確認が必要な条件を作る。主条件は新しい測定で再確認対象に
なることもある。再確認の判定から外した比較や過去の測定値を流用しない。

```bash
selection_enter contiguous
for stage in guard vacation
do
    for v in ordered-aa adaptive static
    do
        selection_run quick "$v" "$stage" "$stage/$v"
    done
done
selection_python "$A/report.py" "$D" "$D/initial" \
    main/{ordered-aa,adaptive,static,static-adaptive} \
    guard/{ordered-aa,adaptive,static} vacation/{ordered-aa,adaptive,static}
selection_python "$A/retention.py" "$D/initial/medians.csv" plan \
    --stages main guard vacation --candidates adaptive static > "$D/rechecks.json"
selection_python - "$A/run.py" "$D" <<'PY'
import json, subprocess, sys
from pathlib import Path
root = Path(sys.argv[2])
for stage, group in json.loads((root/"rechecks.json").read_text()).items():
    for candidate, conditions in group.items():
        if conditions:
            subprocess.run([sys.executable, "-B", sys.argv[1], str(root), "quick",
                            candidate, stage, f"recheck/{stage}/{candidate}", "--pairs", "12",
                            *(s for key in conditions for s in ("--only", key))], check=True)
PY
```

## メモリとコード量

時間を測るブロックと別に、固定 SPI と生成ループ用のプロセスを GDB から起動する。
[既存の検査](../optimization/watermark.gdb)と同じく、専用のスタック上に2種類のバイトを
敷き、操作を挟んで書き換わった範囲を調べる。両方の値と大きい方を残す。
GDB で自プロセスの子を検査できるホストで実行する。
`--trial NAME` を指定した場合、再集計でも同じ名前を指定する。

```bash
selection_enter contiguous
selection_python "$A/footprint.py" "$D" --run
```

## 記録の再検証と公開用の表

新しい出力先に作る。各取得時の入力、ライブラリや実行ファイルのハッシュ、記録の完全性、
時刻、両側の組と実行順を各検査で確認する。実アプリの記録は時刻の重複も拒否する。
保存済みの実行に対しては、展開先と `selection_root` を実際のディレクトリに対応させる。
`range` の再集計はビルドの中間生成物を保存しなかった場合にも対応している。
`release/deps` と `.fingerprint` がともに存在しない構成では、封印したビルド記録を照合する。
測定時と同じ実行ディレクトリ名、ソースと実行ファイルは必要になる。

```bash
for impl in loops straight guarded bounded contiguous
do
    selection_enter "$impl"
    selection_python "$A/evidence.py" "$D" "$OUT/$impl" --policy "$impl"
    case "$impl" in
        bounded|contiguous) selection_extra export "$OUT/$impl/extra" ;;
    esac
done
selection_enter contiguous
selection_python "$A/retention.py" "$OUT/contiguous/medians.csv" \
    decide "$OUT/contiguous/decisions.csv" --stages main guard vacation \
    --candidates adaptive static
selection_python "$A/transactions.py" "$D" export "$OUT/contiguous/transactions"
selection_python "$A/stops.py" "$D" export "$OUT/contiguous/stops"
selection_python "$A/footprint.py" "$D" --out "$OUT/contiguous/resources"
selection_enter range
selection_python "$A/range_results.py" "$D" export "$OUT/range"
selection_python "$A/layout.py" "$D" export "$OUT/range/layout"
```

- `evidence.py` は実行ディレクトリ以下の `options.gz` を自動的に探す。途中で失敗した
  ブロックがある場合は完了した全ブロックを `--block main/ordered-aa` などで列挙する。
  失敗した測定を部分的に再利用しない。新しいパスにブロック全体を取り直す。
  今回の保存済み連続版では、入力検査で中断した `vacation/ordered-aa` を除き、
  `main/*`、`guard/*`、`retry1/vacation/*`、`recheck/*/*` の完了分を指定した。
  資源検査の成功分は `--trial gdb` を使う。
- `medians.csv` では初回と再確認を別の行にする。`decisions.csv` は各候補の初回の値に加え、
  実際の判定に使った値、同じ2b同士の判定元と対数も含む。共有する対照だけを
  再確認する場合がある。`static-adaptive` は両方式を直接比べる補助測定で、
  2bに対する維持判定には含めない。
- `data.sha256` は相対パスを含む SHA-256 の一覧。各 `provenance.json` と照合できる
  取得記録を併せて残す。ハッシュは保存後の差し替えや組の取り違えを検出するためのもので、
  実行者の認証は別途必要になる。
