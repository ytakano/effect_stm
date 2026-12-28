# SS-STM の再読・長い読取ログの実験

[実施計画](../../../plan/local_search_optimization.md) ｜ [今回の判定条件](scope.md) ｜ [当初の条件](protocol.md) ｜ [合成負荷での選定](selection.md) ｜ [検査記録](verification.md) ｜ [結果](../../../docs/local_search_optimization.html)

実行はリポジトリ直下で行う。[HX90 の手順](../../hx90.md)で HPET を独立時計にし、制御用 CPU 0 と
測定用 CPU 2・4・6・8・10・12・14 を確保する。Rust は Stable。Python 3.11 以上、Linux x86-64、
binutils、GDB、strace、C コンパイラが必要。測定中にほかのビルドや実験を走らせない。
測定ランナーは共通の `results/applications/.measurement.lock` を取る。
起動設定や時計を変更する機能はない。

## ビルドと事前確認

作業ツリー内の Rust ソース、マニフェスト、ロックファイル、固定入力と判定条件を保存する。
`source.json` に HEAD、コンパイラ、フラグ、各ファイルとアーカイブの SHA-256 を記録する。
`--explore` は6構成の合成負荷、通常のビルドは現行・再読・索引の3構成。
ビルド用コアは `--build-cpus` で指定できる。

```sh
D=results/local-opt-new
M=bench.applications.optimization
taskset -c 2 python3 -B -m "$M.build" "$D" --explore
taskset -c 10 python3 -B -m "$M.build" "$D" --build-cpus 4 6 8
python3 -B -m "$M.build" "$D" --verify
python3 -B -m unittest discover -s bench
taskset -c 0 python3 -B -m "$M.control" "$D" --run
taskset -c 0 python3 -B -m "$M.resources" "$D" --run
```

- `build.py` は局所探索の通常版と計数版を別にビルドし、各々に対して Clippy、debug・release のテスト、
  実行時の依存、シンボル、リンクマップと逆アセンブリを調べる。分岐前に大きなスタックを確保していないことも検査する。
  STAMP のスクリプトは測定直前にもう一度、リンク先と実効方式を検査する。
- 合成負荷の判定は [selection.md](selection.md) に固定した。`controls.csv` は同じパターン、読取語数、
  周回数、容量の現行版との時間比。初期化は開始・中止の空試行を10万回繰り返した時間を別に掲示する。
  合成負荷ではカウンタ付きエンジンで値と計数を調べ、通常エンジンで各試行の初期化込みの時間を測る。
- `resources.py` は本測定とは別の短命なプロセスで、2,048セルの共有ストアを作成した後、
  作業領域の作成から2周の読み出し、更新、確定までを調べる。GDB でマーカー直下のスタック512 KiBを
  0xa5 と 0x5a で別々に埋め、書き換えを確認できた最大深さを採る。2回の値も残す。
  この値は対象の呼出しで実際に触れた深さであり、最悪時の証明やアプリ全体のスタック予約量とは区別する。
  `size -A` の `.text` とファイル全体のサイズを別記する。インライン化と他の関数の配置も含む。

### 取得から解放までの補足測定

[独立したホスト用プローブ](locks/src/main.rs)だけで `test-hooks` を有効にする。
競合のない1人で全 R 語を同じ順に2回読み、先頭 W 語を更新する。セル別と連続4語を1版にする方式で、
CAS、解放、検証、書込みの件数を照合する。初回を除く1,001回の最初の CAS 成功直後から
最後の版の解放直後までを測る。中央値と昇順991番の p99 を示す。時計を連続して2回読んだ差も記録する。
フックや時計の費用が測定値に含まれるため、差し引いて通常版の絶対時間を推定する用途には使わない。

```sh
L=bench/applications/optimization/locks
mkdir -p "$D/locks"
for v in baseline reread index
do
  set --
  if [ "$v" != baseline ]; then set -- --features "ss-$v"; fi
  cargo +stable build --release --locked --manifest-path "$L/Cargo.toml" \
    --target-dir target/local-opt/locks "$@" || exit 1
  cp target/local-opt/locks/release/ss-lock-probe "$D/locks/$v" || exit 1
done
sha256sum "$L/Cargo.toml" "$L/Cargo.lock" "$L/src/main.rs" \
  "$D/locks/baseline" "$D/locks/reread" "$D/locks/index" > "$D/locks/build.sha256"
taskset -c 0 python3 -B -m "$M.lock_report" "$D" --run
```

