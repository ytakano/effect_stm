# ワーカーごとに拡張する SS-STM のログ

大部分の取引が小さく、一部のワーカーだけが大きな取引を実行する場合に使う。
短い取引のための領域をワーカー内に確保し、不足した側の読取・書込ログを取引の外で拡張する。
[短縮比較](../../validation/ss_growing_logs_bench.md)では、長い取引を全ワーカーに分散させると
拡張後のワーカー別メモリが固定ログより大きくなった。全員が長い取引を繰り返す場合は、
固定ログも同じ入力で比較するとよい。

## 使い方

`effect-stm` の既定機能に `alloc` を追加する。対象は `pub shared`、
`ss-stm` と `version64` の組合せで、`std` や `delegation` も `alloc` を有効にする。
通常の `new()` と `worker()` では、既定どおり固定容量のログを使う。
区画を追加する `#[growable]` と、ワーカーのログを追加する `log_growth` は個別に選べる。

```rust
use effect_stm::{LogLimits, prelude::*};

stm_module! {
    pub mod counters {
        pub shared { values: [u32; 258] = [0; 258] }
        pub transaction add(n: u32) -> u32 {
            for i in 0..bounded(n, 258) {
                write(values[i], read(values[i]) + 1);
            }
            read(values[0])
        }
    }
}

fn main() {
    let limits = LogLimits::new(258, 258, 1 << 20);
    let db = counters::builder().log_growth::<1, 1>(limits).build().unwrap();
    let mut w = db.worker().unwrap();
    assert_eq!(w.add(1).result, Ok(1));
    assert_eq!(w.allocated_bytes(), 0);
    let r = w.add(258);
    assert_eq!(r.result, Ok(2));
    assert_eq!(r.stats.resubmissions, 4);
    assert_eq!(w.log_capacity(), (258, 258));
    assert_eq!(w.add(258).stats.resubmissions, 0);
    w.release_log_blocks();
    assert_eq!(w.log_capacity(), (1, 1));
}
```

- `log_growth::<R, W>` の二つの値はインライン件数で、0も指定できる。
  固定ストアでは `Stm::<GrowingSsStm>::new()` の後に
  `worker_with_log_growth::<R, W>(limits)` でワーカー別に設定してもよい。
  明示的な `bind` と `run` だけでは自動拡張しない。
- `version_groups()` と `without_version_groups()` は `log_growth` の前後で使える。
  既定の推論と最後の選択を尊重し、共有できる版がなければセル別にする。
  同じ版の2語も読取・書込でそれぞれ2件を使う。実際の方式は `stats.backend` に残る。
- `db.store()` で管理や検査用にストアを借用し、ワーカーの使用後に `db.into_store()` で回収する。
  取引名が `log_capacity`、`allocated_bytes`、`release_log_blocks` と同じなら
  管理メソッド側に `__` が付く。待機ワーカーで同名の取引を呼ぶ場合は
  `w.wait().wait()` など、待機用のビューを使う。

## 上限と失敗

`LogLimits::new(max_reads, max_writes, max_bytes)` はワーカー1人分の上限。
`max_bytes` にはインラインの Scratch、両ログの256件ブロック、管理表、表の交換時に同居する
旧表・新表を含める。末尾の未使用分も全量を課金する。超過したインライン件数や初期予算不足は
構築時に `SetupError::Logs` を返す。共有ストアの `memory_budget`、アロケータ内部、
管理取引、返信、条件登録、ローカル作業領域、分岐の退避、スタックの一時領域は別枠である。

1論理要求の追加ブロック数は `max_blocks`（既定は `usize::MAX`）、ログ再投入回数は
`max_resubmissions`（既定は64）で制限する。各投入では最大3試行。容量が不足すると
中止とロック解放を済ませ、登録中の待機を終了し、不足側だけを予算内でブロック単位に倍増する。
同じ入力で再投入するたびに共有状態を読み直す。管理処理は利用者試行に含めない。
区画の再投入上限を X、条件待機の再投入上限を U、ログの上限を G とすれば、
利用者試行の上限は `3 × (1 + G + X + U)`。X は区画数上限、U は64。使わない項は0とする。

