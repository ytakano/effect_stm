# STM バックエンドの選択と実装

`stm-backends` の feature で方式を選び、[`pub shared`](../../docs/shared.md) から生成された `Stm` に型を渡す。
ストア作成後は同じ方式を使い、各ワーカーが自分の `Context` を使い回す。
最初の3方式の手順は[実装計画 §5.1〜5.4](../../plan/rust_stm_implementation_plan.md#5-各バックエンドの実装仕様)、
試験は[履歴検査と再生](../stm-conformance/README.md)、計測は[短縮試験と G05](../../bench/README.md)を参照。

| feature と計測 ID | 型 | 診断用の型 |
|---|---|---|
| `global-try` | `GlobalLock` | なし |
| `tl2-bounded` | `Tl2` | `Tl2WithCounters` |
| `norec-bounded` | `Norec` | `NorecWithCounters` |
| `dctl-bounded` | `Dctl` | `DctlWithCounters` |
| `dcotl-bounded` | `Dcotl` | `DcotlWithCounters` |
| `2plsf-bounded` | `TwoPlsf` | `TwoPlsfWithCounters` |
| `multiverse-bounded` | `Multiverse` | `MultiverseWithCounters` |

`all-backends` で全方式を選べる。通常の計測では診断用の型を使わない。
以下の語数と上限は既定の32ビット版の値である。[64ビット型](#版幅を型で選ぶ)の
[方式ごとの上限](../../plan/version_width.md#2-幅をそろえる情報)と
[実際の配置](../../docs/version_width.md#vw3-の資源記録)も参照。
以下の例は `stm`、`stm-workloads` と、各方式の feature を有効にした `stm-backends` を使用する。
`stm-workloads` の標準の `bank` と `loops` は1,024セルを持つ。`explicit-layout` は不要。
最初の例では `dctl-bounded` を使い、作業領域を切り替えた後の再試行を確認する。

```rust
use stm::{Policy, containers::Failure};
use stm_backends::Dctl;
use stm_workloads::bank::{Context, Initial, Stm, increment};

fn main() -> Result<(), Failure> {
    let db = Stm::<Dctl>::with_initial(Initial { values: [0; 1024] })?;
    let mut a = Context::<Dctl>::new();
    let mut b = Context::<Dctl>::new();
    let policy = Policy::max_attempts(2).unwrap();
    let call = || increment::bind(&db, 0);
    assert_eq!(call()?.run(&mut a, policy).result?, 1);
    assert_eq!(call()?.run(&mut a, policy).result?, 2);
    let report = call()?.run(&mut b, policy);
    assert_eq!((report.result?, report.attempts, report.conflicts), (3, 2, 1));
    assert_eq!(db.into_values().values[0], 3);
    Ok(())
}
```

## 共通の境界

共有値とメタデータの操作には `SeqCst` を使う。書込ログはセルごとに最後の値を残し、
書込後の読取はそこから返す。先に共有値を読んだ場合の読取ログは保持する。
全検査が済むまで共有値を書き換えない。再試行の対象は `Conflict` に限り、
生成側が初回の `begin` を含む上限まで同じ入力でやり直す。
未完了のガードを破棄すると取得済みの資源を解放する。強制終了やガードの意図的なリークからの復旧は保証しない。

以下の計算量は理論上の上限で、CPU の停止や OS の待ち時間を含まない。
各アトミック操作の完了を仮定し、読み書きを一体で行うアトミック操作も1ステップと数える。
CPU がその操作を実現するために要する命令数や実時間の上限は保証しない。
セル数を N、読取・書込のログ容量を R・W、1試行の読取・書込呼出数を r・w、
試行上限を A、同時ワーカー数を P とする。
共通ログの探索は合計 O(r(R+W+1) + w(W+1))。各方式の追加費用と本体の評価時間を足して
1試行分とし、1要求ではその上限の A 倍までかかる。作業領域と実行スタックはワーカーごとに必要で、
再試行時は同じ領域を使う。初期化と全値の回収には別に O(N) の配列を扱う。

## 固定部と区画を一括更新する

上表の7方式の通常型と、Global Lock を除く6方式の診断型が
[`SegmentedBackend`](../stm-spi/src/segmented.rs) を実装する。
ホストでは [`#[growable]` と `stm_host::Host`](../stm-host/README.md) を使う。
固定部 N₀ セルと、幅 M セルの公開済み K 区画を論理的に連結し、N = N₀ + KM とする。
区画 j の位置 i はスロット N₀ + jM + i で、読取、重複判定、候補値の観測、ロック順に同じ番号を使う。
すべての区画に共通の時計や登録表は固定部に1組だけ置き、全領域の操作を一つのログで確定する。

通常試行は公開範囲のスナップショットを1回取得し、STM の解放が終わるまで保持する。
表の取得競合は開始失敗で、方式内部の時計や登録を操作しない。動的 Pool では取得成功後に
同じ試行で表の世代を読み、古い表なら本体に入らず中止する。公開試行だけが仮置きした1区画も参照できる。
[宛先の解決](src/layout.rs) は1件 O(1)。区画内のセルは `SegmentGuard::Cell` で借りる。
失敗時は同じ表で取得済みの位置を引き直せる。成功時は最初の値・旧版の格納までに
書込先と解放先を確定し、以降は表の検索も外部の `Deref` 呼出しも行わない。次の相違がある。

- **[DCTL・DCOTL](src/dctl/segmented_tests.rs)**　時計と作業領域の ID を全区画で共用する。
  同じ時刻に別 ID が変更したセルでは、未読上書きを DCTL は拒否し、DCOTL は許す。
  既読セルは自己ロック下でも取得前の版と書き手で検証する。全取得後の検証と宛先確定をロック中に行い、
  途中失敗なら元の書き手を復元する。競合で時計が進むため、公開直後の別 ID による読取も初回に競合し得る。
- **[2PLSF](src/two_plsf/segmented_tests.rs)**　参加ビットと最初の競合で得た順位は試行につき一つ。
  書込ロックがそろった後、書込先と読者ビットの解除先を別々に解決する。書戻し後に書き手、読者、
  順位通知、参加ビットの順で解放する。読取専用なら通常の解放だけを行う。
  ビット更新の上限 2 min(N, R+W) + 1 回は、仮置きを含む試行に限り N を N+M に置き換える。
- **[Multiverse](src/multiverse/segmented_tests.rs)**　新規セルの開始版は2、旧版2枠は全語0。
  公開前の登録読者が表を保持中でも、旧版の退避先があれば公開できる。公開時の変更セルだけが次の偶数を受け取り、
  未変更セルの開始版2は読取可能な版の下限を表す。旧読者は保持した表の範囲外を参照できない。
  整列は奇数化前に1回行い、奇数区間に登録表の採取、全退避先の計画、宛先確定と書戻しを含める。
  1セルでも退避先が足りなければ、全領域の値・履歴を保って元の偶数に戻す。

### 区画版の費用と保守

表の語は32ビット。ストア共通欄はセル以外の方式固有の語数、右端は更新時に一時配列に保持する
宛先数の理論上限である。DCTL・DCOTL の全ストア共通の ID 発行器は別に1語。

| 方式 | 1セルの語数 | ストア共通 | ログ項目の追加情報と作業領域固有の状態 | 区画版の宛先数 |
|---|---:|---:|---|---:|
| Global Lock | 1 | 1 | なし | W |
| TL2 | 2 | 1 | 読取・書込とも版付きロック1語 | W |
| NOrec | 1 | 1 | なし | W |
| DCTL・DCOTL | 3 | 1 | 読取・書込とも版と書き手の2語、作業領域に ID 1語 | W |
| 2PLSF | 3 | 34 | なし | R+W |
| Multiverse | 8 | 9 | 書込に旧版の添字・開始版・値、作業領域に次回の経路フラグ | W |

共通ログは各項目にスロットと値を持ち、使用長が読書き各1個。診断型はさらに `u64` が3個ある。
1区画は `M × size_of::<B::Cell>()` バイト。予約中の1区画も共有予算に含める。
ワーカー用の `P × size_of::<Scratch<R,W>>()` に加え、入力、ガード、管理操作の作業領域とスタックが必要になる。
[ホストでの型サイズの確認例](../stm-host/README.md#型付きリストのメモリ費用)ではアラインメントと区画表も考慮する。

区画版では各宛先に借用ガード用の `Option<CellRef>` と書戻し用の参照を1個ずつ用意する。
方式別の整列・登録表以外に、両配列の初期化・移動と借用の解放にスタックと時間が
O(W)、2PLSF では O(R+W) 加わる。固定長版には両配列を置かない。
動的 Pool では通常試行の表の世代照合に読取ログを1件使う。
表の取得・解放と区画内のセルを借りるアトミック操作は STM の CAS や再検証と別に数える。
通常試行には全区画走査もヒープ割当もない。拡張は予約・公開・取消し・再投入のうち実際に行う各要求に
取引外の確保、O(M) の初期化、必要な解放を加える。アロケータの待ち時間は含まない。

Global Lock 以外の6方式で [所有者の排他保守](../stm-host/README.md#区画版の排他保守と再開) が使える。
全利用者を停止して保留中の権利を所有者に移し、旧表を含む利用者の残存がないことを確認する。
準備済み・公開済みの区画と固定部をすべて検査してから
方式別の初期化を行う。準備済みの実体は初期メタデータを検査するだけで保持する。
DCTL・DCOTL は確定セルの版と書き手を0、時計を1に戻し、ID を保持する。
2PLSF は全登録・通知と両ロック語が空なら順位時計だけを1に戻す。
Multiverse は登録のない偶数状態でシーケンスと全開始版を2、全旧版の各3語を0に戻す。
予約数 Q が0か1のとき、所有者による区画表の検査を除いた追加4方式の保守は
O(1 + N₀ + (K+Q)M)、追加スタック O(1)、割当0回。
停止待ちに上限はない。診断の累積値は保守で変化しない。

[共通の境界試験](src/segmented_tests.rs) と各方式の試験は次のコマンドで実行できる。
小さい上限と実上限付近で発行拒否を検査し、保守拒否時には各方式の管理語も照合する。

```sh
cargo +stable test --locked -p stm-backends --no-default-features --features all-backends,test-hooks segmented
```

## 固定長の排他保守を横断して検査する

[生成 API の境界試験](../stm-conformance/tests/rebase/cycles.rs)は通常型と診断型の両方で、
最後の発行、次の発行の拒否、読取、保守、別要求としての再投入、上限前の保守を2周期ずつ実行する。
各要求の結果、初回を含む試行数、競合数、確定値と、保守をまたぐ作業領域の累積診断値を照合する。
上限4試行でも、競合以外はその試行で終了する。

| 方式 | 小上限 | 実上限付近の開始値 | 発行を進める操作と枯渇時の結果 |
|---|---:|---:|---|
| [TL2](src/tl2/tests.rs) | 2 | 2³¹−3 | 2回更新。次の更新はロックを戻し、1試行で終了 |
| [NOrec](src/norec/tests.rs) | 4 | 2³²−6 | 2回更新。次の更新は CAS 前に1試行で終了 |
| [Multiverse](src/multiverse/tests.rs) | 6 | 2³²−6 | 2回更新。次の更新は旧版を変更せず1試行で終了 |
| [2PLSF](src/two_plsf/tests.rs) | 3 | 2³²−3 | 別の読者が毎回昇格を阻み、2競合後の3試行目で順位発行を拒否。非競合の更新は可能 |
| [DCTL・DCOTL](src/dctl/rebase_tests.rs) | 3 | 2³²−3 | 2人が交代して書き、各交代で1競合。2回目の交代は2試行目で公開を拒否 |

小上限では同じストアを使う。実幅では、全域の周回を省くため残り2回の新規ストアを周期ごとに作り、
前の周期の全値と同じ作業領域を引き継ぐ。試験専用の `test-hooks` にある `model::FixedFixture` は
初期値または観測型だけを切り替え、試行と保守は元の実装に委ねる。
`Observer::COUNTER_LIMIT` は実上限を超えられず、ワーカー ID に影響しない。
各行のリンク先に空ストア、連続保守、保守拒否時の全メタデータ、解放すべき資源の直接検査がある。
DCTL・DCOTL の未割当 ID の枯渇は独立した発行器で再現し、時計の保守後も `begin` が拒否されることを確認する。

[型付き Pool の試験](../stm-conformance/tests/rebase.rs)は6方式の両型で、有効なリンクのたどり直し、
解放済みと世代違いの参照の拒否、世代上限での `GenerationExhausted` を検査する。
同じ試験群で Global Lock の中止後に再び読み書きできることを確かめ、
[借用の試験](../stm-conformance/tests/visibility/rebase.rs)で保守の呼出しをコンパイル時に拒否する。
[固定長12組](../stm-conformance/tests/pool_matrix.rs)は Global Lock・TL2・NOrec と4つの空き管理方式の既存回帰試験である。

```sh
cargo +stable test --locked -p stm-backends --features all-backends
cargo +stable test --locked -p stm-conformance --test rebase --test pool_matrix -- --show-output
cargo +stable test --release --locked -p stm-conformance --test rebase --test pool_matrix -- --show-output
cargo +stable test --locked -p stm-conformance --test visibility rebase
```

## 固定長 TL2 の排他保守

`tl2-bounded` の `Tl2` と `Tl2WithCounters` は [`Rebase`](../stm-spi/src/lib.rs) を実装する。
通常の `Backend` だけを実装した外部方式でも従来の取引を使える。
版を発行しない `GlobalLock` と区画ストアにはこの固定長 API を使えない。

1. 対象ストアへの新規要求を止める。読取専用、再試行、管理操作もすべて終え、
   ガードとハンドルの借用を解き、全ワーカーを合流させる。一時停止した試行を後から再開してはならない。
2. 所有者が生成型の `db.rebase()` を呼ぶ。低水準 SPI なら `Tl2::rebase(&mut store)` を使う。
   区画ストアの固定部だけに適用してはならない。`RebaseError::Locked` は残存ロックを示す。
   この場合はデータも版も変わらない。運用を止めて原因を調べる。破損や強制終了の復旧は対象外。
3. 成功後にストアを再共有し、`bind` し直す。`explicit-layout` のハンドルは再取得する。同じ `Context` を使える。
   次の `begin` でログが空になり、診断の累積値は `take_counters` まで残る。

次の例は1ワーカーで上限前に保守する。`stm`、`stm-workloads` と `stm-backends` を使う。

```rust
use stm::{Policy, RebaseError};
use stm_backends::Tl2;
use stm_workloads::bank::{Context, Initial, Stm, increment};

fn main() -> Result<(), RebaseError> {
    let mut values = [0; 1024];
    values[0] = 40;
    let mut db = Stm::<Tl2>::with_initial(Initial { values }).unwrap();
    let mut cx = Context::<Tl2>::new();
    let policy = Policy::max_attempts(2).unwrap();
    {
        let call = increment::bind(&db, 0).unwrap();
        assert_eq!(call.run(&mut cx, policy).result, Ok(41));
    }
    db.rebase()?;
    let next = increment::bind(&db, 0).unwrap();
    assert_eq!(next.run(&mut cx, policy).result, Ok(42));
    Ok(())
}
```

[TL2](src/tl2.rs) はロック語の下位1ビットを占有表示に使う。
版0から発行できる回数は最大 2³¹−1 回で、予約後の検証中止でも1回分を消費する。
全ワーカーの更新要求につき最大 A 回の予約を見込んで保守間隔を決める。
枯渇後も読取専用の試行は可能。新たな版を発行できない更新は書き戻さずロックを解放し、
`VersionExhausted` で要求を終了する。自動保守は行わず、保守後の再投入は別要求として数える。

保守は N 個のロック語を検査し、すべて未占有なら時計と全ロック語を0に戻す。
時計だけを戻すと開始版0で既存の値が読めなくなる。旧試行は終了しているので、
同じ版番号を再び使っても過去の読取を検証する試行は残らない。
固定領域の配置、確定値、Pool のリンク・使用状態・空き管理・世代は維持し、
古い参照や `GenerationExhausted` の扱いも変わらない。
成功時は `SeqCst` 読取 N 回と格納 N+1 回、時間 O(N+1)、追加スタック O(1) で、
配列コピーもヒープ割当もない。通常の試行に走査や CAS を追加しない。
停止・合流待ちの時間は別であり、保持者が進まない場合の上限はない。

リポジトリ直下で、[小上限・実上限と全ロック語](src/tl2/tests.rs)、
[生成 API の再試行と型付き Pool](../stm-conformance/tests/rebase.rs)、
[借用と対応方式](../stm-conformance/tests/visibility/rebase.rs)を検査する。

```sh
cargo +stable test --locked -p stm-backends --no-default-features --features tl2-bounded
cargo +stable test --locked -p stm-conformance --test rebase
cargo +stable test --locked -p stm-conformance --test visibility rebase -- --nocapture
```

## 固定長 NOrec の排他保守

`norec-bounded` の `Norec` と `NorecWithCounters` も
[固定長 TL2 の停止・合流・再共有手順](#固定長-tl2-の排他保守)を使う。
上の例で `Tl2` を `Norec` に置き換えられる。区画を使う両方式は
[ホスト所有者の保守](../stm-host/README.md#区画版の排他保守と再開)を使う。

[NOrec](src/norec.rs) の安定したシーケンス番号は偶数で、0から2ずつ
2³²−2 まで進む。初回 CAS に失敗して再検証が成功しても、新しい番号で
次の偶数を発行できなければ2回目の CAS の前に `VersionExhausted` で要求を終了する。
未確定の変更を破棄し、確定値とシーケンス番号を保つ。上限でも読取専用の要求は完了できる。

全利用者の終了後に `db.rebase()` で番号を1回読む。奇数なら `RebaseError::Locked` で
何も変更せず停止し、偶数なら0を1回格納する。どちらも `SeqCst` を使う。
セル別の版がないため時間、追加作業領域、スタックは O(1)。割当とデータ配列のコピーはない。
通常の試行の CAS、再検証回数、保持時間の上限は従来と同じである。

```sh
cargo +stable test --locked -p stm-backends --no-default-features --features norec-bounded
cargo +stable test --locked -p stm-conformance --test rebase
cargo +stable test --release --locked -p stm-conformance --test rebase
```

[小さい上限と実上限の試験](src/norec/tests.rs)に加え、
[生成コードの試験](../stm-conformance/tests/rebase.rs)では実上限まであと2回の新しいストアを使う。
無関係なセルへの2更新を挟み、再検証1回、CAS 1回、要求1試行での枯渇、
保守後の診断値と同じ作業領域での再更新を照合する。

## DCTL

[実装](src/dctl.rs) · [解説](../../docs/papers/dctl.md) · [保存版の原論文](../../docs/papers/pdf/dctl.pdf) Algorithms 1〜4、§4

時計は1、セルの版と書き手は0から始める。未ロックのセルは、版が開始時刻より**小さい**か、
直前の書き手が自分の場合だけ読める。上の例では A の2回の成功はどちらも版1を残す。
B は最初の試行で時計を2に進め、次の試行で読める。上限1なら最初の要求は
`RetryLimit` で終わり、その直後の要求から進んだ時計を使える。

### 読取と逐次化点

読取専用試行と中止試行の共有値は、開始時に時計を読んだ時点で説明できる。
書き手が先に全ロックを取っていた場合を考える。更新が成功するなら、その更新を開始時点の状態に含める。
そこで読者は仮読取の前にもロックを確認する。例えば、更新者が公開版を読み出した直後に停止し、
第三者が時計を進めてから読取が始まると、仮読取後に解放済みの版だけを調べても、
書き戻し前の値をその版の値と取り違え得る。前検査でこの経路を閉じる。
開始後に全ロックを取った他者の更新は、公開版が必ず開始時刻以上になる。
仮読取後にロックと書き手、続いて版を確認し、本体へ返す前に排除する。
同じワーカーの別試行は作業領域の排他借用により重ならない。

原論文の即時書込と undo ログを、セル単位のロックと遅延書き戻しに置き換えた。
更新者は重複を除いた書込先をセル順にロックし、取得直前の書き手と版にも読取と同じ条件を課す。
全取得後、自己ロック中のセルには取得前の情報を使って既読集合を検証する。
成功した更新の逐次化点は最後のロックを取得した時点。そこまでに既読値が変われば、
そのロックまたは他者の開始時刻以上の版で検出する。検証後に時計を読み、全セルの値と版を書き戻してから
書き手を公開して解放する。取得途中や検証で失敗した場合は、取得済みのロックだけを以前の書き手で解放する。
共有値と版はまだ変更していない。

### 時計、識別子、処理量

- 競合時は最終試行も含めて時計を1回の強い CAS で進める。CAS の失敗は他者がすでに進めたことを示す。
  読取専用の成功、更新の成功、明示中止では進めない。`u32::MAX` への加算までは許し、
  その値は読取用に残す。最後の加算の CAS に負けた試行も元の競合を返す。
  加算や公開版の決定時にすでに最大値を読んだ試行は `VersionExhausted` で終了する。
  飽和直前に公開版を決定済みの更新は、飽和後もその版で書き戻しを完了する。
  すでに取得したロックを解放し、最後に公開した版は読める。稼働中に時計だけをリセットしない。
- 作業領域に、プロセス内で重複しない1から `u32::MAX - 1` までの ID を割り当てる。
  0は初期状態、最大値はロック中を示す。アドレスや OS のスレッド番号は使わず、移動しても ID を保つ。
  廃棄した ID は再発行しない。作成時の CAS は最大64回。不成功なら開始時に1回試し、
  競争に負ければ開始競合、識別子を使い切れば `WriterIdExhausted` を返す。
  開始競合で時計を進められない場合は `VersionExhausted` で終了する。
- 共有読取はセルを最大4回ロードする。競合処理では別に時計を1回ロードし、CAS を最大1回試す。
  各ロックの強い CAS は最大1回。ID の再取得と時計の更新を含めて
  1試行の CAS は最大 W+2 回。`WithCounters` は試行内の CAS、検証回数とログ走査件数を数える。
  初期化と整列は計数外。更新では整列 O(W log(W+1))、ロック取得と公開または復元 O(W)、
  読取集合の検証 O(R log(W+2))。ロック保持区間は整列後から解放までで、他者を待たない。
  無制限の再試行や原論文の飢餓回避用の経路は使わず、成功の保証はない。
- 共有ストアは時計1語とセルごとの値・版・書き手の各1語で O(N)、別に ID 発行用の共有1語がある。
  作業領域はログと ID、診断時の計数で O(R+W+1)。試行のガードは O(1)、書込ログのその場整列の
  スタックは O(log(W+2))。ログ配列全体を試行ごとにコピーしない。

## DCOTL

[実装](src/dctl.rs) · [解説](../../docs/papers/dctl.md) · [保存版の原論文](../../docs/papers/pdf/dctl.pdf) Algorithm 4

DCTL と異なるのは書込ロックの取得条件である。DCOTL は他者の版が開始時刻以上でも
ロックを取得できる。書き手の確認とロックを1回の強い CAS で行い、取得直後に安定した版を読む。
ロックを共有する複数箇所の一部をその場で更新する原論文では、取得前の読取条件をビットに残す。
ここでは1セル1ロックで、ロック取得は本体の終了後に行う。既読セルは取得前の**書き手と版の組**を
読取ログと照合する。自己ロック中も検証を省略しない。

| A の開始時刻は 7。B が x を版 7 で公開しようとする | DCTL | DCOTL |
|---|---|---|
| B が初期値を更新後、A は x を読まずに上書き | A はロック取得時の版検査で中止 | A も成功可能 |
| A は直前に自分が版 7 で書いた x を読む。B が未読のまま書き、続いて A も書く | B が版検査で中止 | B の成功後、A は同一版での書き手の交代を検出して中止 |
| A は B が版 6 で書いた x を読み、B の再公開後に上書き | A は版検査で中止 | A は書き手が同じでも版の変更を検出して中止 |

一度読めた他者の版は開始時刻未満なので、その後の更新で同じ組に戻ることはない。
直前の書き手が自分なら、同じ作業領域からの別の更新は並行しない。
書き手の再確認と版の読取の間に他者が公開した場合、読取ログには自分の ID と
他者の新しい版が並ぶことがある。仮読取した値は開始時点の値であり、そのセルをロックして
再検証まで進むと、取得前の書き手の不一致で中止する。ここでも版だけの比較では変更を見逃す。
したがって全ロック取得時点で既読値が保たれていたことを検証できる。
途中失敗時には取得済みのセルだけを書き手の保存値で解放する。値と版はまだ変わっていない。
読取条件、逐次化点、時計の更新と飽和、ID の割当、試行・記憶領域の上限は DCTL と共通。
早く中止できた取引が、残りのロック取得と検証まで進む場合がある。飢餓回避は保証しない。

次の例では両 feature を有効にし、同じ `fill8` を別々の作業領域で2回実行する。
各要求の上限は1試行で、どのセルも先に読まない。

```rust
use stm::{Backend, ConflictReason, Policy, containers::Failure};
use stm_backends::{Dcotl, Dctl};
use stm_workloads::loops::{Context, Initial, Stm, fill8};

fn overwrite<B: Backend>() -> Result<u32, Failure> {
    let db = Stm::<B>::with_initial(Initial { values: [0; 1024] })?;
    let mut a = Context::<B>::new();
    let mut b = Context::<B>::new();
    let once = Policy::max_attempts(1).unwrap();
    let fill = |base| fill8::bind(&db, 0, base);
    fill(10)?.run(&mut a, once).result?;
    fill(20)?.run(&mut b, once).result
}

fn main() -> Result<(), Failure> {
    let busy = Failure::RetryLimit { last: ConflictReason::WriteLock };
    assert_eq!(overwrite::<Dctl>(), Err(busy));
    assert_eq!(overwrite::<Dcotl>()?, 8);
    Ok(())
}
```

## 固定長 DCTL・DCOTL の排他保守

`Dctl`、`Dcotl` と両診断型で[固定長 TL2 の停止・合流・再共有手順](#固定長-tl2-の排他保守)を使う。
上限直前の更新は時計が飽和した後に書き戻しを完了することがある。
読取専用を含む全要求が終わってから所有者が `db.rebase()` を呼ぶ。
成功後は同じ `Context` を使い、再共有したストアに `bind` し直す。
終了済みの要求を再投入する場合は別要求になる。

時計の初期値は1で、最大 2³²−2 回の加算で読取専用の上限に達する。
保守の間隔は最終試行の競合も含め、1要求あたり最大 A 回の加算を見込む。
一方、ワーカー ID は両方式・全ストア共通で、作業領域を移しても変わらない。
あるストアに以前の書き手が記録されている間にその ID を再発行すると、
同じ版で他者の書込を自分の書込として読めてしまう。このため保守は
`NEXT_ID` と発行済みの ID を変更しない。ID 枯渇後も既発行の作業領域を再利用できるが、
未割当の作業領域は保守後も `begin` で `WriterIdExhausted` となる。

旧版からの移行時は `Fault` と `Error` を網羅する `match` に `WriterIdExhausted` を追加する。
従来の `VersionExhausted` 分岐から ID 枯渇の処理を移し、発行済みの作業領域を排他的に借りて
別要求として開始する。作業領域の作成だけでは ID の発行は保証されない。
いずれの枯渇も失敗した開始を1試行とし、競合数を増やさない。旧記録の原因は推定しない。

保守は全セルの書き手を調べ、ロック中なら `RebaseError::Locked` を返す。
時計・値・版・書き手を変更せず運用を停止する。成功時は対象ストアの確定値を保ち、
時計を1、各セルの版と書き手を0に戻す。`SeqCst` 読取 N 回と格納 1+2N 回、
時間 O(N+1)、追加スタック O(1) で、割当と配列コピーはない。
通常試行の CAS、検証、ログ、ロック保持区間には追加がない。

[共通試験](src/dctl/rebase_tests.rs)で時計の上限3と実上限を使い、最後の加算、飽和時の
検証と書き手の復元、保守、再更新を繰り返す。小上限は試験専用の
`Observer::COUNTER_LIMIT` で時計だけに適用する。ID 枯渇の再現には独立した発行器を使う。
実際の発行器で別ストアの書き手が保持されることも、各方式単独と組合せで検査する。
通常は並行試験による ID 発行を許して巻戻しを検出する。
`STM_ISOLATED_ID_CHECK` を設定したビルドでは、保守の拒否時と成功時の両方で
`NEXT_ID` の完全一致を検査する。同じテストバイナリ内で他の試験が並行して ID を
発行しないよう、この設定は `--exact` で下記の1件だけを実行するときに限って使う。

```sh
for feature in dctl-bounded dcotl-bounded dctl-bounded,dcotl-bounded
do
  cargo +stable test --locked -p stm-backends --no-default-features --features "$feature" || exit 1
  STM_ISOLATED_ID_CHECK=1 cargo +stable test --locked -p stm-backends --no-default-features --features "$feature" \
    --lib -- --exact dctl::rebase_tests::global_ids_and_other_stores_survive_maintenance || exit 1
done
```

## 2PLSF

[実装](src/two_plsf.rs) · [解説](../../docs/papers/2plsf.md) · [保存版の原論文](../../docs/papers/pdf/2plsf.pdf) Algorithms 1〜3、§2.1〜2.6

読者が同じセルを同時に読める二相ロックを使う。共有値を読む前に読取ロックを取り、
成功・中止の決定まで保つ。原論文の実装は書くたびに旧値を保存して共有値を変更する。
ここでは論文でも触れている遅延ロックと遅延書き戻しを組み合わせ、重複を除いた
書込先をコミット時にセル順にロックする。したがって、書き込んでもその時点で競合は検出されず、
本体が正常に戻った後にコミットで競合することがある。

次の例は `2plsf-bounded` を有効にし、残高不足で中止した直後に同じ作業領域で送金する。
2回目は両方の口座で読取ロックから書込ロックに昇格する。

```rust
use stm::{Fault, Policy, containers::Failure};
use stm_backends::TwoPlsf;
use stm_workloads::bank::{Context, Initial, Stm, transfer};

fn main() -> Result<(), Failure> {
    let mut values = [0; 1024];
    values[..2].copy_from_slice(&[100, 40]);
    let db = Stm::<TwoPlsf>::with_initial(Initial { values })?;
    let mut cx = Context::<TwoPlsf>::new();
    let policy = Policy::max_attempts(3).unwrap();
    let send = |amount| transfer::bind(&db, 0, 1, amount);
    let rejected = send(110)?.run(&mut cx, policy);
    assert_eq!(rejected.result, Err(Failure::Stm(Fault::Aborted(2))));
    assert_eq!((rejected.attempts, rejected.conflicts), (1, 0));
    assert_eq!(send(10)?.run(&mut cx, policy).result?, 90);
    assert_eq!(db.into_values().values[..2], [90, 50]);
    Ok(())
}
```

### 試行の登録と優先順位

ストアごとに同時に32試行まで参加できる。開始時に空きビットを強い CAS で確保する。
満員または4回の試行で確保できなければ `Conflict(Begin)`。ビットは試行中だけの ID とし、
最後の解放まで再発行しない。ストアが異なれば同じビットを同時に使える。

最初にセルのロックで競合したとき、ストアごとの時計から優先順位を取り、自分の枠で公開する。
未割当は0。1から `u32::MAX - 1` まで順に発行し、小さいほど古く、優先度が高い。
時計の CAS は1試行に最大2回。両方に失敗すれば元の競合を返す。
発行時に時計の最大値を読めば `VersionExhausted` で終わる。飽和後も競合しなければ実行できる。

各ロックは最初の1回と追加の最大4回で取得を試みる。読者は書き手、書き手は他の書き手と
読者ビットの集合を調べる。自分より古い番号を見たら、相手がまだ競合しており公表番号も
変わっていないことを確かめた上で、待機を打ち切る。これで枠が再利用された場合を区別する。
読取なら `Conflict(Read)`、書込なら `Conflict(WriteLock)` を返す。待機の上限に達したときも同様。
優先順位は待機を続けるかどうかにだけ使う。値へのアクセスには必ずロックの取得が必要である。

原論文では優先順位を再試行にも引き継いで相手の終了を待つ。この実装では待機を打ち切り、
次の試行には優先順位を引き継がない。保持者が停止したままでも競合側に実行機会があり、
競合が続けば試行上限で `RetryLimit` に達する。ただし順位の時計が飽和していれば、
それより先に `VersionExhausted` で終わることがある。保持者のロックを強制解除しない。
飢餓回避や、ワーカー数から決まる再試行回数以内の成功は保証しない。

### 読書きの排他と解放

- セルごとに、32試行分を1語にまとめた読者ビットと、書き手1人を表す別の語を持つ。
  原論文では読者のビットを複数のキャッシュラインに分散する。ここでは読者同士でも
  同じ語を更新するため、読取ロックが共存できても登録や解除で競合し得る。
  読者は自分のビットを立ててから書き手がいないことを確認して値を読む。
  反復読取は既存の権利を使う。自分のビットを変更するのは自分だけなので、
  ビットの確認と `fetch_or` は分けられる。他者のビットを消さずに登録・解除する。
- 書き手は CAS で書き手欄を確保してから、自分以外の読者がいないことを確認する。
  この2段階が済むまで値を変更しない。昇格では自分の読者ビットを保つ。
  待機に入る書き手は、未読なら読者ビットを一時的に立てて後続の書き手にも通知する。
  読者のビット設定と書き手欄の確保に全順序があるため、双方が同時に相手の不在を確認して
  読取と書込に進むことはない。
- 読取専用の成功は最後の読取後、更新の成功は全ロック取得後、どちらも最初の解放前に
  逐次化できる。全既読セルを保護しているため、読取集合の再検証は不要。
  中止・実行中の試行も最後に成功した共有読取までの値を同時に説明できる。
  共有読取がなければ本体は入力と自分の未確定値だけを見る。
- 一時的な待機ビットは取得の成否にかかわらずその場で消し、取得途中で失敗した書き手は
  自分が確保した書き手欄も空ける。成功なら全値を書き戻し、失敗なら値を変えず、
  確保済みの書き手欄、既読セルのビット、公表した優先順位、参加枠の順で解放する。
  解放済みガードの破棄は何もしない。

### 処理量と領域

追加待機の上限を L（4）、同時参加枠を S（32）とする。1試行あたり、参加枠と優先順位で
強い CAS は最大6回、書込先ごとに最大 L+1 回。参加枠の解除を含めて
`fetch_or` と `fetch_and` は合計で最大 2 min(N, R+W) + 1 回。
既読セルでは待機用のビットを兼ねる。診断型はこの2種類のビット更新を集計しない。
1回の優先順位の検査で読者は1枠、書き手は最大 S−1 枠を調べる。
共通ログと本体の費用に加えて O(1 + R(L+1) + W((L+1)S + log(W+1)))。
読取ロックは残りの本体と整列中にも保持する。書込ロックは整列後に取得し、
残りの取得・待機、書き戻し、解放の間保持する。診断型は CAS と、
ログおよび優先順位の走査件数を記録する。再検証回数は0。

ストアはセルごとに3語、参加管理と時計に2語、優先順位に S 語で O(N+S)。
各ワーカーの作業領域は O(R+W+1)、ガードは O(1)、整列のスタックは O(log(W+2))。
待機相手の一覧をコピーしない。読み書きのログも同じ固定領域を使い回す。

### 2PLSF の排他保守

`TwoPlsf` と `TwoPlsfWithCounters` は[固定長 TL2 の例](#固定長-tl2-の排他保守)と同じ手順で、
全要求を終えてから `db.rebase()` を呼べる。競合で中止した試行も順位を消費するため、
1要求につき最大 A 回の発行を見込む。参加中のビットまたは順位の通知が残っていれば
`RebaseError::Registered`、セルの読者ビットまたは書き手が残っていれば
`RebaseError::Locked` を返す。どちらもストア全体を変更せず、運用を停止する。

成功時の `SeqCst` 読取は参加ビット集合1語、通知32語、全セルの2語ずつ。
順位の時計だけに1を格納する。時間 O(32+N)、追加スタック O(1)、割当ゼロ。
同じ作業領域で再開しても、次の試行は参加枠を取り直し、優先順位なしで始める。
通常の試行に走査、CAS、保持区間の追加はない。

[試験](src/two_plsf/tests.rs)では時計上限4と実上限で最後の順位を発行し、
次の昇格が枯渇で中止しても、先に取得した書込先を解放し、競合のない更新が通ることを確かめる。
保守後は同じ参加枠が順位1を公表し、順位2の書き手は1回の照合で待機を打ち切る。

```sh
cargo +stable test --locked -p stm-backends --no-default-features --features 2plsf-bounded
```

## Multiverse

[実装](src/multiverse.rs) · [解説](../../docs/papers/multiverse.md) · [保存版の原論文](../../docs/papers/pdf/multiverse.pdf) §3.1〜3.5、§4.1〜4.4

同じストア上で、現在値だけを読む試行と、途中に更新が入っても開始時の版を探せる試行を
並行して実行できる。経路は作業領域ごとに選ぶ。次の例では `multiverse-bounded` を
有効にし、ホスト上の2ワーカーが8口座の合計と送金をそれぞれ実行する。
更新の前後どちらでも合計は800。実際に旧版を使う順序を指定するには
[停止点試験と再生](../stm-conformance/README.md#並行実行の検査と再生)を使う。

```rust
use stm::{Policy, containers::Failure};
use stm_backends::Multiverse;
use stm_workloads::bank::{Context, Initial, Stm, read8, transfer};

fn main() -> Result<(), Failure> {
    let mut values = [0; 1024];
    values[..8].fill(100);
    let db = Stm::<Multiverse>::with_initial(Initial { values })?;
    let mut reader = Context::<Multiverse>::new();
    let policy = Policy::max_attempts(3).unwrap();
    let total = || read8::bind(&db, 0, 1, 2, 3, 4, 5, 6, 7);
    let send = transfer::bind(&db, 0, 7, 10)?;
    std::thread::scope(|s| {
        s.spawn(|| {
            let mut writer = Context::<Multiverse>::new();
            assert_eq!(send.run(&mut writer, policy).result, Ok(90));
        });
        match total()?.run(&mut reader, policy).result {
            Ok(sum) => assert_eq!(sum, 800),
            Err(Failure::RetryLimit { .. }) => {}
            Err(e) => return Err(e),
        }
        Ok(())
    })?;
    assert_eq!(total()?.run(&mut reader, policy).result?, 800);
    assert_eq!(db.into_values().values[..8], [90, 100, 100, 100, 100, 100, 100, 110]);
    Ok(())
}
```

### 経路の選択と読取

ストア全体のシーケンス番号は2から始める。偶数は安定した版、奇数は書き手が
更新を準備または公開している状態。開始時の偶数を s とする。奇数なら待たずに
`Conflict(Begin)` を返す。

- 最初は**単一版**を使う。共有値を仮読取した後に番号が s と一致すれば本体に返す。
  競合したら、同じ作業領域で次に開始する試行は**多版**を選ぶ。
  上限で終われば次の要求にこの選択を持ち越す。成功または非競合の中止で単一版に戻る。
  引き継ぐのは経路の選択だけで、版や登録先は毎回取り直す。
- 多版ではストアの空き枠に s を登録し、直後に番号が s のままかを確認する。
  枠を取れない場合や、確認に失敗した場合は、自分の登録があれば消して
  `Conflict(Begin)` を返す。登録はまだ読んでいないセルにも効く。
- 多版の共有読取では、現在値の開始版が s 以下なら現在値を選ぶ。新しければ
  旧版のうち有効区間の開始が s 以下、終了が s より大きいものを選ぶ。
  読取の前後で同じ偶数を確認する。この偶数は s より新しくてもよい。
  検査に失敗した場合は仮読取を捨てて `Conflict(Read)` を返す。
- 多版の試行が最初に書き込むときは、読者登録を解除して単一版に移る。
  元の s から進んでいたら `Conflict(Validation)` を返す。
  その後の共有読取と更新でも元の s を使う。これにより、古い版に基づく更新を防ぐ。

読取専用試行は開始版 s を取得した時点に逐次化できる。
中止・実行中の試行でも、共有読取はすべてその時点の値で説明できる。
どの経路でも未確定の書込先は自分の書込ログから読む。
成功・中止・未完了ガードの破棄では、残っている自分の登録だけを解放する。

### 旧版の保護、公開、回収

書き手は次の偶数 s+2 の範囲を確認して、強い CAS で s を s+1 に変える。
旧版を使っていた試行も同じ検査を受ける。奇数の間に読者の登録を調べる。
書き手が見逃した遅い登録は、書き手の成功後には開始時の再確認を通過できない。
書き手が更新を取り消して s に戻した場合は、共有値と履歴がともに変わらない。
走査中に読者が登録を終えたり取り消したりするため、確認前の登録や既に終了した読者の
版を余分に保護する場合がある。これにより、書き手が空き枠不足で中止することもある。

各書込先で、現在値の開始版から s+2 の直前までに開始した登録読者がいれば、
現在値とその有効区間を退避する。旧版は、その有効区間に登録読者がいなくなった時点から
再利用できる。同じ版の読者が複数いれば最後の読者が抜けるまで保護する。
不要な旧版はセルの次の退避時に上書きでき、常駐の回収処理は使わない。

たとえば1個のセルについて、版2、4、6の読者がそれぞれ残っているとする。
版2と4が旧版の2枠を使っており、版6も保存する必要があるため、版8への更新は
中止する。版2の最後の読者が抜ければ、その枠を版6に使える。
逆に版6の読者だけが抜けても、現在値を退避する必要がなくなり更新できる。

退避先は全セル分を先に決める。満杯なら履歴も値も変えずに s に戻し、
書き手の CAS に負けた場合と同じ `Conflict(WriteLock)` で終わる。
全検査を通れば旧版と現在値を格納し、次の偶数を公開する。ここが更新の逐次化点となる。
最大偶数は `u32::MAX - 1`。次の版を作れない場合は `VersionExhausted` で終了し、
読取専用の試行には最後の版を残す。

### 原論文からの変更と上限

原論文では、単一版の更新を優先するモード Q と、多版の読者を優先するモード U を
中間モードを通じて切り替える。ここでは読者が開始版を登録し、すべての書き手が
退避の要否を判断する。競合1回で経路を切り替え、ストア全体のモード遷移は行わない。
アドレス別の版リスト、フィルター、バックグラウンドでの回収を固定長配列と
書き手による再利用に置き換えた。書込先が重ならない更新も直列になる。
読者の停止は対応する旧版の再利用を妨げ、書き手の停止は奇数の間、新しい開始を妨げる。
枠不足や無関係な更新でも競合を返し得るため、原論文の進捗性を仮定しない。

読者の登録枠を S（8）、セルごとの旧版枠を H（2）とする。1試行で強い CAS は
登録に最大 S 回、書き手に最大1回。単一版の共有読取は O(1)、多版では O(H+1)。
書込ログの整列 O(W log(W+1)) は奇数にする前に済ませる。奇数区間は登録表を読み、
各セルについて現在値と最大 H 個の履歴の保護を調べ、退避と書き戻しを行うため
O(S + W(H+1)(S+1))。共通の本体とログに加える1試行の上限は
O(1 + S + r(H+1) + W(log(W+1) + (H+1)(S+1)))。登録や読取の成功を待つループはない。
診断型では強い CAS の試行数のほか、登録時・共有読取時・書込への移行時の検証回数と、
ログ、登録表、そのコピー、旧版領域で調べた項目の合計を数える。

ストアはシーケンス番号1語、登録表 S 語と、各セルの現在値・開始版と旧版領域で
1 + S + N(2 + 3H) 語。各ワーカーは O(R+W+1) の作業領域と O(1) のガードを使う。
退避の計画は既存の書込ログに記録する。更新中のスタックには登録表 S 語分のコピーと
整列用の領域があり、合わせて O(S + log(W+2))。ストアやログ全体をコピーしない。

### Multiverse の排他保守

`Multiverse` と `MultiverseWithCounters` も[固定長 TL2 の例](#固定長-tl2-の排他保守)と同様に、
読取専用を含む全要求の終了後に `db.rebase()` を呼ぶ。シーケンス番号が奇数なら
`RebaseError::Locked`、読者登録が残っていれば `RebaseError::Registered` で、
ストア全体を変更せず運用を停止する。

成功時は確定値を保ち、シーケンス番号と各セルの現在値の開始版を2に戻す。
各セルの旧版2枠は区間の両端と退避値をすべて0にする。`SeqCst` 読取は1+8回、
格納は1+7N回、時間 O(8+N)、追加スタック O(1)、割当ゼロ。通常の試行の
走査、CAS、奇数を保持する区間は変わらない。競合後の作業領域が多版経路を選んでも、
再開時に新しい開始版と登録枠を取り直す。

[試験](src/multiverse/tests.rs)では版2と4の読者を保持して版6まで更新する。
読者退出後の保守を挟み、再び版2と4で登録し、両枠から新しい周期の値だけを読む。
シーケンス番号の上限6と実上限で枯渇、読取継続、保守と再更新も繰り返す。

Multiverse と 2PLSF の小上限は試験専用の `Observer::COUNTER_LIMIT` で指定する。
`test-hooks` で使う場合もストアごとに全試行の設定をそろえる。既定の観測型は実上限を使い、
通常ビルドにはこの検査を含めない。

```sh
cargo +stable test --locked -p stm-backends --no-default-features --features multiverse-bounded
```

## 版幅を型で選ぶ

方式の feature と `version64` を有効にすると、64ビットの atomic を持つターゲットで
`Tl2Wide`、`NorecWide`、`DctlWide`、`DcotlWide`、`TwoPlsfWide`、`MultiverseWide` を選べる。
診断用の型には `Tl2WideWithCounters` のように `WithCounters` を付ける。
Global Lock は版を持たないため両幅で同じ型を使う。
通常型の ID は従来の ID に `-64`、診断型は `-64-diagnostic` を付ける。
同じバイナリ内で `Tl2` と `Tl2Wide` を異なるストアで使える。既存型は常に32ビット。
区画版の固定部と全区画は一つの時計を共有する。排他保守の手順は版幅で変わらない。
`version64` を有効にしても共有値、ノードの世代、ワーカー ID の幅は変わらない。

DCTL・DCOTL では両幅、両方式の全ストアが同じ32ビットの ID 発行器を使う。
`rebase` で発行済みの ID は再利用しない。2PLSF の参加上限は32のまま。
Multiverse の読者登録数とセルごとの旧版数も維持する。

`test-hooks` 使用時の `SegmentFixture` は両幅の時計とメタデータを `u64` にそろえて返す。
`Step` は64ビット管理語のイベントを `Load64`・`Store64`・`Cas64` として記録する。
