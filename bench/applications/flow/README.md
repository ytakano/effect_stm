# 動的ポリマーの分担と同期頻度の追試

[G2 のモデル・抽選・逐次版・ハッシュ](../graph/src/model.rs) を読み込み、
[同一の DSL 取引と実行エンジン](../graph/src/engine.rs) を使う。
`build.rs` はエンジンとそのテストを Cargo の OUT_DIR にコピーし、既存のソースをそのままコンパイルする。
社会ネットワークは測定対象外。初期状態、終了時刻 100、無変更、試行上限 8、結果の意味は
[G2](../graph/README.md) と同じ。

## 再現手順

リポジトリ直下、Linux 上で実行する。CPU 番号は HX90 の例。

```sh
manifest=bench/applications/flow/Cargo.toml
export CARGO_TARGET_DIR="$PWD/target/application-flow"
cargo +stable fmt --manifest-path "$manifest" --all -- --check
cargo +stable clippy --manifest-path "$manifest" --locked --all-targets -- -D warnings
cargo +stable test --manifest-path "$manifest" --locked
cargo +stable tree --manifest-path "$manifest" --locked --edges normal,no-proc-macro
cargo +stable build --manifest-path "$manifest" --release --locked
"$CARGO_TARGET_DIR/release/polymer-flow" --case chain --size 64 --shape one \
  --prob 0 --clock continuous --batch 1024 --method ss-cell --workers 7 \
  --cpus 2,4,6,8,10,12,14 --initial-seed 42 --seed 4013 --mode mixed --verify
```

`--case` は chain または branch、`--shape` は one または many、`--size` は 64、1024、16384。
`--initial-seed` は G2 との照合用で、半数遊離の初期配置は固定。
`--method` は ss-cell、ss-auto、seq。seq では成分分割を伴う 2 方式を使わない。
`--verify` は番号順に全候補を逐次再実行して対象、結果、最終状態を比較するため、性能測定から分ける。

| mode | CPU 数 | 抽選の専任 | 更新 | 順序ハッシュの専任 |
|---|---:|---:|---:|---:|
| plain | 1 | 0 | 1 | 0 |
| draw | 2 | 1 | 1 | 0 |
| trace | 2 | 0 | 1 | 1 |
| pipe | 3 | 1 | 1 | 1 |
| components | 1・3・5・7 | 0 | 全員 | 0 |
| mixed | 3・5・7 | 1 | 残り全員 | 1 |

CPU 列の先頭から表の役割順に割り当て、各自で固定して読み戻す。
専任のいない処理と成分の配分・結果の回収は最初の更新者が担当する。
候補を 1024 件ずつ、末尾だけ端数で渡す。キューは容量 4 で、4 個のバッファを循環利用する。
更新時の失敗では配布済みの組の各ワーカーから結果を回収し、その組をハッシュに追加せず停止する。
次の組の更新は行わず、通信路を閉じて全スレッドの終了を待つ。複数の失敗理由は invalid、capacity、
retry_limit の順に優先する。

## 連結成分の使い方

各組で結合候補の親と子、解離候補の子と組の開始時の親を Union-Find で結ぶ。
解離までに新たな親が現れるとすれば、同じ組の先行する結合候補にその親と子が現れている。
このため実際に読み書きするユニットは同じ成分に入る。親のない対象も単独で扱う。
各成分の最初の候補を見た時点で、配分済みの件数が最少の担当を選び、以後その成分は同じ担当で入力順に処理する。
各組の配布と回収は 1 回ずつ。取引直前に親と位置を索引から取得し、実際に変化したときだけ確定後に索引を更新する。
組の終了後に候補番号順へ戻して SHA-256 に加える。最後に索引と全ユニットの状態も照合する。

N ユニット、組の長さ B、更新者 P 人、成分数 C のとき、索引は O(N)、成分の構築と配分は
償却 O(B α(N) + CP + P) 時間。α は逆アッカーマン関数。前回使った頂点だけを再初期化する。
担当別バッファの再利用を含む追加領域は最悪 O(N + PB)、ログは O(P(R+W))。
全候補が一成分に集まると更新を分担できない。抽選、更新、結果のハッシュは各 1 回で、候補列全体を保持しない。

## 記録

1 行の JSON を返す。`init_ns` は初期状態とストアの準備、`process_ns` は索引・キュー構築、
各ワーカーの起動・終了、全候補の抽選・配布・処理・回収、順序ハッシュ確定まで。
最終ストアの回収、最終状態の検査、JSON 出力は処理区間外。
`width_unit=chunk` の `stages` は完了した組数、`width_histogram` はその件数別の頻度。
G2 の依存段階の幅とは区別する。`component_count` は全組の成分数の和、`max_component` は
1 成分に含まれた最大候補数。`worker_commits` は CPU 列の順で、抽選や記録の専任は 0。

## HX90 での比較

[本測定の監督プログラムと元の graph-eval](../README.md)を使う。
再測定は専用起動で他の実験を止め、新しい保存先で実行する。
以下は計画作成、実測、保存済みの記録による再集計を各段階で行う例。

```sh
set -eu
bash bench/applications/flow-audit.sh results/applications/audit-flow-new
dir=results/applications/hx90-new-flow
for stage in verify pilot full
do
    python3 -B -m bench.applications.pipeline "$stage" plan --root "$dir"
    python3 -B -m bench.applications.pipeline "$stage" run --root "$dir"
    python3 -B -m bench.applications.pipeline "$stage" replay --root "$dir"
done
```

今回の記録は `results/applications/hx90-app-02-flow/{verify,pilot,full}/`。
各条件は 31 通りで、内訳は元の G2 逐次・SS 2 方式の 1・7 人（5 通り）、
成分に分割しない seq・SS 2 方式の 4 種類の分担（12 通り）、SS 2 方式の components と mixed（14 通り）。
同じシード・入力で候補列、各結果の件数、最終状態を照合し、失敗や未完了があれば当該段階を止める。
中断時は元のディレクトリを残し、新しい保存先で取り直す。

[集計と実測結果](../../../docs/application_results.html#flow)では全工程を主指標とする。
G2 と追加版では索引などの初期化や順序ハッシュの最終処理の計時境界が異なる。
`plain_ratio` は同じ方法で成分に分けず 1 人で実行した時間を分子とする。
`components_ratio` は成分分割ありの 1 人、`g2_seq_ratio` は元の逐次 Rust、
`same_updaters_ratio` は更新者数が同じ components の所要時間を分子とする。
比はシードごとに計算してから中央値・四分位点を求めた。
`mean_width` は元の G2 の段階幅に限り、組の件数は `mean_chunk_size` とした。
