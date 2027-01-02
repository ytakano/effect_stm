# 非同期タスクからの要求委譲

同じストアを使うタスクが競合したときに、残りの試行を別のワーカーに渡せます。
[同期版](../../crates/stm-delegation/README.md)と同じく、まず自分で実行します。
委譲が成立すると、依頼したタスクは返信が届くまで実行権を返します。
担当者は自分の要求と引き受けた要求をそれぞれ独立に確定します。

## ワーカーで拡張と待機と委譲を組み合わせる

既定の SS-STM と `std` で、委譲だけを使う場合は `jobs::builder().delegation(16).build()?` で始めます。
`let mut worker = db.worker()?;` の後は `worker.put(42)` のように取引名で呼べます。
`delegation(n)` は委譲に参加するワーカーの枠数です。枠に収まらないワーカーは自分で実行します。
委譲枠は1〜65,535で、他のワーカーへの委譲には2枠以上必要です。
条件待ちの枠数は `waiters(n)` で別に指定します。

以下は動的に拡張するキューで、Tokio 1 の `rt-multi-thread` と `macros` を使う例です。
`memory_budget` を省略すると、宣言の上限まで拡張できる予算を使います。

```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod jobs {
        pub shared {
            #[growable]
            items: List<u32, 65>,
        }
        pub transaction put(value: u32) -> u32 {
            items.push_back(value);
            items.len()
        }
        pub transaction take() -> u32 {
            check(items.len() > 0);
            items.pop_front()
        }
    }
}

#[tokio::main]
async fn main() {
    let db = jobs::builder()
        .memory_budget(1024 * 1024)
        .waiters(32)
        .delegation(16)
        .build().unwrap();
    let mut reader = db.worker().unwrap();
    let mut writer = db.worker().unwrap();
    let (item, len) = tokio::join!(
        reader.wait_async().take(),
        writer.wait_async().put(42),
    );
    assert_eq!(len.unwrap(), 1);
    assert_eq!(item.unwrap(), 42);
}
```

同期呼出しでは委譲の返信までスレッドを休止することがあります。返信や条件待ちで初めて
`Pending` になったとき、同期呼出し用の通知領域を確保します。非同期タスクからは上の例のように
`wait_async()` を使います。条件を待たずに委譲の返信だけを非同期に待つには下記の `run_report_async` を使います。
委譲後に Future を破棄しても取引が確定する場合があります。
`client::ExecutionError::Delegation(AsyncError::Poisoned)` でも結果が不明なため、自動で再送しないでください。
委譲中のストアの参照は `db.store()`、全ワーカーの終了後の回収には `db.into_store()` を使います。

## Tokio で優先度の異なるキューを扱う

`effect-stm` の `std` と、アプリケーション側で Tokio 1 の `rt-multi-thread`、`macros` を
有効にします。EffectSTM の実行時依存に Tokio は含まれません。

```rust
use effect_stm::{
    WaitPolicy, delegation::AsyncRuntime, host::HostWait, prelude::*,
};
use std::sync::Arc;

stm_module! {
    pub mod jobs {
        pub shared { urgent: Queue<u32, 8>, normal: Queue<u32, 8> }
        pub transaction take() -> u32 {
            or_else({
                if urgent.len() == 0 { retry(); }
                urgent.pop_front()
            }, {
                if normal.len() == 0 { retry(); }
                normal.pop_front()
            })
        }
        pub transaction put(value: u32) -> u32 {
            normal.push_back(value);
            normal.len()
        }
    }
}

#[tokio::main]
async fn main() {
    let db = jobs::Stm::<SsStm>::new().unwrap()
        .with_waiters(HostWait::with_capacity(1).unwrap());
    let rt = Arc::new(AsyncRuntime::builder(db)
        .max_attempts(16).max_delegates(2).build().unwrap());
    let reader = rt.clone();
    let task = tokio::spawn(async move {
        let mut worker = reader.worker().unwrap();
        let call = jobs::take::bind(reader.store()).unwrap();
        worker.run_async(call, WaitPolicy::max_resubmissions(2)).await.unwrap()
    });
    {
        let mut worker = rt.worker().unwrap();
        let call = jobs::put::bind(rt.store(), 42).unwrap();
        let (report, _role) = worker.run_report_async(call).await.unwrap();
        assert_eq!(report.result, Ok(1));
    }
    let report = task.await.unwrap();
    assert_eq!(report.error, None);
    let (last, _role) = report.last.unwrap();
    assert_eq!(last.result, Ok(42));
    let db = Arc::try_unwrap(rt).ok().unwrap().into_store();
    assert!(db.into_values().normal().eq([]));
}
```

