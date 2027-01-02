# effect-stm の構成と機能の組み合わせ

[effect-stm の概要（英語）](README.md) · [ドキュメント総合索引](../../docs/README.md)

共有状態を宣言し、取引を `stm_module!` で定義します。アプリケーションから直接依存するクレートは
`effect-stm` だけです。既定の SS-STM を固定容量で使う場合、ターゲットにアロケータは不要です。

通常は生成されたワーカーのメソッドを呼び、詳細な実行報告が必要なら生成された
`bind(...).run(...)` を使います。どちらも DSL で検査された取引を実行します。
公開されている `Backend` と `Attempt` を直接使う手書きの取引本体には、
DSL の副作用制限と TIR の命令予算の検査は適用されません。

## 最小構成

リポジトリ直下に `quickstart/src` を作成し、以下を `quickstart/Cargo.toml` として保存します。
次の Rust コードを `quickstart/src/main.rs` に置き、`quickstart` で `cargo +stable run` を実行します。

```toml
[package]
name = "quickstart"
version = "0.1.0"
edition = "2024"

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

`db` を共有し、各スレッドで `db.worker()` を一度呼びます。ワーカーは全取引で作業領域を再利用します。
メソッドの引数は取引の宣言順で、戻り値は `Result<取引の戻り値型, Failure>` です。
競合時だけ同じ入力で最大3回（初回を含む）試行し、各試行にはその取引の命令数上限 `K` を使います。
算術エラーや明示中止では仮の更新を破棄します。

| 必要なこと | 使う API |
|---|---|
| 初期値を実行時に渡す | [`with_initial` と `Initial`](../../docs/user/shared.md#送金と実行時初期化) |
| 通常の固定長ストアで試行回数や命令予算を制限する | [`db.worker_with(policy)`](../../docs/user/transactions.md#試行上限の変更と実行結果の確認) |
| 試行回数や競合理由を調べる | [`bind` と `run` の返すレポート](../../docs/user/transactions.md#試行上限の変更と実行結果の確認) |
| ワーカーごとに読取・書込ログを拡張する | [`builder().log_growth::<R, W>(limits)`](../../docs/user/advanced/ss_growing_logs.md) |
| コンテナを動的に拡げる | [`#[growable]` と `new()`](../../docs/user/growth.md#ホストでの拡張と回復) |
| 条件の成立を待つ | [`builder().waiters(n).build()` と `worker.wait()` または `worker.wait_async()`](../../docs/user/retry.md) |
| 競合時に要求を委譲する | [`builder().delegation(n).build()`](../../docs/user/async_delegation.md) |

