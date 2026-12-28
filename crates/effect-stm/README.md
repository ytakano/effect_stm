# effect-stm

共有状態を宣言し、取引を `stm_module!` で定義します。アプリケーションから直接依存するクレートは
`effect-stm` だけです。既定の SS-STM を固定容量で使う場合、ターゲットにアロケータは不要です。

## 最小構成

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

`db` を共有し、各スレッドで `db.worker()` を一度呼びます。ワーカーは全取引で作業領域を再利用します。
メソッドの引数は取引の宣言順で、戻り値は `Result<取引の戻り値型, Failure>` です。
競合時だけ同じ入力で最大3回（初回を含む）試行し、各試行にはその取引の命令数上限 `K` を使います。
算術エラーや明示中止では仮の更新を破棄します。

| 必要なこと | 使う API |
|---|---|
| 初期値を実行時に渡す | [`with_initial` と `Initial`](../../docs/shared.md#送金と実行時初期化) |
| 試行回数や命令予算を制限する | [`db.worker_with(policy)`](../../docs/shared.md#試行上限の変更と実行結果の確認) |
| 試行回数や競合理由を調べる | [`bind` と `run` の返すレポート](../../docs/shared.md#試行上限の変更と実行結果の確認) |
| コンテナを動的に拡げる | [`#[growable]` と `new()`](../../docs/shared.md#ホストでの拡張と回復) |
| 条件の成立を待つ | [`builder().waiters(n).build()` と `worker.wait()` または `worker.wait_async()`](../../docs/retry.md) |
| 競合時に要求を委譲する | [`builder().delegation(n).build()`](../../docs/async_delegation.md) |

既定の SS-STM では、動的拡張に `alloc`、条件待ちと委譲に `std` を使います。
設定は[組み合わせられます](../../docs/async_delegation.md#ワーカーで拡張と待機と委譲を組み合わせる)。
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

既定の `ss-ordered` はセル別 SS-STM で、同じ順序で配列を読む2つのループのうち、
2周目の読取と書込みでログ位置を照合します。重複や途中終了で位置がずれても、
有効な範囲とセル番号が一致する場合にだけその項目を使います。
書込容量が16以上の取引では、仮書込み済みの最大セル番号より大きい番号の探索も省きます。
どちらもワーカー数や入力に依存する設定は不要です。

版共有の自動選択は従来どおりです。実際に版を共有するストアは独自のログを使います。
セル別の探索だけを以前の設定に戻すには、次のように指定します。

```toml
effect-stm = { path = "../crates/effect-stm", default-features = false, features = ["ss-stm", "version64", "version-groups"] }
```

別の依存元で同じバックエンドの `ss-ordered` を有効にすると Cargo が機能を統合します。
既定機能を外して2bを使う場合は、必要な版幅と `ss-ordered` を指定してください。
`ss-ordered` は `ss-stm` を含みます。
[ログ探索と検証の詳細](../stm-backends/README.md#セル別版の再読と書込み)も参照してください。

### 版共有の既定値と無効化

64ビット版 SS-STM の `new()`、`with_initial(...)`、`builder()` は既定で
[一緒に書き込む語の版を共有](../../docs/shared.md#一緒に書き込むセルで版を共有する)します。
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

Cargo で版共有を一括して無効化するには、既定機能を外し、必要な機能だけを指定します。
下の例ではセル別版の `ss-ordered` を維持します。
別の依存元が同じ `effect-stm` の `version-groups` を有効にすると Cargo が機能を統合するため、
必ず各語を独立させたいストアには上記の明示的な無効化を使います。

```toml
effect-stm = { path = "../crates/effect-stm", default-features = false, features = ["ss-ordered", "version64"] }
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
effect-stm = { path = "../crates/effect-stm", default-features = false, features = ["ss-stm", "version32"] }
```

## 実行環境と追加機能

| feature | 利用できる機能 |
|---|---|
| `alloc` | `effect_stm::alloc` で区画の追加、回収、動的コンテナを管理 |
| `std` | `alloc` と `delegation`、[待機ポート](../../docs/retry.md) `effect_stm::host::HostWait` |
| `delegation` | `alloc` と[同期](../stm-delegation/README.md)・[非同期](../../docs/async_delegation.md)の要求委譲。`no_std` でも `Runtime` と `AsyncRuntime` を利用可能 |
| `version64`（既定） | [64ビット版管理](../../docs/version_width.md)の標準型と `Wide` 別名 |
| `version32` | 32ビット版管理の型を追加 |
| `version-groups`（既定） | [固定長と拡張ストアの版共有](#版共有の既定値と無効化)。既定の版幅が32ビットのときは明示指定でのみ64ビット版の推論を使用 |
| `explicit-layout` | [明示レイアウト](../../docs/typed_layout.md) と領域ハンドル |
| `free-list`、`indexed`、`bitmap`、`hierarchical-bitmap`、`worker-free-list` | 明示レイアウトの Pool の空き管理方式 |

`alloc`、`std`、`delegation`、`version64`、`version-groups` は64ビット atomic 対応環境向けです。
`alloc` だけを追加する場合は実行環境のアロケータを使います。既定の SS-STM で
[`#[growable]` による自動拡張](../../docs/shared.md#ホストでの拡張と回復) を利用できます。

```toml
effect-stm = { path = "../crates/effect-stm", features = ["alloc"] }
```

`no_std` で同期版の要求を委譲するには次のように指定します。`Runtime` の構築時に
`max_delegates` 枠分を確保します。`max_attempts` と `max_delegates` がともに2以上なら、
`.yield_hook(platform_yield)` で返信待ちの関数を指定してください。省略すると
`build()` が `ConfigError::MissingYieldHook` を返します。
[容量と待機方法の選択](../stm-delegation/README.md#no_std-での利用)を参照してください。

```toml
effect-stm = { path = "../crates/effect-stm", features = ["delegation"] }
```

ホストで SS-STM の待機と要求委譲を使う場合は `std` を指定します。
`delegation(n)` を指定したときだけ、ビルダーが委譲用のランタイムを作ります。
[動的ストアでの委譲例](../../docs/shared.md#動的ストアで要求を委譲する)では `worker.run_with_growth` を使います。

```toml
effect-stm = { path = "../crates/effect-stm", features = ["std"] }
```
