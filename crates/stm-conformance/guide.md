# 並行実行の検査と再生

[stm-conformance の概要（英語）](README.md) · [ドキュメント総合索引](../../docs/README.md)

[選択的起床の検証記録](../../docs/validation/selective_wakeup.md)に、複数ブロックの登録表、
依存先の切替、区画版の全員通知と再投入の比較を示す。

[`retry()` の検証記録](../../docs/validation/retry.md)では、条件未成立による中止、起床と取消し、
保守との競合、実装の履歴探索、待機コストの測定を個別に再現できる。

[`or_else` の検証記録](../../docs/validation/or_else.md)には、固定長の参照実行との照合、
区画と待機の統合試験、左の読取を保持した履歴の検査、退避領域と処理量の測定手順を示す。

[共有状態 DSL](../../docs/user/shared.md) の `common`、`transfer`、`sequential` は同じ入力でハンドル版とも照合する。
`shared` は値・別名と失敗時の再利用、`shared_model` は独立モデル、`shared_storage` は回収と拡張を検査する。
`opacity` の `shared::` は各語の直後に相手を実行し、`model` 有効時には固定部と区画が混在する例も検査する。
以下の物理配置・ハンドル・世代・空き管理の例では、
`effect-stm-core` と `stm-workloads` の両方で `explicit-layout` を有効にする。従来の命令数と計測版の差は[検証記録](../../docs/validation/shared.md)にまとめた。

