# OPT8　昇順の配列アクセス

[sequences.patch](sequences.patch) を `cf691ff` のコピーに単独適用する。
[OPT3](../codegen/README.md) の検証済み TIR 解析を再利用し、通常経路と作業領域から最大セル番号の管理を外した。
生成器の違いを調べる対照には同じ SPI とバックエンドを入れる。
いずれも通常起動の実験用で、採否は [OPT6 以降の比較](../precision.md) で扱う。

## 対象と前提

- 同じ配列に対する2回以上の読取だけ、または書込だけを対象にする。
  分岐やヘルパーを含まず、展開後の全添字が範囲内の定数であり、アクセスした順に一意かつ昇順であることを調べる。
  比較するのは解決命令の順序ではなく、実際の読書き順である。
  引数の別名、別配列間の重なり、反復中の再読取、逆順、動的添字、分岐、読書き混在は通常経路に残す。
- `Stm::array` が長さを `usize` に変換し、`check_region` が `base + len <= N` を検査し、`bind` が所有者を照合する。
  この範囲内の定数添字は加算でも桁あふれしないため、生成する `Resolve` は `wrapping_add` のみで足りる。
  SPI のストア境界検査、DSL の値の検査付き加算、各命令の課金位置はそのままにした。
  `sum8` は K=26、`program_hash` は `3136f17839b289eb`、`fill8` は K=25、`0a5ba290a30ca9c5`。
  生成器のソースの変更は `generator_id` で区別する。
- `Attempt::read_sequence` と `write_sequence` は試行を排他的に借用する。
  返す関数の実装は SPI が提供し、DSL の呼出し側から任意の処理を受け取らない。
  既定実装は個別の `read` と `write` を呼び、`commit_ordered` は `commit` を呼ぶ。
  計数・履歴ラッパーも各操作と結果を記録しながら同じ要求を転送する。
- 7方式とも `Log::sequence` で両ログが空の場合だけ探索の省略を開始する。
  読取では書込ログが空であることも毎回調べる。対象ログの最後のセル番号を超えたときだけ新規と判定する。
  順序が崩れたら、その操作から借用終了まで通常探索に戻る。例えば 2、0、2 の最後は再読取または上書きになる。
  非空ログで借り直しても探索を省かない。共有値の読取、観測の照合、再検証、競合時の解放は各方式の処理を通す。
- `fill8` はコミット時にも整列の省略を試す。整列する方式では、先頭から末尾まで実際の順序を検査し、
  逆転があれば従来の整列を行ってから取得に進む。途中に通常書込が入っても昇順を維持できる。
  論理操作数や残容量の自己申告は受け付けない。公開された関数を予定数より多く呼べるため、
  個別の容量検査は残した。途中で満杯になる場合に、予算や算術の失敗を追い越して取引を拒否しない。
  容量検査だけを除く変更と、その速度は未検証。

## 費用

セル数 N、容量 R・W、ワーカー数 P、試行上限 A とする。生成器の追加解析は命令数 I、外側のレジスタ数 D、
対象アクセス数 M に対して O(I + D + M log M) 時間、O(D + M) 領域をビルドホストで使う。

1試行で異なる r 個の昇順読取、または w 個の昇順書込が完了すると、重複探索はそれぞれ
r(r−1)/2 件、w(w−1)/2 件から0件に減る。順序の判定は1操作につき定数時間で、探索の診断件数には含めない。
整列前の確認は最大 w−1 比較、逆転時の整列は最悪 O(w log w)。
通常経路の読取 L 回、書込 S 回では最大 L(W+R)+SW 件の探索が残る。
再検証、CAS、ロック取得回数の上限は変えない。Global Lock の保持中には順序判定が入り、
整列する方式では最初の書込ロック取得前に順序を確認する。1要求の処理量上限は1試行の最大 A 倍。
N セルの共有ストアと P 個の Scratch の型とサイズは変わらない。
追加の借用状態はワーカーごとに O(1) で、配列コピーやヒープ確保はない。スタックとコード量はビルドに依存する。

