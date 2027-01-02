# 競合した要求の委譲

[仕様一覧](../README.md) · [同期 API](../../../crates/stm-delegation/README.md) · [非同期 API](../../async_delegation.md)

## 対象と構成

`delegation` は `alloc` と64ビット atomic を使う。`std` でも利用でき、標準ワーカーでは `builder().delegation(n)` で選ぶ。同期の [Runtime](../../../crates/stm-delegation/src/runtime.rs) はストアを借用し、[AsyncRuntime](../../../crates/stm-delegation/src/asynchronous.rs) は所有する。生成した[要求と返信](../../../crates/stm/src/dispatch.rs)で取引の種類と全入力を運ぶ。固定容量と拡張可能な `pub shared` が対象で、同期版は明示レイアウトの値、Var、Array の要求にも対応する。

低水準のビルダーには正の試行上限 A を指定する。同時登録上限 Q は1〜65,535、既定255。A または Q が1なら直接実行する。`no_std` で同期委譲が有効な場合は返信待ち用の `yield_hook` が必要。非同期版では条件待機とは別に Q 枠以上の返信用 `WakerPort` を用意する。

## 参加と実行権

1. 発行元はまず直接実行する。異なるストアの要求は試行前に拒否する。[参加判定](../../../crates/stm-delegation/src/selector.rs)は読取や失敗を含む発行元自身の完了を一度ずつ記録し、0試行の拒否を除く。
2. 直接実行中は32要求ごとに集計する。競合64回以上で、前の区間も64回以上、または今回の区間で上限到達か8競合以上を経た成功が計8件以上なら参加する。参加中は128要求ごとに調べ、グループ実行が32件未満かつ競合32回未満の区間が2回続けば退出する。
3. 参加中の更新も初回は発行元で試す。競合時に資源を解放してから、残り A−1 試行を委譲できる。既定の `MultiKeyDelegation` は競合位置等の主キーと追加で最大3候補を調べ、`SingleKeyDelegation` は主キーだけを使う。候補は受付先の選択にだけ使う。
4. 加入に成功した要求は担当者だけが同じ入力で実行する。各要求の検証・確定・返信は独立する。報告は自分で実行した `Solo`、他の要求も処理した `Leader`、委ねた `Member` を区別し、試行と競合は発行元の初回分も含めて要求ごとに数える。

[受付と処理](../../../crates/stm-delegation/src/lib.rs)は1回に最大3組。Q に応じて1組は担当者込みで8、6、5、4人となる。1回の非同期 poll で他者の要求を最大21件処理し得る。担当者が進まなければ返信待ちは終わらない。FIFO、公平性、返信時間の上限は保証しない。

## 拡張、取消しと保守

[条件待機](../waiting/README.md)や[区画追加](../containers/README.md)は発行元が管理し、再投入ごとに新しい試行枠を与える。担当者は自分の作業領域を使い、他者のために[ログ](../backends/ss_stm.md)を拡張しない。既定の `CommonCapacity` は共通のインライン容量で参加を制限する。`ActualCapacity` では加入後に担当者が実容量を確認し、不足なら実行を始めずに発行元に返す。発行元には初回競合を差し引いた枠だけが残る。

**加入後に Future を破棄しても取引は確定し得る。** 返信の受取りを放棄して待機登録を外し、担当者の処理が終わってから委譲枠を再利用する。確定済みの値や公開済み区画は残る。結果不明の要求を自動再送しない。保守時は受付を停止し、全処理の完了後にワーカーとランタイムを破棄してから所有者が保守する。

[同期の試験](../../../crates/stm-conformance/tests/delegation.rs) · [非同期の試験](../../../crates/stm-conformance/tests/async_delegation.rs) · [拡張との組合せ](../../../crates/stm-conformance/tests/async_growth.rs)