| `LogReport.result` のエラー | 処理 |
|---|---|
| `ExecutionError::Transaction` | 件数上限での `ReadFull`・`WriteFull` や明示中止など、取引の失敗を保持 |
| `ExecutionError::Logs(side, cause)` | ブロック・再投入・バイト予算、サイズ超過、確保失敗、契約違反を区別。確保失敗時は直前の容量を維持 |
| `GrowthLimit`、`Growth` | 区画側の上限または管理失敗。復旧権があれば[復旧手順](../growth.md#ホストでの拡張と回復)に従う |
| `Wait`、`Delegation` | 待機・委譲の失敗。poison や返信の放棄で結果不明になった要求を自動再送しない |

`stats.attempts`、`conflicts`、`reasons` は利用者試行全体の累計。
`usage` は中止や分岐復元前を含む読取・書込・観測群・ロック数の最大値。
`read_growths`、`write_growths` と `read_blocks`、`write_blocks` は成功した拡張回数と追加個数。
`allocated_bytes` と `peak_bytes` は保持中と一時分込みのヒープ量で、Scratch 本体は除く。
`resubmissions`、`condition_resubmissions`、`segment_resubmissions` は実際に開始した
再投入だけを理由別に数える。`management_attempts`、`management_conflicts`、
`segments_added` で区画の空き再確認と実追加を区別できる。

## 待機と委譲

`std` では上の例のビルダーに `.waiters(8).delegation(4)` を足せる。
`w.wait().add(n)` は同期、`w.wait_async().add(n).await` は非同期である。
拡張直後に非同期呼出しを取り消しても確保済みのブロックは残る。
加入後の取消では、既に担当者が引き受けた取引が確定し得る。
[返信とキャンセル](../../spec/delegation/README.md)も参照。

委譲する読取・書込の必要量は、それぞれ発行元の現在容量と取引の静的上限の小さい方。
担当者はこの必要量を上限として自分の領域で実行し、他人の要求では拡張しない。
`.log_delegation(effect_stm::LogDelegation::ActualCapacity)` で方式を変更できる。

| 方式 | 容量の判定 | 診断 |
|---|---|---|
| `CommonCapacity`（既定） | 両方とも共通のインライン件数以下の場合に通常の参加判定へ進む | 容量で直接実行した投入数が `capacity_skips` |
| `ActualCapacity` | 加入後に担当者の現在容量で判定。不足なら開始せず発行元に返し、初回競合を除く残りの試行だけを実行 | 未開始返却数が `not_started` |

`delegated` は他のワーカーが実際に試行を開始した投入数。
長い取引の委譲機会と返信待ちのトレードオフは[測定結果](../../validation/ss_growing_logs_bench.md#委譲)を参照。

`no_std` の `delegation` では、[明示ポートの例](../../../crates/effect-stm/tests/growing_ports.rs)のように
`logs::delegation::Adapter` と `run_sync` または `run_async` を使う。
同期には yield hook、非同期には返信用の `WakerPort` を指定する。これらは1投入の API である。
発行元で同じ入力・上限・`LogStats` を維持し、容量不足のときだけ
`worker.context_mut().grow_log(...)` で追加する。保持中に最大件数を変更する場合は
論理要求の間で先に `release_log_blocks()` を呼ぶ。自動での条件待機にはホストの `std` が必要。

## 区画の参照表と計算量

動的ログの区画ストアは最大8,192区画。これを超える宣言は `InitError::InvalidShape` で拒否する。
固定ログにこの制限はない。区画セルに書くときだけ、公開区画を借用してロック前に全宛先を検査する。
参照表の配列長は公開数を覆う最小の 4、32、128、512、2,048、8,192 のいずれか。
64ビット環境で2配列は合計で1枠32 B、最大256 KiB をスタックに使う。関数フレームは別途必要。
独自の `SegmentGuard` では `with_segments` に対応すること。未対応の区画への書込みは
最初の CAS 前に `OutOfBounds` になる。

1試行のセル操作数を T、読書き件数を r、w、観測群数とロック数を g、h、公開区画数を s とする。
探索と再検証は最悪 O(T(r+w+1))、整列・照合は O(w log(w+1)+hg)、区画表の準備は O(s)、
CAS は最大 h 回、ロック保持中の処理は O(h+g+w)。新しい群を順に読むだけでも
g(g−1)/2 回の再検査がある。ログの動的確保で長い走査の計算量は減らない。
共有ストアは N セルに対して O(N)、ワーカーのログはインラインと保持ブロックの合計に比例する。