## 再現

リポジトリのルートから次の手順で候補と対照を作る。
パッチの SHA-256 は `fc5fe5bb83034fea049e93156945375cb24db5c21f57dc286f44b7dee6b5fd5c`。

```sh
set -eu
mkdir -p results/opt2
candidate=$(mktemp -d results/opt2/dsl-XXXXXXXX)
control=$(mktemp -d results/opt2/control-XXXXXXXX)
for dir in "$candidate" "$control"
do
    git archive cf691ff Cargo.toml Cargo.lock crates bench | tar -x -C "$dir"
done
patch -d "$candidate" -p1 --fuzz=0 <bench/opt/dsl2/sequences.patch
cp -R "$candidate/crates/stm-spi" "$candidate/crates/stm-backends" "$control/crates/"
```

G05 と比較はそれぞれのコピーで行う。有限探索は [候補用の試験](../screen.rs) を試験用コピーだけに追記する。

```sh
(
    set -eu
    cd "$candidate"
    export CARGO_TARGET_DIR=target-test
    cargo +stable fmt --all -- --check
    cargo +stable clippy --workspace --all-targets --all-features --locked -- -D warnings
    cargo +stable test --locked -p stm-compiler -p stm-ir -p stm-spi -p stm-backends --all-features
    cargo +stable test --locked -p stm-conformance --features version64 --test arrays --test common --test transfer
    for profile in dev release
    do
        cargo +stable test --locked --profile "$profile" -p stm-conformance --features version64 \
            --test loops --test differential --test legacy
    done
    cargo +stable test --locked -p stm-bench --features diagnostic,version64 --bin stm-bench
    for target in x86_64-unknown-none aarch64-unknown-none
    do
        for width in '' ',stm-backends/version64'
        do
            cargo +stable check --locked --target "$target" --no-default-features \
                -p stm-workloads -p stm-backends --features "stm-backends/all-backends$width"
        done
    done
)
cat bench/opt/screen.rs >>"$candidate/crates/stm-conformance/tests/opacity/extensions.rs"
(
    cd "$candidate"
    CARGO_TARGET_DIR=target-test cargo +stable test --locked -p stm-conformance \
        --features model,version64 --test opacity opt_screen
)
```

## 配列取引のスタック高水位

[全52条件の実測値](stack.csv) は各列ともバイト単位。
`base` は `cf691ff`、`control` は同じ SPI とバックエンドで元の生成器を使う対照、`dsl` は候補。
13構成は Global Lock と残る6方式の両幅。接尾辞 `-64` は64ビット版を表す。

| 区間 | 基準版の最大 | 対照の最大 | 候補の最大 | 同じ構成での候補÷基準版の最大 | 同じ構成での候補÷対照の最大 |
|---|---:|---:|---:|---:|---:|
| sum8 成功 | 496 | 496 | 416 | 0.959 | 0.959 |
| fill8 成功 | 672 | 672 | 648 | 0.964 | 0.964 |
| sum8 予算切れ | 472 | 472 | 408 | 0.962 | 0.962 |
| fill8 予算切れ | 552 | 552 | 536 | 1.000 | 1.000 |

[送金の高水位測定](../resources/README.md) と同じく、別の [Rust プローブ](probe.rs) を GDB で観測した。
x86-64 Linux、rustc 1.99.1、`-O -Crelocation-model=static`、固定長 N=1024・R=17・W=8、単一ワーカー、試行上限1。
区間ごとに1回、配列の先頭8から8セルを束縛して取引を実行し、結果・試行数・競合数を確認した。
`_budget` は K−1 で最終命令の予算切れとなる場合。両方を中止した後、同じ作業領域で K の
`sum8` が初期値の合計8を返し、続く `fill8` が 10〜17 を書き込むことを確認した。最後の全セル照合は測定外。

