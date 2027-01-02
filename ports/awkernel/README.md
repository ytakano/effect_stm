# Awkernel 向けアダプタ

[タスク用の同期アダプタ](src/lib.rs)は `no_std` で動作します。`pub shared` に64口座を宣言し、
各口座の初期残高を1000としています。調停側で `bank::Stm::<B>::new()` を一度呼び、
タスクごとに `Worker::<B>::new(policy)` で読取ログ8件、書込ログ4件の作業領域を用意します。

`worker.transfer(&db, from, to, amount)` の返す `Report` に、送金後の送金元残高または失敗理由、
試行数、競合数が入ります。呼び出し中に待機や出力は行いません。タスクの切替や通知は
呼び出しが戻ってから行います。全タスクの終了後に `db.into_values().balances` で残高を回収します。
ホスト試験では同一口座、残高不足、送金先の範囲違反で中止した後、2個のワーカーから順に
送金して全口座を照合します。

## 独立ビルド

リポジトリのルートで実行します。`ss-stm`（既定）、`global-try`、`tl2-bounded`、`norec-bounded` は、
それぞれ `stm_awkernel` から `SsStm`、`GlobalLock`、`Tl2`、`Norec` を公開します。

既定の `version64` および版幅指定のない構成では、Global Lock を除く各方式で
64ビット atomic が必要です。共有値は32ビットのままです。
32ビット版だけを選ぶには、例えば `--no-default-features --features ss-stm,version32` を指定します。
この場合は `SsStm32` を使います。TL2 と NOrec の32ビット版は `Tl232`、`Norec32` です。
既定に `version32` を追加すると両幅の型が使えます。

```sh
set -eu
manifest=ports/awkernel/Cargo.toml
for feature in ss-stm global-try tl2-bounded norec-bounded
do
  cargo +stable test --locked --manifest-path "$manifest" --no-default-features --features "$feature"
  for target in x86_64-unknown-none aarch64-unknown-none
  do
    cargo +stable build --release --locked --manifest-path "$manifest" --target "$target" \
      --no-default-features --features "$feature"
    cargo +stable tree --locked --manifest-path "$manifest" --target "$target" \
      --no-default-features --features "$feature" --edges normal,no-proc-macro --format '{p} [{f}]'
  done
done
```

このディレクトリの `Cargo.lock` を使います。STM の直接依存は [`effect-stm`](../../crates/effect-stm/README.md) だけです。
固定容量では実行時に `stm`、選択した方式の `stm-backends`、`stm-spi` を使い、
アロケータは不要です。`explicit-layout` は使いません。
Awkernel でのタスク生成、計時、QEMU での競合やプリエンプションの検査は M7 で行います。

