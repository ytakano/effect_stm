# 共有状態 DSL の使い方

`stm_module!` の `pub shared` に名前、型、初期値をまとめる。取引はワーカーが借りているストアの値を読み書きする。
同じモジュールから二つのストアを作れば、値、空き領域、版、ロックはそれぞれ独立する。
`pub` は構築、取引、回収の API を公開する。生のセルや書換え用の参照は公開しない。

## 最小構成

Stable Rust、Edition 2024 を使う。リポジトリ直下で `mkdir -p quickstart/src` を実行し、
以下を `quickstart/Cargo.toml` として保存する。`[workspace]` で本体と独立したクレートになる。
既定の SS-STM を固定容量で使う。アロケータは不要である。

```toml
[package]
name = "quickstart"
version = "0.1.0"
edition = "2024"

[workspace]

[dependencies]
effect-stm = { path = "../crates/effect-stm" }
```

次の例を `quickstart/src/main.rs` に保存し、`quickstart` で `cargo +stable run` を実行する。

```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod counter {
        pub shared { count: u32 = 41 }
        pub transaction increment() -> u32 {
            let n = read(count) + 1;
            write(count, n);
            n
        }
    }
}

fn main() -> Result<(), Failure> {
    let db = counter::new()?;
    let other = counter::new()?;
    let mut worker = db.worker();
    assert_eq!(worker.increment()?, 42);
    assert_eq!(db.into_values().count, 42);
    assert_eq!(other.into_values().count, 41);
    Ok(())
}
```

固定容量のストアを直接使うときは、各スレッドで `db.worker()` を一度呼ぶ。
ワーカーは取引の作業領域 `Context` を持ち、成功時も失敗時も次の呼び出しで再利用する。
競合した場合だけ、同じ入力で初回を含め最大3回試行する。各試行の命令予算は取引ごとの上限 `K` である。
通知、ファイル入出力、任意の Rust 関数は取引の外で実行する。外部への通知は確定した結果を見て行う。

正常に終了すれば、加算したストアだけが42になり、もう一つは41のままである。
この例は成功時に何も表示しない。[共有と再試行の仕組み](concepts.md)を確認したら、
[送金](shared.md#送金と実行時初期化)で複数の値をまとめて更新してみよう。
