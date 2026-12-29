# 記録の検証と再測定

[結果](README.md) ｜ [条件と指標](protocol.md)

## 同梱の表を再計算する

Python 3.11 以降の標準ライブラリを使う。以下はリポジトリのルートから実行する。
出力先には既存ディレクトリを指定できない。

```sh
set -eu
P=bench/ss-stm/pair_ro
(cd "$P" && sha256sum -c data.sha256)
python3 -B -m unittest discover -s "$P"
T=$(mktemp -d)
python3 -B "$P/report.py" "$P/data" "$T/tables"
for table in guard main repeat guard-repeat sizes
do
    cmp "$P/data/$table.csv" "$T/tables/$table.csv"
done
```

各系列の記録は先頭のチェックサムを除くと JSON である。次の例で、入力ごとの計数や診断用ビルドの
ハッシュも確認できる。生記録・バイナリを必要とする校正や実行ファイルの検証はこの再集計に含まない。

```sh
python3 -B - <<'PY'
from pathlib import Path
from bench.stamp.runner import read
record = read(Path("bench/ss-stm/pair_ro/data/main.json.gz"))
print(record["builds"]["pair-request"]["layouts"]["normal"]["stm-bench"])
block = record["blocks"][0]
print(block["plan"])
for run in block["records"]:
    print(run["arm"], run["data"][0]["counts"])
PY
```

## 新しい実行

[HX90 の測定条件](../../hx90.md)を満たす Linux x86-64 ホストを使う。
CPU 0 が制御用、CPU 2・4・6・8・10・12・14 がワーカー用。時計源は HPET とし、
カーネルログの読取り、計測ページの常駐、TSC の利用が必要である。
ビルドは Stable Rust、GNU binutils、CC、LLD を使用する。割当て検査には strace も必要。
測定中は他のビルド、検査、測定を止める。

[ビルド用スクリプト](build.py)は Git オブジェクトから基準版と要求計測用の差分だけを取り出す。
浅い clone 等で次の2点がなければ、該当コミットを含む履歴を取得しておく。
現在の作業ツリーの `crates`、マニフェスト、入力を複製するので、測定対象のリビジョンと差分を事前に確認する。
実験用のパッチは計測専用の複製にだけ適用する。リポジトリ本体に適用する必要はない。

```sh
set -eu
P=bench/ss-stm/pair_ro
B="$PWD/target/issue44-new"
R="$PWD/results/issue44-new"
C=0,2,4,6,8,10,12,14
git cat-file -e 78bfe10b1b98bd4463a24884dd9a9f936ef3824b^{commit}
git cat-file -e d18c104ee86f62bf9d52f959ef916e807f41ef98:bench/applications/matched_ro/request-meter.patch
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=4 taskset -c "$C" python3 -B "$P/build.py" "$B"
taskset -c 0 python3 -B bench/hx90.py check --expect-clocksource hpet
taskset -c "$C" python3 -B "$P/preflight.py" smoke "$B"
taskset -c 0 python3 -B "$P/preflight.py" recording "$B"
taskset -c 0 python3 -B "$P/preflight.py" probe "$B"
```

`recording` は各通常配置で、メモリ常駐区間の割当て・マッピング・入出力と、
常駐上限が0のときの測定拒否を検査する。個別呼出しの計時を省く場合も、処理率の集計に必要な
周回の境界と時計の整合性は調べる。`guard` の集計と検証を確認した後に主比較を行う。

```sh
taskset -c 0 python3 -B "$P/measure.py" collect guard "$B" "$R"
python3 -B - "$P" "$R" <<'PY'
import sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
from report import runner, summary
rows = summary(runner.read(Path(sys.argv[2])/"portable/guard.json.gz"))
for row in rows:
    if row["left"] == "base" and row["right"] == "pair":
        print(*(row[k] for k in ("app", "variant", "workers", "engine", "layout", "rate", "call_p99_ns")))
PY
for stage in main repeat guard-repeat
do
    taskset -c 0 python3 -B "$P/measure.py" collect "$stage" "$B" "$R"
done
python3 -B "$P/report.py" "$R/portable" "$R/tables"
```

`collect` は各系列を新しいディレクトリに保存し、最後に検証を行う。
中断した場合は未完の記録を別に保管する。別のビルドや起動の記録とは合成しない。
同じ実行ファイルとソースを保持している間は、以下で生記録を再検証し、配布用の記録を作り直せる。

```sh
for stage in guard main repeat guard-repeat
do
    taskset -c 0 python3 -B "$P/measure.py" verify "$stage" "$B" "$R"
done
python3 -B "$P/report.py" "$R/portable" "$R/replayed"
for table in guard main repeat guard-repeat sizes
do
    cmp "$R/tables/$table.csv" "$R/replayed/$table.csv"
done
```

## 実際の取引に対する生成結果

[実験版の検査器](https://github.com/ytakano/effect_stm/blob/d18c104ee86f62bf9d52f959ef916e807f41ef98/bench/applications/matched_ro/verify_hints.rs)
を各ビルドの生成器にリンクする。`conditional` は判定対象の指定であり STM の実行時設定には使わない。
[結果](data/hints.csv) はインライン化前の構文上の呼出し箇所数で、実行回数とは異なる。
`write` 列は `Attempt::write` のみを数え、反復内の `write_revisit` などを含まない。

```sh
git show d18c104ee86f62bf9d52f959ef916e807f41ef98:bench/applications/matched_ro/verify_hints.rs > "$B/verify_hints.rs"
for name in integrated diagnostic
do
    deps="$B/cargo-$name/release/deps"
    set -- "$deps"/libproc_macro2-*.rlib "$deps"/libstm_compiler-*.rlib
    test "$#" -eq 2
    rustc +stable --edition=2024 -D warnings -L "dependency=$deps" \
        --extern proc_macro2="$1" --extern stm_compiler="$2" \
        "$B/verify_hints.rs" -o "$B/hints-$name"
    "$B/hints-$name" conditional "$B/$name" > "$B/hints-$name.csv"
    cmp "$P/data/hints.csv" "$B/hints-$name.csv"
done
```
