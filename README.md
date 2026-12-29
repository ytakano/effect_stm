# effect_stm
EffectSTM: Software transactional memory for Rust with restricted transaction effects and pluggable backends.

[実装計画](plan/rust_stm_implementation_plan.md) · [DSL拡張](plan/dsl_extensions.md) · [取引例](crates/stm-workloads/src/lib.rs) · [検証と再生](crates/stm-conformance/README.md) · [関連研究](docs/related_work.md) · [作業別の論文索引と解説](docs/papers/README.md)

## Quick Start

まずは [`effect-stm`](crates/effect-stm/README.md) の既定設定で始めてください。
固定容量のストアは `no_std` でも使え、アロケータは不要です。

リポジトリ直下に独立した利用クレートを置く場合の `Cargo.toml` の設定です。

```toml
[workspace]

[dependencies]
effect-stm = { path = "../crates/effect-stm" }
```

```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod counter {
        pub shared { count: u32 = 0 }
        pub transaction increment() -> u32 {
            let n = read(count) + 1;
            write(count, n);
            n
        }
    }
}

fn main() -> Result<(), Failure> {
    let db = counter::new()?;
    let mut worker = db.worker();
    assert_eq!(worker.increment()?, 1);
    Ok(())
}
```

`db` を共有し、各スレッドで `worker` を一つ作って使い回します。
取引名がそのままメソッド名になります。競合時だけ初回を含めて最大3回試行します。
[送金の例](docs/shared.md#送金と実行時初期化)では、失敗した後も同じワーカーで次の取引を実行します。

| 追加したい機能 | feature | 既定の SS-STM での使い方 |
|---|---|---|
| [コンテナの動的拡張](docs/shared.md#ホストでの拡張と回復) | `alloc` | 宣言に `#[growable]` を付けて `new()` |
| [条件待ち](docs/retry.md) | `std` | `builder().waiters(16).build()` で `worker.wait()` と `worker.wait_async()` を有効にする |
| [競合時の要求委譲](docs/async_delegation.md) | `std` | `builder().delegation(16).build()` で有効にし、同じ取引メソッドを呼ぶ |
| [`no_std` での要求委譲](crates/stm-delegation/README.md#no_std-での利用) | `delegation` | 実行環境に合わせて待機関数または返信ポートを指定する |

`std` は `alloc` と `delegation` を含みます。[3機能を組み合わせる例](docs/async_delegation.md#ワーカーで拡張と待機と委譲を組み合わせる)もあります。
動的拡張または委譲を使うときは `let mut worker = db.worker()?;` で初期化エラーを受け取ります。

`alloc` にはアロケータと64ビット atomic が必要です。
既定の SS-STM から方式を変更する場合は [バックエンドの設定](crates/effect-stm/README.md#バックエンドを選ぶ)を参照してください。

## 共有状態を使う

`pub shared` で宣言した値や配列を取引から直接読み書きします。
`new()` は宣言した初期値を使い、`with_initial` は実行時の値を受け取ります。
[試行上限の変更と実行結果の確認](docs/shared.md#試行上限の変更と実行結果の確認)では
`worker_with` と、試行回数や競合理由を取得する `bind`・`run` の使い方を紹介します。

- [送金と失敗時のロールバック](docs/shared.md#送金と実行時初期化)では、入金先の加算に失敗した後も同じ作業領域を使います。
- [`or_else` で複数のキューから選ぶ](docs/or_else.md)例では、緊急用が空なら同じ試行で通常用から取り出します。
  [検証記録](docs/or_else_validation.md)では、取り消した枝の読取や、両方が空のときの待機を検査しています。
- [条件待ちと非同期実行](docs/retry.md)では、空のキューに仕事が届くまで `retry()` で待ちます。
  イベントループ、同期の `run_wait`、非同期の `run_async` で同じ取引を使えます。
  待機枠数はポートが決め、固定長ストアは読取先に応じて起床するタスクを絞ります。
  [検証と計測結果](docs/selective_wakeup_validation.md)には全員通知との比較と待機に必要な資源をまとめています。
- [コンテナの合成](docs/shared.md#コンテナを組み合わせる)では、Queue・Deque・List・Map・Set と値を同時に更新します。
  [仕事の登録と辞書の例](crates/stm-conformance/examples/dispatch.rs)を
  `cargo +stable run --locked -p stm-conformance --example dispatch` で実行できます。
- [ホストでの拡張と回復](docs/shared.md#ホストでの拡張と回復)では、`#[growable]` を付けたコンテナを必要に応じて拡げます。
  ワーカーが取引外で区画を追加します。追加回数や試行の内訳は `run_with_growth` で調べられます。
- [明示レイアウト](docs/typed_layout.md)は `explicit-layout` を追加した場合に使えます。
  Arena、世代付き Pool、[区画版の空き管理方式](crates/stm-host/README.md#区画の配置と管理領域の決め方)を選ぶ実験や互換試験に使います。
  [ベアメタル向け](ports/baremetal/README.md)と [Awkernel 向け](ports/awkernel/README.md)の例は固定容量で別々にビルドします。

## バックエンド

Global Lock・TL2・NOrec・DCTL・DCOTL・2PLSF・Multiverse と SS-STM を同じ DSL の取引で使えます。
[バックエンドの選び方と実装例](crates/stm-backends/README.md)と
[追加4方式の仕様と制約](plan/rust_stm_implementation_plan.md#55-追加4方式)を参照してください。

[明示レイアウトの上限付きループ](docs/typed_layout.md#長い取引と命令予算)では、1試行内で
最大32,768回の計算、共有値の読み書き、早期終了、2段の入れ子を使えます。
[L1〜L5 の検証結果](docs/long_transactions_validation.md)を利用した
[I19 の一括更新と Mutex との比較](bench/evaluation/README.md)を Linux で短縮実行できます。
[I20 の区画版 Pool 評価](bench/evaluation/pool.md)では、`--backends all` で8方式と空き管理5方式の全40構成について、確保・解放と区画の追加・回収を測定できます。

DCTL・DCOTL の書き手 ID 幅は版幅と同じです。網羅的な `match` には `WriterIdExhausted` を追加してください。
[版枯渇と ID 枯渇への対応](docs/rebase.md)と[両幅の検証結果](bench/exhaustion/README.md)を参照してください。

[SS-STM](crates/stm-backends/README.md#固定長の-ss-stm) は既定で64ビットの版付きロックを使います。
固定長と `#[growable]` の両方の `pub shared` で、[一緒に書き込むセルで版を共有](docs/shared.md#一緒に書き込むセルで版を共有する)できます。
`effect-stm` の既定の `new()`、`with_initial(...)`、`builder()` は全取引とノードの再利用方法から
版の共有範囲を決めます。共有できる組がなければセル別の `SsStm` を使います。
自動拡張、条件待機、要求委譲と組み合わせられます。
セル別の版を指定する場合は `new_ungrouped()` または `builder().without_version_groups()` を使います。
[既定化と書戻し最適化の実測](docs/default_version_groups.html)では、拡張ストアの直接実行16条件中13条件で
通常版の処理率を上回りました。7ワーカーの定常 Deque や、2ワーカーで非同期待機と委譲を併用した List では
p99 が延びました。[無効化を検討する条件と再現手順](bench/ss-stm/defaults.md)も参照してください。

`effect-stm` はセル別 SS-STM で、既読位置を書込みでも照合する
[`ss-ordered`（2b）](crates/effect-stm/README.md#セル別-ss-stm-のログ探索)を既定で有効にします。
版共有の推論や既存の取引 API の使い方は変わりません。

[要求委譲](crates/stm-delegation/README.md)を有効にすると、
競合した要求の残りの試行を同じストアの別ワーカーに委譲できます。
[非同期の要求委譲](docs/async_delegation.md)では、Tokio のタスクから
`retry`、`or_else`、区画の自動拡張を組み合わせて実行できます。
[比較結果と再現手順](bench/ss-stm/README.md)では直接実行、単一キー、複数キーを比べています。

## 検査と計測

ライブラリと[基準測定](bench/README.md#版幅の選択)は64ビットの版管理語を使います。
共有値は両幅とも1セル32ビット、メモリ順序は `SeqCst` です。

| `effect-stm` の依存設定 | SS-STM の型 |
|---|---|
| 既定 | `SsStm`（64ビット） |
| `features = ["version32"]` | `SsStm` と `SsStm32` |
| `default-features = false, features = ["ss-stm", "version32"]` | `SsStm32` のみ |

従来の32ビット型を使い続ける場合は `version32` を有効にし、型名に `32` を付けてください。
従来の `SsStmWide` は `SsStm` の別名です。[版幅の選択と移行手順](docs/version_width.md)、
[管理領域の決め方](crates/stm-host/README.md#区画の配置と管理領域の決め方)、
[型付きリストの例と履歴の再生](crates/stm-conformance/README.md#区画をまたぐ型付きリスト)、
[方式別のメモリ費用](crates/stm-host/README.md#型付きリストのメモリ費用)、
[版カウンタの排他保守](docs/rebase.md)を参照してください。

Linux の短縮試験では、[既存3方式の120行](bench/smoke.toml)、[全7方式の280行](bench/smoke-seven.toml)、[拡張4負荷の96行](bench/smoke-extended.toml)を
同じバイナリで検査できます。[G05 の判定と実行手順](bench/README.md)に沿って、入力、生成された取引、
終了理由、最終状態を確認できます。[共有状態 DSL の検証記録](docs/shared_validation.md)には、新旧 API の
資源差と短縮試験の結果を掲載しています。固定9負荷は回帰検査に使います。

**[HX90 での STAMP 4アプリの評価結果](docs/stamp_version_groups.html)** を掲載しています。
[版の自動共有](plan/ss_version_groups.md)を使った K-means と Labyrinth は、各2入力、1・3・5・7ワーカーの
全16条件で過去の SS-STM の処理率を上回りました。Intruder と Vacation はセル別の版を使います。
[過去の4,648件](plan/experiment_schedule.md)と [今回の456件](bench/stamp/README.md)から
[464組の比較](bench/ss-stm/version-groups/comparison.csv)を作成しました。
[移植の差分と測定設計](plan/stamp_evaluation.md)と[時計の検査](plan/benchmark_clock.md)を参照してください。

**[SS-STM の再読とログ探索を STAMP で評価した結果](docs/local_search_optimization.html)** では、
同じ方式の現行版と試作を24対ずつ比較しました。Labyrinth の入力1・7ワーカーでは、
セル別版で再読時の全体再検証を省くと処理率は1.184倍、版共有版で長いログに索引を付けると0.943倍でした。
STAMP 48条件と短い取引12条件で両案に回帰があり、この2案の既定化を見送りました。
[判定条件](bench/applications/optimization/scope.md)と[再集計の手順](bench/applications/optimization/README.md)を掲載しています。

**[セル別 SS-STM の再読とループ先読みの評価結果](docs/reread_optimization.html)** では、
Labyrinth の入力1・7ワーカーで、選択的な再読が既定版の1.139倍になりました。
全60条件のうち10条件で回帰したため、選択的な再読の既定化を見送りました。
[開発用の選別](bench/applications/reread/screening.md)では、位置照合とループ先読み、追加の3試作を調べました。
同じ実行ファイルで2反復目以降の先読みをオンにすると、同じ主条件でオフ時の1.160倍になりました。
[設計と計算量](plan/reread_optimization.md)と[検証・再現の手順](bench/applications/reread/README.md)を掲載しています。

**[セル別 SS-STM に採用した2bの短時間評価](bench/applications/reread/ordered/README.md)** では、
Labyrinth 入力1・7ワーカーで旧設定に比べて処理率が22.2%向上し、STM 呼出の p99 が58.5%短縮しました。
並列効率の差は+6.60ポイントです。主条件と過去の回帰11条件のうち、8条件が目安内でした。
セル別の入力0で経路確保率が下がり、版共有の2条件で処理率と p99 が悪化しました。短い取引の1条件は判断を保留しました。

**[2a・2b・3aの自動選択を2bと比べた結果](docs/reread_selection.html)** では、
2周目だけ逆順にする更新が5通りのコード配置で1.76〜1.94倍、重複する更新が1.35〜1.41倍になりました。
Labyrinth 入力1・セル別・7ワーカーでの適応版は処理率が0.8%低下し、STM 呼出の p99 は2.2%短縮しました。
既定は2bを維持します。[試作の判断規則と測定記録](bench/applications/selection/README.md)には、
配列の右シフトと左シフト、読取り専用の取引を切り出した結果も掲載しています。
[2aと2bの二択](bench/applications/selection/two/README.md)も試しました。
64件で1件だけ重複する更新では、初版の二択は重複が2件目なら1.63倍、最後なら0.67倍でした。

[Bayes と Yada の調査](bench/applications/selection/graph/README.md)では、
STAMP 原版の共有アクセスだけを記録し、SS-STM で再生しました。
[1ワーカーでの比較図](docs/reread_selection.html#graph)で、既読版の再利用と書込先の探索短縮の効果を確認できます。

[既読版を自動で使う実験](bench/applications/reuse/README.md)では、2bの書込み短縮を保ち、
同じセルを見つけたときの版の再利用と、読取り中の検証の変更を別々に測りました。
単一読取りだけを静的に選んで初読も短縮する試作では、Bayes と Yada の大入力の共有操作列を
1ワーカーで再生すると、再測定でも2bの1.45〜1.60倍の速度でした。
版共有の1セル更新で処理率の低下を再現したため、既定は2bを維持しています。
[3通りのコード配置での比較図](docs/reread_reuse.html)では、入力ごとの速度比と省けた再検証の項目数を見られます。

[初読と確定の比較](bench/applications/first_read/README.md)では、同じ実行ファイルで方式を選び、
CPU カウンタで実行した命令数とサイクル数も測りました。
2bに読取り専用の確定短縮を加えると、[1セル読取り](docs/first_read.html#read-only)の処理率は
41.13〜52.52%向上し、p99 は80 nsから70 nsに下がりました。
既読処理の変更も加えると[8セル読取り](docs/first_read.html#read-eight)で13.40〜14.54%向上しました。
いずれも1ワーカーの短い取引での結果です。[同じセルを繰り返し読む条件での低下](bench/applications/first_read/series.md#同じ4方式の追試)
も再現しました。
[Bayes](docs/first_read.html#bayes) と [Yada](docs/first_read.html#yada) は、
共有操作列を1ワーカーで再生した[4方式の比較](bench/applications/first_read/graph.md)を掲載しています。

[競合時の Mutex との比較](bench/applications/first_read/mutex.md)では、1・3・5・7ワーカーで
Labyrinth、K-means、Intruder、Vacation を実行し、Bayes と Yada の共有操作列も
[並列に再生](docs/first_read.html#shared-graph)しました。
復元を除く処理率で STM が優位だったのは、4アプリの並列24条件中11件、共有操作の並列再生12条件中0件でした。
この11条件では、既読版の利用と読取り専用の確定短縮を併用した matched-ro で、
3配置とも2bから処理率が上がりました（0.48〜6.07%）。
[条件別の図](docs/first_read.html#eligibility)では、速度比の基準を Mutex と2bから選び、
初期状態の復元を含めた場合も確認できます。
[方式別にワーカー数を選ぶ](bench/applications/first_read/mutex.md#方式ごとにワーカー数を選ぶとどうなるか)と、
4アプリの8入力で3配置とも Mutex より3%超速いのは、復元を除けば4入力、含めれば1入力でした。
これは2b、matched、matched-ro に共通です。
一方、[ワーカー別のセルを更新する合成負荷](bench/applications/first_read/mutex.md#私有セルの更新で低下が再現するか)で、
matched-ro は2bより最大10.83%遅くなりました。既定は2bです。

[matched-ro の追加実験](bench/applications/matched_ro/README.md)では、単一読取りの後に
そのセルに書き戻すとき、書込みログと既読ログを直接結び付ける pair-ro を試しました。
[7ワーカーの私有セル更新](docs/matched_ro.html#robust)で、別ビルドの11配置とも
初回と追試の両方で処理率が2bを上回りました。
[競合のある11条件×3配置](docs/matched_ro.html#stamp)では、2b比で処理率が32組で向上し、
呼出し p99 は30組で短縮しました。ここでの処理率は初期状態への復元を除きます。
主実験の3アプリでは書込み短縮の対象がなく、matched-ro との差は小さくなりました。
[条件付きの更新まで対象を広げた検証](bench/applications/matched_ro/conditional.md)は別のビルドです。
[Intruder 入力1・7ワーカー](docs/matched_ro.html#focus)では、処理率が2bより9.42〜9.89%高く、
呼出し p99 が10.89〜12.13%短くなりました。復元を含む処理率は単一 Mutex の1.21倍前後でした。
[初読と書込みを分けて測る](docs/matched_ro.html#isolate)と、
matched-ro からの改善の大半は初読の短縮で得られました。
8試行の上限に達した呼出しの割合は2bから最大0.77ポイント増えています。
[再投入を含む要求 p99](docs/matched_ro.html#request) を別ビルドで測ると、
同じ入力1・7ワーカーの全36対で2bより短く、配置別の中央値で11.71〜14.04%短縮しました。
既定は2bのままです。

**[採用前に追加3案を組み合わせた短時間評価](docs/reread_combinations.html)** では、
重複後の位置補正、書込み探索の短縮、途中終了に対応した先読みを組み合わせました。
Labyrinth 入力1・7ワーカーでの3案併用は、既定版に対して処理率が1.147倍、全取引の p99 が0.208倍でした。
併用4通りとも Intruder の処理率と Labyrinth 入力0の経路確保率が選別の目安を外れ、全条件への展開を見送りました。
同じ主条件で2b単独の処理率は1.234倍、STM 呼出の p99 は0.413倍でした。
この p99 は取引本体と呼出内の再試行を含みます。
[実験用の差分と測定手順](bench/applications/combination/README.md)を掲載しています。

**[Honeycomb と確率的グラフ書き換えの実測結果](docs/application_results.html)** では、
上流のメッシュ改善処理、逐次版と同じ抽選結果を保つ並列化、MØD・KaSim との比較を扱います。
[Issue #41 の追試](docs/application_results.html#issue41)と[動的ポリマーの役割分担](docs/application_results.html#flow)も掲載しています。
[実験計画 HTML](docs/application_evaluation.html) と [検証・再集計の手順](bench/applications/README.md) を参照してください。

**[無線チャンネル割り当てと配送経路の局所最適化](docs/local_search_results.html)** では、
同じ解の採点・採否・更新を 1・3・5・7 スレッドで実行しました。最長条件の SS-STM 自動版は
1 スレッドから 7 スレッドで 6.11〜6.31 倍に高速化しましたが、通常の逐次 Rust より時間がかかりました。
独立な提案を直接更新すると、同じ条件の 7 スレッドで逐次 Rust の 1.26〜2.09 倍の処理速度になりました。
[配送のラウンド数を変えた追試](docs/local_search_results.html#reuse)、
[実験計画](docs/local_search_evaluation.html)、[検証と再集計](bench/applications/local/README.md)も参照してください。

RQ4 の提案方式は、[Issue #36](https://github.com/ytakano/effect_stm/issues/36) で導入した
**SS-STM ＋ 適応的な参加判定 ＋ 複数キーによる要求委譲** です。
[現在の型名](plan/ss_stm.md#2-公開名と設定の境界)は順に `SsStm`、`AdaptiveParticipation`（旧 uniform）、`MultiKeyDelegation` です。
[既存方式との比較](plan/rust_stm_implementation_plan.md#11-評価結果に基づくstmアルゴリズムの提案と検証)では、SS-STM の直接実行や単一キー委譲も測り、処理率、遅延、公平性、期限内成功率への影響を調べます。

Linuxの本測定用PCの準備は[HX90の設定と復帰](bench/hx90.md)を参照してください。

[DSL の値型と入出力](plan/dsl_value_types.md)では、真偽値・8/16/32/64ビットの符号付き・符号なし整数・浮動小数点数・構造体・列挙型を取引の引数や戻り値に使えます。
[センサーの更新例](crates/stm-workloads/src/telemetry.rs)は、温度の加算が失敗すると電池残量の更新も取り消します。
[小幅整数の検証記録](docs/small_integers_validation.md)には演算と格納の検査範囲、資源測定をまとめています。
[比較と木のキー](docs/shared.md#比較と木のキー)では、[優先順位を変更する取引](crates/stm-workloads/src/priority.rs)を例に
構造体の順序と `Map` の検索規則を説明しています。
[`f32` と `f64`](docs/shared.md#浮動小数点)は[計測値の更新例](crates/stm-workloads/src/calibration.rs)で使っています。
[浮動小数点の検証記録](docs/floating_point_validation.md)には丸め、NaN、2語の競合と両ターゲットでの再生手順をまとめています。

以下の低レベル例は `stm-workloads/explicit-layout` で有効になります。
[予約判定の例](crates/stm-workloads/src/quota.rs)で列挙型の値に応じて処理を分ける `match` を使っています。
[整数の例](crates/stm-workloads/src/integers.rs)では明示変換 `cast::<T>(x)` と演算を試せます。
[名前付きノード参照](plan/node_references.md)では、`next: Ref<Node>` を宣言し、
`read(p[r].next)` で参照を取得できます。
[型付きノード](plan/typed_nodes.md)では、[Arena](crates/stm-workloads/src/readings.rs) と
[世代付き参照を持つ Pool](crates/stm-workloads/src/chains.rs) に構造体を格納し、
全体または1フィールドずつ読み書きできます。
[列挙型のノード](plan/enum_nodes.md)では、Arena・Pool・区画版の値を丸ごと置き換え、
`match` でバリアントごとの値を取得できます。
[リストと二分探索木の例](crates/stm-conformance/README.md#型付きリストと二分探索木)では
`id` だけで探索し、木から両子を持つ根を削除するときは後継の値全体を移します。
[複数ワードの例](crates/stm-conformance/README.md#複数ワードの共有フィールド)では、
`Sample { valid: bool, count: u64 }` を3セルに格納し、同じ取引で真偽値とカウンターを更新します。
