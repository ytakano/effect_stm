# 名前付きノード参照

> [保存資料](../README.md) · 当時の計画と記録です。本文中の作業指示や未完了項目は現在の予定に含みません。

[Issue #24](https://github.com/ytakano/effect_stm/issues/24) で固定リンク数を廃止した。
[単方向リストと木](../../crates/stm-workloads/src/chains.rs)、
[双方向の参照と補助関数](../../crates/stm-workloads/src/named_references.rs)、
[区画をまたぐリスト](../../crates/stm-workloads/src/seglist.rs)に実行可能な取引がある。

## 宣言と取引

次の `pop` は先頭ノードの `item` と `next` を同じ試行で読む。
`Ref<Node>` はこの型のノードと同じ領域に属する。補助関数の `Ref<p>` は
領域引数 `p` に属し、展開時に実引数の領域に置き換わる。

```rust
stm::stm_module! {
    pub mod example {
        pub struct Reading { id: u32, value: u32 }
        pub struct Node { item: Reading, next: Ref<Node> }

        fn successor(p: Pool<4, Node>, r: Ref<p>) -> Ref<p> {
            read(p[r].next)
        }

        pub transaction prepend(p: Pool<4, Node>, x: Reading) -> u32 {
            let fresh = alloc(p);
            let head = read(p.root);
            write(p[fresh], Node { item: x, next: head });
            write(p.root, fresh);
            1
        }

        pub transaction pop(p: Pool<4, Node>) -> Reading {
            let head = read(p.root);
            if is_null(head) { retry(); }
            let item = read(p[head].item);
            write(p.root, successor(p, head));
            free(p, head);
            item
        }
    }
}
```

`read(p[r])` は全体、`read(p[r].item)` は値の構造体、
`read(p[r].item.id)` は識別子だけを読む。`let x = read(p[r]);` の後は
`x.next` を同じ試行のローカル参照として使える。参照を含むノード型は
Rust では予約の型を区別するためにだけ使う。公開取引の引数や戻り値には
参照もそれを含む値も指定できない。参照と整数の変換もできない。
ノードはスカラー、同じ型を指す参照、スカラーだけからなる構造体、
[列挙値](enum_nodes.md)を持てる。
値による再帰は許さない。一つの配置には複数の Fixed と、最大一つの Arena または Pool を置ける。

## 移行手順

| 旧記法 | 新記法 |
|---|---|
| `Arena<L,D,T>`, `Pool<L,D,T>`, `SegmentedPool<S,L,D,T>` | `Arena<L,T>`, `Pool<L,T>`, `SegmentedPool<S,L,T>`。1語のスカラーにも `u32` を明記 |
| `p[r].link[0]`, `p[r].link[1]` | 宣言した `p[r].left`, `p[r].right` など |
| `p[r].value` | ノード全体は `p[r]`。値を別に持つ場合は宣言した `p[r].item` など |
| `with_typed_arena::<L,D,T>(base)` | `nodes: Arena<L, T>` を宣言し `ArenaInit` を渡す |
| `with_typed_pool::<L,D,T,M>(base)` | `nodes: Pool<L, T, M>` を宣言し `with_layout` で構築 |
| `PoolStore<B,N,S,L,D,T,M>` | `nodes: SegmentedPool<S, L, T, M>` を宣言し `stm_host::segmented` を使う |

未使用のリンクを除き、必要な参照だけを宣言する。旧データは論理値と接続関係から
再構築し、古いプログラムハッシュや物理配置を流用しない。
[型付き初期化](../../docs/user/advanced/typed_layout.md)では root と全ノードの参照を `Option<u32>` で表し、
`Some(i)` の論理添字が領域内かをストア構築時に検査する。
`list8` は計測前に同じ初期画像を検査して読み込む。旧リビジョンとも比較する
外部ドライバだけはビルド先に応じて旧構文を選べる。

## 配置と検査

共有セルは32ビット。宣言順に隙間なく格納し、参照は1語、64ビット整数は
下位・上位の2語を使う。[列挙型](enum_nodes.md)にはタグ1語と最大ペイロード分を使う。全フィールドの合計を C、固定長の管理語数を H とする。

| 領域 | セル数 |
|---|---|
| Arena | `1 + L × C` |
| Pool | `2 + L × (1 + C) + H` |
| SegmentedPool の1区画 | `L × (1 + C) + 方式別の管理語数`。固定ヘッダは別途必要 |

上の Node は C=3。FreeList で4ノードを使うストアは19語。
Reading だけを格納する Arena は4ノードで9語となる。
FreeList と WorkerFreeList は空きノードの最終語を次の空き番号に使う。
確保時には状態と世代を更新し、全 C 語をゼロにしてから参照を返す。
区画の追加・回収も同じ空きリンク位置を使う。
[コンテナ専用ストア](transactional_containers.md)の所属と管理語は独立した配置を維持する。

空参照は0。Arena は番号 1〜L を使い、不正な番号や空の逆参照は
`OutOfBounds`。Pool は[世代付き参照](dsl_extensions.md#世代付き参照)を使う。
全体の読取では各参照も検査してから値を渡す。書込は右辺の全評価後に元の宛先と
格納する各参照の生存を再検査する。古い参照は `InvalidRef` で中止し、
管理語を含めた全書込を破棄する。再試行は競合時だけで、参照を読み直す。

## 命令上限と検証

宣言を平坦化して16成分、展開後256命令、内部一時値を含む64レジスタを上限とする。
ノード全体の読書きは C 回、部分アクセスは指定したフィールドの語数分。
参照の検査には Arena で1命令、Pool で復号・状態読取・照合の最大3命令が必要。
区画版は公開範囲も読み、空参照の生存検査は省く。管理方式ごとの上限を
`Bounds<M>` の `K`、`READ_BOUND`、`WRITE_BOUND` で確認できる。
[検査用の取引一覧](../../crates/stm-conformance/tests/v2.txt)は左から取引名、方式、引数、
ハッシュ、命令数、レジスタ数、K、読取上限、書込上限を示す。

ストア構築は N セルに対し O(N)。1試行で読取 r 回、書込 w 回、線形ログの容量を
R、W とすると本体は O(K + r(R+W) + wW)。要求は試行上限倍まで。
共有領域は O(N)、ワーカー P 人のログは O(P(R+W))。再検証、CAS とロック保持は
各方式の既存の上限を新しい読書き数に適用する。試行中にストア全体をコピーしない。
実時間や実スタック量はこの見積もりからは決まらない。

[差分試験](../../crates/stm-conformance/tests/differential/named_references.rs)は
複数の参照を含む全体コピー、直接アクセス、再確保、異常な初期画像を検査する。
`cargo +stable test --locked -p stm-conformance --test differential named_reference_cases`
で予算と競合を変えながら再生できる。
