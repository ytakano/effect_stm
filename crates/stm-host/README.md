# 区画を所有するホスト側ストア

`Store<B, N, S>` は固定部を N セル、区画表を最大 S 件持つ。
`try_new([10], 2, &[&[20, 30], &[40, 50]])` で固定部1セル、各2セルの区画を2件初期化する。
S が3なら未公開の3件目には表の記述子だけを予約する。ノードやセル別の管理語は確保しない。
実行例は [segmented.rs](tests/segmented.rs) の `commit_abort_reuse` にある。

- Global Lock、TL2、NOrec、DCTL、DCOTL、2PLSF、Multiverse が使える。
  Global Lock 以外は診断型と排他保守にも対応する。32ビット版、`SeqCst` の追加専用ストアである。
  ホストの通常依存は `stm` と `stm-spi` で、方式の feature はアプリ側で選ぶ。
- この API は検証済みコードから使う低水準 SPI。通常ハンドルはストアを借用する。
  `fixed(index)` と `segment(id, offset)` で論理範囲を確認し、同じストアの `bind` で
  所属を確認する。変換した番号はそのストアだけで使い、一般の入力として受け取らない。
  区画の番号は `N + id × width + offset`。未公開枠への読書きは試行内で拒否する。
- `SegmentedStore::begin` は共有、管理用の `begin_exclusive` は排他を1回試み、
  取得後に同じ固定部を使って STM を開始する。使用中は `Conflict(Begin)`。
  `Poisoned` なら処理を停止する。失敗した本体は `abort` し、成功した本体だけを
  `commit` する。途中でガードを破棄した場合も STM、区画表の順で解放する。
  確保や I/O を再実行する本体に含めない。
- 外部で区画を供給する実装は `SegmentGuard` の契約を守る。同じセルを別の番号や
  別の固定部に結び付けない。ガード保持中は番号からセルへの対応を変更しない。
  実体を移動・解放せず、読書きはバックエンドに限定する。区画表の同期だけで
  複数セルの整合性を保証することはできない。

## 計算量とメモリの上限

以下はソース上の見積もり。公開区画数を K、区画のセル数を M、ワーカー数を P とする。
初期化では固定部 N セル、区画表 S 件分の記述子、K × M セルを保持する。
記述子と区画には `Vec::try_reserve_exact` で必要容量を要求し、アロケータの余分な確保や管理費は別に扱う。
初期化のセル処理は O(N + K × M)。ストア識別子の発行では競合により
`try_update` が再試行し得る。発行は初期化時のみで周回させない。

試行は表の取得を1回試し、各スロットを O(1) で解決する。ロック内部の CAS 回数は
ライブラリに依存する。表の借用は STM 開始から後始末まで続く。試行中のヒープ確保はない。
命令数 I、読取 r 回、書込 w 回、ログ容量 R・W なら本体とログ操作は O(I + r(R+W) + wW)。
更新コミット時、区画版は参照 W 個の一時配列を用いて、最初の書戻し前に全宛先を解決する。
2PLSF はさらに読取ビット解除先 R 個を保持する。使用長にかかわらず容量分の初期化・移動を見込む。
固定長版はこの配列を持たない。P 個の `Scratch<R,W>` に加え、区画版のガードと一時領域には
2PLSF で O(P × (1+R+W))、他方式で O(P × (1+W)) を見込む。実際のスタック量は
コンパイラによるコピーにも依存する。書込の整列がある方式の整列用スタックは O(log(W+2))。

- Global Lock は開始 CAS が最大1回で、O(W) の準備と書戻しを含め試行全体をロックする。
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
  登録読者は表の共有借用を保持するため、その読者の終了前に新区画は公開されない。

1要求の上限は初回を含む試行上限を掛けたもの。競合だけを再試行する。
この低水準 API 自体は1試行単位であり、DSL 実行器の再試行は含まない。

## 型付きリストのメモリ費用

