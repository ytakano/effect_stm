# 型付き Layout の使い方

通常の値・配列・コンテナは [`pub shared` の利用ガイド](../shared.md)を参照。
このページは、領域ハンドル、ノードの参照や空き管理方式を明示する `explicit-layout` 用のガイドである。

取引を定義する `stm_module!` と同じモジュールの `Stm::<B>::with_layout` に初期値を渡す。
`B` はバックエンドの型である。ストアから借りたハンドルを `bind` に渡し、ワーカーごとの
`Context` と試行上限を指定して `run` を呼ぶ。ハンドルに使う添字は各領域で0から始まる。

各例は独立に実行できる。`effect-stm` の `features = ["explicit-layout"]` を有効にする。既存の取引を使う例では
`stm-workloads` の `explicit-layout` も有効にし、`stm_workloads::explicit` から読み込む。
Pool の例には同クレートの `free-list`、区画版には `effect-stm` の `alloc` が必要になる。

## 送金

`u32` だけの配列には `Layout::fixed` が使える。1個だけなら `fixed::<u32, 1>([10])` と書く。

```rust
use effect_stm::Policy;
use effect_stm::backends::SsStm;
use stm_workloads::explicit::bank;

fn main() -> Result<(), effect_stm::Error> {
    let db = bank::Stm::<SsStm>::with_layout(bank::Layout::fixed::<u32, 2>([1000, 500]))?;
    let from = db.values().at(0)?;
    let to = db.values().at(1)?;
    let mut cx = bank::Context::<SsStm, 2, 2>::new();
    let policy = Policy::max_attempts(3)?;
    let report = bank::transfer::bind(&db, from, to, 100)?.run(&mut cx, policy);
    assert_eq!(report.result?, 900);
    assert_eq!(db.into_values(), [900, 600]);
    Ok(())
}
```

`at(i)` は1要素、`array()` は全要素、`slice::<K>(i)` は i から連続する K 要素のハンドルを返す。
同じ要素を配列と単一値の両方から指すことができ、DSL の `same_slot` で同一性を調べられる。
取得範囲を超えると `OutOfBounds`、別のストアのハンドルを束縛すると `ForeignStore` で、どちらも取引は始まらない。
DSL 内で動的な添字が範囲を超えるとその試行が中止される。

## 長い取引と命令予算

通常のハンドルを取る取引では、同じ試行の中で最大32,768回の反復ができる。
次の `add` は4セルを順に更新し、更新後の値を合計する。`add_until` は指定した添字への
書込直後にループを抜ける。どちらも1要求の更新をまとめてコミットする。
`effect-stm` の `explicit-layout` を使う。

```rust
use effect_stm::{Error, Policy};
use effect_stm::backends::SsStm;

effect_stm::stm_module! {
    pub mod counters {
        fn increment(v: u32) -> u32 { v + 1 }

        pub transaction add(a: Array<4, u32>, n: u32) -> u32 {
            let mut total = 0;
            for i in 0..bounded(n, 64) {
                let j = i % 4;
                write(a[j], increment(read(a[j])));
                total = total + read(a[j]);
            }
            total
        }

        pub transaction add_until(a: Array<4, u32>, stop: u32) -> u32 {
            let mut completed = 0;
            for i in 0..4 {
                write(a[i], increment(read(a[i])));
                if i == stop { break; }
                completed = completed + 1;
            }
            completed
        }
    }
}

fn main() -> Result<(), Error> {
    use counters::{Context, Layout, Stm, add, add_until};
    let db = Stm::<SsStm>::with_layout(Layout::fixed([0u32; 4]))?;
    let mut cx = Context::<SsStm, 4, 4>::new();
    let bind = || add::bind(&db, db.values().slice(0)?, 64);
    let policy = Policy::max_attempts(2)?;
    assert_eq!((add::K, add::READ_BOUND, add::WRITE_BOUND), (579, 4, 4));
    assert_eq!(bind()?.run(&mut cx, policy).result, Err(Error::Budget));
    let report = bind()?.run(&mut cx, policy.with_instruction_budget(add::K));
    assert_eq!(report.result?, 544);
    let call = add_until::bind(&db, db.values().slice(0)?, 1)?;
    assert_eq!(call.run(&mut cx, policy).result?, 1);
    assert_eq!(db.into_values(), [17, 17, 16, 16]);
    Ok(())
}
```

`add` の1回の反復は剰余1、場所解決3、読取2、加算2、書込1で9命令になる。
初期化・回数検査・返却の3命令を加えると `K = 3 + 9 × 64 = 579`。
既定予算256では途中で中止され、仮書込がすべて破棄される。次の要求では同じ作業領域を使える。
予算が `K` 未満でも、実際に通る経路が収まれば成功する。

