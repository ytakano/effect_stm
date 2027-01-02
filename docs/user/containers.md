# 共有コンテナとノード

[最小構成](getting-started.md)の依存設定で始められる。
キューや辞書には[組込みコンテナ](#コンテナを組み合わせる)を使う。
独自のグラフを作るには、下の例のようにノードの型と個数を決めて参照でつなぐ。

## 共有ノードの確保と解放

`Pool<Node, 4>` に最大4個のノードを置き、`head` を先頭への共有ルートにする。
`pop` では次のノードをルートにしてから、元の先頭を解放する。
元の先頭から次への辺は `free` が取り除く。

```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod chain {
        pub struct Node { value: u32, next: Ref<Node> }
        pub shared { nodes: Pool<Node, 4>, head: Ref<nodes> }

        pub transaction push(value: u32) -> bool {
            let r = alloc(nodes);
            write(nodes[r], Node { value, next: read(head) });
            write(head, r);
            true
        }

        pub transaction pop() -> u32 {
            let r = read(head);
            if is_null(r) { retry(); }
            let item = read(nodes[r]);
            write(head, item.next);
            free(nodes, r);
            item.value
        }
    }
}

fn main() -> Result<(), Failure> {
    let db = chain::new()?;
    let mut worker = db.worker();
    worker.push(7)?;
    worker.push(42)?;
    assert_eq!(worker.pop()?, 42);
    assert_eq!(worker.pop()?, 7);
    assert_eq!(worker.pop(), Err(Failure::Stm(Fault::WouldBlock)));
    Ok(())
}
```

- ノード型のフィールドにはスカラーと自己型を指す `Ref<Node>` を使える。
  `nodes[r].next` と `head` の型は `Ref<nodes>`。同じ型の別の Pool とは参照を交換できない。
  `read(nodes[r].value)` や `write(nodes[r].next, null(nodes))` で個別の欄にもアクセスできる。
- Pool は空、ルートは空参照で始まる。初期値と `#[growable]` は指定できない。
  `alloc` は全欄をゼロにして新しい世代の参照を返す。満杯なら `Failure::Full` になる。
  `Initial` と `into_values()` の結果には Pool もルートも含まれない。必要な値は取引で読み出す。
- 参照は `let`、`local { cursor: Ref<nodes> = null(nodes) }`、補助関数の引数と戻り値に使える。
  公開取引の入出力や既存のコンテナには、参照や参照を含むノードを渡せない。
  `is_null(r)` は空か、`same_ref(r, s)` は番号と世代が同じかを調べる。どちらも生存確認には使えない。
  解放済みの参照を格納・逆参照した場合や、空参照を逆参照・解放した場合は `Fault::InvalidRef` になる。

**解放する前に、そのノードに向かう辺をすべて外す。** ルートと全生存ノードの参照欄を1本ずつ数える。
`let` などのローカル参照は数えない。1本でも残ると `Failure::StillReferenced` になり、
その取引で既に外した辺も元に戻る。この失敗で自動再試行や待機は行わない。

例えば `head → A → B → A` だけがあるときは、A と B をローカル変数に保存し、
`write(nodes[b].next, null(nodes))`、`write(head, null(nodes))`、`free(nodes, a)`、
`free(nodes, b)` の順に実行できる。自己ループも先に外す。
入辺が0になっても自動回収しない。到達不能なノードは容量を占め続け、その出辺も数え続ける。
**最後の参照を失う前に、同じ取引で解放する。**

[二つの始点から同じ終点を指す例](../../crates/stm-workloads/src/shared_graph.rs)と
[資源・競合の検証記録](../shared_node_references_validation.md)も参照。

## コンテナを組み合わせる

コンテナは空の状態から始まる。正の定数 N は各コンテナの最大要素数である。
同じ試行で取り出した直後の空きも使える。どの型でも `len()` で現在の長さを取得する。

| 宣言 | 操作例 | 回収順 |
|---|---|---|
| `Queue<T, N>` | `push_back(x)`、`pop_front()`、`peek_front()` | 先頭から |
| `Deque<T, N>` | Queue の操作と `push_front(x)`、`pop_back()`、`peek_back()`、[添字による読書き](#deque-の一部だけを読み書きする) | 先頭から |
| `List<T, N>` | 両端操作と `at(i, m)`、`insert(i, x, m)`、`remove(i, m)`、`contains(x, m)` | 先頭から |
| `Map<K, V, N>` | `insert(k, v)`、`get(k)`、`contains(k)`、`remove(k)`、`range(lo, hi, m)` | キー順の組 |
| `Set<K, N>` | `insert(k)`、`contains(k)`、`remove(k)`、`range(lo, hi, m)` | キー順 |

走査上限 m はリテラルで指定する。木には `at(i, m)` と `range_at(lo, hi, i, m)` もある。
[範囲と上限の契約](../spec/containers/README.md)を参照。
列の `move_to(dst)` は先頭を、List の `move_to(dst, i, m)` は指定した要素を、同じ要素型の別の列の末尾へ移す。
同じプールの List 間ではノードをつなぎ替える。異なる領域間では値を移し、両方の変更を一緒に確定する。

```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod jobs {
        pub shared {
            pending: Queue<u32, 2>,
            active: Map<u32, u64, 1>,
            count: u32 = 0,
        }
        pub transaction enqueue(id: u32) -> u32 {
            pending.push_back(id);
            pending.len()
        }
        pub transaction register(value: u64) -> u32 {
            let id = pending.pop_front();
            let added = active.insert(id, value);
            if added { write(count, read(count) + 1); }
            id
        }
    }
}

fn main() -> Result<(), Failure> {
    let db = jobs::new()?;
    let mut worker = db.worker();
    for id in [7, 8] {
        worker.enqueue(id)?;
    }
    assert_eq!(worker.register(90)?, 7);
    assert_eq!(worker.register(90), Err(Failure::Full));
    let state = db.into_values();
    assert_eq!(state.count, 1);
    assert!(state.pending().eq([8]));
    assert!(state.active().eq([(7, 90)]));
    Ok(())
}
```

満杯でも Map の既存キーの置換と Set の重複挿入は成功し、`insert` は `false` を返す。
新規追加は `true` を返す。[辞書と固定長文字列の例](../../crates/stm-conformance/examples/dispatch.rs)では
`SymbolId` 用の `&Symbols` を構築時の最後の引数に渡す。別の辞書に属する入力は束縛時に拒否する。

### 配列をまとめてキューに渡す

`Queue<[T; L], N>` と `Deque<[T; L], N>` では、長さ L の配列が1件で、最大 N 件を格納できる。
次の例では1回の追加で256サイトを登録する。取出し時に `copy_from` で作業配列に複製し、
指定したサイトを消してから配列全体を返す。添字が範囲外なら取出しも取り消す。

```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod graph {
        pub struct Site { state: u32, peer: u32 }
        pub shared { blocks: Deque<[Site; 256], 2> }
        pub transaction append(i: u32, site: Site) -> u32 {
            local { sites: [Site; 256] = [Site { state: 0, peer: 0 }; 256] }
            sites.set(i, site);
            blocks.push_back(sites);
            blocks.len()
        }
        pub transaction take(i: u32) -> [Site; 256] {
            local { sites: [Site; 256] = [Site { state: 0, peer: 0 }; 256] }
            sites.copy_from(blocks.pop_front());
            sites.set(i, Site { state: 0, peer: 0 });
            sites.to_array()
        }
    }
}

fn main() -> Result<(), Failure> {
    let db = graph::new()?;
    let mut worker = db.worker();
    let site = graph::Site { state: 1, peer: 42 };
    assert_eq!(worker.append(7, site)?, 1);
    assert!(worker.take(256).is_err());
    assert_eq!(worker.take(0)?[7], site);
    Ok(())
}
```

- 共有コンテナの push だけは `sites.to_array()` を `sites` と書ける。保存した配列値は以後の
  `set` や `copy_from` から独立する。共有配列の操作は引き続き `read(a[i])` と `write(a[i], x)` を使う。
- 取引・補助関数の引数と戻り値、`let` にも配列値を使える。`[x; L]` は x を一度だけ評価し、
  `[a, b, c]` は左から順に各式を一度ずつ評価する。`move_to` では要素型と配列長をそろえる。
- T はスカラーか参照を含まない DSL 構造体。配列の入れ子、列挙型、`SymbolId`、`FixedStr` は使えない。
  配列値は1件あたり1〜4,096語。例えば `[u8; 4096]` と `[u16; 4096]` はどちらも4,096セルを使う。
  より長い作業配列も `LOCAL_WORDS` の範囲で要素ごとに操作できる。
- `alloc` で `#[growable(initial = 4)]` を付ける場合の区画追加と必要なメモリは
  [検証記録](../shared_container_arrays_validation.md)を参照。

### Deque の一部だけを読み書きする

`pub shared` の `Deque<T, N>` では、現在の先頭を0として `read(d[i])` と `write(d[i], value)` を使える。
T が構造体なら `d[i].field`、配列なら `d[i][j]` と、その要素の `d[i][j].field` も指定できる。
指定した値の分だけデータを転送する。配列全体が必要な場合は `read(d[i])` を使う。Queue は添字アクセスに対応しない。

次の例は `alloc` を有効にして、1ブロックに256サイトを持つ Deque を作る。
`connect` は2個の `peer` を1取引で上書きする。2個目が範囲外なら1個目の変更も取り消す。

```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod links {
        pub struct Site { state: u32, peer: u32 }
        pub shared {
            #[growable(initial = 4)]
            blocks: Deque<[Site; 256], 4096>,
        }
        pub transaction append(site: Site) -> u32 {
            blocks.push_back([site; 256]);
            blocks.len()
        }
        pub transaction peer(i: u32) -> u32 {
            read(blocks[i / 256][i % 256].peer)
        }
        pub transaction connect(i: u32, j: u32) -> bool {
            write(blocks[i / 256][i % 256].peer, j);
            write(blocks[j / 256][j % 256].peer, i);
            true
        }
    }
}

fn main() {
    let db = links::new().unwrap();
    let mut worker = db.worker().unwrap();
    let site = links::Site { state: 1, peer: u32::MAX };
    assert_eq!(worker.append(site).unwrap(), 1);
    assert!(worker.connect(255, 256).is_err());
    assert_eq!(worker.peer(255).unwrap(), u32::MAX);
    assert_eq!(worker.append(site).unwrap(), 2);
    assert!(worker.connect(255, 256).unwrap());
    assert_eq!(worker.peer(255).unwrap(), 256);
    assert_eq!(worker.peer(256).unwrap(), 255);
}
```

- 添字は `u32`。定数が宣言上限以上ならコンパイルエラーになる。外側は現在の長さ、内側は配列長を
  上限とし、空を含む実行時の範囲外は `Fault::OutOfBounds` になる。区画追加や要素の生成は行わない。
- 外側の添字、内側の添字、書込値の順にそれぞれ一度評価してから位置を調べる。
  `write(d[0], d.pop_front())` の書込先は取出し後の先頭。再試行時も位置を計算し直す。
  添字を安定した ID として使う場合、例のように末尾への追加だけを許し、削除による再利用を避ける。
- 固定容量なら既存のリングを使う。拡張時は添字を使う Deque に限り固定部にノード索引を置く。
  上の例では4,098セル増え、`connect` のログ上限は読取り13語、書込み2語。
  [検証記録](../shared_deque_index_validation.md)にストアとワーカーの容量、スタック使用量を示す。