全52条件で候補は両比較元以下だった。観測したのはマーカー入口の rsp より下を 0xa5 で埋めてから、
最も深く変更されたバイトまでの距離である。既存の呼出側フレーム、同じ値の書込み、未書込みの領域は含まない。
競合時・再試行時やベンチ本体を含むスタックの最大量は未測定。

上の候補・対照作成後、リポジトリのルートで Python 3.11 以上を使って次を実行する。各出力先にはプローブ、SHA-256、
コンパイラ情報、方式一覧と `stack.csv` が残る。3ファイルを `backend,phase` で照合すると上表を再現できる。
この比較には当時の `Stm::array` を使う。I27 以降のツリーを指定した場合は型付き領域の
`values().slice::<8>(8)` を使い、`explicit-layout` のある版では
`stm-workloads/explicit-layout` を有効にして `stm_workloads::explicit::loops` を選ぶ。
これらの版の結果は当時の比較と分けて扱う。

```sh
set -eu
base=$(mktemp -d results/opt2/base-XXXXXXXX)
git archive cf691ff Cargo.toml Cargo.lock crates bench | tar -x -C "$base"
script="$PWD/bench/opt/dsl2"
for dir in "$base" "$control" "$candidate"
do
    python3 -B "$script/build.py" "$dir" "$dir-loops"
    (cd "$dir-loops" && gdb -nx -batch -x "$script/watermark.gdb" ./probe)
done
```

| 実測に使ったプローブ | SHA-256 |
|---|---|
| 基準版 | `57ea269080386a4bb4402a29e5be9cc6313c26a8f7588e2f46a4d4d3a3ed8693` |
| 対照 | `71709159c8d5f1d6df481c269a338050a91c2fb2b7908ff08f5bdc98c5d94e03` |
| 候補 | `c606b7a39967bbe1151c62271904a34ee8aca7bc22ed1717dafb5bd5b4852768` |

## 検証と採否

開発版・リリース版とも差分93件、ループ8件、旧形式3件に合格した。
探索順が崩れる反例、既存項目、自己書込、残容量、予算切れと加算失敗の順序を含む。
有限探索では [候補共通の範囲](../README.md#候補の分離と履歴検査) で23,204通り、
打切り・反例は0件。10ファイルが VW4 の履歴と一致した。
両ターゲット・両幅でのビルド検査、Clippy、G05 を確認した。
通常版は各幅120・280・96行、診断版は120・96行を照合して除外0組だった。

生成器の ID は `b76e15f81ed6ac4b26c7dd8fa9f619313dcfdb69f24738d3b762359d6ee1c7c0`。
通常版の32ビット TL2 では sum8 の K による分岐が 0x1aa0d8 にあり、静的経路の
0x1aa15e〜0x1aa2eb で8回の読取が 0x1b57e0 を呼んだ。
診断版で TL2・NOrec の1ワーカー・上限1・seed 11の逐次実行を確認した。
array-sum8 は1要求当たり28走査から0走査に減り、read8 は28走査を維持した。
固定長ストア、作業領域、送金のスタック書込範囲に差はなかった。

| 比較元 | run 69個の合計（バイト） | SPI の抽出範囲（バイト） | 処理率比の中央値の範囲 | 目標達成（中央値 / 区間全体） |
|---|---:|---:|---:|---:|
| VW4 | 272,177 → 271,879 | 42,619 → 44,164 | 0.924〜1.223 | 20 / 10 |
| 同じ SPI とバックエンド | 274,335 → 271,879 | 41,252 → 44,164 | 1.042〜1.221 | 22 / 10 |

各比較で array-sum8 の24条件を評価した。VW4 比で32ビット NOrec の1ワーカー・上限8と
2ワーカー・上限1の区間全体が目標未達。生成器だけの比較でも14条件の区間が目標をまたいだ。
[採用条件](../precision.md)を満たさず、通常ビルドへの導入を見送った。