[型付きリスト](../stm-workloads/src/seglist.rs) の `PoolStore<B,13,2,1,1,Record>` を
x86_64 Linux、Stable Rust 1.99.1 の release で調べた。固定部13セル、最大2区画、
1区画は状態、値2語、リンクの計4セル。表は `size_of` によるバイト数である。
所有者には固定部と保留欄が含まれ、H(2) は所有者に区画表の記述子2個（計48バイト）を加えた値。
共有予算の合計は H(2) + 2 × 区画で、公開2区画でも公開1区画と予約1件でも同額になる。

| 方式 | セル | 所有者 | H(2) | 区画 | 合計 | 利用者 Scratch | 管理 Scratch | Manager |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Global Lock | 4 | 200 | 248 | 16 | 280 | 384 | 336 | 344 |
| TL2 | 8 | 256 | 304 | 32 | 368 | 384 / 408 | 336 / 360 | 344 / 368 |
| NOrec | 4 | 200 | 248 | 16 | 280 | 384 / 408 | 336 / 360 | 344 / 368 |
| DCTL・DCOTL | 12 | 304 | 352 | 48 | 448 | 576 / 600 | 504 / 528 | 512 / 536 |
| 2PLSF | 12 | 440 | 488 | 48 | 584 | 384 / 408 | 336 / 360 | 344 / 368 |
| Multiverse | 32 | 600 | 648 | 128 | 904 | 552 / 576 | 488 / 512 | 496 / 520 |

右3列の対は通常型 / 診断型。Global Lock は通常型のみ。共有側のサイズは両型で共通。
`align_of` はセルが4、所有者・両 Scratch・Manager が8バイトだった。
利用者は `Scratch<13,10>`、管理は `Scratch<11,9>`。管理用 Scratch は `Manager` に含まれるため、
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
cargo +stable test --locked -p stm-host
cargo +stable test --locked -p stm-spi -p stm-backends --all-features
cargo +stable test --locked -p stm-conformance --test backend
```

## 区画版の DSL

アプリで `stm` の `macros` と `free-list`、`stm-backends` の利用方式を有効にする。
`SegmentedPool<S,L,D,T>` は1ストア1個で、管理方式は `FreeList` に限る。
下の例では初期区画が1個、最大2個、各区画に1ノード、各ノードに1リンクを持つ。

```rust
use stm::{Policy, PoolOwner, SegmentedError, stm_module};
use stm_backends::Tl2;
use stm_host::PoolStore;

stm_module! {
    pub mod items {
        pub struct Item { active: bool, key: u64 }

        pub transaction push(p: SegmentedPool<2,1,1,Item>, x: Item) -> u32 {
            let q = alloc(p);
            write(p[q].value, x);
            write(p[q].link[0], read(p.root));
            write(p.root, q);
            1
        }
    }
}

let db = PoolStore::<Tl2,13,2,1,1,items::Item>::try_new([0;13],1,4096).unwrap();
let mut cx = items::Context::<Tl2,16,16>::new();
let policy = Policy::max_attempts(3).unwrap();
let item = items::Item { active: true, key: 42 };
let push = || items::push::bind(&db,db.pool(),item).unwrap();
assert_eq!(push().run(&mut cx,policy).result, Ok(1));
let second = push().run(&mut cx,policy);
assert_eq!(second.result,
    Err(SegmentedError::PoolExhausted { owner: db.owner_id(), required: 1 }));
