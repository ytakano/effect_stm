# OPT9　読取容量 17 のマスク

[mask.patch](mask.patch) は VW4（`cf691ff`）に単独適用する実験用パッチ。
OPT8 を見送った通常経路では、異なる8セルの読取に28比較、17セルに136比較が残る。
[OPT2 のマスク](../log/README.md) の再測定で、全操作の有効処理率比の中央値が 1.05 以上だったのは
標準の `read8` が19/24、拡張の `array-sum8` が18/24、`list8` が24/24条件だった。
そこで、最長の探索がある拡張負荷の容量だけを対象に、[事前に定めた48条件](../precision.md)で再評価する。
この境界が任意の入力で最適かは未検証。標準5負荷や拡張の `bit-flip` と `ring` への影響も確認する。

## 適用条件と費用

- 全方式で R = 17 のときに限り、読取ログの `slot % 64` 番のビットを調べる。
  未設定なら読取ログに存在せず、設定済みならセル番号で先頭から照合する。
  新しい観測を記録したときだけビットを立てる。観測の破棄は何も変更せず、試行のリセットで全ビットを消す。
  R = 16 など他の容量では線形探索を維持する。
- 書込は常に線形探索とし、読取時にも書込ログを先に調べる。W = 8 でも対象の2負荷では
  1試行あたり最大3書込であり、書込間の重複探索は最大3比較。読取後の書込は既存の検証対象を残す。
- 1試行の読取 L 回、書込 S 回に対する探索上限は従来どおり L(W+R)+SW 件。
  マスク検査・更新・消去は各 O(1)。17個が同じビットに衝突すると挿入までの比較は136件、
  満杯時の衝突する新規読取の拒否にはさらに17件。初回込み試行上限 A の1要求では最大 A 倍。
  再検証と CAS の回数の上限は変わらない。探索にかかる時間が変わると、Global Lock と 2PLSF の
  ロック保持時間や Multiverse の読者登録時間、競合時の実際の試行数は変わり得る。
- N セルの共有ストアは不変。全容量のログに `u64` を1個、観測中の `SharedRead` に
  `Option<&mut u64>` を1個追加する。1ワーカー1ログの場合、P ワーカーで追加領域は O(P)。
  診断版は操作別にログを持つ。配列の追加コピーやターゲットでのヒープ確保はない。
  コード量、スタックの実使用量、パディング込みのサイズはビルドに依存する。

## 診断値の検査

`scanned_entries` は実際に照合した項目数で、ビット検査を含めない。TL2 の所有ロック探索や
NOrec の再検証は引き続き加算する。Global Lock の非対応カウンタは欠測を要求する。
従来のデータは保存した VW4 の実行ファイルで再検査し、候補の実行ファイルと区別する。

| 操作 | 1試行の探索（再検証を除く） |
|---|---|
| 標準5負荷 | 変更なし。`read8` 完走で28件 |
| `bit-flip`、`array-sum8` | 0件。連続8セルはどの開始位置でも衝突しない |
| `list8` | 0〜16 の異なるセルを読むため、中止した接頭辞を含め読取探索は0件。先頭交換は書込で3件、TL2 の成功時は再検証を加え15件 |
| `ring` の挿入 | カーソル読取は0件。書込まで進むと1件 |
| `ring` の取出し | 3回目の読取で先頭位置の64による剰余が0または1なら2件、それ以外は0件 |

取出しに成功した ID を初期状態と各ワーカーの挿入結果に対応させ、カーソル 256・257 との衝突数を復元する。
検査ホストの追加表は初期件数と全要求数の和に比例し、計測ループには含めない。
失敗した試行の先頭位置は保存されない。衝突し得る試行数の上限は要求ごとに算出する。
コミット失敗の全試行に加え、最終試行がカーソル2個を読み終えて3回目の読取で失敗した場合は1試行を数える。
それ以前の読取失敗については、成功した読取の合計を2で割って切り捨てる。
別の要求や最終試行の端数は合算しない。1試行で0件または2件だけが加わる。
空・満杯による中止はカーソルしか読まない。逐次実行では成功時の探索数と再検証数の合計を厳密に照合する。

## 検査と資源

