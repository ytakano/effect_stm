# stm-reference のモデルと区画版の照合

[stm-reference の概要（英語）](README.md) · [ドキュメント総合索引](../../docs/README.md)

検証済み TIR をホストで逐次実行する。バックエンドと通常の取引には組み込まない。
検査側が `Store` で確定値、試行ごとの読書き、競合の位置、commit と abort を管理する。
`instruction` は失敗した命令を含め、実行した各命令の直前に呼ばれる。

## 共有状態の照合

[標準 API](../../docs/user/shared.md) は同じ宣言を `stm_compiler::containers::compile` で再構築し、
[containers::Model](src/containers.rs) に宣言順の型付き初期値を `with_initial` で渡す。
コンテナは空から始め、`publish` で公開区画数を反映する。取引中は論理値の複製を更新し、成功時にだけ確定する。
[生成コードとの照合](../stm-conformance/tests/shared_model.rs)は両方の命令予算経路で同じ入力を使う。
参照実行とその動的メモリは検証用のホスト内に限る。

## 区画版の実行

以下は `explicit-layout` の物理配置を検査する場合の手順である。

`program` は管理方式を指定して検証した取引、`store` はその方式の物理配置に対応する
検査用ストアとする。例は引数が区画版 Pool だけの取引で、`base` は固定部内の root の位置。
所有者は呼出し側で照合済みとし、空き不足の結果に同じ `owner` を含める。

```rust
let args = [stm_reference::Input::SegmentedPool { base, owner }];
let limit = std::num::NonZeroU32::new(2).unwrap();
let report = stm_reference::run_segmented_for_worker(
    &program, &args, &mut store, limit, 256, usize::MAX,
).unwrap();
```

`run_segmented` はワーカー番号0で同じ処理を行う。WorkerFreeList では
`usize` の全ビットを使って優先リストを選ぶ。分割数 J に応じて固定部末尾に J−1 語を追加する。
Indexed の番号配列、Bitmap と HierarchicalBitmap の各段は区画末尾に置く。
[位置の計算](src/pool.rs) は生成器やホストの配置関数を使わず、各語が表す先頭ノードから
所属区画を求める。予約済みの帯の幅は最大容量から、参照可能な番号とビットは実行中に読んだ公開数から求める。
未使用の帯も最大スロットの検査に含める。
[参照フィールド](../../docs/spec/containers/README.md)を含むノードの幅を C 語とすると、状態を加えた幅は 1+C 語。
FreeList と WorkerFreeList は空きノードの最終語を次の空き番号に使う。

試行を再開するたびに空き数の初回観測値と候補を取り直す。空き0での確保失敗では
初回の空き数 + 1 を返す。管理操作や区画の物理確保はこのインタプリタの対象外。
検証に使うレジスタと履歴はホストのメモリを使う。空き番号の選択は、FreeList と Indexed が定数回、
WorkerFreeList が最大 J 本、Bitmap が公開ノード数を32で割って切り上げた語数まで、
階層が最大7段である。階層の帯位置は各アクセスで下位の幅を合計するため、h 段の計算量は
1操作あたり最大 O(h²)。検査用の位置計算に伴う STM アクセスはない。

```sh
cargo +stable test --locked -p stm-reference
cargo +stable test --locked -p stm-conformance --test differential segmented::policies
```

[全方式の実ストアと独立モデル](../stm-conformance/guide.md#区画版の空き管理5方式) も参照。