```

`PoolStore<B,N,S,L,D,T>` の T は省略すると `u32`。Rust 側の予約型は
`stm::SegmentedPool<S,L,D,stm::FreeList,T>` である。
`S,L > 0`、`S × L < 2³¹`、`D = 1, 2` を要求する。
固定部 N セルの末尾13セルを管理用に初期化し、それより前に通常の
`Var`、`Array`、スカラー `Arena` を割り当てられる。ストアの所有者は移動後も変わらない
ID を初期化時に一度発行する。通常ハンドルはストアを借用し、`bind` は所属を確認して ID を保存する。
アプリから低水準 SPI を使って管理セルやノードへ直接書き込んではならない。

| ヘッダ内の位置 | 内容 |
|---|---|
| 0, 1 | root, tail の世代付き参照 |
| 2, 3, 4 | 空き先頭の番号、空き数 F、公開区画数 K |
| 5, 6 | 予約した ID + 1（未予約は0）、予約世代 |
| 7–8, 9–10, 11–12 | 使用済み、予約済み、上限のバイト数。各64ビットで下位語が先 |

予算には `size_of::<PoolStore>()`、S 件分の表記述子、公開済み区画の
`K × L × (1+C+D) × size_of::<B::Cell>()` を算入する。C は値のセル数。
固定部の直後から番号順に状態、値、リンクを格納する。各区画を初期化する費用は O(L × (1+C+D))。
番号は 1 から始め、区画が増えても参照の下位 `floor(log₂(S × L))+1` ビットを使う。
通常操作は公開数を扱う検査と、確保・解放時に空き数を扱う操作を定数個追加する。
各操作の上限は生成された `K`（命令数）、`READ_BOUND`、`WRITE_BOUND` で確認できる。
空き不足の要求を再試行しない。必要数はその試行の最初の空き数に1を加えた値で、
最初の操作が解放でも、変更前の個数を用いる。通常の `retry()` や偽の `check` は
`SegmentedError::Stm(stm::Error::WouldBlock)` を返す。

ホストの実区画を全7方式で検査する。[差分試験](../stm-conformance/tests/differential/segmented.rs)では
連続配列の検査に加え、型付きリストの `push`、`pop`、`replace_pair`、`sum` を7方式の
固定部13語と各4語の実区画で実行する。物理区画数は破損させたヘッダと独立に決める。
各入力で予算0〜命令上限+1を通し、上限予算では開始・各読書き・コミット直前に
個別に競合を注入する。試行上限1と2で履歴、終了理由、結果、試行・競合数、全語を参照実行と照合する。
この注入は SPI 境界で行う。方式内部の競合は [ホスト試験](tests/segmented.rs)と
[並行履歴](../stm-conformance/README.md#区画をまたぐ型付きリスト)で別に検査する。

DCTL・DCOTL では別 ID による同時刻の更新直後、読取りで実際に1回競合し得る。
例えば管理用の `Manager` と利用者の `Context` が異なる場合、公開直後の利用者が
新しい公開数を読む最初の試行で競合し、上限1なら `RetryLimit` で終わる。
静止状態の全語検査用に別の作業領域を使う場合も、その最初の読取競合が時計を進める。
その際は試行を中止して1度だけ最初から読み直す。検査用の試行を対象要求に加算しない。

```sh
cargo +stable test --locked -p stm-ir -p stm-compiler --test segmented
cargo +stable test --locked -p stm-conformance --test segmented
cargo +stable test --locked -p stm-conformance --test differential segmented::
cargo +stable test --release --locked -p stm-conformance --test segmented
cargo +stable test --release --locked -p stm-conformance --test differential segmented::
```

固定長 Pool と区画版が別の取引にあるモジュールを複数方式で生成した場合は、
同じ選択を `stm_compiler::compile_variants(tokens, &[FreeList, Bitmap])` に渡して再構築する。
ここでの管理方式は `stm_ir::PoolPolicy` の値である。戻り値の先頭は最初の方式、
後続のリストは固定長 Pool に対する残りの方式に対応する。区画版には常に
`FreeList` が必要で、`Bitmap` 単独の指定はコンパイル時に拒否される。

## 空き不足からの拡張と再投入

通常要求が返した `PoolExhausted` をそのまま同じ所有者へ渡す。空き数やエラーをアプリで合成しない。
`SegmentedError` は公開された結果型なので、呼出し元がこの規則を守る必要がある。
別ストア、不足以外、必要数0、最大容量を超える必要数を `reserve` に渡すと0試行で終了する。
`Manager::new` で全段階のログ容量を確保し、公開まで通せる命令予算を確認する。

次は上の `items` で、2件目の `push` が空き不足で終わった後に使う例である。
拡張は1区画まで、再投入は1回までとする。各要求は初回の開始を含め3試行まで。
競合のときだけ同じ入力を使い、取得した資源を解放してから再試行する。
管理の `GrowthReport` と `CancelReport` も要求ごとに `attempts` と `conflicts` を持つ。

```rust
use stm_host::{CancelReport, GrowthError, Manager, PublishFailure};