パッチの SHA-256 は `6834dea579bbbbd253ca32adfd39b8b7cc067b377a5f3a3e80f095d05868cbae`。
SPI と全方式の試験、両幅の共通・送金・配列・反復・差分試験、両ベアメタル向けのビルド検査が通った。
診断版の単体試験55件と CLI 試験11件も通った。カーソルを1個読んで失敗する試行が
別の2要求に1回ずつある場合と、同じ要求の再試行で2回続く場合の両方で、余分な2走査を拒否した。
有限探索は [OPT5 と同じ範囲](../README.md#候補の分離と履歴検査)で、2ワーカー各1試行、
割込み最大2回。既定容量と R = 17、W = 8 のそれぞれで23,204件を完了し、打切り・失敗は0件、
全10ファイルが一致した。区画版や保守前後を含む全探索はこの候補には行っていない。

x86-64 Linux で R = 17、W = 8 の `Context` は Global Lock、32ビット版の TL2、両幅の NOrec で
416→424バイト、TL2 の64ビット版で616→624バイト。R = 16、W = 8 でも同じ8バイトの増加がある。
Multiverse の32ビット版で R = 16 の `increment` の静的フレームは184→248バイト（+34.8%）。
同じ条件の `read8` は248→296バイト。TL2 の R = 17 の SPI の読取も両幅で8→24バイトとなった。
これらは関数入口の push と rsp 減算の合計で、通常版の G05 の `review-symbols.tsv` で確認できる。
生成された run 69個の合計は272,177→275,841バイト、SPI の抽出範囲は42,619→43,297バイト。

GDB で[初期化・送金](../resources/measure.py)と[配列操作](../dsl2/build.py)の
[スタック書込範囲](stack.csv)を調べた。N = 1024、W = 8 で、初期化と送金は R = 16、
配列は R = 17。最大の増加率は Multiverse 64ビット版の予算制限付き fill8 で536→568バイト（約1.060倍）。
実測はこのプローブの実行経路に限られ、静的フレームが1.10倍を超えた `increment` は含まない。
任意の容量や経路での資源上限は保証できない。

通常版と診断版の G05 を確認し、各幅で通常版120・280・96行と診断版120・96行を照合した。除外は0組。
両幅の診断版で1ワーカー、試行上限1、seed 11の1,000要求を実行した結果は一致した。
表は再検証を含む1要求当たりの走査数である。

| 負荷 | TL2 | NOrec |
|---|---:|---:|
| bit-flip | 2 | 0 |
| ring | 4.532 | 0.532 |
| array-sum8 | 0 | 0 |
| list8 | 1.5 | 0.3 |

## 単独比較と採否

[通常起動の24対](../precision.md)で、処理率比1.05以上が目標。各行の分母は24条件。

| 負荷 | 処理率比の中央値の範囲 | 中央値で達成 | 区間全体で達成 | 判定保留 |
|---|---:|---:|---:|---:|
| array-sum8 | 0.981〜1.245 | 19 | 12 | 12 |
| list8 | 1.056〜1.396 | 24 | 19 | 5 |

対象外168条件のうち7条件で処理率比の区間全体が0.97を下回った。
処理率測定の成功率差でも全216条件のうち8条件で区間全体が−1ポイントを下回った。
対象の改善を全条件で確認できず、対象外の性能と静的フレームの増加も許容範囲を超えたため採用しない。

## 再現

リポジトリのルートから新規のコピーで実行する。通常版・診断版の G05 と比較は[測定手順](../precision.md)に従う。
有限探索は検査用のコピーで行い、既定容量と R = 17、W = 8 でスケジューラの選択列と結果を照合する。

```sh
set -eu
mkdir -p results
candidate=$(mktemp -d results/mask-XXXXXXXX)
git archive cf691ff Cargo.toml Cargo.lock crates bench | tar -x -C "$candidate"
patch --fuzz=0 -d "$candidate" -p1 <bench/opt/mask2/mask.patch
export CARGO_TARGET_DIR=target-test CARGO_BUILD_JOBS=3
(
    cd "$candidate"
    cargo +stable fmt --all -- --check
    cargo +stable clippy --locked -p stm-spi -p stm-bench --all-targets --all-features -- -D warnings
    cargo +stable test --locked -p stm-spi -p stm-backends --all-features
    cargo +stable test --locked -p stm-bench --features diagnostic,version64 --bin stm-bench --test modes
    for width in '' version64
    do
        cargo +stable test --locked -p stm-conformance --features "$width" \
            --test loops --test arrays --test differential --test common --test transfer
        for target in x86_64-unknown-none aarch64-unknown-none
        do
            cargo +stable check --locked --target "$target" --no-default-features \
                -p stm-workloads -p stm-backends --features "stm-backends/all-backends${width:+,stm-backends/version64}"
        done
    done
)
mkdir "$candidate/screen"
cp -r "$candidate/Cargo.toml" "$candidate/Cargo.lock" "$candidate/crates" "$candidate/bench" "$candidate/screen/"
cat bench/opt/screen.rs >>"$candidate/screen/crates/stm-conformance/tests/opacity/extensions.rs"
(
    cd "$candidate/screen"
    cargo +stable test --locked -p stm-conformance --features model,version64 --test opacity opt_screen
    mv target/stm-opacity original
    sed -i 's/ops::Context<B, 2, 2>/ops::Context<B, 17, 8>/' crates/stm-conformance/tests/opacity.rs
    sed -i 's/loops::Context::<_, 8, 8>/loops::Context::<_, 17, 8>/' crates/stm-conformance/tests/opacity/extensions.rs
    cargo +stable test --locked -p stm-conformance --features model,version64 --test opacity opt_screen
    diff -r original target/stm-opacity
)
```