## 予定表と採取

[今回の範囲](scope.md)は STAMP 48条件と短い取引12条件。無線・配送は対象外。
共通のビルド手順は以前の検査用プログラムも生成する。以下の採取で使うのは
`stm-bench` と `ss_search`。ソースや設定を変更するときは未使用の実行 ID でビルドから始める。
測定中は制御コアでも別の操作を行わない。

### 1. 短縮試験と A/A の先頭12対

```sh
A=$D/bin/baseline/stm-bench
R=$D/bin/reread/stm-bench
I=$D/bin/index/stm-bench
S=bench/stamp/paired.py
taskset -c 0,2,4,6,8,10,12,14 python3 -B "$S" smoke --candidate reread --left "$A" --right "$R"
taskset -c 0,2,4,6,8,10,12,14 python3 -B "$S" smoke --candidate index --left "$A" --right "$I"
taskset -c 0 python3 -B -m "$M.short" run "$D" aa --pairs 12
taskset -c 0 python3 -B "$S" run "$D/stamp/aa" --candidate aa --left "$A" --pairs 12
python3 -B -m "$M.aggregate" "$D" --stage aa --pairs 12
```

- 各反復の同じ条件で左右を隣接させ、次の反復では順を逆にする。処理率と全件遅延は別実行。
  短い取引は3負荷 × 2並列度 × 2実装 × 2モードで1対あたり片側24件。
  生成した通常の `run` を使い、`read8` の戻り値、増分の最終状態、試行・競合・成功の合計を検査する。