type Items = PoolStore<Tl2, 13, 2, 1, 1, items::Item>;

enum Stop<'a> {
    Reservation(GrowthError),
    Allocation(CancelReport<'a, Items>),
    Publication(PublishFailure<'a, Items>),
}

fn extend_once<'a>(
    db: &'a Items,
    shortage: SegmentedError,
    manager: &mut Manager<Tl2>,
) -> Result<(), Stop<'a>> {
    let request = db.reserve(shortage, manager);
    if let Some(right) = request.result.map_err(Stop::Reservation)? {
        let ready = right.prepare(manager).map_err(Stop::Allocation)?;
        let publication = ready.publish(manager);
        publication.result.map_err(Stop::Publication)?;
    }
    Ok(())
}

let mut manager = Manager::<Tl2>::new(policy).unwrap();
let outcome = match second.result {
    Err(error @ SegmentedError::PoolExhausted { .. }) => {
        extend_once(&db, error, &mut manager)
            .map(|()| push().run(&mut cx, policy))
    }
    _ => Ok(second),
};
match &outcome {
    Ok(report) => assert_eq!(report.result, Ok(1)),
    Err(Stop::Reservation(error)) => panic!("{error:?}"),
    Err(Stop::Allocation(cancel)) => panic!("{cancel:?}"),
    Err(Stop::Publication(failure)) => panic!("{failure:?}"),
}
```

ここで `second` は上の空き不足を確認した呼出しと同じものを使う。最後の検査は
他の利用者がいない試験用である。実運用では `outcome` を照合し、失敗時も権利を保持する。
実行試験は [resubmit と初期0区画からの例](../stm-conformance/tests/segmented.rs) を参照。

1. `Ok(None)` は既に空きが足りている。先行する解放があれば、他の予約があっても
   再投入できる。不足が続く場合は既存予約、区画数、予算、予約世代の順に検査する。
   `InProgress`、`Capacity`、`ByteBudget`、`EpochExhausted` を区別する。
2. `Ok(Some(right))` の所有者だけが `prepare` できる。予約の所属、次の ID、
   周回しない世代が権利に含まれる。全ロックを解放した状態で
   `try_reserve_exact` を1回呼び、値・世代・リンク・方式固有のメタデータを初期化する。
   失敗すれば `CancelCause::Allocation` を記録して自動で取消し要求を1件開始する。
   初期化前に中止する場合は `right.cancel(&mut manager)` を使う。
3. `publish` は区画表を1回だけ排他取得し、空き枠に実体を仮置きして STM を開始する。
   所属、予約 ID、世代、予算を照合し、不一致は `Mismatch` などのエラーになる。
   新区画の末尾を公開時点の空き先頭へつなぎ、先頭、F、K、予算、予約解除を一括コミットする。
   これが公開時点である。開始失敗を含め失敗時は仮置きを回収してから排他を解く。
4. 公開の競合上限では `failure.error` が `GrowthError::Stm(Error::RetryLimit { last })` となる。
   次の独立した要求で `failure.prepared.publish(&mut manager)` を呼べば同じ実体を使える。
   断念時は `failure.prepared.cancel(&mut manager)` を呼ぶ。明示取消しでも公開断念でも、
   未公開メモリを取引外で一度だけ解放してから取消し要求を開始する。
5. `CancelReport.cause` は確保失敗、明示取消し、直近の公開失敗を区別する。
   `result` が `Err(failure)` なら `failure.error` が取消しの失敗理由で、
   予算は予約されたままである。`failure.pending` は取消し専用で、競合上限なら
   `failure.pending.resume(&mut manager)` で別要求として再開できる。
   再開や再投入にもアプリで上限を設ける。

### 停止時の責務

予約の所有者が停止すると他の利用者は拡張できない。所有者の再開まで権利を保管する。
権利の破棄では取引を実行せず、予約も自動で戻らない。強制終了からの自動復旧は保証しない。
管理中の `Stm(Error::VersionExhausted)` や `Poisoned` では更新を停止する。
全利用者を停止し、保持中の未公開メモリを解放し、借用を解いてから
`db.into_values()` でストアを消費できる。戻り値は未完了予約の情報も含む確定済み固定部と、
公開済み区画の論理順の消費イテレータである。破損した表では値を返さずストアを破棄する。

### 管理操作の上限

管理本体は [program.rs](src/pool/growth/program.rs) 内の3つの固定操作だけを許す。
各セル読書き、定数時間の条件検査（検査付き演算を含む）、分岐、成功終了を各1命令とする。
最長経路の読書きはすべて各ログ内で異なる宛先を使う。一般 DSL の TIR と管理命令は別に数える。

| 管理要求 | 最長命令数 | 読取上限 | 書込上限 | 開始・各読書き・コミット直前の注入箇所 |
|---|---:|---:|---:|---:|
| 予約 | 22 | 10 | 4 | 16 |
| 公開 | 29 | 11 | 9 | 22 |
| 取消し | 15 | 5 | 3 | 10 |

1試行では表を1回取得しようとする。STM 内の CAS とログ探索・検証は上記の方式別の式で
R=11、W=9 を使う。排他保持は仮置きから STM の解放と失敗時の回収までで、
実メモリの確保・全初期化・解放を含まない。管理本体の時間と追加作業領域は
N、S、K、M に対して O(1)。1要求はこの費用に初回を含む試行上限を掛ける。
操作全体では利用者の各要求と管理の各要求を足し、実際に準備した区画ごとに
M = L × (1 + C + D) セルの O(M) 初期化と、アロケータ固有の確保・解放時間を加える。

共有予算は初期化時と同じ固定費と、公開数 K に予約数 Q（0か1）を足した
`(K + Q) × M × size_of::<B::Cell>()` から成る。確保前にも予約分を含める。
ワーカー P 人が各1個の管理領域を持つ場合は `P × size_of::<Manager<B>>()` に
通常 DSL の作業領域、入力、権利、試行中の一時変数・スタックを別に加える。
実体の移転では `Vec` の記述子だけを移す。アロケータの間接費・余分な確保と
停止後の回収時の固定部 N セルは別枠である。以上は実装からの上限であり実測時間を示さない。

[管理試験](src/pool/growth/tests.rs) は全7方式で上表の全箇所に競合と単発の失敗を注入する。
版枯渇の注入は戻り値を模擬し、実際のカウンタを飽和させない。確保失敗では
表現不能な容量を要求して `try_reserve_exact` のエラーを通す。
2者の競合試験では予約の最終書込み後で一方を止め、他方を実行してから再開する。
Global Lock は開始時、2PLSF は読者が保持する権利への書込ロック取得時に後発が競合する。
残りの方式では先発がコミット時に競合し、次の試行で予約済みと判定する。

```sh
cargo +stable test --locked -p stm-host
cargo +stable test --locked -p stm-conformance --test segmented
cargo +stable test --release --locked -p stm-host
cargo +stable test --release --locked -p stm-conformance --test segmented
```

## 区画版の排他保守と再開

`FreeList` を使う `PoolStore` の TL2・NOrec・DCTL・DCOTL・2PLSF・Multiverse では
通常型と診断型のどちらでも
`rebase(&mut self)` を呼べる。上限前の保守にも使える。Global Lock には版の保守はない。
[固定長用 API](../stm-backends/README.md#固定長-tl2-の排他保守)を区画ストアの固定部に
単独で使ってはならない。固定部は非公開で、低水準の `Store` にも保守 API はない。

1. 新規受付を止め、読者、再試行中の要求、確保・初期化、管理要求をすべて終える。
   `VersionExhausted` はその要求の終了を意味する。公開失敗時は `publish` が
   仮置きを回収して排他を解き、同じ実体と権利を返す。
2. 予約を持つワーカーは下表の権利を `park()` で元の所有者に戻す。
   成功すれば借用が終わる。保管欄の使用中、毒化、所属違いなどで失敗したときは
   `Err(right)` に元の権利が残る。権利を保持して運用を停止し、原因を調べる。
   保管欄は1件で他の所有者を指定できない。権利を捨てても自動取消しは実行されない。
3. ガードとハンドルの借用をすべて解き、ワーカーを合流させる。所有者が
   `db.rebase()` を呼ぶ。区画表を排他取得後、固定部の管理情報、表の所属・公開範囲、
   各実体の長さ、予算、予約と保留状態を照合し、方式別の検査も完了してから変更する。
   `Locked`、`Registered`、`Poisoned`、`Mismatch` の場合は値・版・保留状態・所有権を維持したまま停止する。
   失われた予約権を復元したり、破損や強制終了を修復したりする API ではない。
4. 保守成功後、同じ所有者の `db.resume_growth()` が所属、ID、予約世代、処理段階を
   再確認し、保管した権利を一度だけ返す。保守前に保留中の権利を取り出すと
   `NotRebased` となる。照合失敗時にも保管欄は変わらない。下表の管理処理を終えるまで
   アプリが通常の受付を停止しておく。保留完了後に再共有し、ハンドルを取得し直して
   再び `bind` する。通常の `Context` と管理用の `Manager` を再利用できる。

| 停止時の状態 | 退避する権利 | 再開時の処理 |
|---|---|---|
| 予約のコミット前に枯渇 | なし。元の空き不足結果を保存 | `Ok(None)`。元の結果で改めて `reserve` し、必要数と空きを再確認 |
| 予約後、初期化前 | `reservation.park()` | `Resumed::Reserved` で初回の `prepare` または取消し |
| 初期化済み、公開未完了 | `prepared.park()` または `failure.prepared.park()` | `Resumed::Prepared` の同じ実体を `publish`。再確保しない |
| 確保失敗、明示取消し、公開断念後に取消しが失敗 | `failure.pending.park()` | `Resumed::Cancel` の `resume` で取消しだけを実行。元の原因を保持 |

`park`、`rebase`、`resume_growth` は取引を開始しない。再開した各管理要求と元の操作の
再投入はそれぞれ独立した要求で、初回を含む試行上限を適用する。自動再試行は競合だけに限る。
再失敗でも返された段階の権利を保持する。再保守が必要ならその権利を再び `park` する。
アプリは再保守や再投入の回数も制限する。

次の例は、退避と合流を終えた後に保守し、返された権利で管理要求を1件実行する。
呼出し側は `GrowthReport` または `CancelReport` の結果を確認し、失敗時には上表に沿って権利を保持する。

```rust
use stm::RebaseError;
use stm_backends::Tl2;
use stm_host::{CancelReport, GrowthReport, Manager, PoolStore, PublishFailure, Resumed};

