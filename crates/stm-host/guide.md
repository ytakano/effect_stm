# 区画を所有するホスト側ストア

[effect-stm-host の概要（英語）](README.md) · [ドキュメント総合索引](../../docs/README.md)

標準 API では [`pub shared`](../../docs/user/shared.md) のコンテナに `#[growable]` を付け、
`Stm::<B>::hosted(effect_stm::alloc::Host)` にバイト予算を設定する。通常の `run` は区画を増やさない。
[自動拡張](#空き不足からの拡張と再投入)には `run_with_growth`、手動の追加や回収には `db.management()` を使う。

`std` を有効にすると、固定長と区画版のどちらでも、[条件待ち](../../docs/user/retry.md)には `HostWait` を使える。
`HostWait::new()` の既定は256枠で、32枠ごとに256個の読者語を予約する。
`HostWait::with_capacity(1024)?` で同時待機枠数を指定できる。
区画版では常に全員に通知するため、`HostWait::with_reader_budget(1024, 0)?` とすれば読者語の予約を省ける。
[測定例](../../docs/validation/selective_wakeup.md#ホストの既定値)に各構成の費用を示す。
旧 `HostWait<Q>` は [`HostWaitPort<Q>` に移行](../../docs/user/retry.md#ポートの選択と旧-api-からの移行)する。
待機中の取引を起こす更新、タイムアウトと取消し、保守時の受付停止も同ガイドを参照。

次の例は `effect-stm` の `features = ["alloc"]` を使う。
初期公開数は0で、最初の追加時に1区画を公開する。構築前に `initial_bytes()` で初期費用、
`maximum_bytes()` で最大公開数までの共有予算を調べられる。

```rust
use effect_stm::{Policy, stm_module};
use effect_stm::backends::SsStm;
use effect_stm::alloc::{GrowthPolicy, GrowthStatus, Host, Manager, run_with_growth};

stm_module! {
    pub mod work {
        pub shared { #[growable] jobs: Queue<u32, 8> }
        pub transaction enqueue(id: u32) -> u32 {
            jobs.push_back(id);
            jobs.len()
        }
    }
}

fn main() {
    let builder = work::Stm::<SsStm>::hosted(Host);
    let budget = builder.maximum_bytes().unwrap();
    let db = builder.budget(budget).new().unwrap();
    let mut cx = work::Context::<SsStm>::new();
    let policy = Policy::max_attempts(3).unwrap();
    let mut manager = Manager::<SsStm>::new(policy).unwrap();
    let growth = GrowthPolicy { max_additions: 1, max_resubmissions: 1 };
    let call = work::enqueue::bind(&db, 42).unwrap();
    let run = run_with_growth(call, &mut cx, policy, &mut manager, growth);
    assert!(matches!(run.status, GrowthStatus::Complete));
    assert_eq!((run.user.result, run.additions), (Ok(1), 1));
    assert!(db.into_values().unwrap().jobs().eq([42]));
}
```

`Complete` には取引の中止も含まれる。失敗時は[管理操作の結果と保持する権利](#自動拡張)を確認する。
区画数や空き管理方式を明示する場合は [区画版の DSL](#区画版の-dsl) を参照。

## ホスト実装とバックエンド試験用の SPI

`effect_stm::alloc::spi` の `Store` と `PoolStore` はストアの内部実装に使う。
生成したストアや管理用の借用から SPI の所有者やセル位置は取得できない。
`LayoutOwner<N>` は所有者ごとの固定部の長さと初期化実装を対応付ける。生成した構築処理はヘッダの位置も照合する。
独自の所有者を実装するときは固定部の初期値を維持し、ヘッダの位置を構築時から変更しない。
`Store<B, N, S>` は固定部を N セル、区画表を最大 S 件持つ。
`try_new([10], 2, &[&[20, 30], &[40, 50]])` で固定部1セル、各2セルの区画を2件初期化する。
S が3なら未公開の3件目には表の記述子だけを予約する。ノードやセル別の管理語は確保しない。
実行例は [segmented.rs](tests/segmented.rs) の `commit_abort_reuse` にある。

- SS-STM、Global Lock、TL2、NOrec、DCTL、DCOTL、2PLSF、Multiverse が使える。
  Global Lock 以外は診断型と排他保守にも対応する。[32・64ビットの版幅](../../docs/user/advanced/version_width.md)で `SeqCst` を使う。
  以下の `PoolStore` で追加と末尾の回収を行う。
  ホストは64ビット atomic を要求し、通常依存に `atomic_refcell`、`effect-stm-core`、`effect-stm-spi` を使う。方式の feature はアプリ側で選ぶ。
- この API は検証済みコードから使う低水準 SPI。通常ハンドルはストアを借用する。
  `fixed(index)` と `segment(id, offset)` で論理範囲を確認し、同じストアの `bind` で
  所属を確認する。変換した番号はそのストアだけで使い、一般の入力として受け取らない。
  区画の番号は `N + id × width + offset`。未公開枠への読書きは試行内で拒否する。
- 低水準の `Store` では `begin` が現在の範囲を保持し、`begin_exclusive` は
  同じ範囲の利用者がいない場合だけ排他的に入る。いずれも登録の競合は `Conflict(Begin)`。
  動的な `PoolStore` の公開・回収ではこの排他 API を呼ばない。
  `Poisoned` なら処理を停止する。失敗した本体は `abort` し、成功した本体だけを
  `commit` する。ガードの破棄時も STM、区画表の順で解放する。
- 外部で区画を供給する実装は `SegmentGuard` の契約を守る。同じセルを別の番号や
  別の固定部に結び付けない。ガード保持中は番号からセルへの対応を変更しない。
  ガードがすべて解放されるまで実体を移動・解放せず、読書きはバックエンドに限定する。
  試行終了後にセルを指す参照やポインタを持ち越さない。番号の再利用は旧実体の解放と
  新実体の初期化が完了してから行う。Cell の破棄は失敗せず panic しないこと。
  区画表の同期だけで複数セルの整合性を保証することはできない。

## 区画表のスナップショット

公開済みの区画は先頭から連続し、取引はその範囲の実体を動かさない。
このため表を丸ごとコピーせず、公開数 K と表世代を1個の `AtomicU64` にまとめて切り替えられる。
上位32ビットが世代、下位32ビットが K。ホストの公開語と利用者数には `SeqCst` を使う。

1. 通常試行は公開語を読み、K ごとの利用者数を強い CAS 1回で増やす。K=0 にも専用の欄がある。
   公開語を再読し、一致しなければ登録を解いて開始競合を返す。照合するまで実体を参照しない。
2. バックエンドの開始直後に、同じ試行の読取ログにヘッダの表世代を登録する。
   不一致なら中止して `Conflict(Begin)` を返す。読取り自体の失敗理由も保存する。
   以後はバックエンドが通常の読取と同様にこの観測を保護する。再試行は新しい表で最初から行う。
3. `SegmentGuard::Cell<'a>` は `Deref` 可能な借用で、単純な実装は `&'a C` を使える。
   ホストは区画ごとの `AtomicRefCell` からセルを借りる。書戻し前に借用と参照をすべて用意する。
   STM の後始末を終えてから利用者数を減らす。通常試行で管理ロックの取得や区画の破棄は行わない。

管理要求は `try_lock` で直列化する。新しい表世代は公開・回収の候補ごとに発行し、
失敗した番号を再発行しない。STM が表世代と管理情報を一括コミットし、所有者が公開語を切り替える。
この間に旧表を得た試行は新しい世代を見れば本体に入れず、旧版を読む場合も旧表の範囲を守る。
ロックフリーの対象は表取得。Global Lock の開始や 2PLSF の読者との競合など、STM 固有の制約は残る。

**移行手順**　旧版の固定部 N を1増やし、同じ形状から共有予算と管理ログ上限を再計算する。
区画版の `PROGRAM_HASH` を更新したので旧レイアウトの入力・再生列を混用しない。
`READ_BOUND` は開始時の1読取を含む。DSL 本体の命令予算は変わらない。
外部の動的所有者でも `begin` で表と STM の対応を確認する。
表世代の上限では `GrowthError::TableGenerationExhausted` を返す。未完了の予約は取消し可能。
`rebase` では表世代を戻せないため、以後の増減が必要なら停止してストアを作り直す。
[短時間比較の手順と結果](../../bench/snapshot/README.md)に旧版との処理率と管理要求の時間を示す。

## 計算量とメモリの上限

以下はソース上の見積もり。公開区画数を K、区画のセル数を M、ワーカー数を P とする。
初期化では固定部 N セル、区画表 S 件分の記述子、K × M セルを保持する。
記述子と区画には `Vec::try_reserve_exact` で必要容量を要求し、アロケータの余分な確保や管理費は別に扱う。
セルと記述子の初期化は O(N + S + K × M)。ストア識別子の発行では競合により
`try_update` が再試行し得る。発行は初期化時のみで周回させない。

通常試行の表取得・解放は O(1)。登録の CAS は最大1回で、競合時も内部で再試行しない。
各スロットは O(1) で解決する。区画セル借用ごとに参照数の増減が加わる。試行中にヒープ確保はない。
命令数 I、読取 r 回、書込 w 回、ログ容量 R・W なら本体とログ操作は O(I + r(R+W) + wW)。
更新コミット時、区画版は借用と参照をそれぞれ W 個まで保持して、最初の書戻し前に全宛先を解決する。
2PLSF はさらに読取ビット解除先 R 個を保持する。使用長にかかわらず容量分の初期化・移動を見込む。
固定長版はこの配列を持たない。P 個の `Scratch<R,W>` に加え、区画版のガードと一時領域には
2PLSF で O(P × (1+R+W))、他方式で O(P × (1+W)) を見込む。実際のスタック量は
コンパイラによるコピーにも依存する。書込の整列がある方式の整列用スタックは O(log(W+2))。

- Global Lock は開始 CAS が最大1回で、O(W) の準備と書戻しを含め試行全体をロックする。
- SS-STM は最大 W 回の CAS。書込時に O(wR) の既読探索、読取時に O(rR) の再検証が加わる。
  O(W log(W+1)) の整列後にロックを取得し、O(R+W) の検証・宛先解決・公開を行う。
- TL2 は最大 W+1 回の CAS、ソートと検証を含め O((W+R) log(W+2))。
  ロック取得後の検証と宛先の解決はロック保持中に行う。
- NOrec は更新 CAS が最大2回。再検証は共有読取ごとと更新時に各最大1回で O((r+1)R)。
  宛先を解決後にシーケンス番号を奇数にし、最大 W セルの格納後に偶数を公開する。
- DCTL・DCOTL は最大 W+2 回の CAS、整列と既読検証を含め O(1 + W log(W+1) + R log(W+2))。
  最初のロックから残りの取得・検証・宛先確定・書戻し・解放まで保持する。DCTL は未読でも
  取得時に可視性を検査する。DCOTL は未読上書きを許し、既読なら両方式とも取得前の書き手と版を照合する。
  作業領域の構築時に行う ID 発行の CAS 最大64回は別枠。
- 2PLSF は CAS 最大 6+5W 回。アクセス可能な総セル数を U（仮置き中はその区画も含む）とすると、
  ビットの `fetch_or` と `fetch_and` は合計最大 2 min(U, R+W)+1 回。
  参加32枠、追加待機4回で O(1 + 5R + W(5×32 + log(W+1)))。
  読取ロックを本体の残りと整列中も保持し、書込ロックを残りの取得・待機・書戻しまで保持する。
- Multiverse は CAS 最大9回。読者登録8枠、旧版2枠で O(1 + 8 + 3r + W(log(W+1) + 3×9))。
  奇数を保持する間に登録表を採取し、全退避先と全書込先を確定してから旧版・値・開始版を格納する。
  登録読者は旧版を読める間も取得時の表を保持し、その後の公開でアクセス可能範囲は広がらない。

1要求の上限は初回を含む試行上限を掛けたもの。競合だけを再試行する。
この低水準 API 自体は1試行単位であり、DSL 実行器の再試行は含まない。

## 型付きリストのメモリ費用

管理用の3個のロックを [TryMutex](../effect-stm-sync/README.md) に移行した。
以下の構成と[5方式の例](#5方式のバイト数の例)では共有固定費が旧版より24バイト増えた。
ワーカーごとのログ容量と管理作業領域は変わらない。共有予算を固定値で指定している場合は
構築時に `budget_for` で再計算する。

[型付きリスト](../stm-workloads/src/seglist.rs) の `PoolStore<B,14,2,1,seglist::Node>` を
Issue #24 移行前の同じセル配置で、x86_64 Linux、Stable Rust 1.99.1 の release で調べた。固定部14セル、最大2区画、
1区画は状態、item の2語、next の1語の計4セル。表は `size_of` によるバイト数である。
所有者には固定部と保留欄が含まれ、H₀(2) は所有者に区画表と世代履歴の記述子各2個（計128バイト）を加えた固定費。
共有予算の合計は H₀(2) + 2 × (区画 + 履歴4バイト) で、公開2区画でも公開1区画と予約1件でも同額になる。

| 方式 | セル | 所有者 | H₀(2) | 区画 | 合計 | 利用者 Scratch | 管理 Scratch | Manager |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Global Lock | 4 | 328 | 456 | 16 | 496 | 400 | 368 | 376 |
| TL2 | 8 | 384 | 512 | 32 | 584 | 400 / 424 | 368 / 392 | 376 / 400 |
| NOrec | 4 | 328 | 456 | 16 | 496 | 400 / 424 | 368 / 392 | 376 / 400 |
| DCTL・DCOTL | 12 | 440 | 568 | 48 | 672 | 600 / 624 | 552 / 576 | 560 / 584 |
| 2PLSF | 12 | 568 | 696 | 48 | 800 | 400 / 424 | 368 / 392 | 376 / 400 |
| Multiverse | 32 | 752 | 880 | 128 | 1144 | 568 / 592 | 536 / 560 | 544 / 568 |

右3列の対は通常型 / 診断型。Global Lock は通常型のみ。共有側のサイズは両型で共通。
`align_of` はセルが4、所有者・両 Scratch・Manager が8バイトだった。
利用者は `Scratch<14,10>`、管理は `Scratch<12,10>`。管理用 Scratch は `Manager` に含まれるため、
両方を持つワーカー1人分の計算では利用者 Scratch と Manager を足す。
アロケータの間接費、スタック使用量、実行時間はこの表の対象外である。

[再現試験](../stm-conformance/tests/segmented.rs)は単体試験用の注入欄を持たない
`Manager` を使い、初期2区画の上限ちょうどと1バイト不足も検査する。

```sh
rustc +stable -Vv
cargo +stable test --release --locked -p stm-conformance --test segmented seglist_sizes_and_exact_budget -- --nocapture
```

## 再現

リポジトリのルートで以下を実行する。最後のコマンドは拡張を実装しない外部方式の回帰試験。

```sh
cargo +stable test --locked -p effect-stm-host -p effect-stm-alloc
cargo +stable test --locked -p effect-stm-spi -p effect-stm-backends --all-features
cargo +stable test --locked -p stm-conformance --test backend
```

## 区画版の DSL

以下の `pub layout` の例では `effect-stm` の `features = ["alloc", "tl2", "explicit-layout"]` に
各例の空き管理方式を加える。
[`pub layout` で宣言した配置](../../docs/user/advanced/typed_layout.md)は `effect_stm::alloc::segmented(layout)` で包み、
生成された `Stm::<B>::with_layout` に渡す。
`SegmentedPool<S,L,T>` は1ストア1個。[ノード参照](../../docs/spec/containers/README.md)を含む T も使える。空き管理は全7バックエンドと独立に選べる。
下の例は `free-list` を使い、初期区画が1個、最大2個、各区画に1ノード、各ノードに次の要素を参照する next フィールドを持つ。

```rust
use effect_stm::{Policy, SegmentedError, stm_module};
use effect_stm::backends::Tl2;
use effect_stm::alloc::segmented;

stm_module! {
    pub mod items {
        pub struct Item { active: bool, key: u64 }
        pub struct Node { item: Item, next: Ref<Node> }
        pub layout Growing { nodes: SegmentedPool<2, 1, Node, FreeList> }

        pub transaction push(p: SegmentedPool<2,1,Node>, x: Item) -> u32 {
            let q = alloc(p);
            write(p[q].item, x);
            write(p[q].next, read(p.root));
            write(p.root, q);
            1
        }
    }
}

let layout = items::Growing::new().initial_segments(1).byte_budget(4096);
let db = items::Stm::<Tl2>::with_layout(segmented(layout)).unwrap();
let mut cx = items::Context::<Tl2,16,16>::new();
let policy = Policy::max_attempts(3).unwrap();
let item = items::Item { active: true, key: 42 };
let push = || items::push::bind(&db,db.nodes(),item).unwrap();
assert_eq!(push().run(&mut cx,policy).result, Ok(1));
let second = push().run(&mut cx,policy);
assert!(matches!(second.result,
    Err(SegmentedError::PoolExhausted { required: 1, .. })));
```

レイアウトの `SegmentedPool<S,L,T,M>` は要素型 T と管理方式 M を指定する。
取引の引数は `SegmentedPool<S,L,T>` で、同じ形状の管理方式を切り替えられる。
初期公開数とバイト上限の既定値はそれぞれ 0 と `u64::MAX`。
`S,L > 0`、`S × L < 2³¹`、`T::CELLS > 0` を要求する。
固定部 N セルの末尾を共通14セルと方式別の追加分に使い、それより前に
`Fixed<L,T>` で宣言した型付き領域を配置する。ストアの所有者は移動後も変わらない
ID を初期化時に一度発行する。通常ハンドルはストアを借用し、`bind` は所有者の一致と配置を確認する。
`run` は再試行ループの直前に所有者 ID を1回取得する。
通常のハンドルでは管理セルやノードの一部分を指定できない。

固定長領域を併設したレイアウトでは、全利用者が停止した後に `db.into_values()` で
ストアを消費できる。たとえば `Growing` に `marker: Fixed<1, u64>` も宣言した場合の戻り値は
`Result<GrowingValues, GrowthError>` で、`marker: [u64; 1]` を回収できる。
所有者の管理ヘッダ、世代履歴、ノード、区画設定は含まない。プールだけのレイアウトでは
この回収メソッドは生成しない。

| ヘッダ内の位置 | 内容 |
|---|---|
| 0, 1 | root, tail の世代付き参照 |
| 2, 3, 4 | 空き先頭の番号、空き数 F、公開区画数 K |
| 5, 6 | 予約した ID + 1（未予約は0）、予約世代 |
| 7–8, 9–10, 11–12 | 使用済み、予約済み、上限のバイト数。各64ビットで下位語が先 |
| 13 | 公開中の表世代。初期値0。予約世代・ノード世代とは独立 |

共通ヘッダは固定部の末尾から管理語数を引いた位置に始まる。
初期公開数は0から S まで。各区画には番号順に状態とノードの全フィールドを格納し、必要な管理語を末尾に置く。
番号は 1 から始め、区画が増えても参照の下位 `floor(log₂(S × L))+1` ビットを使う。
通常操作は公開数を扱う検査と、確保・解放時に空き数を扱う操作を定数個追加する。
各操作の上限は生成された `Bounds::<M>::K`（命令数）、同型の `READ_BOUND`、`WRITE_BOUND` で確認できる。
空き不足の要求を再試行しない。必要数はその試行の最初の空き数に1を加えた値で、
最初の操作が解放でも、変更前の個数を用いる。通常の `retry()` や偽の `check` は
`SegmentedError::Stm(effect_stm::Error::WouldBlock)` を返す。

ホストの実区画を全8方式で検査する。[差分試験](../stm-conformance/tests/differential/segmented.rs)では
連続配列の検査に加え、型付きリストの `push`、`pop`、`replace_pair`、`sum` を8方式の
固定部14語と各4語の実区画で実行する。物理区画数は破損させたヘッダと独立に決める。
各入力で予算0〜命令上限+1を通し、上限予算では開始・各読書き・コミット直前に
個別に競合を注入する。試行上限1と2で履歴、終了理由、結果、試行・競合数、全語を参照実行と照合する。
この注入は SPI 境界で行う。方式内部の競合は [ホスト試験](tests/segmented.rs)と
[並行履歴](../stm-conformance/guide.md#区画をまたぐ型付きリスト)で別に検査する。

DCTL・DCOTL では別 ID による同時刻の更新直後、読取りで実際に1回競合し得る。
例えば管理用の `Manager` と利用者の `Context` が異なる場合、公開直後の利用者が
新しい表世代を読む最初の試行で競合し、上限1なら `RetryLimit` で終わる。
静止状態の全語検査用に別の作業領域を使う場合も、その最初の読取競合が時計を進める。
その際は試行を中止して1度だけ最初から読み直す。検査用の試行を対象要求に加算しない。

```sh
cargo +stable test --locked -p effect-stm-ir -p effect-stm-compiler --test segmented
cargo +stable test --locked -p stm-conformance --test segmented
cargo +stable test --locked -p stm-conformance --test differential segmented::
cargo +stable test --release --locked -p stm-conformance --test segmented
cargo +stable test --release --locked -p stm-conformance --test differential segmented::
```

固定長 Pool と区画版が別の取引にあるモジュールを複数方式で生成した場合は、
同じ選択を `stm_compiler::compile_variants(tokens, &[FreeList, Bitmap])` に渡して再構築する。
管理方式は `stm_ir::PoolPolicy` の値である。固定長は `Indexed` を除いた選択順、
区画版では `FreeList` を指定した場合にその方式を先頭にする。
選択数が異なるときは少ない側の先頭を繰り返す。固定長で `Indexed` は選べない。

## 区画の配置と管理領域の決め方

N は管理ヘッダ込み、C は参照フィールドを含むノードのセル数。1区画のセル数を `Mₛ = L × (1+C) + p` とする。
各行の e は共通ヘッダ直後の追加セル数、p は区画の末尾に置くセル数。
番号 x の状態は `N + floor((x−1)/L) × Mₛ + ((x−1) mod L) × (1+C)` にある。

| 型と `effect-stm-core` の機能 | e | p | 初期配置と確保 |
|---|---:|---:|---|
| `FreeList`、`free-list` | 0 | 0 | 空き番号を昇順につなぎ、先頭から取る |
| `WorkerFreeList<J>`、`worker-free-list` | J−1 | 0 | 所属 (x−1) mod J ごとに昇順のリストを作り、指定したワーカーのリストから巡回 |
| `Indexed`、`indexed` | 0 | L | 空き番号を降順に積み、添字 F−1 から取り、その欄を0に戻す。返却は添字 F へ積む |
| `Bitmap`、`bitmap` | 0 | ⌈L/32⌉ | 空きビットを1とし、下位の語から調べる |
| `HierarchicalBitmap`、`hierarchical-bitmap` | 0 | Σ⌈L/Td⌉ | 子の語が非ゼロのとき親ビットを1に保ち、最上位から降りる |

分割数は 1 ≤ J ≤ S×L。DSL で `#[worker_lists(J)]` を省略すると min(4,S×L)。
論理ワーカー番号は `pool_for_worker(usize)` に渡す。領域名から生成したアクセサ（例 `nodes()`）は0を選ぶ。
リスト0の先頭は共通ヘッダの位置2、リスト1以降は位置14から順に置く。
FreeList と WorkerFreeList は、ノードが空きの間だけ状態から C セル先の最終語に次の空き番号を置く。
確保時に全 C セルをゼロに戻す。他の3方式では位置2は常に0で、空き管理にノード内の領域を使わない。

ビットマップは連続する通算番号に対応し、複数の区画が1語を共有できる。
段 d の1語は Td = 32^(d+1) 番号分を表し、語 q はその先頭を含む区画 floor(q×Td/L) に置く。
葉の d=0 から、階層版では初めて Td ≥ S×L となる段までを順に配置する。
未使用領域と未公開のビットは0で保つ。例えば L=17 の第2区画の公開では、
第1区画の葉0に上位15ビット、第2区画の葉1に下位2ビットを足す。

構築前は `effect_stm::alloc::requirements::<B, _>(&layout)` で共有予算と管理ログ上限を調べられる。
この呼出しは所有者を生成せず、ヒープ割り当ても行わない。構築後は `db.management()` でも同じ値を取得できる。
`budget_for(K)` は初期公開数 K の共有予算を返す。既に回収した区画を含む場合は
[世代履歴と共有予算](#世代履歴と共有予算)の `budget_for_state` を使う。`growth_bounds()` は拡張に伴う全管理要求の
読取・書込ログと命令予算の安全側の上限を返す。形状不正、表現できない容量や命令数は `None`。
たとえば `worker-free-list` を有効にしてワーカー別のリストを4本使い、最大3区画まで追加できる初期0区画の構成は次のとおり。

```rust
use effect_stm::{Policy, stm_module};
use effect_stm::backends::Tl2;
use effect_stm::alloc::{SizedManager, segmented};

stm_module! {
    pub mod workers {
        pub layout Lists { nodes: SegmentedPool<3, 2, u32, WorkerFreeList<4>> }
        pub transaction take(p: SegmentedPool<3, 2, u32>) -> u32 {
            let a = alloc(p);
            read(p[a])
        }
    }
}

let layout = workers::Lists::new();
let costs = effect_stm::alloc::requirements::<Tl2, _>(&layout);
let budget = costs.budget_for(3).unwrap();
let need = costs.growth_bounds().unwrap();
let db = workers::Stm::<Tl2>::with_layout(segmented(layout.byte_budget(budget))).unwrap();
let worker_pool = db.pool_for_worker(7);
type Management = SizedManager<Tl2, 14, 14>;
let policy = Policy::max_attempts(2).unwrap().with_instruction_budget(need.instructions);
let mut manager = Management::new(policy).unwrap();
let call = workers::take::bind(&db, worker_pool).unwrap();
let mut cx = workers::Context::<Tl2, 32, 32>::new();
let growth = effect_stm::alloc::GrowthPolicy { max_additions: 1, max_resubmissions: 1 };
let run = effect_stm::alloc::run_with_growth(call, &mut cx, policy, &mut manager, growth);
assert_eq!(run.user.result, Ok(0));
```

[自動拡張](#自動拡張)で最初の1区画を追加している。大きな L の `Indexed` では作業領域の配列も大きくなる。
構成ごとに `size_of::<Management>()` と利用スレッドのスタック上限を確認する。

### 5方式のバイト数の例

x86_64 Linux、Stable Rust 1.99.1、release、通常型 TL2、S=2、L=17、T=u32 で
[`size_of` と予算の境界を調べた](tests/segmented.rs)。固定費は管理ヘッダに必要な最小の N での
所有者と2種類の記述子各2件の合計。1区画は実体と履歴68バイトの計。
追加欄は `growth_bounds()` に合わせた `SizedManager` 1個、回収欄は
`trim_bounds(2)` に合わせた `TrimManager` 1個の大きさで、後者はさらに136バイトのヒープを使う。
単位はバイト。アロケータの間接費、通常取引の作業領域、実行中のスタックは含めない。

| 方式 | 固定費 | 1区画 | 2区画込みの共有予算 | 追加 | 回収 |
|---|---:|---:|---:|---:|---:|
| FreeList | 512 | 340 | 1192 | 376 | 1720 |
| WorkerFreeList<3> | 528 | 340 | 1208 | 520 | 1752 |
| Indexed | 512 | 476 | 1464 | 1192 | 1992 |
| Bitmap | 512 | 348 | 1208 | 472 | 952 |
| HierarchicalBitmap | 512 | 356 | 1224 | 568 | 984 |

```sh
cargo +stable test --release --locked -p effect-stm-host --test segmented policy_storage -- --nocapture
```

## 空き不足からの拡張と再投入

### 自動拡張

上の `items` で、1区画目のノードを使い切った後に次の呼出しを試せる。
`run_with_growth` は束縛済みの呼出しを受け取る。公開されたエラーや報告を引数にしない。
コンテナの区画版でも同じ関数を使える。

```rust
use effect_stm::alloc::{GrowthPolicy, GrowthStatus, Manager, run_with_growth};

let mut manager = Manager::<Tl2>::new(policy).unwrap();
let growth = GrowthPolicy { max_additions: 1, max_resubmissions: 1 };
let run = run_with_growth(push(), &mut cx, policy, &mut manager, growth);
assert!(matches!(run.status, GrowthStatus::Complete));
assert_eq!(run.user.result, Ok(1));
assert_eq!((run.additions, run.resubmissions), (1, 1));
assert_eq!((run.user_counts.attempts, run.management_counts.attempts), (2, 2));
```

`user` は利用者の最終要求の報告。`Complete` は空き不足以外で利用者要求が終了したことを示す。
中止や予算切れも含むため `user.result` を必ず確認する。実際の確保が失敗して試行を中止すると、
次の要求を再投入できる場合に限り同じ所有者で空きを再確認する。空きが戻っていれば追加せず再投入する。

| `GrowthStatus` | 停止理由と保持する権利 |
|---|---|
| `ResubmissionLimit` | 再投入枠がないため予約しない |
| `AdditionLimit` | 空きの再確認でも不足し、追加枠がないため予約しない |
| `Reserve(error)` | 予約を取得できなかった。別ワーカーの予約、区画数、共有予算などを区別する |
| `Prepare(cancel)` | 取引外の準備に失敗した。`cancel.cause` と `cancel.result` を確認し、取消し失敗時は `failure.pending` を保持する |
| `Publish(failure)` | 公開に失敗した。`failure.prepared` で同じ実体の再公開または取消しを行う |

前の例は単独実行の成功経路だけを検査する。運用では未完了の権利を破棄しない。
公開後の利用者要求が失敗しても公開済み区画は残る。利用者取引内の変更は残らない。

再投入上限 U、追加上限 G、利用者の試行上限 A、管理要求の試行上限 H とすると、
利用者は最大 A × (1 + U) 試行、予約判定は最大 U 件、追加は最大 min(G, U) 区画。
予約1件の後に公開か取消しを最大1件実行するため、管理要求は合計で最大 2 × H × U 試行。
`user_counts` と `management_counts` は各合計を `u128` の `attempts` と `conflicts` に分けて数える。
通常の `run` で追加の管理ログや再投入のための領域は確保しない。
[公開 API の試験](../stm-conformance/tests/growth.rs)と
[管理処理の失敗注入](../stm-alloc/src/pool/growth/tests/automatic.rs)で確認している。

### 手動の予約と再投入

通常要求が返した `PoolExhausted` をそのまま同じ所有者の
`db.management().reserve(error, &mut manager)` に渡す。空き数やエラーをアプリで合成しない。
別ストア、不足以外、必要数0、最大容量を超える必要数を `reserve` に渡すと0試行で終了する。
従来の `Manager<B>` は `SizedManager<B,12,10>` の別名で、`FreeList` の拡張の全段階に使える。
末尾の回収には [`TrimManager`](#空の末尾区画の回収) を別に用意する。
`SizedManager::new` は命令予算32以上を要求する。予約と公開はそれぞれ試行前に
`growth_bounds()` の全項目を確認し、容量不足なら `ReadFull`、`WriteFull`、`Budget` を
`GrowthError::Stm` で返す。公開前の拒否も `Prepared` を返す。取消しとその再開は
読取5・書込3を要求し、不足時は取消し専用の権利を返す。いずれも事前拒否は0試行。

各要求は初回の開始を含め、競合のときだけ同じ入力で再試行する。
管理の `GrowthReport` と `CancelReport` も要求ごとに `attempts` と `conflicts` を持つ。
[手動の予約と再投入の実行例](../stm-conformance/tests/containers.rs)も参照。

1. `Ok(None)` は既に空きが足りている。先行する解放があれば、他の予約があっても
   再投入できる。不足が続く場合は既存予約、区画数、予算、予約世代の順に検査する。
   `InProgress`、`Capacity`、`ByteBudget`、`EpochExhausted` を区別する。
2. `Ok(Some(right))` の所有者だけが `prepare` できる。予約の所属、次の ID、
   周回しない世代が権利に含まれる。全ロックを解放した状態で
   `try_reserve_exact` を区画実体に1回、初回公開なら世代履歴にも1回呼ぶ。
   再追加では既存履歴から最大32語ずつスタックへコピーし、履歴ロックを解いてから各状態を復元する。
   ノードのフィールド・空き管理・方式固有のメタデータは初期化し直す。どちらの確保失敗も
   `CancelCause::Allocation`、履歴の異常などは `CancelCause::Initialization` に理由を残す。
   途中まで確保した領域をすべて解放してから、自動で取消し要求を1件開始する。
   初期化前に中止する場合は `right.cancel(&mut manager)` を使う。
3. `publish` は管理ロックを1回だけ試し、空き枠に実体を仮置きして STM を開始する。
   所属、予約 ID、世代、予算を照合し、不一致は `Mismatch` などのエラーになる。
   リストは追加番号を持つ所属ごとに、新しい末尾を現在の先頭へつなぐ。
   `Indexed` は現在の F から L 個の未使用欄を確認し、追加番号を降順に置く。
   ビットマップは各段で追加範囲に重なるビットを立てる。既存の区画にある部分語も含め、
   空き管理、F、K、表世代、予算、予約解除を一括コミットする。
   これが公開時点である。初回なら管理ロック保持中に履歴を所有者に移し、最大公開数を増やす。最後に公開語を切り替える。
   開始失敗を含め失敗時は仮置きを回収してから排他を解く。初回用の履歴も同じ権利に残る。
4. 公開の競合上限では `failure.error` が `GrowthError::Stm(Error::RetryLimit { last })` となる。
   次の独立した要求で `failure.prepared.publish(&mut manager)` を呼べば同じ実体を使える。
   断念時は `failure.prepared.cancel(&mut manager)` を呼ぶ。明示取消しでも公開断念でも、
   未公開メモリを取引外で一度だけ解放してから取消し要求を開始する。
5. `CancelReport.cause` は確保・初期化失敗、明示取消し、直近の公開失敗を区別する。
   `result` が `Err(failure)` なら `failure.error` が取消しの失敗理由で、
   予算は予約されたままである。`failure.pending` は取消し専用で、競合上限なら
   `failure.pending.resume(&mut manager)` で別要求として再開できる。
   再開や再投入にもアプリで上限を設ける。

**追加専用版からの移行**　共有予算を固定値で指定していた場合は、世代履歴を含む
[`budget_for` または `budget_for_state`](#世代履歴と共有予算) で計算し直す。
エラーを網羅的に `match` している場合は、回収用の作業配列を確保できなかったときの
`GrowthError::Allocation` と、再追加の初期化に失敗したときの
`CancelCause::Initialization(error)` を扱う分岐を追加する。後者では原因の `error` と
取消しの成否を両方確認し、取消しが未完なら `failure.pending` を保持する。

### 停止時の責務

予約の所有者が停止すると他の利用者は拡張できない。所有者の再開まで権利を保管する。
権利の破棄では取引を実行せず、予約も自動で戻らない。強制終了からの自動復旧は保証しない。
DCTL・DCOTL の `Stm(Error::WriterIdExhausted)` では、発行済みの作業領域を持つ
`Manager` に切り替え、元の権利で公開または取消しだけを再開する。
[ID 枯渇だけなら退避しない](../../docs/user/advanced/rebase.md#dctldcotl-の書き手-id-枯渇への移行)。
管理中の `Stm(Error::VersionExhausted)` や `Poisoned` では更新を停止する。
全利用者を停止し、未完了の権利を退避してから[保守](#区画版の排他保守と再開)を行う。
破損した表では値を信頼せずストアを破棄する。

### 管理操作の上限

拡張の管理本体は [program.rs](../stm-alloc/src/pool/growth/program.rs) 内の3つの固定操作だけを許す。
各セル読書き、定数時間の条件検査（検査付き演算を含む）、分岐、成功終了を各1命令とする。
最長経路の読書きはすべて各ログ内で異なる宛先を使う。一般 DSL の TIR と管理命令は別に数える。
次の表は `FreeList` で、予約・取消しの経路は他方式にも共通。

| 管理要求 | 最長命令数 | 読取上限 | 書込上限 | 開始・各読書き・コミット直前の注入箇所 |
|---|---:|---:|---:|---:|
| 予約 | 23 | 10 | 4 | 16 |
| 公開 | 32 | 12 | 10 | 24 |
| 取消し | 15 | 5 | 3 | 10 |

追加4方式で `growth_bounds()` が返す上限は読取 12+Z、書込 10+2Z、命令 32+8Z+4(h+1)。
h は `Bitmap` が1、階層版が段数（最大7）、それ以外は0。公開時に訪問する対象と Z は次のとおり。

| 方式 | 公開時の更新対象 | Z |
|---|---|---:|
| `WorkerFreeList<J>` | 新しい番号を持つリストの先頭と新しい末尾のリンク | min(J,L) |
| `Indexed` | 公開時の添字 F から F+L−1 まで。既存区画も含む | L |
| ビットマップ2方式 | 各段で追加番号の範囲に重なる語。境界の部分語を含む | Σ(⌈L/Td⌉+1) |

管理ロックの取得は1試行につき最大1回。公開時の保持は仮置きから STM の後始末と失敗時の回収まで。
確保・全初期化・解放は含めない。管理本体はログ操作を除き `FreeList` で O(1)、
追加4方式で O(1+Z)。階層版のアドレス計算は語ごとに高々7段を処理する。
本体の追加領域は O(1)。管理ロック保持中のログ探索は O(r(R+W)+wW)、
さらに上記のバックエンド別 CAS、整列、検証と書戻し先確定の費用がかかる。
r,w は実際の読書き回数、R,W は管理作業領域の容量。1要求では初回を含む最大試行数を掛ける。
操作全体では利用者と管理の各要求を足し、準備した区画ごとに M = Mₛ セルの
O(M) 初期化とアロケータ固有の確保・解放時間を加える。

世代履歴の初期化・復元 O(L) は上記の O(M) に含む。確保前にも共有予算に予約分を含める。
ワーカー P 人が各1個の管理領域を持つ場合は `P × size_of::<SizedManager<B,R,W>>()` に
通常 DSL の作業領域、入力、権利、試行中の一時変数・スタックを別に加える。
実体の移転では `Vec` の記述子だけを移す。アロケータの間接費・余分な確保と
停止後の回収時の固定部 N セルは別枠である。以上は実装からの上限であり実測時間を示さない。

[管理試験](../stm-alloc/src/pool/growth/tests.rs) は全8方式で上表の全箇所に競合と単発の失敗を注入する。
[追加4方式の試験](../stm-alloc/src/pool/growth/tests/policies.rs) では L=17 で全7バックエンドの
公開の開始・各読書き・コミット直前に競合と版枯渇を注入する。
`WorkerFreeList<3>`、`Indexed`、`Bitmap`、階層版の順で1方式あたりの箇所数は30、56、26、28、
この入力の命令数は46、100、41、46。事前検査とは別に実際の命令数ちょうどと1不足を検査する。
準備直後の未公開全セルを期待値と照合し、各公開失敗と命令不足の直後にも、同じアドレス・予約・
セル内容を再試行前に確認する。版を持つ6方式では未公開メタデータの初期状態も検査する。
公開部の静止時の観測で読取競合を1回だけ許すのは DCTL・DCOTL の通常型と診断型に限る。
3段の親子境界、準備中の解放、短い区画と異なる所属、管理作業領域の変更、診断6型の保守も調べる。
版枯渇の注入は戻り値を模擬し、実際のカウンタを飽和させない。確保失敗では
表現不能な容量を要求して `try_reserve_exact` のエラーを通す。
2者の競合試験では予約の最終書込み後で一方を止め、他方を実行してから再開する。
後発の管理要求はバックエンドに入る前に管理ロックの取得で競合する。

```sh
cargo +stable test --locked -p effect-stm-host -p effect-stm-alloc
cargo +stable test --locked -p stm-conformance --test segmented
cargo +stable test --release --locked -p effect-stm-host -p effect-stm-alloc
cargo +stable test --release --locked -p stm-conformance --test segmented
```

## 空の末尾区画の回収

`try_trim` は1要求で末尾1区画だけを対象にする。通常の `free` は区画を解放しない。
例では `hierarchical-bitmap` を有効にし、最初に完全に空の予備を1区画残し、次に予備も回収する。

```rust
use effect_stm::{Policy, stm_module};
use effect_stm::backends::Tl2;
use effect_stm::alloc::{Spare, TrimOutcome, segmented};

stm_module! {
    pub mod heap {
        pub layout Bits { nodes: SegmentedPool<2, 17, u32, HierarchicalBitmap> }
        pub transaction take(p: SegmentedPool<2, 17, u32>) -> u32 {
            let a = alloc(p);
            read(p[a])
        }
    }
}

let db = heap::Stm::<Tl2>::with_layout(segmented(
    heap::Bits::new().initial_segments(2).byte_budget(4096)
)).unwrap();
let mgmt = db.management();
let need = mgmt.trim_bounds(2).unwrap();
let policy = Policy::max_attempts(1).unwrap().with_instruction_budget(need.instructions);
let mut cx = mgmt.trim_manager::<64, 16>(policy, 2).unwrap();
assert!(matches!(mgmt.try_trim(&mut cx, Spare::KeepOne).result,
                 Ok(TrimOutcome::Removed { id: 1, .. })));
assert_eq!(mgmt.try_trim(&mut cx, Spare::KeepOne).result, Ok(TrimOutcome::KeptSpare));
assert!(matches!(mgmt.try_trim(&mut cx, Spare::None).result,
                 Ok(TrimOutcome::Removed { id: 0, .. })));
assert_eq!(mgmt.try_trim(&mut cx, Spare::None).result, Ok(TrimOutcome::Empty));
let info = mgmt.storage_info().unwrap();
assert_eq!((info.published, info.high_water, info.retiring_bytes), (0, 2, 0));
```

- 公開数 K が0なら `Empty`、末尾に利用中のノードがあれば `InUse`。
  `KeepOne` で他に完全に空の区画がない場合は `KeptSpare`。空きが複数区画に散在していても
  予備と数えない。これらの結果は読取専用コミットで確定する。
- 1試行につき管理用の `try_lock` は1回。他の管理操作と競合した場合は `Conflict(Begin)`、
  上限に達すれば `Stm(Error::RetryLimit { last })`。`GrowthReport` の `attempts` は
  最初の表取得から数え、`conflicts` は競合回数を示す。競合だけを再試行する。
  予約中・退役中は `InProgress`、検査で見つけた不整合は `Mismatch`、毒化は `Poisoned`。
  いずれの失敗でも実体・履歴・予算を維持する。競合や版の予約によるバックエンド内部の変化はあり得る。
- 撤去する番号を空き情報から外し、F、K、表世代、使用額を一括コミットする。
  世代履歴 L 件を保存して公開語を切り替え、旧 K に利用者がいなければ実体を取り外す。
  ロックを解いて実体を解放し、`Removed { id, bytes }` を返す。
- 旧表が残る場合は `Retired { id, bytes }` を返す。管理側が別途 `db.try_reclaim()` を呼ぶ。
  保持中・解放中・他の管理操作との競合は `Err(GrowthError::InProgress)`、
  解放成功は `Ok(Some(TrimOutcome::Removed { .. }))`、退役なしは `Ok(None)`。
  自動再試行や待機を行わない。利用者が停止したままなら解放完了時間に上限はない。
- 解放完了まで残存区画の通常試行は可能で、新規予約と次の回収は拒否する。
  したがって以前のより長い範囲を参照する利用者はおらず、旧 K の計数だけで解放を判断できる。
  登録が遅れた読者は同じ K が再利用されても世代の違いで拒否する。実体の破棄中に異常停止したら管理を再開しない。
- 再追加は前節の `reserve` → `prepare` → `publish` を使う。保存済みの世代 g を空き状態で
  復元し、確保成功時に g+1 とする。世代上限なら `GenerationExhausted` となる。
  回収や保守で世代と予約世代を巻き戻さない。残存番号とアドレスは維持し、他の区画を移動しない。
  旧参照の利用は未公開時には公開範囲、再追加後は利用状態と世代で拒否する。
  `free` 前に入辺を切るのは利用者の取引の責務。回収時に `root`、`tail` が対象を指せば拒否する。
  利用中ノードの全リンクの探索や修復は行わない。

### 世代履歴と共有予算

H を過去の最大公開数とする。`0 ≤ K ≤ H ≤ S` で、未公開の候補は H に含めない。
初期化時に実体と世代履歴の記述子を各 S 件、初期公開された区画ごとに実体と履歴を各1個確保する。
確保要求は計 2+2K 回。履歴は回収後にも保ち、同じ ID の再追加で再利用する。以下の単位はバイト。

| 項目 | 算出式 |
|---|---|
| 固定費 | `size_of::<PoolStore<…>>() + S × (size_of::<Descriptor<B::Cell>>() + size_of::<Vec<u32>>())` |
| 実体 Bₛ | `Mₛ × size_of::<B::Cell>()` |
| 履歴 Gₛ | `4L` |
| 使用済み | 固定費 + K × Bₛ + H × Gₛ |
| 予約済み | 予約なしなら0。初回 K=H なら Bₛ+Gₛ、再追加 K<H なら Bₛ |
| 退役中 | 実体を解放するまで Bₛ。それ以外は0 |

`budget_for_state(H,K,Q)` は予約の有無を `bool` で受け、使用済みと予約済みの合計を返す。
不正な形状、K=S での予約、表現できない額は `None`。`budget_for(K)` は H=K、予約なしの場合。
`storage_info()` は管理ロックの下で K、H、退役中の額を一括取得する。排他中は `InProgress`。
この照会は STM ヘッダの Q を読まない。退役中は必ず予約なしで、使用済みに退役中の額を加える。
予約状態を含めて厳密に合算するには、管理要求を停止して同じ時点の Q を使う。
稼働中に別時点の Q と組み合わせない。退役中でなく Q が不明なら、その時点で予約可能な場合は
Q=true で上限を見積もる。K=S、または予約込みで表現範囲や設定予算を超える場合は Q=false。
この見積もりで今後の空きや再予約を保証することはできない。

### 回収の上限と検査

処理できる最大公開数 kmax を `0..=S` から選ぶ。`trim_bounds(kmax)` は形状・容量が不正、
命令数や作業配列の長さを表現できない場合に `None` を返す。`trim_manager` の構築時は
これらを `GrowthError::Capacity`、読取・書込ログと命令予算の不足を `Stm` の
`ReadFull`、`WriteFull`、`Budget`、ヒープ確保失敗を `GrowthError::Allocation` として返す。
すべて試行前の失敗である。他の構成用の管理領域を渡した場合も、容量が足りなければ
0試行で拒否する。表取得後に K > kmax なら、その1試行で `Capacity` を返す。

X=kmax×L、n=K×L とする。J はリスト数（`FreeList` は1）、h は段数、V=Σ⌈X/Td⌉。
使わない J、h、V は0とする。次の R、W は相異なる宛先の上限である。

| 方式 | R | W | 空き情報の照合と変更 |
|---|---:|---:|---|
| `FreeList` | 14+2X | 5+L | 重複・循環を検査し、連続する除外範囲ごとに直前のリンクまたは先頭を変更 |
| `WorkerFreeList<J>` | 13+J+2X | 5+L | 全リストで番号の所属も検査。各リストの残存順を維持 |
| `Indexed` | 14+2X | 5+X | 有効 F 件の重複と未使用欄の0を確認。残存番号を元の順に詰めて余りを0に戻す |
| `Bitmap` | 14+X+V | 6 | 全有効語のビットを照合し残存する境界語を更新 |
| `HierarchicalBitmap` | 14+X+V | 5+h | 親から子へ照合し各段の境界語を更新。範囲全体が残る子のビットを保ち、一部が残る子だけ最後の空き番号で判定 |

共通5書込は F、K、表世代、使用額2語。全 n 状態と公開区画の長さを調べる。命令上限は
`66 + 32X + 8J + 160V + 8h`。定数部に加え、状態・リスト・配列の各項の検査と更新、
ビットマップの各ビットと子の再読も含む。1試行の走査量はログを除き O(1+n+J+V)。
管理ロック保持中に検査、STM の確定または中止、成功時の世代保存 O(L) と取り外し O(1) を行う。
実行命令 I、読取 r 回、書込 w 回なら本体は O(I+r(R+W)+wW)。
J、V が O(X) でログをこの表に合わせると最悪 O(X²) に達する。
さらに[バックエンド別の CAS、整列、検証とスタック](#計算量とメモリの上限)の式を
この R、W で適用する。1要求では初回を含む上限 A 回分と、成功時に1回の解放時間を見込む。
アロケータやスケジューラの待ち時間、標準ライブラリ内部の CAS 回数は含まない。

管理ワーカーごとに `size_of::<TrimManager<B,R,W>>()` と作業配列 4X バイトを用意する。
構築時に X>0 なら1回確保し O(X) で初期化する。試行中のヒープ確保は0回。
大きな R、W では管理用の固定配列の初期化と移動、コミットの一時配列も含めてスタックを確保する。

[障害注入](../stm-alloc/src/pool/growth/program/trim/checks.rs)では全7バックエンドで、L=17、K=2 の回収を検査する。
上表の順に各90、94、106、58、62箇所で単発の版枯渇と連続2回の競合を注入する。
実際の TL2 の版枯渇、復元時の世代上限、退役中の再入と並行試行も別に調べる。
階層版では K=8、L=1024 で先頭7区画の状態と葉を意図的に不一致にする。
公称上限 R=8471、W=8、命令数304634 で `Mismatch` を返し、修復後は同じ管理領域で回収できることを確認する。
[診断型の検査](../stm-alloc/src/pool/growth/tests/policies.rs)では6方式と全5種類の空き管理で、
管理ロックの競合時、成功時、保守後の再利用時の CAS 計数を確認する。
`effect-stm-host` の `test-hooks` 機能は照合専用で、`segment_address` は公開区画の先頭アドレス、
`saved_generation` は最後に退避した世代（初回は0）を返す。いずれも取得できなければ
`None` を返す。公開中の現在の世代の読取りや、アドレスによるセルへのアクセスには使えない。

```sh
cargo +stable test --locked -p effect-stm-alloc --lib growth::program::trim
cargo +stable test --release --locked -p effect-stm-alloc --lib growth::program::trim
```

## 区画版の排他保守と再開

5種類の空き管理を使える `PoolStore` の TL2・NOrec・DCTL・DCOTL・2PLSF・Multiverse では
通常型と診断型のどちらでも
`rebase(&mut self)` を呼べる。上限前の保守にも使える。Global Lock には版の保守はない。
[固定長用 API](../stm-backends/guide.md#固定長-tl2-の排他保守)を区画ストアの固定部に
単独で使ってはならない。固定部は非公開で、低水準の `Store` にも保守 API はない。

1. 新規受付を止め、読者、再試行中の要求、確保・初期化、管理要求をすべて終える。
   `VersionExhausted` はその要求の終了を意味する。公開失敗時は `publish` が
   仮置きを回収して排他を解き、同じ実体と権利を返す。
2. 予約を持つワーカーは下表の権利を `park()` で元の所有者に戻す。
   成功すれば借用が終わる。保管欄の使用中、毒化、所属違いなどで失敗したときは
   `Err(right)` に元の権利が残る。権利を保持して運用を停止し、原因を調べる。
   保管欄は1件で他の所有者を指定できない。権利を捨てても自動取消しは実行されない。
3. ガードとハンドルの借用をすべて解き、ワーカーを合流させる。所有者が
   退役分を `try_reclaim` で解放してから `db.rebase()` を呼ぶ。
   保守と再開では管理ロックを1回試し、空表と全 S 枠の利用者数、各実体の借用を調べる。
   各枠で可変借用を1回試すため、公開区画がなくても最大 S 回の CAS が加わる。
   忘却された旧ガードでも `Locked` で拒否する。固定部の管理情報、表の所属・公開範囲・世代、
   各実体と履歴の長さ、K と H、予算、予約と保留状態、初回公開用の履歴の有無・初期値を照合する。
   退役中を拒否し、方式別の検査も完了してから変更する。
   `Locked`、`Registered`、`Poisoned`、`Mismatch` の場合は値・版・保留状態・所有権を維持したまま停止する。
   失われた予約権を復元したり、破損や強制終了を修復したりする API ではない。
4. 保守成功後、同じ所有者の `db.resume_growth()` が所属、ID、予約世代、処理段階を
   再確認し、保管した権利を一度だけ返す。保守前に保留中の権利を取り出すと
   `NotRebased` となる。照合失敗時にも保管欄は変わらない。下表の管理処理を終えるまで
   アプリが通常の受付を停止しておく。保留完了後に再共有し、ハンドルを取得し直して
   再び `bind` する。通常の `Context` と管理用の `Manager` を再利用できる。

| 停止時の状態 | 退避する権利 | 再開時の処理 |
|---|---|---|
| 回収で版が枯渇 | なし | 保守後に新しい回収要求として再実行 |
| 予約のコミット前に枯渇 | なし。元の空き不足結果を保存 | `Ok(None)`。元の結果で改めて `reserve` し、必要数と空きを再確認 |
| 予約後、初期化前 | `reservation.park()` | `Resumed::Reserved` で初回の `prepare` または取消し |
| 初期化済み、公開未完了 | `prepared.park()` または `failure.prepared.park()` | `Resumed::Prepared` の同じ実体を `publish`。再確保しない |
| 確保失敗、明示取消し、公開断念後に取消しが失敗 | `failure.pending.park()` | `Resumed::Cancel` の `resume` で取消しだけを実行。元の原因を保持 |

`park`、`rebase`、`resume_growth` は取引を開始しない。再開した各管理要求と元の操作の
再投入はそれぞれ独立した要求で、初回を含む試行上限を適用する。自動再試行は競合だけに限る。
再失敗でも返された段階の権利を保持する。再保守が必要ならその権利を再び `park` する。
アプリは再保守や再投入の回数も制限する。

[コンテナでの退避と再開](../stm-conformance/tests/containers.rs)では
`parked_growth_and_values_survive_maintenance` が、退避した実体で取消しと公開の両方を検査する。
`Tl2` は既定で64ビット版を使う。32ビット版を使う場合はアプリで `effect-stm` の `tl2` と `version32` を指定し、
`use effect_stm::backends::Tl232 as Tl2;` に変更する。所有者、管理要求、各ワーカーの
`Context` で型をそろえ、共有予算も方式ごとに再計算する。

### 保守費用と確認方法

保守と再取得は区画表 S 件、履歴の記述子 H 件と、準備済みなら新規履歴 L 語の初期値も確認する。
過去に退避した世代は退避時と復元時に検査し、保守では変更しない。固定部 N セル、公開 K 区画、1区画 M セル、
予約 Q 件（0か1）なら TL2 は O(1 + N + S + H + (K + Q)M)。固定部と全公開区画のロック解放、
準備済みの未公開区画のロック語がすべて0であることを確認する。
共通時計と固定部・全公開区画のロック語だけを0に戻す。NOrec は表の検査を含め
O(1 + S + H + QL)、ワーカー別リストでは O(1 + S + H + QL + J) で、共通の偶数シーケンス番号を1回だけ0に戻す。ノードやリンクの全走査は行わない。

DCTL・DCOTL、2PLSF、Multiverse は検査込みで O(1 + N + S + H + (K + Q)M)。
DCTL・DCOTL は時計を1、版と書き手を0に戻し、発行済み ID と共有 ID 発行器を保つ。
2PLSF は参加枠、通知32枠、全ロックの解放を確認し、順位の時計を1に戻す。
Multiverse は偶数と登録8枠の空きを確認し、シーケンス番号と全開始版を2に戻し、各旧版2枠を消す。
準備済みの実体は初期状態の検査だけを行う。[保守契約と停止手順](../../docs/user/advanced/rebase.md)を参照。

全方式で保守の追加作業領域とスタックは O(1)。共通14語に加え、ワーカー別の先頭は
1語ずつ所属と上限を確認する。空き数0と全先頭が0であることの一致も調べる。
配列とビットマップでは共通の先頭語が0であることを確認する。空き情報の再構築は行わない。
保守中のヒープ確保、区画実体のコピーは0回。退避は O(1)、再取得は区画表と先頭の検査を含め O(1+S+H+QL)、ワーカー別ではさらに O(J)。
実体は最初の予約予算で数える。保管用のロックを通常試行や管理取引では取得しない。
ログ探索、再検証、CAS、保持時間と1要求の試行上限は上記の見積もりから変わらない。
停止・合流の待ち時間には進行の仮定が必要で、保守や再開後の管理要求の時間とは分けて扱う。

**バイト予算は更新時に再計算する。** 保存履歴と所有者、表の記述子のサイズを
[世代履歴と共有予算](#世代履歴と共有予算)に含めた。実際のサイズはビルド環境に依存する。
初期区画と予約予定の区画も含めて `budget_for` を確認する。

[保守試験](../stm-alloc/src/pool/growth/maintenance/tests.rs)では初期化直後のストアだけを上限付近に設定し、
予約・公開・取消しで枯渇と再開を調べる。2PLSF は3操作とも読者と競合させて実際に順位を枯渇させる。
固定部・全区画の値と方式別の管理語、アドレス、権利、予算を照合する。
[型付きリストの試験](../stm-conformance/tests/seglist.rs)では保守を挟む2区画の更新と中止、
世代の違う古い参照の拒否を調べる。型・借用の拒否例は [visibility](../stm-conformance/tests/visibility/rebase.rs) にある。

```sh
cargo +stable test --locked -p effect-stm-host -p effect-stm-alloc
cargo +stable test --release --locked -p effect-stm-host -p effect-stm-alloc
cargo +stable test --release --locked -p effect-stm-alloc --lib owner_space -- --nocapture
cargo +stable test --locked -p stm-conformance --test seglist --test segmented --test rebase
cargo +stable test --release --locked -p stm-conformance --test seglist --test segmented --test rebase
cargo +stable test --locked -p stm-conformance --test visibility rebase -- --nocapture
```
