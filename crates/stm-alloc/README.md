# stm-alloc

アロケータと64ビット atomic を提供する環境で、区画の追加・回収と世代管理を行います。
アプリケーションでは [effect-stm](../effect-stm/README.md) に `alloc` を指定し、
`effect_stm::alloc` から利用します。既定の SS-STM を含む全8方式が利用できます。

```toml
effect-stm = { path = "../crates/effect-stm", features = ["alloc"] }
```

[動的キューの例](../stm-host/README.md)と[Awkernel の利用例](../../ports/awkernel/examples/growth.rs)を参照してください。
`Host` はアロケータを使う構築用の型です。通常の試行では区画の確保や解放を行いません。
`run_with_growth` は容量不足の後に、取引の外で予算内の区画を準備します。
管理要求が失敗した場合は、[返された権利を保持して再公開か取消し](../stm-host/README.md#手動の予約と再投入)を行います。

管理要求の直列化には [TryMutex](../effect-stm-sync/README.md) を使います。
競合時は取得を待たず、その試行を終了します。通常の試行は区画表の世代と利用者数を検査し、
管理ロックは取りません。管理中に unwind すると、処理を囲むスコープがロックの解放前に
poison を記録します。この場合は新規の利用を停止し、ストアを破棄してください。

管理ロックの表現が変わったため、以前のバイト予算は `maximum_bytes()` または明示配置の
`requirements` で再計算してください。[共有予算と管理ログの例](../stm-host/README.md#5方式のバイト数の例)も参照してください。
