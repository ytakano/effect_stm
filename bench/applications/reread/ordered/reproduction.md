# 採用版 2b の再現手順

[結果と判断](README.md) ｜ [測定条件](protocol.md) ｜ [再集計コード](../ordered_results.py)

同梱の表の整合性だけを調べる場合はリポジトリのルートで以下を実行する。

```sh
(cd bench/applications/reread/ordered && sha256sum -c data.sha256)
python3 -B -m unittest bench.applications.reread.test_ordered_results
```

## 別の測定を行う場合

[HX90 の条件](../../../hx90.md)を満たす Linux ホストを使う。測定時は Stable Rust 1.99.1。
Python 3.11 以降、binutils、GNU coreutils、taskset が必要。
各ブロックは同じシェルでリポジトリのルートから順番に実行する。
測定中は他のビルドや測定を止める。実行 ID は `results` と `target` のどちらにもない新しい名前を使う。
実行ごとにコンパイラ、Git リビジョン、ソース、ビルドの記録を保存する。

```sh
set -eu
M=bench.applications.reread
P=bench/applications/reread
B="$PWD/results/ss-ordered-new"
OUT="$PWD/target/ss-ordered-new-tables"
CPUS=0,2,4,6,8,10,12,14
taskset -c "$CPUS" python3 -B -m "$M.trial" build "$B" --candidate ordered
```

[間接更新](../ordered_probe.rs)では、2構成、3通りの順序、5サイズを検査する。
両側の事前検査が各100件とも成功すると、測定手順書、検査プログラム、検査結果、
ビルドとモデルのハッシュを含む `preflight.json` が残る。

```sh
mkdir -p "$B/probes"
sed -n 's|^// CSV columns: ||p' "$P/ordered_probe.rs" > "$B/probes/orders.csv"
for v in baseline ordered
do
  deps="target/$(basename "$B")/$v/release/deps"
  set -- "$deps"/libstm_backends-*.rlib "$deps"/libstm_spi-*.rlib
  test "$#" = 2
  rustc +stable --edition 2024 -D warnings -C panic=abort -O -L "dependency=$deps" \
    --extern "stm_backends=$1" --extern "stm_spi=$2" \
    "$P/ordered_probe.rs" -o "$B/probes/orders-$v"
  "$B/probes/orders-$v" >> "$B/probes/orders.csv"
done
cmp "$B/probes/orders.csv" "$P/ordered/orders.csv"
taskset -c "$CPUS" python3 -B -m "$M.ordered_results" "$B" --preflight
```

合成負荷を調べ、次に Labyrinth 入力1の4条件、回帰11条件をそれぞれ A/A、A/B の順で測る。
初回は計180対。処理率と呼出の p99 の測定を分ける。

```sh
taskset -c 0 python3 -B -m "$M.trial" loops "$B" "$B/micro" --candidate ordered
for stage in scaling guard
do
  for v in aa ordered
  do
    taskset -c 0 python3 -B -m "$M.quick" run "$B" "$B/quick/$stage-$v" \
      --stage "$stage" --candidate "$v"
  done
done
python3 -B -m "$M.ordered_results" "$B" "$OUT-initial" --initial
```

再確認する条件には、最後の集計が出力した `--stage` から始まる行を使う。
下の例は今回の4条件で計96対。別の測定では出力に応じて段階名、保存先、条件を変える。
出力がなければ再確認を省く。中断した場合はそのディレクトリを別に保管し、該当ブロック全体を取り直す。

```sh
for v in aa ordered
do
  taskset -c 0 python3 -B -m "$M.quick" run "$B" "$B/quick/check-guard-$v" \
    --candidate "$v" --stage guard --pairs 12 \
    --only short:private-inc:-:ss-grouped:1 --only stamp:labyrinth:0:ss-grouped:3 \
    --only stamp:labyrinth:0:ss:3 --only stamp:labyrinth:1:ss-grouped:7
done
```

## 記録を再集計する場合

`B` は元の計測記録のあるディレクトリ、`OUT` は未使用の保存先とする。
上の測定から続ける場合は変数をそのまま使える。6表を出力する。
今回の測定の生記録とバイナリはローカルの `results/ss-ordered-01` に保存し、リポジトリには集計表を収録した。

```sh
python3 -B -m "$M.ordered_results" "$B" "$OUT"
```

