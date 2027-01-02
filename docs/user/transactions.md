# 取引の実行と試行ごとの作業領域

[最小構成](getting-started.md)のように、`pub transaction` の名前でワーカーのメソッドを呼ぶ。
複数の更新をまとめて確定するには、[送金](shared.md#送金と実行時初期化)のように一つの本体に書く。
呼出しを二つに分けると、その間に別の取引が実行され得る。

## 試行上限の変更と実行結果の確認

通常の固定容量の `Stm<B>` で試行上限を変えるには、`db.worker_with(policy)` を使う。
`Policy::max_attempts` は0を拒否する。1を指定すると競合時に再試行しない。
`worker_with` は指定した命令予算を全取引に適用する。`Policy` の初期値は1試行256命令なので、
長い取引には `with_instruction_budget` で必要な上限を指定する。

試行回数や競合理由を調べる場合は、同じ取引を `bind` と `run` で実行する。
`bind` が入力を拒否した場合は試行を開始しない。`run` の返すレポートには失敗時にも試行回数が残る。
待機や自動拡張のクライアントは `worker_with` を提供しない。ポリシーを指定して直接 `run` する場合は、
[条件待ち](retry.md)や[区画の追加](growth.md#追加上限を指定して実行報告を受け取る)も別途扱う。
次の例は同じ上限で2回加算し、2回目の試行回数と競合回数を確認する。

```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod counter {
        pub shared { count: u32 = 0 }
        pub transaction add(amount: u32) -> u32 {
            write(count, read(count) + amount);
            read(count)
        }
    }
}

fn main() -> Result<(), Failure> {
    let db = counter::new()?;
    let policy = Policy::max_attempts(1).unwrap()
        .with_instruction_budget(counter::add::K);
    let mut worker = db.worker_with(policy);
    assert_eq!(worker.add(40)?, 40);

    let mut cx = counter::Context::<SsStm>::new();
    let call = counter::add::bind(&db, 2)?;
    let report = call.run(&mut cx, policy);
    assert_eq!((report.result?, report.attempts, report.conflicts), (42, 1, 0));
    Ok(())
}
```

他の方式を使うときは[バックエンドを有効にし](../../crates/effect-stm/README.md#バックエンドを選ぶ)、
`counter::Stm::<Tl2>::new()?` のように構築時に型を指定する。`db.worker()` は方式をストアから引き継ぐ。

## 反復とローカル変数

### 反復間で値を引き継ぐ

取引の先頭に `local { 名前: 型 = 初期値, ... }` を置く。各変数は1試行の間だけ有効で、
ループの前後でも条件分岐の中でも更新できる。整数8型、`bool`、`f32`、`f64` と
参照を含まない構造体・列挙型のほか、[共有ノードの参照](containers.md#共有ノードの確保と解放)を使える。初期値には引数、定数、検査付きの演算・変換・構築式を使う。
共有読取りや補助関数による更新は本体の該当位置で代入する。初期化式から他の可変変数を参照できない。
補助関数の値変数は呼出しごとに初期化する。変数の読書き自体は共有ログを消費しない。

**破壊的変更**　shared の `let mut` は廃止した。旧構文の `let mut cursor = end;` は次のように移す。動的反復が0回なら直前の値を保つ。
`let old = cursor;` はその時点の値を保持し、後から `cursor` を更新しても変わらない。

```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod chain {
        pub struct Cursor { previous: u32, current: u32, distance: u64 }
        pub shared { prev: [u32; 5] = [0, 0, 1, 2, 3] }
        pub transaction walk(end: u32, limit: u32) -> Cursor {
            local { c: Cursor = Cursor { previous: 0, current: end, distance: 0u64 } }
            for i in 0..bounded(limit, 32768) {
                if c.current == 0 { break; }
                c = Cursor {
                    previous: c.current,
                    current: read(prev[c.current]),
                    distance: c.distance + 1u64,
                };
            }
            c
        }
        pub transaction ancestor(end: u32, distance: u32) -> u32 {
            local { cursor: u32 = end }
            for i in 0..bounded(distance, 32768) {
                if cursor == 0 { break; }
                cursor = read(prev[cursor]);
            }
            cursor
        }
    }
}

fn main() -> Result<(), Failure> {
    let db = chain::new()?;
    let mut worker = db.worker();
    let c = worker.walk(4, 2)?;
    assert_eq!((c.previous, c.current, c.distance), (3, 2, 2));
    assert_eq!(worker.ancestor(4, 0)?, 4);
    assert_eq!(worker.ancestor(4, 2)?, 2);
    assert_eq!(worker.ancestor(4, 32768)?, 0);
    Ok(())
}
```

固定×固定、固定×動的、動的×固定、動的×動的のいずれも2段まで入れ子にできる。
固定反復は展開後も取引全体で静的な命令数256、レジスタの成分数64の範囲に収める。
例えば固定32回の中に固定32回を置くと、添字だけで命令数の上限を超える。
添字と変数には別々の名前を付ける。内側の反復に入るたびに回数を評価する。
毎回初期値に戻す変数には内側のループ直前で代入する。構造体は `cursor.current = id;` のように
フィールドも変更できる。一つの代入では右辺全体の評価に成功してから更新する。
`if 条件 { found = true; break; }` は実行済みの代入と仮書込みを保持して最内の動的反復を抜ける。
`break` は固定反復の本体からは使えず、補助関数や `or_else` の枝をまたいで外側に出ることもできない。
[主鎖と隣接サイトの走査](../../crates/stm-conformance/tests/shared_loops.rs)では内側が終了しても外側は続く。

動的反復の本体と一時領域は反復間で再利用する。命令予算には入口の1、各反復の添字の1と本体の費用を
上限回数まで含める。`break` の判定は条件式に加えて1を使う。値の初期化・読出し・代入は式の費用に加え、
1回の転送につき対象の語数から1を引いた費用を使う。単独の `if 条件 { break; }` と違い、
代入を含む枝では `if` と実行した `break` にそれぞれ1を使う。`or_else` は両枝が変更し得る値変数の合計幅を H 語として
入口で 3H を予約する。条件未成立では値変数と仮書込みを入口に戻し、成功した枝の変更だけを残す。
`K`、`READ_BOUND`、`WRITE_BOUND` は早く終了することを仮定せず内側の上限も含めて検査する。

### 試行だけに使う作業領域

値変数と同じ `local` ブロックで作業領域を宣言する。次の例は始点からたどれる頂点を数える。
0、1、2 は閉路を構成し、3 は孤立している。同じ頂点を二度キューに入れない。

```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod graph {
        pub shared { edges: [u32; 4] = [6, 5, 3, 0] }
        pub transaction reachable(start: u32, limit: u32) -> u32 {
            local { queue: Queue<u32, 4>, visited: BitSet<4>, count: u32 = 0 }
            visited.insert(start);
            queue.push_back(start);
            for i in 0..bounded(limit, 4) {
                if queue.is_empty() { break; }
                let row = read(edges[queue.pop_front()]);
                for j in 0..4 {
                    if (row & (1 << j)) != 0 {
                        if visited.insert(j) { queue.push_back(j); }
                    }
                }
                count = count + 1;
            }
            count
        }
    }
}

fn main() -> Result<(), Failure> {
    let db = graph::new()?;
    let mut worker = db.worker();
    assert_eq!(graph::LOCAL_WORDS, 7);
    assert_eq!(worker.reachable(0, 2), Err(Failure::Limit));
    assert_eq!(worker.reachable(0, 4)?, 3);
    assert_eq!(worker.reachable(3, 1)?, 1);
    Ok(())
}
```

容器の要素 `T` には値変数と同じ型を使える。容器の入れ子はできない。
`N` は正の整数リテラルで、`s` は要素の符号化に使う32ビット語数を表す。
例えば `u64` は2語、`u32` と `u64` の構造体は3語、列挙型はタグ1語と最大ペイロードの合計になる。
次表の固定費は各試行の初期化と、必要なら成功直前の残件検査の分で、入口でまとめて命令予算から差し引く。

| 型 | 操作 | 語数 | 固定費 |
|---|---|---:|---:|
| `Queue<T, N>` | `push_back(x)`、`pop_front()`、`len()`、`is_empty()`、`clear()` | Ns + 2 | 3 |
| `Stack<T, N>` | `push(x)`、`pop()`、`len()`、`is_empty()`、`clear()` | Ns + 1 | 2 |
| `Vec<T, N>` | Stack の操作と `get(i)`、`set(i, x)` | Ns + 1 | 1 |
| `[T; N]` | `get(i)`、`set(i, x)`、`len()`、[配列値との変換](containers.md#配列をまとめてキューに渡す) | Ns | Ns |
| `BitSet<N>` | `contains(i)`、`insert(i)`、`remove(i)` | ⌈N/32⌉ | ⌈N/32⌉ |

- `get`、`set`、追加、取出しは引数の評価に加えて s、配列の `to_array()` と `copy_from(value)` は各 Ns、ほかの操作は1を使う。
  容器操作自体は共有ログを消費しない。添字と長さは `u32`。ビット番号は0から始まり、`insert` と `remove` は値が変化したときに `true` を返す。
  共有グラフには引き続き `read` と `write` を使う。自身の仮書込みを読め、他ワーカーの更新は通常どおり検証される。
- キューとスタックは未処理の作業を表す。通常終了でも早期 `return` でも、要素が残れば
  `Failure::Limit` で試行を中止する。到達を確認して探索を打ち切る場合は明示的に `clear()` する。
  結果の ID 列をためる `Vec` は非空でも終了できる。
- 容量を超える追加は `Failure::Full`、空からの取り出しは `Failure::Empty`、
  範囲外は `Failure::Stm(Fault::OutOfBounds)`。配列は長さ N で、`a: [u64; 8] = [start; 8]` のように
  初期値を一度だけ評価して全要素に複製する。初期値を省略できるのはゼロ初期化の `[u32; N]` のみ。
  `Vec` は空から始まり `get` と `set` の添字は現在の長さ未満に限る。
- 作業領域は値変数と別に1取引で最大32個、合計65,536語まで使える。作業領域のあるモジュールでは取引ごとの `LOCAL_WORDS` の最大値がモジュールの
  `LOCAL_WORDS` である。これだけの領域をワーカーの `Context` に埋め込む。
  スタックに置く場合は、ログ、アラインメント、関数の一時領域も含めてサイズを確認する。
- 物理領域は再利用し、論理状態は競合、明示中止、条件待ち、委譲を含め毎試行で初期化する。
  長さで無効化した要素は物理的には消去しない。作業領域の配列は非公開で、
  ローカルな容器自身や内部参照を引数、共有値、戻り値にすることはできない。
  操作結果の値は取引内で使える。`or_else` は補助関数を介した場合も配列や容器を宣言した取引では使えない。

[辺を削除した後の到達判定](../../crates/stm-conformance/tests/shared_search.rs)、
[最短距離の計算・連結成分の付け替え](../../crates/stm-workloads/src/search.rs)、
[構造体のキューと64ビット配列を使った距離の集計](../../crates/stm-workloads/src/search.rs)、
[初期化時間とピークメモリの実測](../validation/shared_search.md)、
[型付き変数と容器の検証記録](../validation/shared_local_variables.md)も参照。