`add_until` では `i == 1` のとき、2個目のセルを書いた直後に `break` する。
2個の更新が確定し、末尾まで実行した回数 `completed` は1になる。

- 固定回数は `for i in 0..32768` のように書く。1〜32回の既存の取引は従来の展開を優先する。
  33回以上、または短い反復の展開で静的な命令・レジスタ上限に収まらない場合は、
  条件を満たす本体を1組だけ生成する。`pub shared` と `pub store` の規則は従来どおり。
- `bounded(n, MAX)` の `n` は初期化済みの `u32` の名前か定数、`MAX` は1〜32,768のリテラル。
  入るたびに回数を検査する。0回なら初期値を返し、上限を超えると `OutOfBounds` で試行を中止する。
- 直前の `let mut` で初期化した `u32` を1個だけ引き継ぎ、本体末尾で1回代入する。
  `if 条件 { break; }` は最も内側のループを抜ける。その回の代入は行わず、それまでの仮書込は残る。
  入れ子は外側と内側の2段までで、各段に別の引継ぎ変数を置く。
- 使えるのは整数演算、比較、局所束縛、`u32` の変数と配列の読み書き、
  同じモジュールの検証済みの純粋な補助関数。補助関数は引数と結果が `u32` で、
  ループや別の呼出しを含まない直線的な計算に限る。

[入れ子と早期終了の実例](../../../crates/stm-workloads/src/long.rs)、
[反復と命令予算](../../spec/dsl/README.md)、[検証結果](../../validation/long_transactions.md)を参照。

## 小幅整数の領域

