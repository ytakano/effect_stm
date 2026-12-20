# 区画を所有するホスト側ストア

`Store<B, N, S>` は固定部を N セル、区画表を最大 S 件持つ。
`try_new([10], 2, &[&[20, 30], &[40, 50]])` で固定部1セル、各2セルの区画を2件初期化する。
S が3なら未公開の3件目には表の記述子だけを予約する。ノードや TL2 のロック語は確保しない。
実行例は [segmented.rs](tests/segmented.rs) の `commit_abort_reuse` にある。

- 利用可能な方式は Global Lock、TL2、NOrec。TL2 と NOrec は診断型でも使える。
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
読取 r 回、書込 w 回、ログ容量 R・W ならログ操作は O(r(R+W) + wW)。
更新コミット時、区画版は参照 W 個の一時配列を用いて、最初の書戻し前に全宛先を解決する。
初期化と配列の移動に O(W) を見込む。固定長版はこの配列を持たない。
ワーカー全体では既存の P 個の `Scratch<R,W>` に加えて、区画版のガードと
一時領域に O(P × (1+W)) を見込む。実際のスタック量はコンパイラによるコピーにも依存する。

- Global Lock は開始 CAS が最大1回で、O(W) の準備と書戻しを含め試行全体をロックする。
- TL2 は最大 W+1 回の CAS、ソートと検証を含め O((W+R) log(W+2))。
  ロック取得後の検証と宛先の解決はロック保持中に行う。
- NOrec は更新 CAS が最大2回。再検証は共有読取ごとと更新時に各最大1回で O((r+1)R)。
  宛先を解決後にシーケンス番号を奇数にし、最大 W セルの格納後に偶数を公開する。

1要求の上限は初回を含む試行上限を掛けたもの。競合だけを再試行する。
この低水準 API 自体は1試行単位であり、DSL 実行器の再試行は含まない。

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
assert_eq!(push().run(&mut cx,policy).result,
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

以下の試験は、ホスト上の実区画を使う3方式の試験と、連続した論理セル上で
競合を注入する生成コード・参照実行の照合を分けて実行する。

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