`worker()` はタスクごとにループの外で呼び、同じハンドルを使い回します。
競合履歴から参加を決めるので、上の例のような少数の呼出しは通常 `Role::Solo` で完了します。
シングルスレッドでも条件待ちができます。委譲成立には別のワーカーが受付中に並行して実行される必要があります。

## 呼出しと結果

| 呼出し | 用途 |
|---|---|
| `worker.run_report_async(call).await` | 1要求を実行し、報告と役割を返す。待機登録は行わず、条件未成立は `WouldBlock` |
| `worker.run_async(call, wait).await` | 条件未成立時に再確認して休止する。戻り値の `error` は待機の失敗、`last` は最終要求の報告と役割 |
| `worker.run_with_growth_async(call, &mut manager, growth, wait).await` | 区画不足への対応も発行元で行う。`user` が条件待ちの結果、`status` が拡張結果 |

全方式の固定・動的 `pub shared` と、明示レイアウトの値・Var・Array 引数を委譲できます。
`pub store` と明示的な Arena・Pool 引数は委譲対象外です。
`run_async` と `run_with_growth_async` では、待機上限が0でも構築時に `with_waiters` を指定します。
明示レイアウトでは待機対応ストア用の `bind_wait` を使います。
既存の `call.run_async` は直接実行を続けます。

- 外側の `Err(AsyncError::ForeignStore)` は異なるストアの拒否です。
  `Poisoned` は実行中の panic でグループが使用不能になったことを表します。結果不明の要求を自動再送しないでください。
- 競合時の上限は初回を含みます。[条件待ち](retry.md)と拡張の再投入上限はそれぞれ呼出し全体に適用します。
  条件登録直後の再確認も1回分です。返信待ちの再 poll は再投入に含めません。
- 自動拡張では `AsyncGrowthStatus::Complete` の場合も `user.error` と最後の取引結果を確認します。
  `ResubmissionLimit` は拡張用の再投入上限、`Failure(status)` は管理失敗です。
  公開や取消しが失敗したら返された権利を使って[回復](growth.md#ホストでの拡張と回復)してください。
  [実行例と境界試験](../../crates/stm-conformance/tests/async_growth.rs)では区画追加後の休止と復旧を確認できます。
- `user_counts` と `management_counts` は各処理の試行数・競合数を u128 で集計します。
  `user.stats` は全要求の試行数・競合数を u64 で飽和させ、条件待ちに伴う再投入・休止・起床を記録します。
  `resubmissions` は拡張に伴う再投入だけを数えます。

## キャンセルと実行時間

**委譲が成立した後に Future を破棄しても、取引が確定することがあります。**
`select!` の別の枝が勝った場合や `JoinHandle::abort` を使う場合も同様です。
依頼元は返信の受取りを放棄します。確定済みの更新や公開済み区画は残ります。
待機登録は破棄時に解除し、委譲枠は担当者が処理を終えてから再利用します。
条件待ちのキャンセルやタイムアウトは、すでに受理された要求の実行を取り消しません。

担当者は1回の poll で最大3組、他の要求を最大21件処理します。
自動拡張の確保・初期化・公開も1回の poll 内で実行します。
試行上限は返信時間やスケジューラの遅延を制限しません。応答性が重要な場合は、
命令予算、試行上限、区画サイズと担当者の優先度を合わせて検討してください。

## Awkernel

`no_std` では64ビット atomic、アロケータと `delegation` feature が必要です。
`db.with_waiters(&conditions)` とは別に、ビルダーの `reply_port(&replies)` に
`max_delegates` 枠以上の専用ポートを渡します。非同期版に `yield_hook` は不要です。
[Awkernel の接続手順](../../ports/awkernel/README.md#非同期の要求委譲)と
[委譲の契約と検査](../spec/delegation/README.md)を参照してください。