type Db = PoolStore<Tl2, 13, 2, 2, 1>;

enum Step<'a> {
    Publish(GrowthReport<(), PublishFailure<'a, Db>>),
    Cancel(CancelReport<'a, Db>),
}

fn resume_once<'a>(
    db: &'a mut Db,
    manager: &mut Manager<Tl2>,
) -> Result<Option<Step<'a>>, RebaseError> {
    db.rebase()?;
    Ok(db.resume_growth()?.map(|right| match right {
        Resumed::Reserved(r) => match r.prepare(manager) {
            Ok(p) => Step::Publish(p.publish(manager)),
            Err(report) => Step::Cancel(report),
        },
        Resumed::Prepared(p) => Step::Publish(p.publish(manager)),
        Resumed::Cancel(c) => Step::Cancel(c.resume(manager)),
    }))
}
```

### 保守費用と確認方法

保守は表の公開範囲だけを直接たどる。固定部 N セル、公開 K 区画、1区画 M セル、
予約 Q 件（0か1）なら TL2 は O(1 + N + (K + Q)M)。固定部と全公開区画のロック解放、
準備済みの未公開区画のロック語がすべて0であることを確認する。
共通時計と固定部・全公開区画のロック語だけを0に戻す。NOrec は表の検査を含め
O(1 + K) で、共通の偶数シーケンス番号を1回だけ0に戻す。ノードやリンクの全走査は行わない。

DCTL・DCOTL、2PLSF、Multiverse は検査込みで O(1 + N + (K + Q)M)。
DCTL・DCOTL は時計を1、版と書き手を0に戻し、発行済み ID と共有 ID 発行器を保つ。
2PLSF は参加枠、通知32枠、全ロックの解放を確認し、順位の時計を1に戻す。
Multiverse は偶数と登録8枠の空きを確認し、シーケンス番号と全開始版を2に戻し、各旧版2枠を消す。
準備済みの実体は初期状態の検査だけを行う。[保守契約と停止手順](../../docs/rebase.md)を参照。

全方式で保守の追加作業領域とスタックは O(1) で、固定13語のヘッダの読取りを含む。
保守中のヒープ確保、区画実体のコピーは0回。退避と権利の再取得は O(1) で、
実体は最初の予約予算で数える。保管用のロックを通常試行や管理取引では取得しない。
ログ探索、再検証、CAS、保持時間と1要求の試行上限は上記の見積もりから変わらない。
停止・合流の待ち時間には進行の仮定が必要で、保守や再開後の管理要求の時間とは分けて扱う。

**バイト予算は更新時に再計算する。** `H(S) = size_of::<PoolStore>() + S × size_of::<Vec<B::Cell>>()`。
所有者に保留欄、予算上限、表の所属が加わる。x86_64 Linux、Stable Rust 1.99.1 の release で
`PoolStore<B,13,2,2,1>` の H(2) は D4 時点から TL2 で224→304バイト、
NOrec と Global Lock で168→248バイトとなった。共通の型を使う Global Lock にも
80バイトの増加がある。区画1個のバイト数は TL2 が48、NOrec と Global Lock が24のまま。
サイズはビルド環境に依存する。旧予算を上限ぎりぎりに設定していた利用者は、
初期区画と予約予定の区画も含めて確認する。

[保守試験](src/pool/growth/maintenance/tests.rs)では初期化直後のストアだけを上限付近に設定し、
予約・公開・取消しで枯渇と再開を調べる。2PLSF は予約・取消しで読者と競合させて実際に順位を枯渇させる。
排他中の公開には競合相手がいないので、2PLSF の公開失敗はコミット直前に注入する。
固定部・全区画の値と方式別の管理語、アドレス、権利、予算を照合する。
[型付きリストの試験](../stm-conformance/tests/seglist.rs)では保守を挟む2区画の更新と中止、
世代の違う古い参照の拒否を調べる。型・借用の拒否例は [visibility](../stm-conformance/tests/visibility/rebase.rs) にある。

```sh
cargo +stable test --locked -p stm-host
cargo +stable test --release --locked -p stm-host
cargo +stable test --release --locked -p stm-host --lib owner_space -- --nocapture
cargo +stable test --locked -p stm-conformance --test seglist --test segmented --test rebase
cargo +stable test --release --locked -p stm-conformance --test seglist --test segmented --test rebase
cargo +stable test --locked -p stm-conformance --test visibility rebase -- --nocapture
```