- STAMP は1対あたり片側96件。集計、検査結果、時計証跡を保存し、異常のある対を片側だけ再利用しない。
  予約の診断は別実行。常駐監査・保存量・再開は [STAMP の手順](../../stamp/README.md#再読索引の対比較)を参照する。
- 初回の集計が `initial-aa.json` に先頭12対と計画のハッシュを保存する。追測前に必ずこの段階まで終える。
  今回の `local-opt-03` では範囲変更前に短い取引の初回12対を採取済みだったため、
  `short run "$D" aa --pairs 12 --import-prefix` で `local/aa` の短い取引だけを照合して取り込んだ。
  新規採取では上記のとおり新しい予定表で直接採る。

### 2. 精度不足の場合の追測

初回の集計が必要対数24を報告した場合に限り、同じ保存先で以下を実行する。先頭12対を残す。
短い取引の中断時は同じ `run` コマンドで続行する。未完の区間は別名で保存する。
時計に一時的な問題があれば両側を記録して対を取り直す。正しさの異常では停止する。

```sh
taskset -c 0 python3 -B -m "$M.short" run "$D" aa --pairs 24
taskset -c 0 python3 -B "$S" resume "$D/stamp/aa" --candidate aa --left "$A" --pairs 24
python3 -B -m "$M.aggregate" "$D" --stage aa --pairs 24
```

### 3. 候補の比較と補足の A/A

必要対数が24の例を示す。初回で全ての精度条件を満たした場合は `n=12` とする。
補足は別ディレクトリで最初の STAMP 12対と同じ予定を繰り返す。
24対のときは判定用の13〜24対と合わせた精度を調べる。採否や必要対数には反映しない。

```sh
n=24
for v in reread index
do
  taskset -c 0 python3 -B -m "$M.short" run "$D" "$v" --pairs "$n" || exit 1
  taskset -c 0 python3 -B "$S" run "$D/stamp/$v" --candidate "$v" --left "$A" --right "$D/bin/$v/stm-bench" --pairs "$n" || exit 1
done
taskset -c 0 python3 -B "$S" run "$D/stamp/quiet" --candidate aa --left "$A" --pairs 12
```

## 再集計

[公開用の15本の CSV](data/) と [summary.json](data/summary.json) から HTML を再生成できる。
測定機や実行ファイルは不要。CSV ごとの SHA-256、件数、指標と判定、資源の最大比を照合する。
リンクは HTML を `docs/` に置くことを前提とする。

```sh
M=bench.applications.optimization
python3 -B -m "$M.document" --out /tmp/local_search_optimization.html
cmp docs/local_search_optimization.html /tmp/local_search_optimization.html
```

### 保存した計測記録からの再現

後続の[再読改善の実験](../reread/README.md)で、実効設定と診断の検査項目を増やした。
過去の `local-opt-03` は当時のスクリプトと照合するため、以下のように別の作業ディレクトリで
ビルド入力と採取・集計コードを展開してから、再現と照合のコマンドを実行する。

```sh
D=results/local-opt-03
sha256sum -c --quiet "$D-SHA256SUMS" || exit 1
work=$(mktemp -d)
ln -s "$PWD/results" "$work/results"
tar -xzf "$D/source.tar.gz" -C "$work"
tar -xzf "$D/scripts.tar.gz" -C "$work"
cd "$work" || exit 1
unset PYTHONPATH
```

実行 ID と同じ名前のディレクトリを使う。次の例は `local-opt-03` の判定・補足を含む。
短い取引では採取時のホスト名、Python のバージョン文字列、スクリプトと実行ファイルを照合する。
STAMP では保存したバイナリを起動してビルド情報を確認する。新しい実験の場合はその `D` と
必要対数 `n` を指定して HTML 生成まで進み、別実験とのバイト一致は求めない。

```sh
M=bench.applications.optimization
D=results/local-opt-03
n=24
out=$(mktemp -d)
python3 -B -m "$M.build" "$D" --verify
python3 -B -m "$M.aggregate" "$D" --stage all --pairs "$n" --out "$out"
python3 -B -m "$M.document" --data "$out" --out "$out/report.html"
for file in bench/applications/optimization/data/*.csv bench/applications/optimization/data/summary.json
do
  cmp "$file" "$out/$(basename "$file")" || exit 1
done
cmp docs/local_search_optimization.html "$out/report.html"
```

`--stage all` は合成負荷・資源・ロックも再集計する。初回 A/A と全測定の時計、実行ファイル、入力、
実効方式、左右の順、欠測・重複、必要対数を検査する。
[decisions.csv](data/decisions.csv) の `speed` は右の処理率÷左の処理率、`p99` は右÷左。
`success` と `limit` は右の割合から左の割合を引いた値。空欄は対象外または欠測。
`*_median` は対内の比・差の中央値。`low` と `high` は順位に基づく両側区間で、`q1` と `q3` は包含的四分位。
[stamp.csv](data/stamp.csv) には復元を除く完了周の処理率比、各試行の総復元時間比、
業務1件あたりの取引呼出しと再探索の比も収録した。各試行で正規化した後に対を比較する。

### 保存と照合

`results/` の大きい記録は Git 管理外。発行する集計と HTML を上記の場所に置いた後、
`python3 -B -m "$M.evidence" "$D"` で一度だけ固める。`source.tar.gz` はビルド時の入力、
`scripts.tar.gz` は採取・検査・報告書作成用ファイルと配布版。初回の採取内容と変更前の記録も残す。
以下は今回のアーカイブ・保存先・作業ツリーを変更せず照合する。

```sh
python3 -B -m bench.applications.optimization.evidence results/local-opt-03 --verify
sha256sum -c --quiet results/local-opt-03-SHA256SUMS
```

### 案Aの比較範囲

[案A](../../../plan/ss_version_groups_followup.md#案a再読時にログの位置を渡す)の前提は同じ反復範囲で
読取語数が固定された2ループ。[無線](../local/src/radio.rs#L49)は候補と辺を1ループに平坦化しており、
[配送](../local/src/routing.rs#L30)も2台の区間を1ループで処理する。両方とも現行の DSL に該当する対がない。
取引は変更せず、[Labyrinth の予約](../../../crates/stm-bench/src/stamp/labyrinth/grouped.rs#L64)に対し、
[独立したモデル](position.py)で2周目の比較件数を計算する。`position.csv` は A/A の左側で成功した
経路の実測度数を使う。通常の線形探索、前のループで保存した論理位置だけを渡す場合、代表位置も渡す場合を比較する。
u16 の1始まりの位置を使用中のログ長と実際の番号で照合し、不一致なら通常探索に戻す。検証、仮書込み、失敗した試行、
位置保存と初期化の費用は含めない。実測した `ss-index` のハッシュ表とは別の試算で、実行時間や採否を示すものではない。