初期構成と検査項目は[実装計画の第8節](../../plan/rust_stm_implementation_plan.md#8-no_stdとawkernelへの移植)を参照してください。
実機評価にはLinux用のHX90とは別に、[Awkernel専用のx86マシン](../../plan/rust_stm_implementation_plan.md#awkernel専用のx86マシン)を用意します。
移植後は固定長メモリプールとタスク間メッセージキューを候補に、[Awkernelの実機能への適用評価（RQ3）](../../plan/rust_stm_implementation_plan.md#77-awkernelの実機能への適用評価)を行う予定です。
[リアルタイム性の本測定](../../plan/rust_stm_implementation_plan.md#710-リアルタイム性の評価)では、実機で周期タスクの優先度と競合条件を変え、応答時間、期限内成功率、締切超過率を比較します。

## 非同期タスクの待機

[Tasks](src/tasks.rs) はストアごとに `Q` 個の Waker 格納先と登録表の領域を持ち、
32枠ごとに1個の `AtomicU32` で配送待ちの通知を保持します。
[ホストでの模擬実行](examples/wait.rs)では、実行中と待機中のタスクへの通知、Waker の置換、
再利用後の遅延通知を検査します。65枠の試験では、通知者2人と配送者2人の同時実行と、
配送中に31、32、63、64番の枠へ届く通知を検査します。

```sh
cargo +stable run --locked --manifest-path ports/awkernel/Cargo.toml --all-features --example wait
cargo +stable test --locked --manifest-path ports/awkernel/Cargo.toml --all-features --all-targets
```

### Awkernel 側との接続手順

Awkernel のリビジョン `e9ef59c88f6c232f633e6d9dcd1cbf9990bf743d` で
`awkernel_async_lib/src/task.rs` と `scheduler/prioritized_fifo.rs` のソースを確認しました。
この例では OS をリンクせず、ホストの Mutex と模擬タスクで順序を検査しています。

1. OS 側で各 `Slot` を空の `Option<Waker>` で初期化します。例えば
   `awkernel_lib::sync::mutex::Mutex` に格納し、`Slot::with` ごとにローカルの
   `MCSNode::new()` を用意して `lock(&mut node)` のガード内で格納先を操作します。
   移植先でプリエンプションと CPU 間の排他が保たれることを確認します。
   ロック中の Waker 複製は参照数の増加だけで完了するものに限定します。複製、起床、破棄は
   確保、休止、panic を伴わず有限の手順で完了する必要があります。所有する Waker が遅延通知の
   終了までタスクの同一性を保ち、終了済みタスクへの通知は無害であることも必要です。
2. スケジューラが提供する枠数 `Q > 0` から `M = Q.div_ceil(32)` を求め、
   読取先のバケット数の予算を掛けて `WORDS` を決めます。65枠、4バケットなら
   `Tasks::<_, _, 65, 3, 12>::new(slots, signal)` で構築します。`WORDS = 0` では全員通知を使います。
   以前の1〜31枠の `Tasks::new(slots, signal)` は `Tasks::<_, _, Q>::new(slots, signal)` と書くと、
   追加した配列長に既定の1ブロック、読取領域0語を使えます。
   `db.with_waiters(&tasks)` で専用のポートを取り付けます。各タスクは専用の作業領域で
   `run_async(&mut cx, policy, wait).await` を実行します。`awkernel_async_lib::spawn` で
   起動する場合は `Send + 'static` を満たすようストアとポートの寿命を確保します。
3. 更新後はビットを立て、事前確保した通知先へ `signal` でディスパッチを依頼します。
   この関数は確保や休止を行わず、ディスパッチャの休止直前でも通知を保持する必要があります。
   OS 側でこの通知経路を実装します。ISR は外部入力の通知だけを行い、STM 操作はタスクへ委ねます。
4. タスク側で `dispatch` に現在の実行状態を渡します。ISR 内、外側の IRQ 禁止中、ロック保持中は
   未処理ビットを残して失敗するので、タスクへ復帰して再実行します。通常は起床先の所有権を
   確保して排他区間を抜けてから `wake()` を呼びます。各ブロックのビット列は1回ずつ取り出します。
   未走査ブロックへの新着通知は今回の走査で、走査済みブロックへの新着通知は次の走査で処理します。
   取り出したビット数を `q` とすると、1走査の処理量は O(M + q) です。
   起床先ごとに `signal` が呼ばれるため、保留中の依頼をまとめれば空の走査を減らせます。
5. Awkernel の `Task` の `ArcWake` 実装は `Waiting` を `Runnable` にします。
   `Running` 中の通知は `need_sched` に記録し、`Poll::Pending` を返した直後に再度起床します。
   タスク ID を保存し直して起床先を検索する処理は不要です。

実機でのスケジューラ連携と割り当て上限は未検証です。特に `PrioritizedFIFO` の
`invoke_preemption` は実行タスクの一覧を `Vec` に収集します。起床先の呼び出しを
ディスパッチャに分けても、タスク生成、実行キュー、Future の自己起床を含むシステム全体の
無割り当ては保証できません。実機に合わせて事前確保と起床処理の検証が必要です。

## SS-STM での動的拡張

区画を使う [journal](src/lib.rs) は既定の SS-STM に `alloc` を追加すると使えます。
TL2 単独なら `--no-default-features --features alloc,tl2-bounded` を指定します。区画管理には64ビット atomic と実行環境が提供する
アロケータが必要です。タスクから呼び出してください。

[ホストの実行例](examples/growth.rs)では、空き不足で件数の加算が取り消された後に
取引の外で1区画を追加します。同じ要求を再投入し、件数と記録が1件だけ増えたことを確認します。
次のコマンドはホストでの模擬実行と、各ターゲット向けのライブラリ生成を行います。

```sh
set -eu
manifest=ports/awkernel/Cargo.toml
cargo +stable run --locked --manifest-path "$manifest" --features alloc --example growth
for target in x86_64-unknown-none aarch64-unknown-none
do
  cargo +stable build --release --locked --manifest-path "$manifest" --target "$target" \
    --features alloc
done
```

## 非同期の要求委譲

`delegation` feature を指定すると、`asynchronous::jobs` の2キューと
[所有型の AsyncRuntime](../../docs/user/async_delegation.md) を利用できます。
64ビット atomic とアロケータを使います。タスク生成時にはストアを所有する
ランタイムを `alloc::sync::Arc` で共有し、各タスクの中でワーカーを登録します。

条件待ち用と返信用に2組の `Tasks` を用意し、それぞれ `with_waiters` と
`reply_port` に渡してください。返信用は `max_delegates` 以上の枠を用意し、
読取バケットは不要です。両方の通知を保持し、タスクコンテキストで両方の
`dispatch` を実行します。担当者の優先度が低い場合、依頼元が実行権を返しても
担当者が実行されるまで返信は届きません。優先度継承は行いません。

[ホスト模擬試験](examples/wait.rs)の `task_dispatch_routes_delegated_replies_then_condition_updates`
では、担当者の実行順を制御して加入を成立させ、返信後に条件待ちへ移り、
通常用キューの更新で再開するまでを検査します。試験は上記の `--all-features --all-targets`
で実行できます。ターゲット用ライブラリは次の手順で確認します。

```sh
for target in x86_64-unknown-none aarch64-unknown-none
do
  cargo +stable build --release --locked --manifest-path ports/awkernel/Cargo.toml \
    --target "$target" --all-features || exit 1
done
```

Awkernel 本体とのリンク、QEMU、実機スケジューラでの検証は未実施です。
