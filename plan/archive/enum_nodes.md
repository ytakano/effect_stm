# 列挙型のノード

> [保存資料](../README.md) · 当時の計画と記録です。本文中の作業指示や未完了項目は現在の予定に含みません。

[Issue #21](https://github.com/ytakano/effect_stm/issues/21) で、DSL の固定長列挙型を
`Arena<L, T>`、`Pool<L, T>`、`SegmentedPool<S, L, T>` の T に使えるようにした。
列挙型をノードのフィールドに置けば、[名前付き参照](node_references.md)と一緒に扱える。

## 値の置換と読取

次の例では同じ取引で `state` を置換し、書き込んだ値を読み直す。
`next` は維持される。空リストのときは `retry()` で中止する。

```rust
stm::stm_module! {
    pub mod jobs {
        pub enum State { Idle, Ready { id: u32 }, Done { count: u64 } }
        pub struct Node { state: State, next: Ref<Node> }

        pub transaction finish(p: Pool<4, Node>, n: u64) -> u64 {
            let r = read(p.root);
            if is_null(r) { retry(); }
            write(p[r].state, State::Done { count: n });
            match read(p[r].state) {
                State::Idle => { 0u64 },
                State::Ready { id } => { cast::<u64>(id) },
                State::Done { count } => { count },
            }
        }

        pub transaction replace(a: Arena<2, State>, x: State) -> State {
            let r = node(a, 0);
            let old = read(a[r]);
            write(a[r], x);
            old
        }
    }
}
```

`read(p[r])`、`write(p[r], value)` でノード全体も扱える。
列挙型を含む構造体はノード専用で、公開引数や戻り値には使えない。
列挙値自体は従来どおり引数・戻り値にできる。型は宣言ごとに区別する。
タグ、個々のペイロードや未使用領域の場所は公開しない。
バリアントのフィールドは `match` で選ばれたアームだけで束縛する。
フィールドには整数と真偽値を使う。参照、任意の Rust 型、再帰、型引数は受け付けない。

## 32ビットセル上の表現

先頭語は宣言順に0から付けるタグ。各バリアントのペイロードは宣言順に詰め、
最大のペイロードに足りない分は毎回ゼロで埋める。上の State は3語になる。

| 値 | タグ | 第1語 | 第2語 |
|---|---:|---:|---:|
| `Idle` | 0 | 0 | 0 |
| `Ready { id: 9 }` | 1 | 9 | 0 |
| `Done { count: 8589934595 }` | 2 | 3 | 2 |

`bool` は false が0、true が1。32ビット整数は1語、64ビット整数は下位、上位の順に2語。
符号付き整数には2の補数を使う。Rust の列挙型のメモリ表現に依存しない。
初期画像を指定しない Arena と、Pool の新規確保・再確保では全語をゼロにする。
最初が値付きのバリアントなら各整数は0、真偽値は false となる。
解放中は管理方式によって末尾語が空きリンクになる。世代と生存状態を検査してから
値を読むため、再確保前の参照は `InvalidRef` になる。

初期画像付き Arena の構築と取引内の読取では、範囲外のタグ、不正な真偽値、
非ゼロの未使用語を `OutOfBounds` として拒否する。
全語を同じ試行で読み、復号が成功してから `match` に渡す。
書込では右辺を評価して全語を準備し、Pool の宛先を再検査してから順番にログに積む。
競合時は読み直し、予算・容量の不足や明示中止のときは全ての仮書込を破棄する。
既存の構造体と `u32` の配置、ログとコミットの手順は変わらない。

## 容量と予算

- ローカル幅は `1 + max(各バリアントのフィールド数)`、共有幅 C は
  `1 + max(各バリアントのペイロード語数)`。両者の最大を与えるバリアントは異なり得る。
  上の State のローカル幅は2、C は3。Node は参照を含めて4語。
  [領域別の容量式](node_references.md#配置と検査)に代入すると
  `Arena<2, State>` は7語、FreeList の `Pool<4, Node>` は23語になる。
- バリアントは最大16個。ローカル幅は16以下で、列挙型の共有幅は最大31語。
  構造体の幅には各フィールドのローカル幅を加える。展開後256命令、
  共有語の一時値を含めて64レジスタまで。例えば、15個の64ビット整数を持つ
  バリアントを含む型は、Arena での全体読取に49レジスタ、同じ位置での
  読取と書込には81レジスタを要し、後者はコンパイル時に拒否される。タグとペイロードを個別に操作する命令は設けない。
- 読取と書込はそれぞれ C 回のセル操作と、列挙値ごとに復号または符号化の1命令を使う。
  これに場所の決定、世代・公開範囲の検査、取引本体の命令を加える。
  [上限の試験](../../crates/stm-compiler/tests/nodes.rs)で方式ごとに K、ログ数、レジスタ数を検査する。
- 変換は O(C) 時間、追加の一時領域はワーカーごとに O(C) 語。対象側でヒープを使わない。
  読書き数 r、w と線形ログ容量 R、W に対する1試行の本体は
  O(K + r(R+W) + wW)。1要求では試行上限倍まで。共有ストアのサイズは総セル数に比例する。
  実スタックサイズと実行時間はこの見積もりからは決まらない。

## 適用範囲と試験

[実行例](../../crates/stm-workloads/src/states.rs)と
[適合試験](../../crates/stm-conformance/tests/state_nodes.rs)は全7方式で、
固定長 Pool の FreeList、WorkerFreeList、Bitmap、HierarchicalBitmap と、
区画版でさらに Indexed を扱う。
[競合履歴](../../crates/stm-conformance/tests/opacity/enum_nodes.rs)は書き手または読み手を
各語の操作後に止め、明示中止を含む各接頭辞が逐次実行と整合することを検査する。
[コンテナの例](../../crates/stm-conformance/tests/container_match.rs)では
`List` の取出しと `TreeMap` の検索を同じ取引で行い、選ばれたアームだけを実行する。