検査項目は事前検査の記録、モデル、バイナリ、入力、実行順、時計、計測前後の環境、
対の欠落・重複、初回の集計から求めた再確認の対象。各対で比と差を求め、
`phase` が `initial` の6対と `check` の12対は別々に集計する。
`left` は常に旧設定、`right` は `aa` が旧設定、`ordered` が採用版。
`success_rate` は毎秒の成功件数、`success_fraction` は成功件数を総件数で割った割合、
`success` はその割合の右と左の差。ポイント表示では差を100倍する。
比の分母が0の対や完了した周のない対は該当する集計から除き、利用した対数を `_n` に記す。

## 補足の診断

[右シフト](shift.rs)の採用前後の2行を同じリリースのライブラリで検査する。
[結果](shift.csv)の `combination` の4行は[隔離コピー](../../combination/README.md)の
`baseline`、`compact`、`ordered`、`prefetch` の各ライブラリで同じ検査を行ったもの。

```sh
for v in baseline ordered
do
  deps="target/$(basename "$B")/$v/release/deps"
  set -- "$deps"/libstm-*.rlib "$deps"/libstm_backends-*.rlib
  test "$#" = 2
  rustc +stable --edition 2024 -D warnings -C panic=abort -O -L "dependency=$deps" \
    --extern "stm=$1" --extern "stm_backends=$2" \
    "$P/ordered/shift.rs" -o "$B/probes/shift-$v"
  printf 'main,%s,' "$v"
  "$B/probes/shift-$v"
done > "$B/probes/shift-main.csv"
grep '^main,' "$P/ordered/shift.csv" | cmp - "$B/probes/shift-main.csv"
```

版共有で回帰したため、計時後に [機械語を調べる既存の関数](../layout.py)を使って
[Labyrinth の取引とバックエンドの一部](grouped-layout.csv)を比較した。
診断カウンタのない版を選び、命令名を出現順に並べてハッシュを計算する。
命令名の一致だけではオペランドや呼出先を含めた機械語の一致を示せない。
コンパイラやインライン化によってシンボル名や有無は変わり得る。

```sh
python3 -B - "$B" "$B/probes/grouped-layout.csv" <<'PY'
from pathlib import Path
import sys
from bench.applications.optimization import control
from bench.applications.records import file_hash
from bench.applications.reread import layout, trial

root, dest = map(Path, sys.argv[1:])
binding = trial.binding(root, "ordered")
module = "stm_bench::stamp::labyrinth::grouped::tx"
args = f"stm_backends::atomic::Native, {module}::__VersionGroups, ()"
engine = f"stm_backends::wide::ss_grouped::Engine<{args}>"
store = f"stm::containers::Static<{engine}, 3248, 3248, 0, 1>"
tx = f"stm_backends::wide::ss_grouped::Tx<3248, 648, 216, {args}, ()>"
symbols = {f"<{module}::{name}::Call<{store}>>::run::<648, 216>": name
           for name in ("reset_grid", "reset_head", "pop", "copy_grid", "stage", "reserve", "publish")}
symbols.update({f"<{tx} as stm_spi::Attempt>::{name}": name for name in ("read", "commit")})
rows = []
for side, variant in (("left", "baseline"), ("right", "ordered")):
    binary = root/"bin"/variant/"stm-bench"
    digest = file_hash(binary)
    assert digest == binding["builds"][side]["binary_sha256"]
    entries = layout.entries(binary, symbols)
    for symbol, name in symbols.items():
        rows.append(dict(variant=variant, function=name, **entries[symbol], binary_sha256=digest))
assert not dest.exists()
control.write(dest, rows)
PY
```

今回のバイナリでは、書込件数が1件を超えると旧設定は `0x2da8b2`、採用版は `0x5ba952` へ分岐した。
いずれも次に21件以上の場合を分ける。2〜20件では旧設定が `0x2da8cc` で
`insertion_sort_shift_left` を呼び、採用版は `0x5ba95c` から直接ソートする。
再ビルド時には次の手順で各ファイルのアドレスを使う。

```sh
for v in baseline ordered
do
  set -- $(awk -F, -v v="$v" '$1==v && $2=="commit" {print $3, $5}' "$B/probes/grouped-layout.csv")
  test "$#" = 2
  objdump -d -C --no-show-raw-insn --start-address="$1" --stop-address="$(($1 + $2))" \
    "$B/bin/$v/stm-bench" > "$B/probes/$v-commit.txt"
done
```
