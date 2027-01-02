# 区画の追加と回復

[共有コンテナ](containers.md)の最大要素数を宣言したまま、必要に応じて空きノードを追加する。
読取・書込ログを拡げたい場合は[ログ拡張](advanced/ss_growing_logs.md)を参照。

## ホストでの拡張と回復

既定の SS-STM で区画を追加するには `alloc` を有効にする。`std` を指定した場合も利用できる。
64ビット atomic とアロケータを備えた環境で使える。

```toml
effect-stm = { path = "../crates/effect-stm", features = ["alloc"] }
```

`#[growable(initial = I)]` は初期に I 件分の空きを見込む。要素の投入は取引で行う。
`#[growable]` は I=0 と同じで、許容範囲は 0〜N。拡張対象は空きノードを共有する。

### 宣言だけで自動拡張する

`new()` は宣言から最大バイト数を求め、初期区画だけを公開する。ワーカーは空き不足で試行を取り消した後、
必要な区画を追加し、同じ入力で取引をやり直す。

```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod journal {
        pub shared {
            #[growable]
            events: List<u32, 65>,
        }
        pub transaction append(id: u32) -> u32 {
            events.push_back(id);
            events.len()
        }
    }
}

fn main() {
    let db = journal::new().unwrap();
    let mut worker = db.worker().unwrap();
    assert_eq!(worker.append(42).unwrap(), 1);
    assert!(db.into_values().unwrap().events().eq([42]));
}
```

- バイト数を制限する場合は `journal::builder().memory_budget(1024 * 1024).build()?` を使う。
  予算はストア用で、ワーカーや待機・委譲用の領域は別に必要になる。
- 実行時の初期値は `with_initial(initial)` で渡す。必須の初期値があれば `build(initial)`、
  `SymbolId` を使えば最後の引数にシンボル表への参照を渡す。
- 構築とワーカーの初期化は `client::SetupError`、取引は `client::ExecutionError` を返し得る。
  `ExecutionError::Growth(status)` には回復に必要な権利も含まれる。下記の `Prepare` と `Publish` の場合は、
  ストアを消費する前に処理する。権利を破棄しても予約は解除されない。

### 追加上限を指定して実行報告を受け取る

通常の `run` は領域を追加しない。次の例では先にカウンターを書き、空き不足でその書込みも戻ることを確認する。

```rust
use effect_stm::{Policy, containers::Failure, stm_module};
use effect_stm::backends::SsStm;
use effect_stm::alloc::{GrowthPolicy, GrowthStatus, Host, Manager, run_with_growth};

stm_module! {
    pub mod journal {
        pub shared {
            count: u32 = 0,
            #[growable]
            events: List<u32, 65>,
        }
        pub transaction append(id: u32) -> u32 {
            write(count, read(count) + 1);
            events.push_back(id);
            read(count)
        }
    }
}

fn main() {
    let builder = journal::Stm::<SsStm>::hosted(Host);
    let budget = builder.maximum_bytes().unwrap();
    assert!(builder.initial_bytes().unwrap() < budget);
    let db = builder.budget(budget).new().unwrap();
    let mut cx = journal::Context::<SsStm>::new();
    let p = Policy::max_attempts(3).unwrap().with_instruction_budget(journal::append::K);
    let call = journal::append::bind(&db, 42).unwrap();
    assert_eq!(call.run(&mut cx, p).result, Err(Failure::PoolExhausted));
    assert_eq!(db.management().storage_info().unwrap().published, 0);
    let mut manager = Manager::<SsStm>::new(Policy::max_attempts(3).unwrap()).unwrap();
    let limit = GrowthPolicy { max_additions: 1, max_resubmissions: 1 };
    let run = run_with_growth(call, &mut cx, p, &mut manager, limit);
    assert!(matches!(run.status, GrowthStatus::Complete));
    assert_eq!((run.additions, run.resubmissions), (1, 1));
    assert_eq!(run.user.result, Ok(1));
    let state = db.into_values().unwrap();
    assert_eq!(state.count, 1);
    assert!(state.events().eq([42]));
}
```

初期予算を下回る構築は `InitError::Budget` になる。最大予算未満で始めると、論理上限に届く前に
追加が `GrowthError::ByteBudget` で止まり得る。管理処理は不足を所有者に照合し、空きが戻っていれば追加を省く。
公開した区画は再投入後の取引が中止されても残る。

- `run.user` は最後の利用者取引、`run.status` は管理処理の結果である。`Complete` のときも `user.result` を確認する。
  `user_counts` と `management_counts` で試行回数と競合回数を別々に集計する。
- `AdditionLimit`、`ResubmissionLimit`、`Reserve` では上限や予算と不足情報を確認する。
  `Prepare` や `Publish` の失敗が返した権利を保持し、[再公開・取消しの手順](../../crates/stm-host/README.md#手動の予約と再投入)に従う。
- 末尾の空き区画は [明示的に回収](../../crates/stm-host/README.md#空の末尾区画の回収)できる。
  版の上限で止まった場合は全利用者を停止し、[排他保守と予約の再開](advanced/rebase.md)を行う。

### 動的ストアで要求を委譲する

`features = ["delegation"]` で [委譲](../../crates/stm-delegation/README.md) を使える。`std` もこの機能を含む。
複数のスレッドで一つの `Runtime` を共有し、ワーカーと管理用の作業領域はスレッドごとに作る。
以下はホスト上で1ワーカーを使って空き不足からの再投入を確認する例である。
`no_std` で委譲するときは `std::thread::yield_now` を[実行環境の待機関数](../../crates/stm-delegation/README.md#no_std-での利用)に置き換える。

```rust
use effect_stm::prelude::*;
use effect_stm::alloc::{GrowthPolicy, GrowthStatus, Host, Manager};
use effect_stm::delegation::{Role, Runtime};

stm_module! {
    pub mod jobs {
        pub shared {
            #[growable]
            items: List<u32, 65>,
        }
        pub transaction append(id: u32) -> u32 {
            items.push_back(id);
            items.len()
        }
    }
}

let builder = jobs::Stm::<SsStm>::hosted(Host);
let budget = builder.maximum_bytes().unwrap();
let db = builder.budget(budget).new().unwrap();
let rt = Runtime::builder(&db)
    .max_attempts(8)
    .yield_hook(std::thread::yield_now)
    .instruction_budget(jobs::append::K)
    .build().unwrap();
let mut worker = rt.worker().unwrap();
let mut manager = Manager::<SsStm>::new(Policy::max_attempts(8).unwrap()).unwrap();
let growth = GrowthPolicy { max_additions: 1, max_resubmissions: 1 };
let call = jobs::append::bind(&db, 42).unwrap();
let run = worker.run_with_growth(call, &mut manager, growth).unwrap();
assert!(matches!(run.status, GrowthStatus::Complete));
assert_eq!((run.additions, run.resubmissions), (1, 1));
assert_eq!((run.user.result, run.user.role), (Ok(1), Role::Solo));
```

競合時に委譲された試行で空きが不足すると、担当者は不足情報を返す。
発行元が空きを再確認し、必要な区画を追加して同じ入力で再投入する。
`run.user.role` は最後の要求での役割を示す。`worker.run` と `worker.run_report` は区画を追加しない。