既定の SS-STM では、動的拡張に `alloc`、条件待ちと委譲に `std` を使います。
設定は[組み合わせられます](../../docs/user/async_delegation.md#ワーカーで拡張と待機と委譲を組み合わせる)。
動的拡張か委譲を使うときは `db.worker()?` で作成します。
これらの追加機能を使う場合、構築エラーは `client::SetupError`、取引のエラーは `client::ExecutionError` です。

## バックエンドを選ぶ

`prelude` は `stm_module!`、`Backend`、`Policy`、`Fault`、`containers::Failure` と
有効な方式の標準型を公開します。派生型を含む各方式は `effect_stm::backends` からも取得できます。
`effect_stm::spi` は独自バックエンドや待機ポートの実装に使います。

| feature | 標準型 |
|---|---|
| `ss-stm`（既定） | `SsStm` |
| `global` | `GlobalLock` |
| `tl2` | `Tl2` |
| `norec` | `Norec` |
| `dctl` | `Dctl` |
| `dcotl` | `Dcotl` |
| `2plsf` | `TwoPlsf` |
| `multiverse` | `Multiverse` |

複数の方式を同時に選べます。`all-backends` は全8方式を有効にします。
固定容量の `counter::new()` と `counter::with_initial(...)` は `ss-stm` が有効なときに使えます。
TL2 だけを利用する場合は依存設定を次のように変更し、上の例の `counter::new()?` を
`counter::Stm::<Tl2>::new()?` に置き換えます。ワーカーと取引の呼び方は同じです。

```toml
effect-stm = { path = "../crates/effect-stm", default-features = false, features = ["tl2", "version64"] }
```

既定機能を無効にするライブラリでは、他の依存が `version32` を有効にしても
`Tl2` を使えるよう、上の例のように `version64` を明示してください。

### セル別 SS-STM のログ探索

既定の `ss-pair-ro` は固定長と区画版のセル別 SS-STM でログ探索を短縮します。
取引の書き換えや実行時の設定は不要です。`pub shared` では上の `increment` のような更新や、
1語を読んで条件が成立したときだけ書き戻す更新が対象です。
明示レイアウトでは `Var<u32>` を1回読み、同じ引数に書き戻す場合に対応します。
読取りの後の `check(...)` や `if ... { retry(); }` にも対応します。
複数の読取りや書込み、残ったループ、途中の返却がある取引ではこの対応付けを行いません。
書込みを飛ばした場合も通常の確定を使います。

配列の添字が異なる場合や、既読・仮書込み・先読みの状態が想定と異なる場合は通常の探索に戻ります。
反復で読取り位置を予測するヒントは、明示レイアウトの対応する2つのループで発行します。
別の取引が先に更新すると、確定時の競合を受けて同じ入力で読み直し、書込みが不要になることもあります。
処理率が上がっても、競合時に試行上限に達する割合が増えることがあります。
外側で再投入しないアプリケーションでは、`RetryLimit` の件数を含めて
[成功率と遅延](../../bench/ss-stm/pair_ro/README.md)を確認してください。

| 既定機能を外したときの feature | セル別 SS-STM |
|---|---|
| `ss-pair-ro` | 2b に加え、既読版の再検査、読取り専用確定と単一セル更新の短縮 |
| `ss-ordered` | 固定長の 2b のみ。対応する反復で既読位置を照合し、仮書込み先の最大番号を使って探索を省略 |
| `ss-stm` | 従来のログ探索 |

各設定に必要な版幅を指定します。版共有の推論を維持して従来の探索に戻す例です。

```toml
effect-stm = { path = "../crates/effect-stm", default-features = false, features = ["ss-stm", "version64", "version-groups"] }
```

Cargo が他の依存元の feature を統合すると、短縮が再び有効になる場合があります。

### 自動拡張、待機、版共有との併用

- `alloc` で `#[growable]` を使うと、区画表の世代を読んだ後でも単語の読取りと更新を対応付けます。
  区画の追加・回収との競合を検出するため、世代の検証は維持します。
  ノードの確保や解放で複数の管理用セルに触れる場合は、各セルの読書きを記録します。
- `std` で待機や委譲を有効にしても同じ取引を使えます。読取り専用の取引や、条件分岐で
  書込みをしなかった取引は待機者を起こしません。固定長の選択通知では取引本体が読んだ
  セルを使います。区画版は[全員に通知](../../docs/user/retry.md)し、各待機者が条件を再確認します。
- `version-groups` を使う64ビット版では、同じ版を共有する別のセルを区別します。
  読取りの記録と選択通知には実際のセル番号を使い、版の検査とロック取得はグループごとに行います。
  `.without_version_groups()` で版共有を外しても `ss-pair-ro` は使えます。

少数のワーカーで同じ拡張リストを更新しながら非同期待機すると、セル別版では処理率が上がっても
要求の p99 が延びることがあります。待機と再投入を含む時間や `RetryLimit` の割合を確認してください。
従来の探索と比較するには、上の `ss-stm` の設定に `std` を追加し、版共有と委譲の設定をそろえます。

### 版共有の既定値と無効化

64ビット版 SS-STM の `new()`、`with_initial(...)`、`builder()` は既定で
[一緒に書き込む語の版を共有](../../docs/user/shared.md#一緒に書き込むセルで版を共有する)します。
コンパイラが固定長の共有値と `#[growable]` のノードを調べます。
共有できる組がないときは従来の `SsStm` を使います。条件待機と委譲でも同じ既定値です。

型を明記してきたコードは、例えば `bank::Stm<SsStm>` を
`effect_stm::DefaultStm<bank::Initial>` に変更すると、取引の追加で推論結果が変わっても
同じ名前を使えます。直接 `bind` する場合は `bank::Context::<_>::new()` のように
バックエンドをストアから推論できます。

| 使い方 | 構築方法 |
|---|---|
| 既定値に従う | `bank::new()?`、`bank::with_initial(initial)?` |
| ストア単位で各語の版を独立させる | `bank::new_ungrouped()?`、`bank::with_initial_ungrouped(initial)?` |
| ビルダーで無効にする | `bank::builder().waiters(2).without_version_groups().build()?` |
| 64ビット版の推論を明示する | `bank::Stm::new_grouped()?`、`bank::Stm::with_initial_grouped(initial)?`、`bank::builder().version_groups().build()?` |

ビルダーでは最後の指定が有効です。予算、条件待機と委譲の設定は保持します。
`Stm::<B>` でバックエンドを直接指定する低水準 API は従来どおりです。

Cargo で一括して無効化するには、既定機能を外し、必要な機能だけを指定します。
次の例はセル別のログ探索の短縮を維持します。
別の依存元が同じ `effect-stm` の `version-groups` を有効にすると Cargo が機能を統合するため、
必ず各語を独立させたいストアには上記の明示的な無効化を使います。

```toml
effect-stm = { path = "../crates/effect-stm", default-features = false, features = ["ss-pair-ro", "version64"] }
```

### 版管理語の幅を選ぶ

Global Lock を除く標準型は64ビットの版管理語を使います。共有値は両幅とも `AtomicU32` です。
版幅を指定しない場合も64ビットになります。従来の `backends::SsStmWide` は `SsStm` の別名です。
既定に `version32` を追加すれば、同じバイナリで `SsStm` と `SsStm32` を別々のストアに使えます。
`prelude` からも `SsStm32`、`Tl232` などの32ビット型を取得できます。

`counter::new()` は両幅が有効な場合も64ビット版を使います。64ビット atomic のない環境では
次の設定で32ビット版だけを有効にします。この場合は `counter::new()` が `SsStm32` を使い、
`SsStm` は公開されません。

```toml
effect-stm = { path = "../crates/effect-stm", default-features = false, features = ["ss-pair-ro", "version32"] }
```

### 固定長ストアの実行制御

`Stm<B>` と `Context<B>` の方式に `Controlled<SsStm32, BoardIrq>` のような型を指定できます。
`BoardIrq` はポートが実装する `LocalControl` です。通常の `SsStm32` は制御を追加しません。
2PLSF の制御には `2plsf` の `TwoPlsfNoWait` または `TwoPlsfNoWait32` を使います。
[制御の選択と前提](../../ports/baremetal/README.md)と[各方式の保護区間](../../docs/spec/backends/execution_control.md)を確認してください。

## 実行環境と追加機能

| feature | 利用できる機能 |
|---|---|
| `alloc` | `effect_stm::alloc` で区画の追加、回収、動的コンテナを管理 |
| `std` | `alloc` と `delegation`、[待機ポート](../../docs/user/retry.md) `effect_stm::host::HostWait` |
| `delegation` | `alloc` と[同期](../stm-delegation/guide.md)・[非同期](../../docs/user/async_delegation.md)の要求委譲。`no_std` でも `Runtime` と `AsyncRuntime` を利用可能 |
| `version64`（既定） | [64ビット版管理](../../docs/user/advanced/version_width.md)の標準型と `Wide` 別名 |
| `version32` | 32ビット版管理の型を追加 |
| `emulated-atomic64` | [M55 の特権・単一コア限定の追加構成](../../ports/baremetal/boards/README.md)。固定長の `version64` と最終バイナリでの明示設定が必要 |
| `version-groups`（既定） | [固定長と拡張ストアの版共有](#版共有の既定値と無効化)。既定の版幅が32ビットのときは明示指定でのみ64ビット版の推論を使用 |
| `explicit-layout` | [明示レイアウト](../../docs/user/advanced/typed_layout.md) と領域ハンドル |
| `free-list`、`indexed`、`bitmap`、`hierarchical-bitmap`、`worker-free-list` | 明示レイアウトの Pool の空き管理方式 |

`alloc`、`std`、`delegation`、`version64`、`version-groups` は64ビット atomic 対応環境向けです。
`alloc` だけを追加する場合は実行環境のアロケータを使います。既定の SS-STM で
[`#[growable]` による自動拡張](../../docs/user/growth.md#ホストでの拡張と回復) を利用できます。

```toml
effect-stm = { path = "../crates/effect-stm", features = ["alloc"] }
```

`no_std` で同期版の要求を委譲するには次のように指定します。`Runtime` の構築時に
`max_delegates` 枠分を確保します。`max_attempts` と `max_delegates` がともに2以上なら、
`.yield_hook(platform_yield)` で返信待ちの関数を指定してください。省略すると
`build()` が `ConfigError::MissingYieldHook` を返します。
[容量と待機方法の選択](../stm-delegation/guide.md#no_std-での利用)を参照してください。

```toml
effect-stm = { path = "../crates/effect-stm", features = ["delegation"] }
```

ホストで SS-STM の待機と要求委譲を使う場合は `std` を指定します。
`delegation(n)` を指定したときだけ、ビルダーが委譲用のランタイムを作ります。
[動的ストアでの委譲例](../../docs/user/growth.md#動的ストアで要求を委譲する)では `worker.run_with_growth` を使います。

```toml
effect-stm = { path = "../crates/effect-stm", features = ["std"] }
```