標準の取引は Global Lock、TL2、NOrec、DCTL、DCOTL、2PLSF、Multiverse で検査する。
固定長の共通試験、送金、逐次照合と途中観測には [SS-STM の2型](#ss-stm-と要求委譲)も加える。
共通試験では各方式で同じ AOT 取引を使い、C09 は方式ごとに 100 seed × 1,000 要求を
独立した配列モデルと照合する。C04 の再試行回数や入力の評価回数は試験用の方式で検査する。
固定長の DSL 拡張の従来の固有試験と履歴探索には主に3方式を使う。
[型付き Layout](../../docs/user/advanced/typed_layout.md) の公開境界、複数語の履歴、固定長 Pool と自動拡張の行列は全7方式を対象とする。
[区画をまたぐ型付きリスト](#区画をまたぐ型付きリスト) は全8方式、排他保守は版のある7方式で検査する。

ルートで以下を実行する。通常のテストでも、停止点を使った C05〜C07 と C10、履歴検査器の単体テスト、
追加の同期ログを使わない C07 を実行する。`model` で有限探索が加わる。

```sh
cargo +stable test --locked -p stm-conformance --test common --test transfer --test sequential
cargo +stable test --locked -p stm-conformance --test shared --test shared_model --test shared_storage
cargo +stable test --locked -p stm-conformance --features version32 --test or_else --test or_else_wait --test selective --test attempt_access
cargo +stable test --locked -p stm-conformance --features model,version32 --test retry_history -- --skip exhaustive_
cargo +stable test --locked -p stm-conformance --features model --test opacity -- --skip exhaustive_
cargo +stable test --locked -p stm-bench --test cli
```

最後のコマンドは Linux で比較用 CLI の正常系と、入力・方式・結果を取り違えたデータの扱いを調べる。
実際の短縮試験は [G05 と計測の手順](../../bench/README.md)に従い、3方式の120行と7方式の280行を
別々に保存する。両設定で同じ要求列を使うが、ワーカーの交代順は測定ごとに変わり得る。
以下の `STM_REPLAY` は保存した有限探索の交代順を再生するために使う。
長時間の `exhaustive_` 試験は明示依頼時に限る。下記の過去の探索件数は通常の回帰試験には含めない。

## SS-STM と要求委譲

[既読位置](tests/ss_reread.rs) と [競合履歴](tests/opacity/ss_hints.rs) の試験は、
既定の [pair-ro](../../docs/spec/backends/ss_stm.md) を使う。
2周目の別名と順序の変化、同じセルと別セルへの書込み、同値の再公開、読み取った後の競合、
再試行時の書込み省略、失敗後のロックと作業領域の再利用を検査する。
書込み先が異なる場合も、必要な予算と1不足する予算で検査する。履歴検査は決めた交代順を対象にする。

[`ss-pair-ro` の区画版と版共有](../../docs/spec/backends/ss_stm.md)では、
[区画表を保持した試行](tests/opacity/segmented/instrument.rs)からも実際のヒントを転送する。
競合した試行と再試行、予算不足での中止、読取り専用の確定と区画表の解放を履歴で照合する。
[自動拡張と条件待機](../effect-stm/tests/delegated.rs)では、区画を追加して起床しても
条件が偽なら再び待つこと、キャンセル後に枠を再利用できることを版共有の有無ごとに検査する。
[委譲先での更新](tests/async_delegation.rs)は加入を強制し、Global Lock と SS-STM の両方で検査する。
[SS-STM の有限探索の記録](../../verification/ss-pair-ro/README.md)に、条件待機、版共有、
末尾区画の回収、保守前後の探索範囲と再現方法をまとめた。

```sh
cargo +stable test --locked -p stm-conformance --features version32,version64,version-groups --test ss_reread --test ss_shared_groups
cargo +stable test --locked -p stm-conformance --features model,version32,version64,version-groups --test opacity ss_hints:: -- --skip exhaustive_
cargo +stable test --locked -p stm-conformance --features model,version32,version64,version-groups --test opacity generated_segmented_pair_ -- --skip exhaustive_
cargo +stable test --locked -p effect-stm-backends --no-default-features --features ss-pair-ro,version32,version64,version-groups
cargo +stable test --locked -p effect-stm-compiler --test word_access --test repeat_codegen
cargo +stable test --locked -p effect-stm --features std --test delegated
cargo +stable test --locked -p stm-conformance --test async_delegation
```

[バックエンド単体](../stm-backends/src/ss_stm/tests.rs)で先読み、ログ容量、ロック失敗、検証、解放、
版枯渇と保守を検査する。[バックオフ](tests/common/backoff.rs)では経路長、読取接頭辞、書込上限、
予算、競合後の呼出順を確認する。固定長の比較用の一覧には `SsStm` と `SsStmBase` を加え、
`version32` で両方式の32ビット型も検査する。区画版も両幅を検査する。固定9負荷の対象方式は従来どおり。

[委譲試験](../stm-delegation/src/tests.rs)は両構成で ID の再利用、受付の競合、返信、panic を検査する。
[生成した要求の引渡し](../stm-delegation/src/runtime/handoff.rs)は競合箇所と担当者を制御し、
型の異なる取引、最後の試行の結果、発行元の履歴を照合する。
動的ストアでは全8方式で空き不足、他ストアの拒否、再投入と状態の回収を検査する。
[固定容量の共有状態](tests/delegation.rs)では直接実行と独立の参照実行に照らして、
合成、明示中止、条件未成立、キュー操作、選択と再利用を検査する。
[排他保守の借用検査](tests/visibility/rebase.rs)では、ワーカー登録中や今後も使う `Runtime` の
借用中に `db.rebase()` を呼ぶと拒否され、借用終了後にはコンパイルできることを確認する。

```sh
set -eu
cargo +stable test --locked -p effect-stm-delegation
cargo +stable test --locked -p effect-stm-delegation --no-default-features
cargo +stable test --locked -p effect-stm --features delegation
cargo +stable test --locked -p effect-stm-delegation --features wait-timing
cargo +stable test --locked -p stm-conformance --features version32 \
  --test common --test transfer --test sequential --test rebase --test selective \
  --test dispatch --test shared_dispatch --test delegation
cargo +stable test --locked -p stm-conformance --features version32 --test visibility rebase
cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity -- --skip exhaustive_
mkdir -p target/stm-audit
for target in x86_64-unknown-none aarch64-unknown-none
do
  cargo +stable check --locked --target "$target" -p effect-stm-delegation --no-default-features
  cargo +stable check --locked --target "$target" -p effect-stm --features delegation
  cargo +stable check --locked --target "$target" -p effect-stm --no-default-features --features delegation,all-backends
  cargo +stable tree --locked --target "$target" -p effect-stm --features delegation \
    --edges normal,no-proc-macro --format '{p} [{f}]'
  for feature in ss-stm all-backends ss-stm,effect-stm-backends/version32 all-backends,effect-stm-backends/version32
  do
    cargo +stable check --locked --target "$target" --no-default-features \
      -p stm-workloads -p effect-stm-backends --features "effect-stm-backends/$feature"
    label=$(printf '%s' "$feature" | tr / -)
    report="target/stm-audit/$target-$label.txt"
    cargo +stable tree --locked --target "$target" --no-default-features \
      -p stm-workloads -p effect-stm-backends --features "effect-stm-backends/$feature" \
      --edges normal,no-proc-macro --prefix none > "$report"
    test -s "$report"
    if grep -E '^(effect-)?stm-(reference|compiler|ir|macros|fixtures|host|delegation|bench) ' "$report"
    then
      exit 1
    fi
  done
done
cargo +stable tree --locked -p effect-stm-delegation --edges normal,no-proc-macro
```

委譲を選んだターゲットでは `effect-stm-host` と `std` feature が入らないことを確認する。
最後のコマンドでは `effect-stm-delegation` から `effect-stm-core → effect-stm-spi` と `effect-stm-sync → atomic_refcell` の2経路になる。
[比較と計測範囲](../../bench/ss-stm/README.md)に通常版と返信待ち計測版の実行手順を示す。

## 長い取引

[上限付きループ](../../docs/spec/dsl/README.md)の検証では、生成コードを論理 ID で動く参照実装と照合する。
予算は実行経路長 `k` と静的上限 `K` の前後を含める。競合は各 SPI 操作へ個別に注入する。
実際の方式では同じワーカーを中止直後に再利用し、独立した配列モデルとも照合する。
`opacity` では最終回に失敗する試行も含め、実行履歴の全接頭辞を検査する。

```sh
cargo +stable test --locked -p effect-stm-ir -p effect-stm-compiler --test repeat
cargo +stable test --locked -p effect-stm-compiler --test repeat_codegen
cargo +stable test --locked -p stm-conformance --test differential -- long::
cargo +stable test --locked -p stm-conformance --features version32 --test long_transactions
cargo +stable test --locked --release -p stm-conformance --features version32 --test differential -- long::
cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity -- long:: --skip exhaustive_
```

[検証記録](../../docs/validation/long_transactions.md)にスタックとコードサイズ、QEMU の再実行手順を示す。

## 版幅ごとの回帰試験

`version32` を有効にすると、既定の64ビット型に加えて `stm_backends::v32` の32ビット型も検査する。Global Lock は共通。
固定長 Pool の基準12組では、4種類の空き管理と TL2・NOrec の組を32ビット版でも繰り返す。
区画版の5種類の空き管理と6方式の排他保守では、全区画を同じ幅で扱う。
`wide` は大きなセル数で C09 を繰り返す独立の feature である。

```sh
set -eu
cargo +stable test --locked -p effect-stm-backends --all-features
cargo +stable test --locked -p effect-stm-alloc --features version32 --lib
cargo +stable test --locked -p stm-conformance --features version32 \
  --test shared --test shared_model --test shared_storage \
  --test common --test transfer --test sequential --test pool_matrix --test differential \
  --test rebase --test seglist --test segmented --test segmented_matrix \
  --test typed_layout --test growth --test long_transactions
cargo +stable test --locked -p stm-conformance --features version32 --test visibility rebase
cargo +stable test --locked --release -p stm-conformance --features version32 --test differential
cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity -- --skip exhaustive_
```

有限探索では下記の32ビット版と同じ交代回数、打切り、接頭辞検査を使う。
VW4 の比較では、両幅に共通する6方式の履歴から実行順と完了件数を照合した。
区画の配置で変わる予算値などの初期状態は幅ごとに検査し、比較対象から外した。

| 探索範囲 | 幅ごとのファイル数 | 幅ごとの完了件数 |
|---|---:|---:|
| 固定長と DSL 拡張 | 51 | 2,512,974 |
| 区画版 | 6 | 1,322,180 |
| 保守前後の組合せと書込み後の交代 | 12 | 4,936,264 |

全69対で実行順と探索結果が一致し、打切りと失敗は0件だった。保守前後は片側1回までの
割込みを組み合わせた探索に、両側で書込み後に交代する各方式4件を加えている。
この件数は指定の上限内の探索に限られる。

固定長・区画版・保守前後の履歴は方式 ID ごとに保存する。64ビット型の ID は
`-64` で終わる。出力先が重なる探索は同時に起動しない。例えば TL2 の64ビット版は次のように1行ずつ再生する。

```sh
for kind in fixed segmented rebase
do
  case "$kind" in
    fixed) dir=stm-opacity; test_name=explore::replay_wide_tl2 ;;
    segmented) dir=stm-segmented-opacity; test_name=explore::segmented::replay_segmented_tl2_wide ;;
    rebase) dir=stm-rebase-opacity; test_name=explore::segmented::rebase::replay_rebase_tl2_wide ;;
  esac
  STM_REPLAY="$(grep -m1 -v '^#' "target/$dir/tl2-bounded-64.txt")" \
    cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity \
    "$test_name" -- --exact --ignored --nocapture
done
```

[検証手順](../../docs/developer/testing.md)の
単独方式と全方式を64ビット単独、32ビット単独、両幅の3構成で検査する。下記は Stable の各ターゲットが導入済みのときの例。

```sh
set -eu
for extra in '' ,version32 ,version32,version64
do
  for feature in ss-stm global-try tl2-bounded norec-bounded dctl-bounded dcotl-bounded 2plsf-bounded multiverse-bounded all-backends
  do
    cargo +stable test --locked -p effect-stm-backends --no-default-features --features "$feature$extra"
    for target in x86_64-unknown-none aarch64-unknown-none
    do
      cargo +stable build --locked -p effect-stm-backends --no-default-features --features "$feature$extra" --target "$target"
    done
  done
done
cargo +stable check --locked -p effect-stm-backends --target thumbv7em-none-eabi --no-default-features --features all-backends,version32
if cargo +stable check --locked -p effect-stm-backends --target thumbv7em-none-eabi \
    --features all-backends 2>target/version64-negative.log
then
  exit 1
fi
grep -F 'version64 requires 64-bit atomic operations' target/version64-negative.log
```

## 標準取引の履歴検査

対象は `tests/opacity/explore.rs` の取引の組で、ワーカー 2、セル 2、各 1 試行、
試行ごとの読書き合計は最大 3 回。実行可能なワーカー間の途中交代を最大 2 回とする。
最初の選択と相手の終了に伴う交代は数えない。この境界内で選択列を全探索する。
結果の適用範囲はこの取引集合と `SeqCst` の境界内に限られる。

`target/stm-opacity/<方式ID>.txt` の `#` 行に条件と件数を、他の行にケース名と選択列を記録する。
各桁は実行するワーカー兼試行 ID で、SPI 操作の呼出、応答、バックエンドの load・store・CAS・ビット更新を
それぞれ 1 ステップとして進める。通信やローカル計算は選択の対象外とする。
各ケースの交代回数ごとに最初の選択列を自動再生し、履歴・要求結果・最終値を照合する。
個別に確認するには、記録した行を `STM_REPLAY` に指定する。
以下で方式 ID に `-64` がない例は32ビット版の履歴を使う。
従来の再生試験名を維持するため、32ビット版の再生には `version32` を指定する。

```sh
STM_REPLAY="$(grep '^c05 ' target/stm-opacity/global-try.txt | head -n 1)" \
  cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity \
    replay_global -- --ignored --nocapture
STM_REPLAY="$(grep '^c05 ' target/stm-opacity/tl2-bounded.txt | head -n 1)" \
  cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity \
    replay_tl2 -- --ignored --nocapture
STM_REPLAY="$(grep '^c05 ' target/stm-opacity/norec-bounded.txt | head -n 1)" \
  cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity \
    replay_norec -- --ignored --nocapture
```

TL2 では時計と版付きロックの読取も `Load`（64ビット版は `Load64`） として 1 ステップずつ実行する。
C10 では更新先のロック取得直後に保持者を止め、同じセルの読取競合を確認する。
NOrec では番号の読取を `Load`（64ビット版は `Load64`）、既読値の再検証と候補の再読をそれぞれ `Candidate` として記録する。
C10 では更新者が CAS で奇数を取得した直後に止め、競合側が開始時に試行上限に達することを確認する。

[DCTL](../stm-backends/guide.md#dctl) と [DCOTL](../stm-backends/guide.md#dcotl) は
標準取引に共通の C01〜C10 と方式別の試験を実行する。
作業領域を作る際の ID 発行は試行の外で行う。観測器は書き手の ID を
初期状態 0、自分 1、他者 2、ロック中は版幅の最大値で記録する。比較や CAS は実際の ID を使う。
`writer_step` はセルの書き手操作だけを受け取り、同じ値の時計・版の操作と区別できる。
64ビット型の書き手は `Load64`・`Store64`・`Cas64` を使う。
`wide_equal_low_halves_preserve_every_prefix` は下位32ビットが同じ2者の
明示中止と途中更新による読取競合を各接頭辞で検査する。
既存の探索件数は旧構成の実績であり、[拡張後の再生範囲](../../bench/exhaustion/README.md)と区別する。
C10 では書込ロックの取得直後に止める。保持者の再開後は、
別のワーカーが同じ版を読む際に時計を進めるための競合を1回ずつ確認する。

`deferred-dctl-bounded.txt` と `deferred-dcotl-bounded.txt` には
最初にワーカー0が初期値と同じ値を書き、版1を残す場面を記録する。
`equal-writer` はそのまま両者が書き、`writer-aba` と `lock-aba` は先に競合させて時計を2に進める。
後者では、別の更新を挟んで同じ書き手 ID が再び現れる場合の読取と取得をそれぞれ調べる。
この準備は探索範囲の外で行う。別の停止点試験では、更新者の時計取得後に第三者が時計を進めてから
読者を開始し、書き戻し前の値を仮読取する前に競合を検出することを調べる。

DCOTL の `overwrite-dcotl-bounded.txt` ではワーカー0が版1で公開した `[0, 100]` から、
ワーカー0の先頭セルの加算とワーカー1の `[30, 70]` への上書きを競合させる。
加算の読取後に上書きが成功すると、版1のまま書き手が変わる。
先頭セルをロックできても古い値に基づく加算をコミットできないことを検査する。

次の DCTL の例はワーカー1が6ステップ目で先頭セルの60を仮読取した直後に切り替える。
ワーカー0の更新で書き手 ID が元に戻っても、版が変わるため60を本体に渡さず `Read` で中止する。
DCOTL の例はワーカー0の9ステップ目の `ReadOut` の直後にワーカー1を最後まで動かす。
ワーカー0は再開後に `Validation` で中止する。どちらも最終値は `[30, 70]` となる。

```sh
cargo +stable test --locked -p effect-stm-backends --no-default-features --features dctl-bounded
STM_REPLAY="$(grep -Em1 '^writer-aba 1{6}0+1+$' target/stm-opacity/deferred-dctl-bounded.txt)" \
  cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity \
    replay_dctl -- --ignored --nocapture
cargo +stable test --locked -p effect-stm-backends --no-default-features --features dcotl-bounded
STM_REPLAY="$(grep -Em1 '^read-own-overwritten 0{9}1+0+$' target/stm-opacity/overwrite-dcotl-bounded.txt)" \
  cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity \
    replay_dcotl -- --ignored --nocapture
```

[2PLSF](../stm-backends/guide.md#2plsf) では読者と参加枠のビット更新を
`FetchOr` と `FetchAnd` で記録する。各イベントの引数は更新に使うマスク。
C05〜C07 は、読取後に止まった試行が読取ロックを保持するため、後続の書き手が
`WriteLock` で中止する。C10 では参加枠の確保を通過し、書き手欄を取得した時点で停止する。
もう一方の読取が3試行で上限に達した後、保持者を再開して両方の作業領域を再利用する。

`locks-2plsf-bounded.txt` には、読取成功と明示中止の並行実行 `reader-pair`、
2セルを上書きする競合 `writer-priority`、反復読取後の昇格を含む `upgrade-priority` がある。
下の例では、ワーカー0の最初の読取後にワーカー1が書き手欄を確保して優先順位1を公表する。
ワーカー0は反復読取ができるが、昇格時に優先順位2を割り当てられ、
先に競合したワーカー1に譲る。最終値は `[1, 0]`。

```sh
cargo +stable test --locked -p effect-stm-backends --no-default-features --features 2plsf-bounded
STM_REPLAY="$(grep -Em1 '^upgrade-priority 0{10}1{18}0+1+$' target/stm-opacity/locks-2plsf-bounded.txt)" \
  cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity \
    replay_2plsf -- --ignored --nocapture
```

[Multiverse](../stm-backends/guide.md#multiverse) の基本探索では、両者が単一版で開始する。
C10 は書き手が番号を奇数にした直後に停止し、競合側が3回とも `Begin` で中止することを確かめる。
追加の `versioned-multiverse-bounded.txt` では、探索前に初期値と同じ値を公開する書き手を
同じ位置で止め、ワーカー0を一度だけ開始競合させる。書き手が版4を公開してから探索を開始し、
ワーカー0は多版の経路で読者登録を行う。登録中の交代も探索対象に含める。

次の3例はワーカー0の最初の読取が本体に返った直後にワーカー1を最後まで動かす。
`old-pair` と `old-abort` では、残高が `[60, 40]` から `[30, 70]` に変わっても、
ワーカー0は60と旧版の40を読み、前者は100を返し、後者は明示中止する。
`switch-update` ではワーカー0が旧版の0を再読できても、書込への移行時に
`Validation` で中止し、ワーカー1の加算結果 `[1, 100]` が残る。

```sh
cargo +stable test --locked -p effect-stm-backends --no-default-features --features multiverse-bounded
for scenario in old-pair old-abort switch-update
do
  STM_REPLAY="$(grep -Em1 "^$scenario 0{11}1+0+$" target/stm-opacity/versioned-multiverse-bounded.txt)" \
    cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity \
      replay_multiverse -- --ignored --nocapture || exit 1
done
```

検査器は各接頭辞で両方の逐次順を試し、実時間順と本体に返した値を照合する。
`Candidate` は未検証の値で、読取値としては `ReadOut(Ok(...))` を使う。
コミットの応答待ちは成功・中止の両方を許す。全試行の終了後には共有値も照合する。
違反時は同じディレクトリの `<方式ID>.failure.txt` に再生用の完全な選択列と最短の失敗接頭辞を保存する。
最後の応答の次に最終値、さらにその次に要求結果と各試行の終了理由・計数の一致を検査する。

## DSL 拡張の試験

`cargo +stable test --locked -p stm-conformance --test differential -- --show-output`
の `bounds` 行には取引、プログラムハッシュ、展開後の全命令数、仮想レジスタ数、静的な命令・読取・書込上限、
試験時の容量、基準経路の結果と命令数を出力する。`observed` は中止と競合を含めて
各試行で観測した命令数・読取ログ長・書込ログ長の組で、重複を除いている。
`tests/differential/extensions.rs` の `exercise` は各ケースの末尾に、成否・競合を含めた
成分ごとの最大値 `max` と静的上限から最大値を引いた `gap` もこの順で記録する。
3成分が同じ試行で最大になるとは限らない。どれか1成分でも上限を超えた試行はその場で失敗する。
命令数は参照実行で数え、各予算で AOT の操作列と結果も照合する。
`--release` でも同じ検査を行う。`--test sequential` は各方式と独立モデルで
100 seed × 1,000 要求を実行し、試験専用の SPI ラッパーから毎回全セルを再読する。

拡張取引の有限探索も `--features model,version32 --test opacity` で実行する。
`target/stm-opacity/<試験名>-<方式ID>.txt` にセル数、操作数上限、初期値、選択列、
完了件数と打切り件数を残す。交代上限、失敗接頭辞の記録と再生は標準試験と共通。
例えば `bits-global-try.txt` の `bit-flip` 行を `STM_REPLAY` に指定すると同じビットを
2要求が反転する履歴を `replay_global` で再生できる。

### M6-2 の実行条件での照合

計測と同じ `N=1024, R=17, W=8`、予算256の AOT 取引を Global Lock、TL2、NOrec で検査する。
`wide` の逐次試験では各方式・各 seed（1〜100）でストアを初期化し、ワーカー0が
同じ作業領域で1,000要求を順に実行する。試行上限は8。競合なしの1試行で返る結果と、
各要求後に `Inspect` で1セルずつ読み直した未使用域を含む全1,024セルを独立モデルと照合する。
不一致は方式・seed・0始まりの要求番号を手掛かりに同じコマンドで再現できる。
入力生成は計測クレートから独立しており、ワーカーごとに SplitMix64 を
`seed ^ (worker << 32)` で初期化する。

```sh
cargo +stable test --locked -p stm-conformance --features wide --release --test sequential m6_ -- --show-output
cargo +stable test --locked -p stm-conformance --test operators
cargo +stable test --locked -p stm-conformance --test opacity m6_bit_flip_without_a_shared_log
```

**bit-flip**　全セルを0で初期化し、1要求につき乱数を1個消費して `next() % 32` のビットを
スロット0で反転する。逐次モデルはビットごとの要求数の偶奇から旧値を求め、加減算で共有語を復元する。
別の2ワーカー試験では seed 11・29、試行上限1・8、各1,000要求で、観測フックや共有履歴を使わない。
各ワーカーが成功したマスクの XOR、各ビットの成功数、旧値1の回数を手元で数え、終了後に合算する。
成功数 `m` に対する旧値1の回数 `⌊m/2⌋`、共有語と XOR の一致、残り1,023セルの不変性を確認する。
交代順や競合数は固定しない。

小容量の `c09_bit_flip_and_test_and_set` はシフト量32・33も含む。実方式の `operators` は
`Arithmetic`、`ReadFull`、`WriteFull`、書込記録後の予算6での `Budget` の後に
同じストアと作業領域で次の要求を実行する。差分試験は予算0〜8、各 SPI 境界への競合注入、
コミット準備の競合後に別の語を再読する場合を含む。正常経路では上限と観測最大値がともに
`[7, 1, 1]`、差が `[0, 0, 0]` になる。

有限探索では初期値 `[0]` の1セルに対して2ワーカーがそれぞれビット31を反転する。
各1試行、読書き合計最大2回、途中交代最大2回。中止・実行中を含む全接頭辞を検査する。
上記の `--features model,version32 --test opacity` の全件実行後、`bits-<方式ID>.txt` で
`completed`、`cutoff=0`、`shortest_failure=None` と選択列を確認する。
反例があれば `bits-<方式ID>.failure.txt` の先頭行を `STM_REPLAY` に渡し、続く
`prefix` と履歴から最短の失敗接頭辞を調べる。例として TL2 の1列を再生する。

```sh
STM_REPLAY="$(grep -m1 '^bit-flip ' target/stm-opacity/bits-tl2-bounded.txt)" \
  cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity \
    replay_tl2 -- --ignored --nocapture
```

**ring**　スロット0〜255を実効容量255のキュー、256・257を先頭・末尾とする。
初期値は先頭0、末尾128、スロット0〜127に ID 1〜128、残りは0。
ワーカーごとに500組の挿入・取出しを作る。組ごとに乱数を1個消費し、
下位ビットが0なら挿入を先に、1なら取出しを先に行う。
挿入 ID は `129 + worker × 500 + pair`（どちらも0始まり）。
`wide` の `m6_ring` は `VecDeque` から取出し ID と挿入位置を求め、取出し済みの
スロットも含めて照合する。逐次実行では要素数が127〜129なので、空・満杯は別に検査する。

```sh
cargo +stable test --locked -p stm-conformance --test arrays
cargo +stable test --locked -p stm-conformance --test sequential ring
cargo +stable test --locked -p stm-conformance --test opacity -- \
  --exact ring_fifo_without_an_observer m6::m6_ring_without_a_shared_log
```

`arrays` は空の取出しと満杯の挿入でそれぞれ `WouldBlock` を確認し、255件の挿入と
取出しを2周行う。`ring_discards_buffered_writes_and_reuses_context` は末尾255で
1セル目の書込後の `WriteFull`（`W=1`）と2セル目の書込後の `Budget`（予算15）を起こす。
各失敗直後の全258セルが不変で、同じ作業領域で取出しに成功し、先頭だけが進むことを確認する。
差分試験では予算0〜17を使う。`g03_ring_reloads_positions_and_resolves_the_new_slot` は
コミット直前の競合を注入し、模擬ストアの読取応答で先頭・末尾が (254, 255) から
(255, 0) に進む状況を作る。再試行時の挿入先は255から0、取出元は254から255に変わる。
両操作の観測最大値はそれぞれ `[16, 2, 2]`、`[16, 3, 1]`、差はともに `[0, 0, 0]`。

共有履歴なしの試験は長さ3での生産者・消費者間の FIFO と、長さ256での
2ワーカーのペア列（seed 11・29、試行上限1・8）を分ける。後者では成功した挿入の
戻り位置の度数、最終位置、初期・挿入 ID と取出し・残存 ID の多重集合、未使用域を照合する。
FIFO の並行履歴は長さ3の有限探索で確認する。初期5セルは `ring-empty` が `[0,0,0,2,2]`、
`ring-full` が `[0,11,22,1,0]`、`ring-wrap` が `[0,0,22,2,0]`。
ワーカー0は99を挿入、ワーカー1は取出しを行い、各1試行、読書き合計最大4回、途中交代最大2回。
全接頭辞の opacity と、同じ逐次順での FIFO 結果・全セルを検査する。
全件探索後は `ring-<方式ID>.txt` の各ケースの完了数と `cutoff=0 shortest_failure=None`
を確認する。反例は `ring-<方式ID>.failure.txt` の先頭行を再生し、`prefix` までを調べる。
例えば NOrec の折返しの選択列を次のように再生する。

```sh
STM_REPLAY="$(grep -m1 '^ring-wrap ' target/stm-opacity/ring-norec-bounded.txt)" \
  cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity \
    replay_norec -- --ignored --nocapture
```

**array-sum8**　各セルをスロット番号で初期化する。1要求ごとに乱数を1個消費し、
下位7ビットで128組から選んだ組の先頭 `b = 8 × (next() % 128)` を使う。
`wide` の `m6_array_sum8` は独立した配列の `b..b+8` の総和と各戻り値を照合し、
全セルの不変性と100 seed 全体で全128組を読んだことを確認する。
共有履歴なしの試験では2ワーカーが seed 11・29、試行上限1・8で各1,000要求を実行し、
成功値 `8b + 28` と終了後の全セルを検査する。Global Lock の開始競合による再試行と
上限到達を許す。更新がないので TL2・NOrec はすべて1試行で成功する。

```sh
cargo +stable test --locked -p effect-stm-compiler --test compile
cargo +stable test --locked -p effect-stm-ir --test verify
cargo +stable test --locked -p stm-conformance --test visibility public_call_compiles_but_internal_state_and_live_borrows_are_protected -- --exact
cargo +stable test --locked -p stm-conformance --test loops
cargo +stable test --locked -p stm-conformance --test sequential loop_cases
cargo +stable test --locked -p stm-conformance --test opacity -- \
  --exact update_before_the_final_iteration m6::m6_array_sum8_without_a_shared_log
```

`loops` は `sum8` の `ReadFull`、`Arithmetic`、予算25での `Budget` と直後の再利用、
`fill8` の先行書込後の `WriteFull`、`Arithmetic`、`Budget` での破棄を調べる。
差分試験では予算0〜27を使う。最終反復の読取で競合を注入すると、予算24以上で
再試行が先頭の値を99から1に読み直す。予算24・25では `Budget`、26・27では和8を返す。
通常経路とこの再試行の観測最大値は
`[26, 8, 0]`、静的上限との差は `[0, 0, 0]`。

有限探索の `sum8-fill8` は0で初期化した8セルに対するワーカー0の総和とワーカー1の
1〜8の一括書込を対象とする。各1試行、読書き合計最大8回、途中交代最大2回。
全接頭辞を検査し、成功した総和は同じ逐次順で0または36になることを確認する。
上記の全件探索後に `loops-<方式ID>.txt` の完了数と `cutoff=0 shortest_failure=None` を確認する。
反例があれば `loops-<方式ID>.failure.txt` の先頭行を `STM_REPLAY` に渡し、
`prefix` までの呼出しと応答を調べる。次の例は TL2 の1列を再生する。

```sh
STM_REPLAY="$(grep -m1 '^sum8-fill8 ' target/stm-opacity/loops-tl2-bounded.txt)" \
  cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity \
    replay_tl2 -- --ignored --nocapture
```

**list8**　スロット0から `Arena<32, ListNode>` を置き、ルートは1、ノード番号 `i = 1..=8` の
値はスロット `2i−1` に `i`、リンクは `2i` に次の番号を入れる。末尾リンクと残りは0。
10要求ごとにキー0〜8と交換を表す9を昇順に並べ、`i` を9から1まで下げながら
`i` 番目と `next() % (i+1)` 番目を交換する（0始まり、1組9乱数）。
`wide` の `m6_list8` は各キーの在否と交換の成功値1を確認し、交換回数の偶奇から
先頭2ノードの順序を決め、全リンクを復元する。各要求後の全セル一致により長さ8、
非循環、値と未使用24ノードの不変性も確認する。共有履歴なしの試験では2ワーカーが
seed 11・29、試行上限1・8で各1,000要求を実行し、成功値と上限到達時の競合理由を検査する。
交換成功数だけを終了後に合算し、復元した配列と全セルを照合する。

```sh
cargo +stable test --locked -p stm-conformance --test arena
cargo +stable test --locked -p stm-conformance --test sequential node_cases
cargo +stable test --locked -p stm-conformance --test differential list8 -- --show-output
cargo +stable test --locked -p stm-conformance --release --test differential list8 -- --show-output
cargo +stable test --locked -p stm-conformance --test opacity -- --exact \
  arena_races::replacement_during_search arena_races::search_and_reorder_without_a_shared_log \
  m6::m6_list8_without_a_shared_log
```

`arena` は9件目や循環が残るときの `Aborted(3)`、不正参照の `OutOfBounds`、
17セル目での `ReadFull`（`R=16`）、交換の先行書込後の `WriteFull`（`W=1`）と
`Budget`（予算18）、失敗直後の作業領域再利用を調べる。通常の8件でこれらの終了は認めない。
差分試験の `list8` は模擬ストアで初回のコミット準備に競合を入れる。初回に見える順序は
2→1→3、再試行は1→2→3。探索の予算は0〜70で、位置 `n` の命中は `8n+1` 命令・
`2n` 読取、不在は69命令・17読取。キー1の読取数は4→2、キー2は2→4に変わる。
キー2で予算9〜16なら競合後の再試行で `Budget` となる。交換の予算は0〜20で、
3セルの保留書込を破棄し、読み直したルートと2リンクから再計算する。
全キーを通じた探索と交換の観測最大値は順に `[69, 17, 0]`、`[19, 3, 3]`、
静的上限との差はともに `[0, 0, 0]`。探索は `retry key=` の行にキー別の最大値と差も残す。

有限探索の `search-swap` は先頭5セルが `[1,10,2,20,0]`、残り60セルが0の2件リストを使う。
ワーカー0は交換、ワーカー1は20の探索。各1試行、読書き合計最大6回、途中交代最大2回で、
中止・実行中を含む全接頭辞を検査する。全件探索後は `nodes-<方式ID>.txt` の完了数と
`cutoff=0 shortest_failure=None` を確認する。反例があれば `nodes-<方式ID>.failure.txt` の
先頭行を `STM_REPLAY` に渡し、`prefix` までの観測を調べる。TL2 の1列を再生する例を示す。

```sh
STM_REPLAY="$(grep -m1 '^search-swap ' target/stm-opacity/nodes-tl2-bounded.txt)" \
  cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity \
    replay_tl2 -- --ignored --nocapture
```

### 取引と上限

表の `K` は最長経路、`R` と `W` は異なるセルの静的上限。容量が下回る場合も、
実際に新しいログ枠が必要になった命令まで実行できる。
標準5負荷は `transfer.rs` で基礎となる取引の上限を固定している。

| モジュール | 取引 | K | R | W |
|---|---|---:|---:|---:|
| bank | read8 | 16 | 8 | 0 |
| bank | increment | 4 | 1 | 1 |
| bank | transfer | 11 | 2 | 2 |
| bits | test_and_set, bit_flip | 7 | 1 | 1 |
| bits | after_write | 23 | 0 | 1 |
| bits | guarded | 12 | 0 | 0 |
| ring | enqueue, enqueue3 | 16 | 2 | 2 |
| ring | dequeue, dequeue3 | 16 | 3 | 1 |
| ring | copy_at | 8 | 3 | 1 |
| ring | alias | 10 | 2 | 2 |
| loops | sum8 | 26 | 8 | 0 |
| loops | find8 | 35 | 8 | 0 |
| loops | fill8 | 25 | 0 | 8 |
| loops | stop | 38 | 0 | 3 |
| nodes | contains8 | 69 | 17 | 0 |
| nodes | pop_front | 14 | 3 | 2 |
| nodes | swap_front | 19 | 3 | 3 |
| nodes | child | 10 | 4 | 0 |
| nodes | edit | 37 | 3 | 6 |

`ring` は配列の後に先頭と末尾を置く。長さ256と3のそれぞれについて挿入と取出しを
各 seed で1,000件ずつ混ぜ、独立した `VecDeque` と突き合わせる。長さ3の並行試験では
空・満杯・折返しから各1件を試す。SPI 履歴を説明できる同じ逐次順で、FIFO の結果と
全5セルが一致することを求める。観測用のフックを使わない2スレッド試験も別に行う。

`loops` の `sum8` は初期値1命令、場所解決・読取・加算の8組と返却1命令で
26命令、仮想レジスタ25個。補助関数で探索する `find8` の先頭一致は7命令で終了する。
`sum8-fill8` は同じ8セルの総和と一括書込を並行させる。別に最後の読取直前で停止し、
競合時に引継ぎ変数と予算を初期化して先頭から再開する経路を確認する。

`nodes` の逐次試験では順序を入れ替えた0〜12個のノードに対し、先頭交換、探索、
先頭の切離しを各 seed で1,000組実行する。各操作後に独立した順序列から65セルを
復元し、切り離したノードの値とリンクも照合する。8件目での一致には16セル、
続きの有無の判定には17セルが必要になる。左右の子は3ノードの木で別に確認する。
`child` の静的上限は左右両方の命令を合算して4読取、実行時は片側の最大2読取。
`edit` は `value`、`left`、`right` を選んで更新する。右の子に範囲外の番号を指定すると
`node` が `OutOfBounds` を返し、先行するルート更新も破棄する。

`nodes-<方式ID>.txt` は同じ先頭の切離し、先頭2個の交換と探索、不正な末尾リンクに
達する探索と切離しを記録する。初期リストは2件、各試行は読書き合計最大6回。
失敗した試行についても、呼び出したスロットの列が逐次実行の接頭辞であることを検査する。
別の試験で探索中に先頭を切り離し、楽観方式の再試行と Global Lock の競合上限を確認する。

`pop_front` と `swap_front` は非循環リストを前提にする。`swap_front` は異なる先頭2ノードが
ない場合（空、1件、先頭の自己リンク）に `WouldBlock` を返す。長い循環や複数親の検出は
行わない。`contains8` は循環時にも最大8件で探索を終え、続きがあれば `Aborted(3)` を返す。

### 固定プールと空き管理

[参照フィールド](../../docs/spec/containers/README.md)を持つ型 T では、名前付き配置の `nodes: Pool<L, T, FreeList>` に1つのプールを宣言し、
`db.nodes()` または `db.pool_for_worker(worker)` を各取引に渡す。スカラーの `Pool<L, u32>` も同じ形状の同じ予約を使う。
追加の値や配列は別の Fixed 領域に宣言する。物理画像や不正なリンクを調べる試験は[試験専用の生成モジュール](fixtures/src/lib.rs)の内部で実行する。
先頭の2セルは root、tail。その後にノードごとの状態1セルと参照を含む全フィールド C セルを置く。
状態は `(世代 << 1) | 使用中フラグ`、参照は `(世代 << b) | 1始まりの番号` で、
`b` は L のビット長。空は0。FreeList は末尾1セルに空き先頭の番号を置き、
空きノードの最終語に次の番号を持つ。

`effect-stm-ir` の検証器が生成した固定手順を命令ごとに数える。例えば FreeList の
`alloc` は先頭読取、候補検査、状態読取、空き検査、次番号読取、番号検査、
先頭更新、世代更新の計算、状態更新、値と全リンクのゼロ書込の順で `9 + C` 命令。
状態の再確認を要する場所解決や書込にも予算がかかる。空を許す場所で0を復号したときは
状態読取と世代照合を短絡する。表の `I` は展開後の全命令数、`K` は前方分岐を含む
最長経路、`regs` は内部読取の一時レジスタを含む。各方式の定数は
`取引::Bounds::<FreeList>::K` などから取得する。

| FreeList の取引 | I | K | regs | R | W |
|---|---:|---:|---:|---:|---:|
| pools::put | 25 | 25 | 9 | 6 | 6 |
| pools::take | 28 | 27 | 12 | 6 | 4 |
| pools::peek | 14 | 13 | 7 | 4 | 0 |
| pools::cycle | 123 | 59 | 49 | 6 | 6 |
| pools::put4 | 41 | 41 | 16 | 11 | 7 |
| pools::take4 | 35 | 34 | 15 | 10 | 4 |
| layout::mixed | 71 | 71 | 32 | 12 | 10 |
| layout::clear | 65 | 65 | 29 | 11 | 10 |
| layout::regular | 5 | 5 | 4 | 2 | 0 |

`pools` は容量1での再利用、二重解放、古い参照の逆参照・格納、
右辺の補助関数が書込先を解放するケース、容量4での空き順を扱う。
`layout` は2本のリンクと tail を持つプール、配列、単一セルを併用する試験用取引。
`mixed` が作った自己リンクを `clear` が解放・再確保し、両リンクと値の初期化を確かめる。
各組を空から開始する。

`--test pool_faults` は3方式で実際に書込ログを更新した直後に失敗を注入する。
各書込後の予算切れと、実際にログ容量を絞った場合も別に検査する。世代上限などの
初期状態は試験専用の SPI ラッパーで構築し、本番用の管理領域にアクセスするAPIは設けない。
`--test sequential` では空き順と世代を独立に再構成し、実際のセルからも使用中と空きの
全ノードをたどって重複・欠落を検査する。

`pools-<方式ID>.txt` には最後の空き1件の競合、解放と再割当を含む更新と読取、
その更新を明示中止する場合を記録する。6セルで読書き回数は各試行最大12、19、17回。
容量1で空・満杯から挿入と取出しを競合させる2例も各試行最大12回で検査する。
通常試験では古いルートを読んだ直後のスレッドを止めて別の試行で世代を進める。
観測フックを外した試験では両ワーカーで確定した値の集合と割当回数から最終世代を照合する。

### Bitmap と HierarchicalBitmap

`stm-workloads` で管理方式の feature を1つでも指定すると、選んだ方式だけの
`run` と `Bounds` を生成する。管理方式を指定しなければ全方式を生成する。
マーカー型と初期化関数は共通。対象外の方式で取引を実行しようとするとコンパイルに失敗する。
複数方式があるプール取引では `words::change1025::Bounds::<stm::Bitmap>::K` のように
方式を指定して上限を参照する。非プール取引と単独構成では取引直下の定数も利用できる。
Cargo は依存元が要求した feature を統合する。他の依存元の指定により生成対象が
変わり得るため、必要な方式は明示し、プールの上限は常に `Bounds::<M>` で参照する。
このクレートの dev-dependencies でも試験に必要な全方式を明示している。

```sh
for scheme in free-list bitmap hierarchical-bitmap worker-free-list
do
  cargo +stable build --locked -p stm-workloads --no-default-features --features "$scheme"
done
cargo +stable test --locked -p stm-conformance --release --features wide --test sequential words::change10
```

空きビットは1、語内の下位ビットが若い番号。葉を番号順に置き、その後に各親段を
下から順に並べる。各段の最終語の余分なビットは0。解放したノードの値とリンクは
再確保時に消去する。並行時も、各語の更新とノードや root の変更は同じ書込ログに入る。
葉の語数を `m = ceil(L/32)`、葉を含む段数を `h` とする。各段の語数は直下の
語数を32で割って切り上げる。平坦な方式の管理領域は m セル、階層方式は全段の語数の和。
以下は管理操作の展開後の命令上限と、同じセルへの再訪を数えたアクセス上限。

| 方式と操作 | 命令数 | 読取 | 書込 |
|---|---:|---:|---:|
| Bitmap 確保 | 2m + 6 + C | m + 1 | 2 + C |
| Bitmap 解放 | 7 | 2 | 2 |
| HierarchicalBitmap 確保 | 5h + 3 + C | h + 1 | h + 1 + C |
| HierarchicalBitmap 解放 | 4h + 3 | h + 1 | h + 1 |

`words::changeL` は0で取出し、他の入力で追加する取引。L は31、32、33、1023、
1024、1025のいずれか。1025の場合、葉33語、階層版はさらに2語と1語の親段を持つ。
1取引全体の上限は次の通り。実際の走査は最初の非ゼロ語で止まり、親の更新も
子の空きの有無が変化した場合だけ行う。

| change1025 | I | K | regs | R | W |
|---|---:|---:|---:|---:|---:|
| FreeList | 65 | 35 | 26 | 17 | 10 |
| Bitmap | 127 | 98 | 60 | 48 | 9 |
| HierarchicalBitmap | 81 | 44 | 32 | 20 | 13 |
| WorkerFreeList<4> | 71 | 41 | 30 | 20 | 10 |

通常の逐次試験は6容量で全ノードを使い切ってから解放し、各操作の後に全セルを照合する。
100 seed × 1,000要求の追加の乱択試験は33以下では通常試験に含む。3,000セルを超える
残り3容量は上記の `wide` で実行する。各要求後に読取専用の試行で全セルを観測し、
独立に保持した空き番号の列から管理語を再構成する。実際の各語のビットを使った
到達可能性、重複、親子関係、末尾ビットの検査も行う。

`words-<方式ID>.txt` は33ノード中31個が使用中の状態から、同じ葉のビット31を消す
追加とビット30を立てる取出しを競合させる。階層版では親も変更し得る。
初期状態は104セル、各試行の読書き合計の上限は17回。

### WorkerFreeList と全12組の照合

`stm::WorkerFreeList<S>` はノード i をリスト `(i - 1) % S` に割り当てる。
管理領域は S 個の先頭番号。初期状態は各リスト内で昇順、返却は常に所属リストの
先頭に行う。空きノードの最終語を次の番号に使う。確保は固定した
`worker_id % S` から順に調べ、最後のリストから先頭に戻る。
1要求の試行中も再試行間も論理ワーカー番号は変化しない。頭の番号、リンク先ともに
範囲とリストの所属を確認し、世代を使い切った候補は飛ばさない。

既定では各定義で `S = min(L, 4)`。分割数を固定するには `stm_module! {` の直後、
`pub mod` の前に `#[worker_lists(3)]` のように書く。明示した値は対象の全プールで
`1 <= S <= L` が必要。選択した管理方式の展開結果が命令・レジスタ上限に収まることも
必要になる。ホストで同じ既定構成を調べるには `stm_compiler::Selection::WorkerLists`、
固定構成を調べるには `stm_ir::PoolPolicy::WorkerFreeList(S)` を `compile_for` に渡す。

確保は最大 `2S + 7 + C` 命令、読取 `S + 2` 回、書込 `2 + C` 回。
解放は8命令、読取2回、書込3回。管理対象の探索費は確保 O(S)、解放 O(1)。
既読ログの照合費は別途必要で、空のログから全リストを調べると最悪 O(S²) になる。
初期化以外に S 個の先頭を丸ごとコピーする操作はない。

```sh
cargo +stable test --locked -p stm-conformance --test pool_matrix -- --show-output
cargo +stable test --locked -p stm-conformance --test pool_faults
```

`pool_matrix` は3つの実バックエンドで、全管理方式に同じ要求列を与える。
容量1と4でそれぞれ17要求を実行し、各要求の戻り値、失敗理由、試行・競合回数、
世代と管理情報を含む全セルを独立モデルと照合する。全管理方式間で論理結果を照合し、
同じ管理方式ではバックエンド間で入力、プログラムのハッシュ、上限も照合する。
`matrix` 行は方式、管理方式、容量、入力ハッシュ、要求列全体の成功数/要求数、
取引名、プログラムハッシュ、K、R、W の順。入力は先頭位置、形状、初期セルと
論理ワーカーを含む要求列から計算する。失敗を期待する要求を含む。

| 管理方式 | put | take | peek | cycle | put4 | take4 |
|---|---|---|---|---|---|---|
| FreeList | 25/6/6 | 27/6/4 | 13/4/0 | 59/6/6 | 41/11/7 | 34/10/4 |
| Bitmap | 24/5/6 | 26/6/3 | 13/4/0 | 57/6/6 | 40/10/7 | 33/10/3 |
| HierarchicalBitmap | 24/5/6 | 26/6/3 | 13/4/0 | 57/6/6 | 40/10/7 | 33/10/3 |
| WorkerFreeList | 25/6/6 | 27/6/4 | 13/4/0 | 59/6/6 | 47/14/7 | 34/10/4 |

各値は `K/READ_BOUND/WRITE_BOUND`。末尾に4の付く取引だけが容量4。
`workers-<方式ID>.txt` は4分割した18セルで、折返しと別ワーカーの解放、
最後の空きを巡る競合、全体枯渇からの復帰を探索する。各試行の読書き合計は最大21回。
別の試験では折返し直前に優先リストを空から非空に変えて再試行を確認する。
観測フックを使わない4ワーカー試験は、確定した値と世代数の合計、到達可能性、
空きリストの所属と全ノードの被覆を検査する。

## 固定プールの4構造

[取引ソース](../stm-workloads/src/structures.rs)は全方式で共通。
`stm_workloads::explicit::structures` で、構造ごとに空の専用プールを1つ作り、対応する組の
取引だけを使う。スタック、FIFO、リストは形が同じなので、操作の組を混在させないことは
呼出し側の責任になる。各操作は空き管理、世代、構造を1取引でまとめて確定する。

| 構造 | プール | 追加 | 削除 | 境界と順序 |
|---|---|---|---|---|
| スタック | `Pool<4, ListNode>` | `push` | `pop` | 最後に追加した値を返す |
| FIFO | `Pool<4, ListNode>` | `enqueue` | `dequeue` | 最初に追加した値を返す。空からの追加と最後の削除では root と tail を同時更新 |
| 単方向リスト | `Pool<4, ListNode>` | `prepend` | `erase` | 先頭に追加。先頭から最大3件で最初の一致を1件削除。未探索の4件目が残れば `Aborted(3)` |
| 二分探索木 | `Pool<3, TreeNode>` | `insert` | `remove` | 根と左右の葉まで。孫の追加が必要なら `Aborted(3)`。2子の根を消すときは右部分木の最小キーを根に移し、元の右の葉を外して解放 |

追加とキー指定の削除は変更したときに1を返す。リストと木で調べ終えた不在、木の重複挿入は
変更せずに0を返す。木は重複判定、探索境界の判定、確保の順。空の取出しと確保時の枯渇は
`WouldBlock`。0と `u32::MAX` も通常の値・キーとして扱う。
木では左右の参照を `left` と `right` に格納する。両子が常に葉であることは空から帰納的に保たれる。
リストの4件目の探索や孫の挿入と後継の探索を同じ手順で展開すると64レジスタを超える。
この境界を越える入力で失敗しても、探索した部分の変更は残らない。

### 方式別の上限

各欄は `I / regs / K / R / W`。I は全分岐と管理操作を含む展開命令数、regs は内部の一時値を
含む仮想レジスタ数。K は静的な最長経路、R・W は異なる読取・書込セル数の上限で、
同じセルを繰り返し読むときの SPI 呼出回数とは区別する。WorkerFreeList は木で3分割、
他は4分割。追加の `push` と `prepend` は同じ補助関数を展開する。

| 取引 | FreeList | Bitmap | HierarchicalBitmap | WorkerFreeList |
|---|---|---|---|---|
| push, prepend | 43 / 17 / 43 / 11 / 7 | 42 / 19 / 42 / 10 / 7 | 42 / 17 / 42 / 10 / 7 | 49 / 21 / 49 / 14 / 7 |
| pop | 35 / 15 / 34 / 10 / 4 | 34 / 15 / 33 / 10 / 3 | 34 / 15 / 33 / 10 / 3 | 35 / 15 / 34 / 10 / 4 |
| enqueue | 50 / 20 / 50 / 12 / 8 | 49 / 22 / 49 / 11 / 8 | 49 / 20 / 49 / 11 / 8 | 56 / 24 / 56 / 15 / 8 |
| dequeue | 42 / 18 / 41 / 11 / 5 | 41 / 18 / 40 / 11 / 4 | 41 / 18 / 40 / 11 / 4 | 42 / 18 / 41 / 11 / 5 |
| erase | 144 / 62 / 78 / 15 / 12 | 141 / 62 / 77 / 15 / 9 | 141 / 62 / 77 / 15 / 9 | 144 / 62 / 78 / 18 / 12 |
| insert | 130 / 54 / 73 / 15 / 15 | 128 / 58 / 72 / 15 / 15 | 128 / 54 / 72 / 15 / 15 | 138 / 60 / 77 / 17 / 15 |
| remove | 161 / 62 / 68 / 15 / 15 | 156 / 62 / 67 / 15 / 15 | 156 / 62 / 67 / 15 / 15 | 161 / 62 / 68 / 17 / 17 |

### 構造ごとの照合と再生

```sh
cargo +stable test --locked -p stm-conformance --test structures -- --show-output
cargo +stable test --locked -p stm-conformance --test sequential extensions::structures
cargo +stable test --locked -p stm-conformance --test differential structure_cases -- --show-output
cargo +stable test --locked -p stm-conformance --release --test differential structure_cases -- --show-output
cargo +stable test --locked -p stm-conformance --test pool_faults structure_faults
cargo +stable test --locked -p stm-conformance --features model --test opacity -- --skip exhaustive_
```

逐次試験では全12組に同じ100 seedを使う。各seedで追加1,000件と削除1,000件の順を混ぜる。
独立モデルでは列を `VecDeque`、木を根のキーと `BTreeMap` で表す。
各要求の後、戻り値、全セル、空き情報と世代を照合し、実際のルートから全使用中ノードをたどる。
使用中と空きの重複・欠落を検出し、木では中間順巡回の結果をキーの昇順と照合する。
管理方式間ではノード番号を除いた論理状態と結果を比べる。書込を記録する操作では、記録ごとに
失敗を注入し、中止直後の全セルと同じ作業領域での再実行を検査する。

`structures-<方式ID>.txt` の有限探索は18セル、2ワーカー、各1試行、途中交代2回まで。
4管理方式ごとに、同じ先頭の取出し、空・満杯のFIFO、リストの重複追加と削除、隣接削除、
探索境界を変える削除、後継の競合、木の挿入境界を変える削除、同じキーの重複挿入と削除の9組を検査する。
試行ごとの読書き合計はスタック14、FIFO 21、リスト26、木24回以内。
別途、書込後の競合で検索先や終了理由が変わる再試行と、観測フックを使わない4ワーカーでの
確定値・世代・構造の照合を行う。後者では各構造の追加・削除の成功件数がどちらも容量を超えたことを検査する。
この試験の結果は実行時に生じた履歴の範囲に限られる。

```sh
STM_REPLAY="$(grep '^worker-successor ' target/stm-opacity/structures-tl2-bounded.txt | head -n 1)" \
  cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity \
    replay_tl2 -- --ignored --nocapture
```

## DSL の値型

[values](../stm-workloads/src/values.rs) の `enable` は変更前の真偽値を返す。
`confirm=false` のとき、先行する書込は `WouldBlock` で破棄される。
`advance` は `Update` を補助関数と2回の反復に渡す。更新時には指定値を記録した後、
2を加えて同じセルを上書きする。構築式で先に書いた `previous` が更新を実行し、
次の `current` が自己書込を読む。Rust の公開フィールドと参照実行の成分は宣言順に並ぶ。
`scatter` は2セルの配列の先頭に真偽値を記録し、`Update.next` 番目に2を書く。
書込容量1なら添字0は成功、1は `WriteFull`、2以上は `OutOfBounds` となる。
失敗後に全セルが不変で、同じ `Context` を使って直後に成功することを確認する。

```rust
use stm_workloads::explicit::values::{Context, Layout, Stm, Update, advance};
fn example<B: stm::Backend>() -> Result<(), stm::Error> {
    let db = Stm::<B>::with_layout(Layout::fixed([13]))?;
    let x = Update { next: 7, enabled: true };
    let call = advance::bind(&db, db.values().at(0)?, x)?;
    let report = call.run(&mut Context::<_, 1, 1>::new(), stm::Policy::max_attempts(3)?);
    let receipt = report.result?;
    assert_eq!((receipt.previous, receipt.current), (13, 9));
    assert_eq!(db.into_values(), [9]);
    Ok(())
}
```

| 取引 | I | regs | K | R | W |
|---|---:|---:|---:|---:|---:|
| enable | 19 | 11 | 16 | 1 | 1 |
| advance | 17 | 10 | 16 | 1 | 1 |
| scatter | 13 | 7 | 12 | 1 | 2 |

[上限と予算](../../docs/spec/dsl/README.md)に従い、値引数の合計幅と1値の幅は各16、
ハンドルは32個、展開後は256命令・64レジスタまで。`legacy` は開始点 `cf4c507` の
[112構成](tests/v2.txt)の引数、戻り値、v2 ハッシュ、I・regs・K・R・W を照合する。
新しい値を含む差分試験は `run_typed` で入力の型・成分を先に照合し、全予算
`0..=K+1` と各 SPI 操作での競合を試す。逐次試験は各取引・方式で100 seed × 1,000要求。

```sh
cargo +stable test --locked -p stm-conformance --test legacy
cargo +stable test --locked -p stm-conformance --test sequential extensions::values
cargo +stable test --locked -p stm-conformance --test differential value_cases -- --show-output
cargo +stable test --locked -p stm-conformance --release --test differential value_cases -- --show-output
cargo +stable test --locked -p stm-conformance --features model --test opacity -- --skip exhaustive_
STM_REPLAY="$(grep '^advance-discard ' target/stm-opacity/values-tl2-bounded.txt | head -n 1)" \
  cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity \
    replay_tl2 -- --ignored --nocapture
```

`values-<方式ID>.txt` は1セルで `advance` と `enable` の成功・明示的な条件不成立を競合させる。
読書きは各試行最大4回。`scatter-<方式ID>.txt` は2セルで異なる宛先の更新と、
同じ宛先への上書き・範囲外による中止を競合させる。読書きは各試行最大3回。
探索中は交代位置が決まった連続区間をまとめて実行許可する。
各イベントごとの分岐と全接頭辞の検査は維持し、自動・手動再生は1イベントずつ実行する。

### 列挙型と予約判定

[quota](../stm-workloads/src/quota.rs) の `reserve` は要求サイズと管理費用の合計を空き容量と比較する。
例えば空き100で `Request { bytes: 60, own_size: 4 }` を渡すと、残量を36にして
`Ok(Admission::Granted { remaining: 36 })` を返す。予算6では書込を記録したところで
次の構築命令が `Budget` となる。空き63なら6命令で `Ok(Admission::Insufficient)` を返す。
逐次試験は `reserve_scalar` の返す1と直後の残量から許可結果を復元し、0なら不足として、
型付き版と独立した広い整数のモデルの結果・全セルを照合する。

`record` は許可の場合だけ残量を書き、不足なら書込容量0でも成功する。
`audited` は先に監査カウンタを増やす。不足のときも更新が確定するが、
`strict=true` なら `Aborted(7)` で破棄する。これらはそれぞれ独立した取引。
列挙型は16バリアントまで。幅はタグ1と最大ペイロードの合計で16まで。

| 取引 | I | regs | K | R | W |
|---|---:|---:|---:|---:|---:|
| reserve | 10 | 8 | 8 | 1 | 1 |
| reserve_scalar | 8 | 4 | 7 | 1 | 1 |
| record | 5 | 1 | 4 | 0 | 1 |
| audited | 20 | 14 | 15 | 2 | 2 |

`quota-<方式ID>.txt` は初期値 `[100, 7]`、各試行の読書き合計は予約2回、監査付き4回、記録1回。
競合注入で両方向の分岐変更を試す。実バックエンドのテストではコミット直前に別の予約を実行し、
楽観的な方式では再試行が別のアームを選ぶことを検査する。

```sh
cargo +stable test --locked -p stm-conformance --test sequential extensions::quota
cargo +stable test --locked -p stm-conformance --test differential quota_cases -- --show-output
cargo +stable test --locked -p stm-conformance --release --test differential quota_cases -- --show-output
cargo +stable test --locked -p stm-conformance --features model --test opacity -- --skip exhaustive_
STM_REPLAY="$(grep '^quota-audited ' target/stm-opacity/quota-norec-bounded.txt | head -n 1)" \
  cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity \
    replay_norec -- --ignored --nocapture
```

### 整数の演算と明示変換

[小幅整数の試験](tests/small_integers.rs)では、両 DSL の生成コードと参照実行を
`i128` で計算した期待値と照合する。符号別の8ビット全入力、16ビットの境界と固定 seed、
8整数型間の64組の変換、7方式での巻き戻しと再利用を検査する。
[明示レイアウトの差分試験](tests/differential/small.rs)は全語の操作履歴と予算も照合する。
[再現手順と資源の測定結果](../../docs/validation/small_integers.md)を参照。

[integers](../stm-workloads/src/integers.rs) の4取引は先に `u32` の印を読み、
下位1ビットを反転した値を書込ログに記録する。演算結果の `value` と、入力を比較した
`less`、`equal` をまとめて返す。`Op::Neg` は符号付きでは単項負号、`unsigned64` では
`0u64 - a` を選ぶ。`convert` は4型のすべての組合せで `cast::<T>(x)` による
数値変換を行う。各整数は64ビットでも計算上は幅1。この例の共有変数 `Var<u32>` は1セル。

```rust
use stm_workloads::explicit::integers::{Context, Layout, Number, Op, Stm, Width, convert, signed64};
fn example<B: stm::Backend>() -> Result<(), stm::Error> {
    let db = Stm::<B>::with_layout(Layout::fixed([8]))?;
    let mut cx = Context::<_, 1, 1>::new();
    let policy = stm::Policy::max_attempts(3)?;
    let shift = signed64::bind(&db, db.values().at(0)?, Op::Shr, -3, 0, 1)?;
    assert_eq!(shift.run(&mut cx, policy).result?.value, -2);
    let cast = convert::bind(&db, db.values().at(0)?, Number::I32 { n: -1 }, Width::U64)?;
    assert_eq!(cast.run(&mut cx, policy).result, Err(stm::Error::Arithmetic));
    assert_eq!(db.into_values(), [9]);
    Ok(())
}
```

| 取引 | I | regs | K | R | W | 算術失敗までの命令数 |
|---|---:|---:|---:|---:|---:|---:|
| signed32 / unsigned64 / signed64 | 31 | 17 | 9 | 1 | 1 | 5 |
| convert | 61 | 60 | 10 | 1 | 1 | 6 |

予算3なら印の書込記録の直後に `Budget` となる。逐次試験は広い整数で計算した値を
変換先の範囲と照合する。差分試験では選ばれないリテラル同士の演算失敗、同名の
補助関数 `cast(x)`、2回の反復も検査する。`integers-<方式ID>.txt` は1セル、
各試行の読書き合計は最大2回。算術失敗、予算切れ、2件とも成功する経路を含む。

```sh
cargo +stable test --locked -p stm-conformance --test sequential extensions::integers
cargo +stable test --locked -p stm-conformance --test differential integer_cases -- --show-output
cargo +stable test --locked -p stm-conformance --release --test differential integer_cases -- --show-output
cargo +stable test --locked -p stm-conformance --features model --test opacity -- --skip exhaustive_
STM_REPLAY="$(grep '^integers-i64-rem ' target/stm-opacity/integers-tl2-bounded.txt | head -n 1)" \
  cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity \
    replay_tl2 -- --ignored --nocapture
```

## 値の比較と木の順序

[比較の試験](tests/comparisons.rs)は、全順序の性質と等値の一致、Map と Set の分割・重複・範囲検索、
辞書の所属と文字列の順序を検査する。[入れ子の試験](tests/differential/comparison.rs)は
各予算と競合注入で両辺の評価順と更新の破棄を照合する。[資源の記録](../../docs/validation/comparison.md)も参照。

```sh
cargo +stable test --locked -p stm-conformance --test comparisons
cargo +stable test --locked -p stm-conformance --test differential comparison::
cargo +stable test --locked --release -p stm-conformance --test comparisons --test differential
```

## 浮動小数点と2語の観測

[境界値の試験](tests/floating_point.rs)は通常・コンテナ両方の生成コードと参照実行を、
既知のビット列と照合する。[固定領域](tests/differential/float_fixed.rs)、
[ノード](tests/differential/float_nodes.rs)、[共有状態](tests/differential/float_shared.rs)では
各語の操作と失敗時の全セルを確認する。
[実スレッドの交互更新](tests/float_races.rs)と[停止点を指定した履歴](tests/opacity/floating.rs)は、
中止試行が読み取った `f64` と自己書込みの途中までを検査する。

```sh
cargo +stable test --locked -p stm-conformance --test floating_point --test float_races
cargo +stable test --locked -p stm-conformance --test differential float_
cargo +stable test --locked -p stm-conformance --release --features version32 --test floating_point --test float_races --test differential
cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity floating -- --skip exhaustive_
cargo +stable run --release --locked -p stm-conformance --example float_resources
python3 -B verification/floating-point/verify.py
```

最後のコマンドは2ターゲットのリンク、命令列検査、QEMU での実行を行う。
必要なツール、計測範囲と結果は[浮動小数点の検証記録](../../docs/validation/floating_point.md)を参照。

## 列挙型のノード

[格納仕様](../../docs/spec/containers/README.md)と[使用例](../stm-workloads/src/states.rs)を参照。
全7方式の固定長・区画版、各語で交代する2試行の履歴、List と TreeMap の分岐を次のコマンドで検査する。

```sh
cargo +stable test --locked -p stm-conformance --features version32 --test state_nodes --test container_match
cargo +stable test --locked -p stm-conformance --features version32 --test opacity enum_nodes
```

## 型付き Arena

[readings](../stm-workloads/src/readings.rs) は `Reading { id: u32, value: u32 }` を
`Arena<2, Node>` の `item` フィールドに格納する。先頭が0なら `[root, id0, value0, next0, id1, value1, next1]`
の7セル。`Pair` に `ArenaInit` を渡して一度だけ初期化し、`db.nodes()` でハンドルを得る。
1ストアに Arena または Pool は1件まで。型・形の違いはコンパイル時に、別ストアのハンドルは `bind` で
`ForeignStore` として拒否する。Arena と重なる変数・配列は構築できない。

```rust
use stm_workloads::explicit::readings::{ArenaInit, Context, NodeInit, Pair, Reading, Stm, replace};
fn example<B: stm::Backend>() -> Result<(), stm::Error> {
    let empty = NodeInit { item: Reading { id: 0, value: 0 }, next: None };
    let db = Stm::<B>::with_layout(Pair {
        nodes: ArenaInit { root: None, nodes: [empty; 2] },
    })?;
    let x = Reading { id: 1, value: 10 };
    let call = replace::bind(&db, db.nodes(), x)?;
    let mut cx = Context::<_, 2, 2>::new();
    let old = call.run(&mut cx, stm::Policy::max_attempts(3)?).result?;
    assert_eq!(old, Reading { id: 0, value: 0 });
    assert_eq!(db.into_values().nodes.nodes, [NodeInit { item: x, next: None }, empty]);
    Ok(())
}
```

| 取引 | I | regs | K | R | W |
|---|---:|---:|---:|---:|---:|
| replace | 8 | 5 | 8 | 2 | 2 |
| observe | 11 | 8 | 7 | 4 | 0 |
| revise | 22 | 15 | 21 | 4 | 4 |
| connect | 14 | 11 | 14 | 4 | 2 |
| follow | 11 | 8 | 11 | 4 | 1 |

`replace` は各アクセスで1回だけ場所を解決し、宣言順に2セルずつ読む・書く。
予算6では第1フィールドの書込後に `Budget`、書込容量1では第2フィールドで `WriteFull` となり、
どちらも予約領域と隣接セルは不変。`observe` は全体の読取とフィールドごとの読取を選べる。
`read(a[p].item).id` は両セルを読み、`read(a[p].item.id)` は先頭セルだけを読む。
`revise` は値全体を記録し、その値をフィールドごとに読み直して更新し、最後に全体を返す。
このため読取は全て保留中の書込で満たせる。表の上限は全分岐と再アクセスを含めて算出した。
`connect` は root とリンクを書き、`follow` はそれらをたどって次の値を得る。

逐次試験は3方式で取引ごとに100 seed × 1,000要求を実行し、論理モデルから復元した
全9セル（前後の番兵を含む）を毎回照合する。並行試験は `(1,10)` と `(2,20)` の
混在を途中の応答で検出し、中止後にも拒否する。`readings-<方式ID>.txt` の7条件では
7セル、2ワーカー、各1試行、割込み2回まで、各試行の読書き合計は最大8回。

```sh
cargo +stable test --locked -p stm-conformance --test visibility typed_arena -- --nocapture
cargo +stable test --locked -p stm-conformance --test sequential extensions::readings
cargo +stable test --locked -p stm-conformance --test differential reading_cases -- --show-output
cargo +stable test --locked -p stm-conformance --release --test differential reading_cases -- --show-output
cargo +stable test --locked -p stm-conformance --features model --test opacity -- --skip exhaustive_
STM_REPLAY="$(grep '^readings-fields ' target/stm-opacity/readings-tl2-bounded.txt | head -n 1)" \
  cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity \
    replay_tl2 -- --ignored --nocapture
```

## 型付き Pool

[chains](../stm-workloads/src/chains.rs) の `prepend` と `pop` は
`Pool<4, ListNode>` の先頭に追加・取出しを行う。空なら `pop` は `WouldBlock`。
FreeList で先頭が0なら19セルを使う。root と tail の後に
`[状態, id, value, link]` が4組、その後に空きリストの先頭が続く。
使用中の参照は番号と世代を含み、空きノードの link は次の空き番号を保持する。

```rust
use stm_workloads::explicit::chains::{Context, List, Reading, Stm, pop, prepend};
fn example<B: stm::Backend>() -> Result<(), stm::Error> {
    let db = Stm::<B>::with_layout(List::empty())?;
    let mut cx = Context::<_, 11, 9>::new();
    let policy = stm::Policy::max_attempts(3)?;
    let x = Reading { id: 1, value: 10 };
    let add = prepend::bind(&db, db.pool_for_worker(0), x)?;
    assert_eq!(add.run(&mut cx, policy).result?, 1);
    let take = pop::bind(&db, db.pool_for_worker(1))?;
    assert_eq!(take.run(&mut cx, policy).result?, x);
    Ok(())
}
```

`install`、`peek`、`exchange`、`cycle` は別ストアの `Pool<1, TreeNode>` 用。
全方式で8セルを使う。`install` は確保直後に両リンクが空であることを調べ、
新しい値を書き込む前に読んだ初期値を返す。`peek` は全体またはフィールド単位で読む。
`exchange` はモード0で全体、1で第2フィールドを更新し、更新後の値を返す。
2と3では右辺で解放し、3では同じ番号を再確保する。どちらも元の宛先を
再検査して `InvalidRef` になる。4では書込後に `Aborted(7)`。
`cycle` はモード0で解放・再確保、7で取出しを行う。1〜4で二重解放や古い
参照の使用、5と6で再確保後の `retry()` と `abort(7)` を検査する。

表の各欄は展開命令数 I、仮想レジスタ数、K、R、W の順。WorkerFreeList は
先頭の2取引と `visit` で4分割、容量1で1分割。各取引の `Bounds::<M>` は
`K`、`READ_BOUND`、`WRITE_BOUND`、`PROGRAM_HASH` を公開する。
I と仮想レジスタ数はホストで `VerifiedProgram` の `expanded_len()` と
`registers().len()` から取得できる。

| 取引 | FreeList | Bitmap | HierarchicalBitmap | WorkerFreeList |
|---|---|---|---|---|
| prepend | 43/16/43/11/9 | 42/18/42/10/9 | 42/16/42/10/9 | 49/20/49/14/9 |
| pop | 36/16/35/11/4 | 35/16/34/11/3 | 35/16/34/11/3 | 36/16/35/11/4 |
| install | 54/23/54/8/8 | 53/25/53/8/8 | 53/23/53/8/8 | 54/24/54/8/8 |
| peek | 27/14/19/8/0 | 27/14/19/8/0 | 27/14/19/8/0 | 27/14/19/8/0 |
| exchange | 96/41/62/8/8 | 94/43/60/8/8 | 94/41/60/8/8 | 96/42/62/8/8 |
| cycle | 103/43/77/8/8 | 100/45/75/8/8 | 100/43/75/8/8 | 103/44/77/8/8 |
| visit（試験専用） | 62/27/62/17/12 | 124/61/124/48/11 | 78/33/78/20/15 | 68/31/68/20/12 |

全12組で公開6取引をそれぞれ100 seed × 1,000要求実行し、番兵・世代・未使用の値・
管理情報を含む全セルを照合する。実バックエンドでは書込ごとに中止・ログ容量不足・
競合を注入し、同じ作業領域で続けて実行する。差分試験では各操作の前と予算
`0..=K+1` を組み合わせる。再試行で確保候補が変わる例は1回目の確定直前に
競合させ、先頭取出し後の状態からやり直す。

[visit](tests/support/typed_words.rs) は1,025ノードのうち1件だけを空けた試験用取引で、
確保と解放に伴う管理セルの更新順、tail の書込と再読、再使用時の初期値を検査する。
実バックエンドで各書込の直後に中断し、3段の階層ビットマップでは管理語の
更新中に書込ログが満杯になる場合も検査する。
`wide` で31・32・33・1023・1024・1025番のいずれかを再利用する試験を
各組100 seed × 1,000要求に広げ、毎回4,140セルを照合する。
WorkerFreeList は4分割である。

並行探索は各方式で2ワーカー各1試行、割込み2回まで。
`chains-<方式ID>.txt` は8セル・読書き合計が各試行最大25回の20条件で、空き・
全体と個別の読取・再確保・右辺での解放を扱う。`chains-stack-<方式ID>.txt`
は22セル・最大23回の12条件で、最後の空き、満杯時の取出し、同じ先頭の取出しを扱う。
混在した値を読んだ履歴は実行中・中止後ともに拒否する。
記録を使わない実スレッドでも、最後の空きの競合と再利用中の読取を調べる。

```sh
cargo +stable test --locked -p stm-conformance --test visibility typed_pool -- --nocapture
cargo +stable test --locked -p stm-conformance --test sequential extensions::chains
cargo +stable test --locked -p stm-conformance --features wide --release --test sequential typed_words
cargo +stable test --locked -p stm-conformance --test pool_faults
cargo +stable test --locked -p stm-conformance --release --test pool_faults
cargo +stable test --locked -p stm-conformance --test differential chain_cases -- --show-output
cargo +stable test --locked -p stm-conformance --release --test differential chain_cases -- --show-output
cargo +stable test --locked -p stm-conformance --features model --test opacity -- --skip exhaustive_
STM_REPLAY="$(grep '^chains-worker-fields ' target/stm-opacity/chains-tl2-bounded.txt | head -n 1)" \
  cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity \
    replay_tl2 -- --ignored --nocapture
```

## 型付きリストと二分探索木

[chains](../stm-workloads/src/chains.rs) は `Reading { id: u32, value: u32 }` を格納する。
リストは上記の `prepend` で重複する id も先頭に追加できる。`erase` は先頭3件のうち
最初に一致した id のノードを削除して1を返す。末端まで調べて不在なら0を返す。
4件目が残っていればその id にかかわらず `Aborted(3)` で中止する。

木の `insert` と `remove` は根と左右の葉だけを探索し、成功時に1、
重複挿入や存在しないキーの削除では無変更で0を返す。孫の位置への挿入は
確保前に `Aborted(3)` で中止する。下の例では左右の子を持つ根を削除する。
後継の右の葉から `id` と `value` をまとめて根に移し、右リンクを外して葉を解放する。
根の番号は変わらない。

```rust
use stm_workloads::explicit::chains::{Context, Reading, Stm, Tree, insert, remove};
fn example<B: stm::Backend>() -> Result<(), stm::Error> {
    let db = Stm::<B>::with_layout(Tree::empty())?;
    let mut cx = Context::<_, 18, 18>::new();
    let policy = stm::Policy::max_attempts(3)?;
    for (id, value) in [(2, 20), (1, 10), (3, 30)] {
        let call = insert::bind(&db, db.pool_for_worker(0), Reading { id, value })?;
        assert_eq!(call.run(&mut cx, policy).result?, 1);
    }
    let call = remove::bind(&db, db.pool_for_worker(0), 2)?;
    assert_eq!(call.run(&mut cx, policy).result?, 1);
    let remove_again = remove::bind(&db, db.nodes(), 2)?;
    assert_eq!(remove_again.run(&mut cx, policy).result?, 0);
    let successor = remove::bind(&db, db.nodes(), 3)?;
    assert_eq!(successor.run(&mut cx, policy).result?, 1);
    Ok(())
}
```

各欄は I / レジスタ数 / K / R / W。WorkerFreeList はリストで4分割、木で3分割し、
予約領域は順に22、20セル。他の3方式は19、18セル。各操作を1取引で行う。

| 取引 | FreeList | Bitmap | HierarchicalBitmap | WorkerFreeList |
|---|---|---|---|---|
| erase | 144/62/78/19/12 | 141/62/77/19/9 | 141/62/77/19/9 | 144/62/78/22/12 |
| insert | 134/54/75/18/18 | 132/58/74/18/18 | 132/54/74/18/18 | 142/60/79/20/19 |
| remove | 163/63/70/18/18 | 158/63/69/18/17 | 158/63/69/18/17 | 163/63/70/20/20 |

全12組で38境界例と4取引各100 seed × 1,000要求を照合する。各 seed で容量を
超える回数の追加と削除を成功させる。リストの順序、木の中間順、全フィールド、
到達集合、空き集合、解放済みの値や世代を含む全22セルを独立モデルと比較する。
後継を移す途中の `ReadFull` と `WriteFull`、各書込直後の中止・競合を含め、
失敗後は同じ作業領域を再利用する。

`catalog-<方式ID>.txt` には各バックエンドで空き管理4方式 × 6場面の選択列を記録する。
2ワーカー各1試行、割込み2回まで、各試行の読書き合計は最大26回。
重複、隣接ノードの削除、探索の打切り、後継移動を扱う。
新旧のフィールドが混在する履歴は実行中・中止後ともに拒否する。
別に、読取中の解放・再確保と、実スレッドによる各場面の競合も検査する。

```sh
cargo +stable test --locked -p stm-conformance --test visibility catalog -- --nocapture
cargo +stable test --locked -p stm-conformance --test sequential extensions::catalog
cargo +stable test --locked -p stm-conformance --test pool_faults catalog_faults
cargo +stable test --locked -p stm-conformance --release --test pool_faults catalog_faults
cargo +stable test --locked -p stm-conformance --test differential catalog_cases -- --show-output
cargo +stable test --locked -p stm-conformance --release --test differential catalog_cases -- --show-output
cargo +stable test --locked -p stm-conformance --features model --test opacity -- --skip exhaustive_
STM_REPLAY="$(grep '^catalog-worker-successor ' target/stm-opacity/catalog-tl2-bounded.txt | head -n 1)" \
  cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity \
    replay_tl2 -- --ignored --nocapture
```

## 複数ワードの共有フィールド

[samples](../stm-workloads/src/samples.rs) の `Sample { valid: bool, count: u64 }` は
値幅2、格納時は真偽値・カウンター下位・上位の順で3セルを使う。
`assign` は旧値を返す。下の例では全体を書き込み、`fetch` でフィールドごとに読み直す。
最後の引数を `true` にして `assign` を呼ぶと、両フィールドの書込記録後に `Aborted(7)` となる。

```rust
use stm_workloads::explicit::samples::{ArenaInit, Context, Readings, Sample, Stm, assign, fetch};
fn example<B: stm::Backend>() -> Result<(), stm::Error> {
    let zero = Sample { valid: false, count: 0 };
    let db = Stm::<B>::with_layout(Readings {
        nodes: ArenaInit { root: None, nodes: [zero; 2] },
    })?;
    let nodes = db.nodes();
    let x = Sample { valid: true, count: 4_294_967_298 };
    let mut cx = Context::<_, 3, 3>::new();
    let policy = stm::Policy::max_attempts(2)?;
    let set = assign::bind(&db, nodes, 0, x, false, false)?;
    assert_eq!(set.run(&mut cx, policy).result?, Sample { valid: false, count: 0 });
    let get = fetch::bind(&db, db.nodes(), 0, true)?;
    assert_eq!(get.run(&mut cx, policy).result?, x);
    assert_eq!(db.into_values().nodes.nodes, [x, zero]);
    Ok(())
}
```

`Packet` は宣言順に `bool, i32, u32, i64, bool, u64` の6成分を8セルに格納する。
符号付き整数は2の補数で表す。`revise_packet` は旧値を読み、root と `next`を対象ノードに向け、
全体またはフィールドごとに書き込む。この Arena は19セル。単一の64ビットフィールドを
選んだときはその2語だけを読み書きする。配置と命令の内訳は
[符号化と課金](../../docs/spec/containers/README.md)を参照。

| 取引 | I | regs | K | R | W |
|---|---:|---:|---:|---:|---:|
| assign | 29 | 17 | 28 | 3 | 6 |
| fetch | 19 | 14 | 11 | 6 | 0 |
| revise_packet | 61 | 38 | 44 | 8 | 18 |

`Pool<1, SampleNode>` は全方式で9セル。`start` は1件を確保し、ゼロ化された値と
両リンクを確認してから格納する。`inspect` は値を読み、`publish` のモード0と1は
全体またはフィールド単位で書き込んで全体を読み返す。モード2は `count` の右辺で
解放・再確保するため、符号化後の宛先検査が `InvalidRef` を返す。モード3は書込記録後に
`Aborted(7)` で中止する。`recycle` は値を取り出して解放し、`remove=false` なら
再確保して初期値を返す。空の読取・更新・解放と満杯時の確保は `WouldBlock` になる。

`Pool<2, PacketNode>` のスタックは `next`を使う。`push_packet` は確保後の初期値を返し、
`take_packet` は各フィールドを読んでから先頭を外す。WorkerFreeList の分割数は
SampleNode で1、PacketNode で2。スタックの予約は WorkerFreeList で24セル、他の方式で23セル。
各欄は I / レジスタ数 / K / R / W。分岐の組合せや同じセルへの再アクセスを含む静的上限を示す。

| 取引 | FreeList | Bitmap | HierarchicalBitmap | WorkerFreeList |
|---|---|---|---|---|
| start | 63/29/63/9/9 | 62/31/62/9/9 | 62/29/62/9/9 | 63/30/63/9/9 |
| inspect | 35/20/23/9/0 | 35/20/23/9/0 | 35/20/23/9/0 | 35/20/23/9/0 |
| publish | 113/50/61/9/9 | 111/52/59/9/9 | 111/50/59/9/9 | 113/51/61/9/9 |
| recycle | 84/39/82/9/9 | 82/41/80/9/9 | 82/39/80/9/9 | 84/40/82/9/9 |
| push_packet | 81/38/81/20/21 | 80/40/80/19/21 | 80/38/80/19/21 | 83/40/83/21/21 |
| take_packet | 69/37/68/22/4 | 68/37/67/22/3 | 68/37/67/22/3 | 69/37/68/22/4 |

全体の読取は全語を読んでから、宣言順にすべての真偽値を検査し、各成分を復元する。
0と1以外の符号は `OutOfBounds`。同じ値に未読の語があれば、その読取エラーが先になる。
例の `assign` に予算17を与えると下位語の書込直後に `Budget`、書込容量2では上位語で
`WriteFull` になる。どちらも全セルを保持する。差分試験では各 SPI 操作に競合を注入し、
各予算で操作列と結果を照合する。独立モデルと実 STM の比較は取引・構成ごとに
100 seed × 1,000要求、Arena 3取引 × 3方式と Pool 6取引 × 12組で計810万要求。

[試験専用の2取引](tests/support/word_failures.rs)は、`count` の両語を書いた後で
同じ `Sample` を読み、`count + 1u64` を返す。真偽値を修復するオプションを設け、
初期符号が不正で `count = u64::MAX` の場合、修復を省くと `OutOfBounds`、
修復すると `Arithmetic` になる順序も検査する。どちらも元の全セルを保持し、
同一ストアと作業領域で次の要求を成功させる。両取引でさらに150万要求を照合する。

| 取引 | I | regs | K | R | W |
|---|---:|---:|---:|---:|---:|
| adjust_arena | 19 | 13 | 19 | 3 | 3 |

| 取引 | FreeList | Bitmap | HierarchicalBitmap | WorkerFreeList |
|---|---|---|---|---|
| adjust_pool | 38/20/38/7/3 | 38/20/38/7/3 | 38/20/38/7/3 | 38/20/38/7/3 |

有限探索は各方式で2ワーカー各1試行、途中交代は最大2回。初期値・試行ごとの読書きの
合計上限・選択列を次のファイルに記録する。上位語を読む前に相手が更新した場合や、
旧値と新値の混在を観測して中止した場合の履歴も検査する。

| ファイル名末尾が `<方式ID>.txt` の記録 | セル数 | 場面数 | 読書き合計の最大値 |
|---|---:|---:|---:|
| `samples-` | 9 | 42 | 32 |
| `samples-packet-` | 19 | 1 | 18 |
| `samples-stack-` | 24 | 4 | 42 |
| `samples-failure-` | 9 | 10 | 13 |

```sh
cargo +stable test --locked -p stm-conformance --test visibility samples -- --nocapture
cargo +stable test --locked -p stm-conformance --test sequential extensions::samples
cargo +stable test --locked -p stm-conformance --test pool_faults samples
cargo +stable test --locked -p stm-conformance --release --test pool_faults samples
cargo +stable test --locked -p stm-conformance --test differential sample_cases -- --show-output
cargo +stable test --locked -p stm-conformance --release --test differential sample_cases -- --show-output
cargo +stable test --locked -p stm-conformance --features model --test opacity -- --skip exhaustive_
STM_REPLAY="$(grep '^samples-worker-renew ' target/stm-opacity/samples-tl2-bounded.txt | head -n 1)" \
  cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity \
    replay_tl2 -- --ignored --nocapture
STM_REPLAY="$(grep '^samples-stack-bitmap ' target/stm-opacity/samples-stack-norec-bounded.txt | head -n 1)" \
  cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity \
    replay_norec -- --ignored --nocapture
STM_REPLAY="$(grep '^samples-failure-worker-invalid ' target/stm-opacity/samples-failure-tl2-bounded.txt | head -n 1)" \
  cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity \
    replay_tl2 -- --ignored --nocapture
```

## I20 の7本のスタック

[評価用 DSL](../stm-workloads/src/pool_eval.rs) と同じソースを試験用に生成し、
7バックエンド × 空き管理5方式を64ビット版で検査する。固定部は
`WorkerFreeList<7>` が20語、他方式が14語。通常取引の共通上限は K=87、R=34、W=15。

```sh
cargo +stable test --locked -p stm-conformance --test pool_eval
cargo +stable test --locked -p stm-conformance --test differential pool_eval -- --nocapture
cargo +stable test --release --locked -p stm-conformance --test differential pool_eval -- --nocapture
cargo +stable test --locked -p stm-conformance --features model --test opacity pool_eval -- --skip exhaustive_ --nocapture
```

- [逐次試験](tests/pool_eval.rs) は各構成で seed 0〜99、初期化を含む各1,000要求を
  [独立モデル](tests/pool_eval/model.rs)と照合する。初期空き128件と4件を交互に使い、
  各要求の応答と初期化後・終端の全セルを比較する。別途、短いログと命令予算の失敗、
  3区画の枯渇、予約、公開、再投入、回収、再追加の各段階で共有値と世代を検査する。
  Global Lock と 2PLSF は即時解放、他の5方式は旧表を保持した退役と最終解放を検査する。
- [差分試験](tests/differential/segmented/pool_eval.rs) は5方式で `init`、各先頭の
  push・pop、`peek` を参照実行と照合する。各予算0〜K+1、各操作の競合注入と再試行、
  最後の1件の確保と枯渇、空の取出しを含む。静的上限と観測最大値を表示する。
- [有限履歴](tests/opacity/segmented/pool_eval.rs) は1区画、2人、各1試行で、
  最後の空きの競合、同一先頭の取出し、読取中の取出し、空からの追加と取出し、
  コミット直前に中止する追加と読取の5組を検査する。逐次順と先頭または空き数の
  読取直後に1回交代する順の計350履歴について、中止を含む各接頭辞と終端を照合する。
  `--nocapture` で各選択列を確認できる。全交代位置の網羅探索と実機計測は含まない。

## 区画版の空き管理5方式

[実ストアの比較](tests/segmented_matrix.rs) は7バックエンドそれぞれで
FreeList、Indexed、Bitmap、HierarchicalBitmap、WorkerFreeList<4> を使う。
[取引](tests/segmented_matrix/program.rs) は2語の `item` と参照フィールド `next`、`saved` を持ち、1区画2ノード、
最大3区画。固定部17語のうちヘッダの開始は WorkerFreeList が0、他方式が3。
`db.pool_for_worker(worker)` で選んだワーカーを各要求に渡す。通常の作業領域と
`SizedManager` はいずれも R=W=32、初回を含む試行上限は2。

```sh
cargo +stable test --locked -p stm-conformance --test segmented_matrix -- --nocapture
cargo +stable test --release --locked -p stm-conformance --test segmented_matrix -- --nocapture
cargo +stable test --locked -p stm-conformance --test differential segmented::policies -- --nocapture --test-threads=1
cargo +stable test --release --locked -p stm-conformance --test differential segmented::policies -- --nocapture --test-threads=1
```

- debug、release ともに全35組で seed 0〜99、各1,000要求、合計350万要求を照合する。
  先頭17件で0区画からの不足、free に続く確保と不足、区画横断更新と途中中止、
  区画上限、古い書込先、二重解放を実行する。その後は seed+1 から始める xorshift32 で
  操作と入力を選ぶ。各列に別途、増設中の1件の返却、管理操作と検査用の読取りがある。
  方式ごとに再生するには `--test segmented_matrix indexed` などを指定する。
- [独立モデル](tests/segmented_matrix/model.rs) が使用中の順序、空き番号、世代、
  値、解放後に残るリンクから最大53語を復元する。各要求と管理段階で実際の全セルを照合し、
  root からの訪問順、世代と自己リンク、公開範囲直後のアクセス拒否も確認する。
  公開済み数、表の世代、予約、予約世代、実サイズに基づく使用・予約バイトと総予算を含める。
  取引の終了理由、試行数と競合数を比較し、別の検査用読者による DCTL・DCOTL の
  同じ時計値での読取競合は1回だけ再開を許す。
- 各増設では同じ不足による二重予約の拒否、取消し後の再予約、準備後の公開を検査する。
  通常試行の開始後に公開すると、Global Lock は開始時、2PLSF は書込ロック取得時に競合する。
  両方式では試行上限2に達した後、同じ準備済み区画を公開し、失敗した候補2件の表世代が
  再利用されないことを確認する。他の5方式は読者が保持中に公開できる。2区画目の準備後に既存ノードを返し、
  Indexed の追加先が旧区画と新区画の両方になる場合も調べる。別の境界試験では
  予約直前の再充足、別所有者、1バイト不足、未公開番号、世代上限、低予算と
  読書きログ不足を検査する。短いログも中止後に同じ領域を再使用する。
- 保守がある6方式では列中の5か所で停止して保守・再開する。各診断型でも
  5管理方式の seed 0 を保守あり・なしで再生し、利用者の累積計数を照合する。
  [ビット境界の取引](tests/segmented_matrix/words.rs) は Global Lock で
  公開ノード数が1、31、32、33、1,024、1,025に達する増設と空きの消費・返却を実行する。
  各段の部分語と余分な帯を含め、最後の1件だけが空いた状態を全語比較する。
  分割リストには J=1、J=最大番号、J>区画長と `usize::MAX` 付近の入力がある。

[差分試験](tests/differential/segmented/policies.rs) は方式別のプログラムハッシュと
命令・ログ上限を照合し、検査用の連続配列上で生成コードと
[参照実行](../stm-reference/guide.md) を比較する。各予算0〜K+1と、開始・読書き・
コミット各位置での競合を試行上限1と2で調べる。各試行の操作列、命令数とログ数の上限、
終了理由、確定値を確認する。3段の親子を消去・復活させる例と、部分語の余分なビットや
子の欠落も検査する。これらは逐次実行と決定的な競合の検査である。
従来の区画横断・保守の有限探索では FreeList を使う。回収の並行試験とその対象範囲は
[末尾回収の履歴検査](trim_history.md) にまとめた。

### 末尾回収と再追加

[回収試験](tests/segmented_matrix/trim.rs) で上記35組を使う。
呼び出す側は、回収時に扱う最大区画数を決めて `Db::trim_bounds(最大区画数)` から
読取・書込容量と命令予算を求め、対応する `Db::trim_manager::<R,W>(policy, 最大区画数)`
を先に作る。`db.try_trim(&mut trimmer, Spare::None)` は完全に空いた末尾1区画だけを
論理的に取り外す。旧表を使う試行が残るときは `Retired` となり、`db.try_reclaim()` で
後から実体を解放する。`Spare::KeepOne` ではほかに完全に空いた区画が必要で、空きの合計だけでは足りない。
実際の呼び出し例と各結果の扱いは [所有者の説明](../stm-host/guide.md) を参照。

```sh
cargo +stable test --locked -p stm-conformance --test segmented_matrix trim -- --nocapture --test-threads=1
cargo +stable test --release --locked -p stm-conformance --test segmented_matrix trim -- --nocapture --test-threads=1
```

- 各組で0区画から3区画まで追加し、全ノードを使ってから0区画まで戻す操作を3周する。
  初回と再追加で異なる予約額、残存区画の先頭アドレス、全番号の退避世代と復元値を検査する。
  `effect-stm-host` の `test-hooks` は開発用依存で有効にし、アドレスと退避済み世代の照合に使う。
  退役後に同じ物理アドレスが戻るかは問わない。
- 末尾以外だけが空、空きが散在、非隣接または複数の区画が完全に空の各場合を調べる。
  解放順の準備だけは低水準の1取引で生存中のリンクと root を並べ替える。並べ替え直後の
  全語を照合し、生成した pop で解放する。リストから先頭・途中・末尾や連続する番号を
  外す場合と、Indexed で交互に残る番号を順に詰め直す場合を含む。
  回収直後は残った範囲だけを満杯にして不足を確認し、再追加後も重複なく満杯まで使う。
- 生成した remember は生き残るノードの `saved` に意図的に旧参照を残し、末尾最後の
  ノードを解放する。明示中止時には回収できず、確定後はすぐ回収できる。別の確保が
  先行すれば回収できない。旧参照を保持したまま未公開時、再公開直後、同一番号の再確保後に
  probe でたどり、いずれも `InvalidRef` を確認する。同時に残存参照と新規参照で値を読める。
- 通常・管理とも初回を含む上限2。回収用には R=32、W=16、最大3区画分の命令予算を使う。
  予約中の回収拒否、再追加の公開失敗と同一の準備済み実体による再試行を検査する。
  通常試行で公開数を読み終えてから回収する場合、Global Lock と2PLSFでは回収も競合する。
  他の5方式では退役費を計上し、試行を中止するまでは物理解放を拒否する。解放後は
  `try_reclaim` が `Ok(None)` を返す。保守可能な6方式では退避世代のある再追加を park してから保守を行い、
  同じ権利を再開して取消しと公開の両方を試す。
- 追加のランダム試験は各組で debug が seed 0〜1、release が 0〜99。各 seed は
  xorshift32 を seed+1 で開始し、通常要求1,000件に管理と検査の要求を加える。
  1要求ごとに左13、右17、左5の順に更新し、下位2ビットが0のときに回収を試す。
  各列で回収と再追加が各2回以上成功したことを検査する。`trim` で始まる出力には
  合計回収数、再追加数、取消し数を記録する。各試験は `trim::indexed` などで選べる。
- [ビットの境界試験](tests/segmented_matrix/trim_words.rs) は全8方式で Bitmap と
  HierarchicalBitmap の公開数1、31、32、33、34、1,024、1,025を使う。1区画1番号とし、
  回収後の空きが0件と1件の両方が可能なら両方を試す。生き残る番号から親子のビットを
  独立に構成し、余分な帯を含め全セルを照合する。回収の R=1,075、W=8 のため
  検査用スレッドに8 MiBのスタックを指定する。確保直後に検査用読者を挟まず回収するため、
  DCTL・DCOTL で直前の書込と時計値が等しい場合は回収自体の読取競合1回を照合する。

最大区画数を S、公開数を K、過去最大の公開数を H、区画内の番号数を L とする。
独立モデルは所有者の実サイズに、区画用と履歴用の Vec 記述子をそれぞれ S 個、
区画ごとの借用状態と利用者数として `usize` を 2S 個足す。
さらに K 区画の全セルと H×L 個の u32 を使用額に計上する。予約額は1区画分のセルと、
K=H の場合だけ L 個の u32。退役中は実体1区画分を別に計上する。回収後も履歴は保持される。
従来の D4・RB5 の追加専用履歴では
常に K=H となり、予約に毎回履歴分を含める。表世代の読取を追加したため、
再生には同じ版で探索した選択列を使う。

### Bitmap の最終語とログ容量

`last_bitmap_leaf_matches_all_budgets_and_log_limits` は1区画1ノードで1,025区画を公開し、
1,025番だけが空いた状態から `words::take` を実行する。異なる読取先は表の世代、公開数と空き数、
葉33語、確保するノードの状態、root と旧 root の状態の計39語。書込先は葉、状態、値、
リンク、空き数、root の6語で、リンクのクリアと設定を1語と数える。生成側と参照側に
同じログ容量を渡して全予算と各競合位置を照合する。差分試験の4,114語の配列を複数保持する
ため、このケースだけ検証ホストの専用スレッドに8 MiBのスタックを指定する。

上記の `--nocapture` で出る `segmented_words` 行は33件と1,025件について静的上限、
中止を含む観測最大、差、公開数、容量、競合注入位置数、無注入時の結果を記録する。
1,025件の静的上限は命令・読取・書込の順に (104, 47, 7)。次の値は各容量の実測値である。

| R/W | 無注入時の結果 | 観測最大 | 静的上限との差 |
|---|---|---|---|
| 64/16、39/6 | 成功 | (104, 39, 6) | (0, 8, 1) |
| 38/6 | ReadFull | (88, 38, 5) | (16, 9, 2) |
| 39/5 | WriteFull | (103, 39, 5) | (1, 8, 2) |

実区画を使う `full_bitmap_scan_on_real_segments_requires_both_exact_log_capacities` でも、
38/6 と39/5の失敗直後に全4,114語が不変であることを確認し、39/6の成功後に全語を比較する。
この試験は単独実行で、検査用スナップショットは更新のない間に32語ずつ取得する。

## 区画をまたぐ型付きリスト

[seglist](../stm-workloads/src/seglist.rs) は区画版の各方式で使用できる。以下の試験は FreeList を使う。
アプリでは `seglist::List::new().initial_segments(1).byte_budget(limit)` を
`stm_host::segmented` に渡し、`seglist::Stm::<B>::with_layout` で初期化する。
`seglist::Context::<B,14,10>::new()` をワーカーごとに用意する。
両フィールドに同じ `u32` を入れ、`seglist::push::bind(&db, db.nodes(), x)` で先頭に加える。
`pop` は先頭のレコードを返す。1区画1ノードなので2件目の追加で空き不足になる。
[ホスト側の拡張と再投入](../stm-host/guide.md#空き不足からの拡張と再投入) に従い、
実体を公開したら別要求として追加を再投入する。表を取得した直後に停止した利用者がいても
公開できる。バックエンドや他の管理要求との競合で試行上限に達した場合は
同じ予約と初期化済み区画を保持し、別要求で公開を再開できる。
拡張を断念するときは明示的に取消し、失敗時には取消し専用の権利を保管する。
続く `replace_pair` は root と先頭のリンクを
読み直し、2区画の値を一括更新する。最後の引数を真にすると1個目の記録後に `Aborted(7)` で終わる。
`sum` は各レコードの2語を照合し、不一致で `Aborted(9)`、加算後の明示中止で `Aborted(8)` を返す。

### 逐次モデルと差分試験

[独立モデル](tests/seglist/model.rs) は使用中と空きの各スタック、世代、値、予約状態から
全セルを再構成する。Global Lock、TL2、NOrec、DCTL、DCOTL、2PLSF、Multiverse の
各方式で seed 0〜99 ごとに利用者要求1,000件。
各列の先頭7件で満杯、不足、再投入、片側記録後の中止、一括更新、読取中止、読取成功を通す。
不足と再投入の間に予約、重複拒否、初期化、取消し、再予約、重複拒否、再初期化、
読者保持中の公開を検査する。バックエンドのロックが競合すれば、読者終了後に同じ実体を公開する。
xorshift32 の初期値は seed + 1。先頭の固定7件も含め、1,000件の各要求の直前に
左13、右17、左5ビットの順で更新し、8件目から更新後の値で操作と入力を選ぶ。
各段階で結果、試行数、競合数、全確定セル、予算、世代、未公開枠の拒否を照合する。
実データでも root と空き先頭からリストを別々にたどり、全公開ノードを重複・循環なく覆うか調べる。

[全語の検査](tests/seglist/run.rs) には利用者や管理者とは別の作業領域を使う。
DCTL・DCOTL では別 ID の書き手が現在時刻で更新した語を読むと、書き手の終了後も
`Read` 競合が起き、時計が1進む。そのときだけ検査を中止し、同じ作業領域で全語を読み直す。
更新が進行しない状態での全語検査は最大2試行、その後の範囲外の確認は1試行。
検査者の試行・診断値は対象要求の集計から除く。各利用者要求は1試行・競合0件で
モデルと同じ結果になることを要求する。

[差分試験](tests/differential/segmented.rs) は同じソースを再コンパイルしてハッシュと上限を比較する。
型付きリストの4操作は、従来の連続配列と、固定14語・各4語の実区画を持つ全8方式に適用する。
空、単一ノード、拡張直後、満杯、古い世代、未公開範囲、不正値、加算オーバーフローを含む。
各入力で命令予算0〜K+1、開始・各読書き・コミット準備の個別競合と試行上限1・2を検査し、
参照実行と生成コードの順序付き操作、ログ集合、結果、試行数、競合数、最終値を照合する。
下表の観測値はこの入力集合での最大値。読書きはログ内の異なるセル数である。
生成側と参照側の検査用ストアは、開始時に表の世代を1語読み、読取ログと競合注入の対象に含める。
世代不一致で本体に入らず中止する実区画の履歴は[並行試験](trim_history.md)で検査する。

| 操作 | 静的上限 K / R / W | 観測値 K / R / W |
|---|---|---|
| push | 53 / 14 / 10 | 53 / 8 / 7 |
| pop | 44 / 14 / 5 | 44 / 10 / 5 |
| replace_pair | 44 / 14 / 4 | 44 / 6 / 4 |
| sum | 43 / 14 / 0 | 43 / 10 / 0 |

通常の利用者要求は1試行で最大53命令となり、追加の区画走査や実メモリ確保はない。
読取 r 回、書込 w 回、ログ容量 R・W のとき本体は O(53 + r(R+W) + wW)。
方式別の CAS、再検証、表の保持と管理要求の費用は [ストアの見積もり](../stm-host/guide.md) に従う。
各要求の上限は試行上限を掛け、拡張・再投入では各要求と取引外の4セルの初期化を足す。
共有領域は固定14セルを含むストア、区画と履歴の記述子各2個、区画ごとの借用状態と利用者数、
公開分と予約分で最大8セルの実体、最大2個の世代保存語を含む。
利用者・管理用の作業領域、入力、スタックはワーカー別。以下の検査器が使う配列、複製、
通信キュー、履歴、探索ファイルはホスト試験用である。

```sh
cargo +stable test --locked -p effect-stm-host
cargo +stable test --locked -p stm-conformance --test seglist --test segmented --test pool_matrix
cargo +stable test --release --locked -p stm-conformance --test seglist --test segmented --test pool_matrix
cargo +stable test --locked -p stm-conformance --test differential segmented:: -- --nocapture --test-threads=1
cargo +stable test --release --locked -p stm-conformance --test differential segmented:: -- --nocapture --test-threads=1
```

### 区画版の有限探索

[13ケース](tests/opacity/segmented.rs) で各2ワーカー、各1試行、再試行なし、
途中交代は最大2回。初回選択と終了による交代は数えない。
固定14セル、公開1〜2区画、各4セル、合計最大22セルを使う。
準備で第1区画を埋め、第2区画の予約と初期化まで進める。
2区画のケースでは公開後、満杯なら2件目を再投入し、残り1枠ならそのまま、
空なら第1ノードを除去してから探索する。

| ケース | ワーカー0、ワーカー1 |
|---|---|
| `pair`、`abort-reader`、`abort-writer` | 60・40を30・70に更新し、もう一方が和を読む。読者または書き手を明示中止する場合も含む |
| `writers` | 30・70への更新と80・20への更新を競合させる |
| `pop-pop` | 満杯の2区画から同じ先頭の取出しを競う |
| `push-push` | 2区画の最後の空き1枠を値60と70の2要求で競う |
| `sum-pop` | 2区画をたどる読者と、先頭を切り離してリンクを書き換える pop を競合させる |
| `empty` | 空のリストへの push と pop を競合させる |
| `pending-reuse` | 予約を維持した状態で既存ノードの pop と push を競合させる |
| `publish`、`rollback` | 公開と push。後者は仮置き後のコミット直前で競合を注入する |
| `inspect`、`inspect-rollback` | 公開と検査用 SPI 読者。読者は表世代と K を読み、2なら新区画の全4セルも読む。後者は公開を失敗させる |

実際の STM の load・store・CAS・ビット更新、SPI の呼出しと応答、区画表の取得と解放を選択の単位にする。
通常試行は表の取得直後と STM 開始の間でも停止できる。管理要求は仮置き後、STM 開始前に取得を記録し、
失敗時の復元または成功時の公開語切替の直後に解放を記録する。所有者内の登録 CAS、借用計数、
アロケータとローカル計算は展開しない。登録・公開語切替の境界は[別の試験](../stm-alloc/src/pool/growth/tests/snapshots.rs)で検査する。
[検査器](tests/opacity/segmented/check.rs) は各接頭辞で両方の実時間順候補を調べる。
成功した読取応答を先行コミットと自己書込みから再現し、内部の仮読取を区別する。
コミット応答待ちは成功・中止の両方を許し、それ以外の未完了試行は中止で補完する。
成功候補の各変更を独立モデルの1操作と照合し、最後には同じ順序で公開結果と全セルを照合する。
未公開領域は論理配列の末尾を0で埋めるが、別途取得時の K と表世代を追跡する。
公開者以外が未公開枠を参照した場合や、表世代の不一致後に本体へ進んだ場合は拒否する。
同一試行での表の再取得を拒否し、検査読者が成功したときは読取列が
`[13,4]` または `[13,4,18,19,20,21]` に一致することを調べる。
探索後には両ワーカーの利用者用作業領域でそれぞれ和を読み、結果と全セルを
履歴に一致した逐次状態と比較する。未公開区画が残ったら同じ管理作業領域と権利で
公開を1回だけ行い、試行数、競合数、予算を含む全22セルとノードの被覆を照合する。

DCTL・DCOTL の準備では最初の push 後の予約前と、公開後に準備用の push または pop を
行う前にも全語を照合する。各探索の開始前と終了後には全方式で同じ検査を行う。
探索中は検査を挟まず、他方式と同じく各1試行を守る。書き手 ID の記録は標準取引と同じ
4種類に分け、実 ID は割り当て直さない。

`inspect` で公開前の読者は K=1 を読み、公開成功後の読者は DCTL・DCOTL でのみ
同時刻の表世代の読取で競合する。この2方式では K=2 の成功が0件で、公開後にスロット13の
`Read` 競合が発生したことを要求する。他の5方式では K=1 と K=2 の両方の成功が必要である。
`inspect-rollback` は全方式で K=1 の成功があり、K=2 の成功と公開後の読取競合は0件となる。
[別の決定的試験](tests/opacity/segmented/instrument.rs) では DCTL・DCOTL で
公開直後の別 ID による競合と中止、続く同じ読者の成功を連続して記録する。
検査を挟まず、2試行目に K=2 と新区画4語の初期値がすべて返ることを各接頭辞で検査する。
この再試行は1試行の探索件数から除く。

初期化途中の交代は別の決定的試験で扱う。第1セルの生成直後に所有者を止め、別ワーカーが
既存ノードを解放・再確保してから初期化を完了する。
`generated_retry_reloads_the_recycled_root` では生成された sum の試行上限を2にする。
TL2・NOrec・DCTL・DCOTL・Multiverse の読者が root の旧参照6を読んだ直後に停止し、別ワーカーが pop と push で
同じ番号を次の世代に進める。読者の読取競合と中止を確認し、再試行で新参照10、
リンク5、値80・40を再読して120を返すことを調べる。Multiverse では再試行時に登録した
読者が参照10を読んだ後、さらに参照14・値90へ差し替え、旧版から80を返すことを検査する。
Global Lock と2PLSF では読者が root を保持する間に他者が更新できないため、
前者は全体ロック、後者は全32参加枠を確保して初回の開始を競合させ、再取得前に同じ変更を行う。
再試行の読取応答は各試行に対応する初期状態で再生する。
2PLSF では別途、読者がいる間の pop が優先順位を通知してから `WriteLock` で中止し、
読者終了後は同じ作業領域で取出しと再利用ができ、保守で残存資源が検出されないことを調べる。
`push-push` では両者が読取ロックを保持して昇格を競い、双方が `WriteLock` で中止する場合もある。
共有の履歴ログを持たない実並行試験では、各方式の2ワーカーが各5,000要求で更新と読取を実行し、
最後に成功した更新から全22語を照合する。
上の13ケース、指定の境界と `SeqCst` を越える
履歴の網羅性や弱い順序での安全性はこれらの結果から主張しない。

次のコマンドでは保守を挟む検査を除く。保守前後の18ケースと2交代の試験は
[区画版の保守を挟んだ検査](#区画版の保守を挟んだ検査) のコマンドで実行する。

```sh
cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity segmented:: \
  -- --skip segmented::rebase::
for entry in global:global-try tl2:tl2-bounded norec:norec-bounded \
  dctl:dctl-bounded dcotl:dcotl-bounded 2plsf:2plsf-bounded multiverse:multiverse-bounded
do
  backend=${entry%:*}
  file=target/stm-segmented-opacity/${entry#*:}.txt
  grep '^#' "$file"
  STM_REPLAY="$(grep -m1 '^inspect ' "$file")" \
    cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity \
      "explore::segmented::replay_segmented_$backend" -- --exact --ignored --nocapture || exit 1
done
```

`target/stm-segmented-opacity/<方式ID>.txt` の各データ行にケース名と選択列を保存する。
各桁はワーカー ID。再生では `STM_REPLAY` に任意の1行を指定できる。
各ケースの交代回数ごとに最初の列を1ステップ単位でも再生し、履歴・結果・全セルを比較する。
`#` 行に初期状態、交代別件数、接頭辞数、実際の最大読書き回数、成功・競合件数、
書込応答後の競合件数、検査読者が観測した K 別件数を記録する。
DCTL・DCOTL の `inspect_read_conflicts` は公開と検査読者を組み合わせたときの
公開直後の読取競合件数。保守を挟む検査では前半と後半の順に記録する。
違反時はその方式で最短の失敗接頭辞と選択列を `<方式ID>.failure.txt` に保存する。
下表は13ケースの合計で、各選択列の接頭辞を共有部分も含めて数えた。
I11 の release ビルドで全7方式の1,335,280列、293,610,695接頭辞を検査し、
境界内の打切りと反例は0件だった。

| 方式 | 0交代 | 1交代 | 2交代 | 完了列数 | 接頭辞数 |
|---|---:|---:|---:|---:|---:|
| Global Lock | 26 | 1,504 | 11,570 | 13,100 | 1,274,310 |
| TL2 | 26 | 2,511 | 210,774 | 213,311 | 44,480,607 |
| NOrec | 26 | 1,837 | 120,731 | 122,594 | 19,314,317 |
| DCTL | 26 | 3,042 | 298,549 | 301,617 | 74,106,188 |
| DCOTL | 26 | 3,042 | 298,703 | 301,771 | 75,628,980 |
| 2PLSF | 26 | 2,691 | 245,398 | 248,115 | 57,663,551 |
| Multiverse | 26 | 2,018 | 132,728 | 134,772 | 21,142,742 |

DCTL・DCOTL の `inspect` は各6,085列中、K=1 の成功2,721件、競合3,364件。
うち公開直後の読取競合は191件だった。両方式の `writers` では値のフィールドを読まずに上書きする。
同時刻の別 ID による上書きを制限する DCTL では各ワーカーに22,320件、許す DCOTL では
各4,360件の書込記録後の競合があった。方式ごとに探索列が異なるため、これらの件数は
実行時の競合率を表さない。

### 区画版の保守を挟んだ検査

[逐次試験](tests/seglist.rs) では TL2・NOrec・DCTL・DCOTL・2PLSF・Multiverse の
通常型と診断型それぞれで、上記と同じ
100 seed × 1,000要求の**各要求直後**に `db.rebase()` を行う。満杯時の不足通知も保守をまたぎ、
同じ所有者に対する別要求で予約する。保守の直前と直後で所有者・全セル・未公開枠の拒否を照合し、
保守後はハンドルを取り直して同じ `Context` で実行する。各 seed の診断3項目の累積値は
同じ入力で保守を行わない実行と比較する。

別の決定的な試験では、保存した root 6 とリンク5で両区画のレコードを読み書きする。
両ノードを解放し、同じ番号を次世代の参照10と9で再取得した後、試験用 SPI で
古い root と古い内部リンクを別々に戻す。連続保守後もそれぞれ `InvalidRef` となり、
有効な参照を復元すれば同じ作業領域で再び読めること、ノード世代枯渇も保守では解消しないことを調べる。
[所有者の試験](../stm-alloc/src/pool/growth/maintenance/tests.rs) は取消し後に同じ区画 ID を
新たな予約世代で再取得し、保守後も旧予約での公開・取消しがともに拒否されることを確かめる。
公開失敗・退避・保守・再開を繰り返した場合の実体アドレス、確保回数と管理用診断値もそこで検査する。

[保守前後の有限探索](tests/opacity/segmented/rebase.rs) は `SeqCst` の同じ6方式を対象にする。
前後それぞれ2ワーカー、各1要求・1試行、途中交代は片側ごとに0回または1回。
各前半の選択列を先頭から実行し直し、その終端から可能な後半の選択列をすべて実行する。
初回と終了時の強制交代の扱いは上記13ケースと同じ。状態の併合や後半の代表抽出は行わない。

1. 同じ所有者で前半の2要求を実行し、両ワーカーを合流させ、確定した全語を独立モデルと照合する。
   未公開区画の権利が残っていれば `park()` で退避する。
2. 所有者を排他的に借用して実際に `db.rebase()` を呼ぶ。直後の検査用 SPI 読取で、前半の
   確定状態・保守直後・モデルの全22語が一致することを確認する。公開1区画なら末尾4語は
   論理上の0埋めとし、物理的には未公開枠に到達できないことを調べる。
3. `resume_growth()` で保留があれば同じ実体を1回公開してから通常要求を受け付ける。
   後半も同じ所有者、同じ利用者用と管理用の作業領域で実行する。検査用 SPI 読者は専用の
   作業領域を使う。後半の合流後に未公開区画があれば同じ権利で公開し、両利用者の
   作業領域を再利用して `sum` と全セルを照合する。

| ケース | 前半 | 後半 |
|---|---|---|
| `pair`、`abort-reader`、`abort-writer`、`writers` | 上記と同じ | 更新値を60・40に変更。対抗する書き手は25・75を記録。明示中止の指定も前半と同じ |
| `pop-pop`、`push-push` | 上記と同じ | 前者は2件の push、後者は2件の pop |
| `sum-pop`、`empty`、`pending-reuse` | 上記と同じ | push と pop |
| `publish`、`rollback`、`inspect`、`inspect-rollback` | 上記と同じ | 55の push と検査読者 |
| `new-` で始まる5ケース | 空の1区画に40と45の push | 保守後、新たな push の不足で予約・初期化し、`pending-reuse`、`publish`、`rollback`、`inspect`、`inspect-rollback` のいずれかを実行 |

各側の全接頭辞を上記の物理アクセス検査と opacity 検査に通す。保守をまたいで生存する
試行はなく、各区間の確定状態を次の初期状態と照合するので、区間ごとに成立した直列順を
実時間順につなげられる。間に挟む不足・予約・再開時の公開と、末尾の回復時の公開にも同じ
接頭辞検査を行う。集計では前半・間の逐次要求・後半・末尾の回復の記録イベント数を
`events` に並べる。これらに保守境界の照合1件を加えた数が各列の接頭辞数となる。
初期状態の準備、検査用の全語読取、末尾の作業領域再利用、取引外の初期化、保守内部の
操作は選択列に含めない。境界の各語、保守後に中止した読者の読取値、公開失敗からの回復時に
公開する値を改変した不正例でも検査器の拒否を確かめる。

下表は I11 の release ビルドでの18ケースの合計である。
全6方式で4,936,240列、2,370,834,345接頭辞を検査し、境界内の打切りと反例は0件。
列見出しの組は前半・後半の途中交代数、両側競合は前半と後半それぞれで
少なくとも1件の競合があった列数を示す。

| 方式 | (0, 0) | (0, 1) | (1, 0) | (1, 1) | 完了列数 | 接頭辞数 | 両側競合 |
|---|---:|---:|---:|---:|---:|---:|---:|
| TL2 | 72 | 6,991 | 7,782 | 775,869 | 790,714 | 354,772,218 | 340,923 |
| NOrec | 72 | 5,077 | 5,614 | 405,227 | 415,990 | 139,432,721 | 121,454 |
| DCTL | 72 | 8,660 | 9,404 | 1,138,626 | 1,156,762 | 610,214,320 | 663,612 |
| DCOTL | 72 | 8,660 | 9,404 | 1,138,626 | 1,156,762 | 618,376,600 | 573,932 |
| 2PLSF | 72 | 7,456 | 8,162 | 856,925 | 872,615 | 453,451,117 | 269,137 |
| Multiverse | 72 | 5,630 | 6,276 | 531,419 | 543,397 | 194,587,369 | 276,454 |

DCTL・DCOTL の公開と検査読者が競う側では、各方式で `inspect` の前半に
K=1 の成功24,416件、公開直後の読取競合672件を確認した。`new-inspect` の後半では
それぞれ36,406件、1,002件だった。どちらも K=2 の成功は0件で、保守前後とも
公開失敗を注入した側から未公開の区画へは到達しなかった。

NOrec の `writers` では途中交代1回で書込記録後の競合に届かない。両者が更新前の値を読まずに
上書きでき、片方が完了してからの再検証で読取集合が変化しないためである。
そこで別の `late-writers` では、各側で最初のワーカーが書込応答を得た直後と、もう一方が
コミット開始後に最初の CAS に成功した直後の計2回で交代する。先発の書き手が競合し、後発が確定することを、
各側で先発を入れ替えた全4通りで調べる。2PLSF の参加と Multiverse の読者登録の CAS は
停止対象に含めない。2PLSF では先発の優先順位1の通知と解除を保守前後で確認する。
Multiverse の前半敗者は保守後に登録するため、前半を固定して実行した後半の履歴から
交代位置を求め直す。上表と別に TL2 は1,804、NOrec は1,260、DCTL・DCOTL は各2,196、
2PLSF は1,948、Multiverse は1,468接頭辞を検査し、打切りと反例は0件。
対象はこの交代位置に限り、任意の2交代を両側で組み合わせた全列や
弱い順序についての結論は含めない。

`target/stm-rebase-opacity/<方式ID>.txt` のデータ行はケース名・前半の選択列・後半の選択列を
空白で区切る。`by_preemptions` の行が前半、列が後半の途中交代数で、各組合せの最初の列を
1ステップずつ再生し、履歴・結果・確定値が一致することを検査する。`resumed` は保守直後に
公開した列数、`recovered` は後半終了後に公開した列数。2交代の4通りは `<方式ID>.late.txt`
へ別に保存する。

通常の探索は検査器が返した最短の失敗接頭辞、2交代の各列の検査は最初の失敗を
`.failure.txt` に記録する。先頭行のケース名と選択列を `STM_REPLAY` に指定できる。
後半の開始前に失敗すると後半列は `-` になる。この行では前半の選択列を照合し、
修正後に後半まで進めば後半は既定の選択で実行する。記録する `stage` は履歴のほか、
保留権利の有無・退避・再開、保守、予約・公開の結果、回復後の全語照合、利用者の作業領域の
再利用など、どの検査で失敗したかを表す。選択対象外の検査の失敗は対応する境界または
直前の記録済み接頭辞に付ける。履歴検査器は終端後の最終値・結果にも個別の検査位置を使う。

この記録には、初期状態の構築、モデルや入力の前提、`snapshot` が必要とする SPI の開始・
公開範囲の読取・確定・範囲外アクセスの拒否が正常に動作することを要する。
これらの前提違反、内部の panic、スケジューラの停止、入出力障害、網羅性の集計や
1ステップ再生自体の検査失敗については反例の保存を保証しない。
負例試験は、再開に必要な権利を先に取り出して失う場合と、回復後に公開済み実体の値を
改変する場合を `target/stm-rebase-negative/` に別途記録する。それぞれ同じ障害を
注入して同じ段階で失敗すること、障害を取り除くとその行の再生が成功することを確認する。

```sh
cargo +stable test --locked -p stm-conformance --test seglist
cargo +stable test --locked -p effect-stm-alloc --lib maintenance::
cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity segmented::rebase::
for backend in tl2 norec dctl dcotl 2plsf multiverse
do
  for suffix in .txt .late.txt
  do
    file=target/stm-rebase-opacity/$backend-bounded$suffix
    grep '^#' "$file"
    STM_REPLAY="$(grep -m1 -E '^(new-rollback|late-writers) ' "$file")" \
      cargo +stable test --locked -p stm-conformance --features model,version32 --test opacity \
        "explore::segmented::rebase::replay_rebase_$backend" -- --exact --ignored --nocapture || exit 1
  done
done
```
