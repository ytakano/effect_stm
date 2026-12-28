# 原版の採取と SS-STM 再生の再現

[調査結果](README.md) ｜ [測定設計](protocol.md) ｜ [同梱データの検査値](data.sha256)

リポジトリのルートから Bash で実行する。分析用の表と検査値は同梱した。
生の操作列、変換済みの入力、実行ファイルはローカルの結果ディレクトリとビルド先にだけ置く。

## 収録した表を検査する

```bash
(cd bench/applications/selection/graph && sha256sum -c data.sha256)
python3 -B -m unittest discover -s bench/applications/selection/graph -t .
python3 -B bench/applications/selection/graph/figure.py --check
```

## ソースと記録を用意する

Stable Rust、Python 3、GCC と glibc、Git、tar、taskset を使う。
[STAMP の Git リポジトリ](https://github.com/kozyraki/stamp)をローカルに用意し、
`STAMP_REPO` にパスを指定する。既定のパスはこの測定で使ったもの。
作業ツリーの状態に依存せず、指定のコミットから一時ディレクトリへ必要なファイルを展開する。
領域を分離するため、以下では新しい出力先を使う。

```bash
set -eu
ROOT="$PWD"
G="$ROOT/bench/applications/selection/graph"
U="$ROOT/bench/applications/selection/two"
C="$ROOT/bench/applications/combination"
T="$ROOT/target/graph-new"
P="$T/pick"
D="$ROOT/results/graph-new"
export PYTHONDONTWRITEBYTECODE=1
STAMP_REPO="${STAMP_REPO:-$ROOT/target/stamp-dev/original}"
git -C "$STAMP_REPO" cat-file -e 9222e2707e598448d90112991a3a90544469d4b4^{commit}
mkdir -p "$ROOT/target" "$ROOT/results"
mkdir "$T"
taskset -c 6 python3 -B "$G/capture.py" "$STAMP_REPO" "$D"
taskset -c 6 python3 -B "$G/profile_access.py" "$D" "$D/tables"
taskset -c 6 python3 -B "$G/encode.py" "$D" "$D/formats"
taskset -c 6 python3 -B "$G/sensitivity.py" "$STAMP_REPO" "$D/extra"
```

[採取ドライバ](capture.py)は一時コピーだけに [TM マクロ](trace.h) と
[記録処理](trace.c) を追加する。元の Yada の `mesh.c` が返り値を無視する
`fgets` について GCC の警告が出る。処理時間の行を除いて記録なしの同じプログラムと出力を照合する。
Bayes は2種のスコア、Yada は最終メッシュサイズと処理要素数を必須とする。
[元の Yada の `mesh_check`](https://github.com/kozyraki/stamp/blob/9222e2707e598448d90112991a3a90544469d4b4/yada/yada.c#L326-L345)
は無効である。表示される妥当性のメッセージ自体は検証に使えない。

[集計](profile_access.py)は入力引数、完了、取引数、各操作数、フィールド番号、境界、
元記録の SHA-256 を検査する。[変換](encode.py)では同じ記録から1周分の読み値の総和と
診断の期待値を計算する。原版のプログラムを再実行できないときは、採取済みの
`manifest.json` と4つの JSONL ファイルがあれば集計から再開できる。
末尾の[感度確認](sensitivity.py)は別の乱数種と角度で原版を実行し、操作数を集計する。
追加結果の `extra/sensitivity.csv` は再生と計時の入力に使わない。

## 再生用のソースと4つの実行ファイルを用意する

[二択の実験](../two/reproduction.md)と同じく
`bd2575055cd80296212a2f55c2787bf7563ef5cb` に
[組合せの差分](../../combination/experiment.patch)と [二択の差分](../two/pick.patch)を適用する。
バックエンドと SPI を使う。DSL のコンパイルやベンチ専用のアプリ移植は不要。

```bash
GIT_CEILING_DIRECTORIES="$T" python3 -B "$C/prepare.py" "$P"
(
    cd "$P"
    export GIT_CEILING_DIRECTORIES="$T"
    git apply --no-index --whitespace=error - < "$U/pick.patch"
    PYTHONPATH="$P:$U" python3 -B -c 'import pick; print(pick.source())'
)
taskset -c 2 python3 -B "$G/trials.py" build "$P" "$T/bin"
```

検査した入力ファイル群のハッシュは
`447c19cae3d8eba8c607cf879a25f18c4ac964ad18ef8f61b5e08cbc7a0da4bc`。
[ビルド手順](trials.py)は構成ごとに空の Cargo 出力先を用いて
`version64` と `ss-ordered`、`ss-compact`、`ss-pick`、`ss-ordered,ss-reread` のいずれかを選ぶ。
`rustc +stable --edition=2024 -O -D warnings` で [再生コード](replay.rs)をコンパイルし、
各構成でテストも実行する。

## 短時間の計時

[測定機](../../../hx90.md)でビルドや他の試験が動いていない状態にして、1つの CPU に固定する。
再生1回の周回数、条件順、実行回数は [測定設計](protocol.md) を参照。
入力の解釈と全件照合を各プロセスで行うので、シェルから見た所要時間は計時区間より長い。

```bash
taskset -c 6 python3 -B "$G/trials.py" measure "$T/bin" "$D/formats" "$D/replay"
```

同じ記録の集計なら `tables` の3ファイルは同じになる。計時値は実行ごとに変わる。
`blocks.csv` の `elapsed_ns` は指定周回数の合計、`ns` は1周あたり。
方式 A から B への速度比は同じ入力・配置・ブロックで A の時間を B の時間で割る。
`medians.csv` の `speed` は baseline を分子とした比の中央値、`position_speed` は
position を分子とした比の中央値。異なる基準から計算した中央値同士の除算は行わない。
`provenance.json` はビルド・入力の記録と計測表の検査値を含む。

## コード配置による差を調べる

既読版を使うときの追加の書込先照合と、Bayes で二択が2aを一度も選ばなかったときの時間差を
確かめるため、通常配置の計時後に2つのコード配置を追加した。
[再リンク](layout.py)では同じライブラリを使い、Rust のリンク引数だけを変える。
LLD の `--shuffle-sections=.text.*` を種17と43で指定する。
再生の各実行経路の先頭アドレスが3通りで異なり、各経路のサイズは同じであることを
`nm -S -C` で確認した。セル番号の置換とは独立した変更である。

```bash
taskset -c 2 python3 -B "$G/layout.py" build "$T/bin" "$T/layout"
taskset -c 6 python3 -B "$G/layout.py" measure "$T/bin" "$D/formats" "$T/layout"
```

通常配置と同じ8方式・8ブロックの試験を2配置で順に行う。
結果は `$T/layout/17/replay` と `$T/layout/43/replay` に出力する。
[図](../../../../docs/reread_selection.html#graph)に埋め込むのは通常配置。
同梱データから図を更新する場合は、ルートで
`python3 -B bench/applications/selection/graph/figure.py` を実行する。
