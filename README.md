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

[SS-STM](crates/stm-backends/README.md#固定長の-ss-stm) はセルごとに版を持ちます。
既定の `SsStm` では、各セルの版付きロックが64ビットです。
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

[Linux の主評価](plan/controlled_evaluation.md)では、取引長・並列度・競合度・読み書き構成を変え、
SS-STM を含む8方式と単一・分割 Mutex の成功毎秒、成功率、要求の p99、終了理由を比較する予定です。
[Pool の評価案](plan/pool_evaluation.md)では、最大8方式 × 空き管理5方式で通常の確保・解放と区画の追加・回収を分けます。
現行版で[主評価](docs/controlled_validation.md)と [Pool](docs/pool_evaluation_validation.md) の短縮試験、専用起動での予備測定を終えました。
[実験一覧と一晩の実行計画](plan/experiment_schedule.md)では、各実験を予備から再集計まで独立して8時間以内に終えることを目標にしています。
[I19 直接・SS-STM 委譲・I20](plan/overnight_evaluation.md)は別々に実行できるように計画し、[計時の比較と時計の検査（#38）](bench/evaluation/clock.md)を実装しました。
I19 の直接実行と I20 の通常の確保・解放で、一括計時だけの場合と、全件・抽出で個別計時した場合を比較できます。
[RQ1 の比較手順](bench/evaluation/codegen.md)では、TL2 で生成コードと手書き Rust を同じ入力で実行し、[5負荷の照合と復旧](docs/codegen_validation.md)を検査できます。

[4つの研究課題](plan/rust_stm_implementation_plan.md#研究課題と評価方法)のうち、RQ1〜RQ3では生成コードの実行時コスト、
[STAMP の4アプリケーションでの性能と進捗性](plan/stamp_evaluation.md)、
[Awkernelの実機能への適用可能性](plan/rust_stm_implementation_plan.md#77-awkernelの実機能への適用評価)を扱います。
Linuxでの本測定には[型付き連結リストと二分探索木の性能比較](plan/rust_stm_implementation_plan.md#78-型付きノードの性能比較)と
[既存のRust製STMライブラリとの性能比較](plan/rust_stm_implementation_plan.md#79-既存のrust製stmライブラリとの性能比較)を含めます。
Awkernelの実機評価には[専用のx86マシン](plan/rust_stm_implementation_plan.md#awkernel専用のx86マシン)を用意し、[周期タスクの応答時間と締切超過率](plan/rust_stm_implementation_plan.md#710-リアルタイム性の評価)も測定します。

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
