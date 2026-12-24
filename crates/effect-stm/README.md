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
    let db = counter::Stm::<SsStm>::new()?;
    let mut cx = counter::Context::<SsStm>::new();
    let policy = Policy::max_attempts(3).unwrap();
    let report = counter::increment::bind(&db)?.run(&mut cx, policy);
    assert_eq!(report.result?, 1);
    Ok(())
}
```

`Stm` を共有し、`Context` はワーカーごとに用意します。試行上限は最初の1回を含みます。
競合だけを再試行し、算術エラーや明示中止では仮の更新を破棄します。
[共有状態の使い方](../../docs/shared.md)に送金やキューの例があります。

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
TL2 だけを利用する場合は依存設定を次のように変更し、上の例の `SsStm` を `Tl2` に置き換えます。

```toml
effect-stm = { path = "../crates/effect-stm", default-features = false, features = ["tl2"] }
```

## 実行環境と追加機能

| feature | 利用できる機能 |
|---|---|
| `alloc` | `effect_stm::alloc` で区画の追加、回収、動的コンテナを管理 |
| `std` | `alloc` と `delegation`、[待機ポート](../../docs/retry.md) `effect_stm::host::HostWait` |
| `delegation` | `alloc` と[同期](../stm-delegation/README.md)・[非同期](../../docs/async_delegation.md)の要求委譲。`no_std` でも `Runtime` と `AsyncRuntime` を利用可能 |
| `version64` | [64ビット版管理](../../docs/version_width.md)に対応する型を追加 |
| `explicit-layout` | [明示レイアウト](../../docs/typed_layout.md) と領域ハンドル |
| `free-list`、`indexed`、`bitmap`、`hierarchical-bitmap`、`worker-free-list` | 明示レイアウトの Pool の空き管理方式 |

`alloc`、`std`、`delegation`、`version64` は64ビット atomic 対応環境向けです。
`alloc` だけを追加する場合は実行環境のアロケータを使います。既定の SS-STM で
[`#[growable]` と `run_with_growth`](../../docs/shared.md#ホストでの拡張と回復) を利用できます。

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
`Runtime` の構築は明示的です。直接実行するだけなら委譲用の領域を確保しません。
[動的ストアでの委譲例](../../docs/shared.md#動的ストアで要求を委譲する)では `worker.run_with_growth` を使います。

```toml
effect-stm = { path = "../crates/effect-stm", features = ["std"] }
```