`Fixed` の要素、Arena・Pool の値フィールドでも[標準 API と同じ整数型](../shared.md#816ビット整数)を使える。
`i8` と `u8` は下位8ビット、`i16` と `u16` は下位16ビットだけを使い、1値を1セルに置く。
通常 TIR のノードでは全語の読取後に未使用の上位ビットを検査する。不正な語は `OutOfBounds` になる。
`pub store` の取引でも整数の検査付き変換、シフト、ビット演算を使える。
[固定領域、Arena、Pool の取引例](../../../crates/stm-conformance/tests/differential/small_dsl.rs)を参照。

## 浮動小数点を格納する

`Fixed`、`Arena`、`Pool`、`SegmentedPool` の要素や、各要素のフィールドに
[`f32` と `f64`](../shared.md#浮動小数点) を使える。固定長・区画版とも確保直後の値は +0 である。
`f64` の1要素は下位32ビット、上位32ビットの順に2セルを占める。
添字は要素単位で、片方の語を `Var<u32>` として取り出せない。

```rust
use effect_stm::{Policy, stm_module};
use effect_stm::backends::SsStm;

stm_module! {
    pub mod sensor {
        pub layout Pair { samples: Arena<2, f64> }
        pub transaction copy(a: Arena<2, f64>) -> f64 {
            let src = node(a, 0);
            let dst = node(a, 1);
            write(a[dst], read(a[src]));
            read(a[dst])
        }
    }
}

fn main() -> Result<(), effect_stm::Error> {
    let bits = 0xfff0_0123_4567_89ab;
    let samples = sensor::ArenaInit {
        root: None,
        nodes: [f64::from_bits(bits), 0.0],
    };
    let db = sensor::Stm::<SsStm>::with_layout(sensor::Pair { samples })?;
    let mut cx = sensor::Context::<SsStm, 2, 2>::new();
    let call = sensor::copy::bind(&db, db.samples())?;
    assert_eq!(call.run(&mut cx, Policy::max_attempts(2)?).result?.to_bits(), bits);
    assert_eq!(db.into_values().samples.nodes[1].to_bits(), bits);
    Ok(())
}
```

`pub store` では `Var<f32>` と `Var<f64>` も使える。列の要素と TreeMap の値には浮動小数点を含む値を置ける。
TreeMap と TreeSet のキーには全順序が必要である。
[配置ごとの検証と実行環境](../../validation/floating_point.md)も参照。

## 値の比較

同じ型の値を `==`、`!=`、`<`、`<=`、`>`、`>=` で比較できる。左右の評価は左から各1回、
結果は `bool`、比較の費用は差が見つかる位置によらず1命令である。
異型の値は暗黙に変換しない。許可されている配置や取引の引数の範囲は従来どおりである。
通常 DSL では比較を連鎖させず、`(x < y) == enabled` のように括弧を付ける。

| 型 | 比較規則 | 木のキー |
|---|---|---|
| 同一の整数型、`bool` | 数値順、真偽値は `false < true` | 可 |
| 同一の浮動小数点型 | ±0 は等しい。NaN との比較では `!=` だけが真 | 不可 |
| 浮動小数点を含み、全成分を比較できる構造体・列挙型 | タグと有効なフィールドの `==`、`!=` | 不可 |
| 全フィールドが全順序を持つ構造体 | フィールドの宣言順で辞書式に比較 | コンテナに格納できる型なら可 |
| 全フィールドが全順序を持つ列挙型 | バリアント宣言順、同じ場合は有効なフィールドの宣言順 | 可 |
| コンテナの `SymbolId`、`FixedStr<N>` | 同一辞書の登録順、同一容量の UTF-8 バイト列順 | 可 |
| 参照、参照を含むノード、単位型 | 比較不可。参照の同一性には `same_ref` 等の専用操作を使う | 不可 |

[入れ子の例](../../../crates/stm-conformance/tests/differential/comparison_dsl.rs)では Fixed の要素を
そのまま比較する。初期化式の順序や未使用領域を判定に使わない。
宣言順を変えるとキーの順序やタグも変わり得るため、旧データを論理値に戻してから移行し、木を再構築する。
汎用コードで `T: Codec` に暗黙に要求していた比較の境界は、等値なら `+ PartialEq`、木のキーなら
`+ Ord` と明記する。[標準 API の比較と移行方法](../shared.md#比較と木のキー)も参照。

## 構造体をまとめて更新する

`pub layout` に領域名、要素数と値型を宣言する。`Fixed<L, T>` は整数、真偽値、
参照を含まない構造体・列挙型を格納できる。複数語を使う `Account` も1要素として読み書きする。
次の例では凍結口座への入金が中止され、先に成功した入金だけが残る。

```rust
use effect_stm::{Error, Policy, stm_module};
use effect_stm::backends::SsStm;

stm_module! {
    pub mod accounts {
        pub struct Account { balance: u64, frozen: bool }
        pub layout Accounts { accounts: Fixed<2, Account> }

        pub transaction deposit(account: Var<Account>, amount: u64) -> u64 {
            let old = read(account);
            if old.frozen { abort(1); }
            let balance = old.balance + amount;
            write(account, Account { balance, frozen: false });
            balance
        }
    }
}

fn main() -> Result<(), Error> {
    use accounts::{Account, Accounts};
    let db = accounts::Stm::<SsStm>::with_layout(Accounts {
        accounts: [
            Account { balance: 1000, frozen: false },
            Account { balance: 500, frozen: true },
        ],
    })?;
    let mut cx = accounts::Context::<SsStm, 3, 3>::new();
    let policy = Policy::max_attempts(3)?;
    for (i, expected) in [(0, Ok(1100)), (1, Err(Error::Aborted(1)))] {
        let call = accounts::deposit::bind(&db, db.accounts().at(i)?, 100)?;
        assert_eq!(call.run(&mut cx, policy).result, expected);
    }
    let [first, second] = db.into_values();
    assert_eq!((first.balance, second.balance, second.frozen), (1100, 500, true));
    Ok(())
}
```

この例では1口座に3語を使う。ログの上限は語数で指定する。格納語を `Var<u32>` として取り出す操作はない。
複数の固定長領域を使う例は [ring](../../../crates/stm-workloads/src/ring.rs) を参照。

## Arena のルートとリンク

既存ノードの参照先を初期化するには `Arena<L, T>` を使う。
`Some(i)` は同じ領域の論理ノード i、`None` は空参照を表す。到達不能なノードのリンクも構築時に検査する。

```rust
use effect_stm::Policy;
use effect_stm::backends::SsStm;
use stm_workloads::explicit::nodes::{self, ArenaInit, List, ListNodeInit};

fn main() -> Result<(), effect_stm::Error> {
    let mut items = [ListNodeInit { value: 0, next: None }; 32];
    items[7] = ListNodeInit { value: 42, next: Some(0) };
    let list = List { nodes: ArenaInit { root: Some(7), nodes: items } };
    let db = nodes::Stm::<SsStm>::with_layout(list)?;
    let mut cx = nodes::Context::<SsStm, 4, 2>::new();
    let pop = nodes::pop_front::bind(&db, db.nodes())?;
    assert_eq!(pop.run(&mut cx, Policy::max_attempts(3)?).result?, 42);
    let list = db.into_values();
    assert_eq!(list.nodes.root, Some(0));
    assert_eq!(list.nodes.nodes[7].next, None);
    Ok(())
}
```

## 固定長 Pool

ノードを取引内で確保・解放するには `Pool<L, T, M>` を使う。長さ L と管理方式 M は配置に含める。
[Single](../../../crates/stm-workloads/src/pools.rs) は `Pool<1, Node, FreeList>` を持つ。
満杯時の `WouldBlock` でノードは増えず、解放後は再び確保できる。

```rust
use effect_stm::{Error, Policy};
use effect_stm::backends::SsStm;
use stm_workloads::explicit::pools;

fn main() -> Result<(), Error> {
    let db = pools::Stm::<SsStm>::with_layout(pools::Single::empty())?;
    let mut cx = pools::Context::<SsStm, 16, 16>::new();
    let policy = Policy::max_attempts(3)?;
    let put = |x| pools::put::bind(&db, db.nodes(), x);
    assert_eq!(put(42)?.run(&mut cx, policy).result, Ok(1));
    assert_eq!(put(99)?.run(&mut cx, policy).result, Err(Error::WouldBlock));
    let take = pools::take::bind(&db, db.nodes())?;
    assert_eq!(take.run(&mut cx, policy).result, Ok(42));
    assert_eq!(put(99)?.run(&mut cx, policy).result, Ok(1));
    Ok(())
}
```

## 区画版 Pool と明示的な自動拡張

[seglist::List](../../../crates/stm-workloads/src/seglist.rs) には `SegmentedPool<2, 1, Node, FreeList>` がある。
最大2区画、各1ノードで、最初は0区画とする。`requirements` で構築前に共有予算を見積もる。
通常の `run` は区画を追加しない。`run_with_growth` は束縛した取引を実行し、実際の確保で不足した場合にだけ
取引外で再確認、予約、準備、公開を行う。別のワーカーが空きを戻していれば追加を省く。

```rust
use effect_stm::{Policy, SegmentedError};
use effect_stm::backends::SsStm;
use effect_stm::alloc::{GrowthPolicy, GrowthStatus, Manager, requirements, run_with_growth, segmented};
use stm_workloads::explicit::seglist::{self, List, Record};

fn main() {
    let layout = List::new().initial_segments(0);
    let budget = requirements::<SsStm, _>(&layout).budget_for(2).unwrap();
    let db = seglist::Stm::<SsStm>::with_layout(segmented(layout.byte_budget(budget))).unwrap();
    let mut cx = seglist::Context::<SsStm, 16, 16>::new();
    let policy = Policy::max_attempts(3).unwrap();
    let mut manager = Manager::<SsStm>::new(policy).unwrap();
    let push = || {
        let item = Record { left: 42, right: 42 };
        seglist::push::bind(&db, db.nodes(), item).unwrap()
    };
    assert!(matches!(push().run(&mut cx, policy).result,
        Err(SegmentedError::PoolExhausted { required: 1, .. })));

    let growth = GrowthPolicy { max_additions: 1, max_resubmissions: 1 };
    let run = run_with_growth(push(), &mut cx, policy, &mut manager, growth);
    assert!(matches!(run.status, GrowthStatus::Complete));
    assert_eq!(run.user.result, Ok(42));
    assert_eq!((run.additions, run.resubmissions), (1, 1));
    assert_eq!((run.user_counts.attempts, run.management_counts.attempts), (2, 2));
}
```

`Complete` でも利用者の取引が中止された可能性があるので `user.result` を確認する。
上の例は単独実行での成功経路を検査する。運用時は公開失敗で返る `prepared` を再公開または取り消し、
取消しが完了しなければ `pending` を保管する。管理操作、再開方法、上限の詳細は
[ホスト側の手順](../../../crates/stm-host/README.md#空き不足からの拡張と再投入) を参照。

## 旧 API からの移行

以下は生のセル位置を使っていたコードを `explicit-layout` に移す場合の対応表である。
標準 API に移る場合は [共有状態の宣言と移行例](../shared.md)を参照。

| 旧 API | 移行先 |
|---|---|
| `Stm::<B, N>::new(raw)` | `Stm::<B>::with_layout(Layout::fixed::<u32, L>(initial))?` または名前付きの初期値 |
| `tvar(slot)`、`array(base)` | `db.values().at(i)?`、`db.items().array()`、`db.items().slice::<K>(i)?` |
| `db.arena(base)`、`with_typed_arena` | `pub layout` に `Arena<L, T>` を宣言し、ルートと型付きノードを渡す |
| `with_pool`、`with_typed_pool` | `pub layout` に `Pool<L, T, M>` を宣言し、`db.nodes()` または `db.pool_for_worker(worker)` を使う |
| 生の区画所有者からの束縛 | `Stm::<B>::with_layout(effect_stm::alloc::segmented(layout))` で構築し、管理は `db.management()` に限定 |
| 型を省いた DSL 引数 | `Var<T>`、`Array<L, T>`、`Arena<L, T>`、`Pool<L, T>`、`SegmentedPool<S, L, T>` |

領域名が `items` ならアクセサは `items()` となる。管理方式は取引引数に含めない。
一つのストアに複数の Fixed と、最大一つの Arena または Pool を置ける。
`into_values()` は単一の Fixed なら配列、複合配置なら名前付きの値を返す。
区画版で固定部があるときは `Result<…Values, GrowthError>` で回収する。Pool 内部の管理語は含まない。
Pool だけの配置では DSL の取引で内容を読む。

[配置と参照の仕様](../../spec/containers/README.md) ・ [検証結果](../../validation/typed_layout.md)
