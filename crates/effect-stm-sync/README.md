# effect-stm-sync

管理処理で使う、ヒープ割り当てのない `no_std` の排他制御。既定の feature はない。
`TryMutex<T>` をスレッド間で共有するには `T: Send + Sync` が必要になる。

- `try_lock()` は1回だけ取得を試す。同じスレッドからの再取得を含め、使用中は
  `TryLockError::WouldBlock` を返す。ガードは取得したスレッドで破棄すると解放される。
- `try_with(f)` は取得に成功した場合だけ `f(&mut T)` を1回実行する。取得済みの
  ガードでは `guard.with(f)` を使う。どちらも `f` の外まで panic が巻き戻ると、
  解放前に poison を記録する。通常の戻り値が `Err` でも poison は記録しない。
- `std` feature を有効にすると、ガード取得後に始まった panic でガードが破棄される場合も
  poison を記録する。`no_std` ではガードを直接操作した場合に panic を検知できないため、
  更新には `try_with` または `with` を使う。panic で中断された変更の巻き戻しは行わない。
- poison 後は `try_lock`、`try_with`、`get_mut`、`into_inner` が、解放済みの値への
  アクセスを `TryLockError::Poisoned` で拒否する。`into_inner` は失敗時にも値を破棄する。
  `test-hooks` の `inspect` は試験用で、poison を解除せずに値を調べる。

排他制御には `atomic_refcell 0.1.14` の `try_borrow_mut` を使う。取得はポインタ幅の
CAS 1回（成功時 Acquire）、解放は Release ストア1回で、poison フラグには
`SeqCst` を使う。同期処理の時間と値以外の追加領域は O(1)。
呼び出し側の処理時間や再試行回数はこの上限に含めない。
