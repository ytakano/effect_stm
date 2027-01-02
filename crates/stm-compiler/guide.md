# 共有状態と区画版 Pool の生成・検証

[effect-stm-compiler の概要（英語）](README.md) · [ドキュメント総合索引](../../docs/README.md)

標準 API では `effect-stm-core` の `macros` を有効にし、[`pub shared`](../../docs/user/shared.md) に
値やコンテナを宣言する。コンパイラが容量から固定部と区画の配置を決め、各取引の
`READ_BOUND` と `WRITE_BOUND` の最大値を `Context<B>` の既定値に使う。
ホストで同じ共有宣言を検査するには `stm_compiler::containers::compile` を使う。
通常のアプリは `effect-stm-compiler` を実行時依存に加える必要がない。

以下は区画の形状や空き管理方式を明示するための
[型付き Layout](../../docs/user/advanced/typed_layout.md) の説明である。
`effect-stm-core` の `features = ["macros", "explicit-layout"]` と、必要な空き管理方式を有効にする。

`stm_module!` はビルド時に DSL を `effect-stm-ir` の検証済み命令に展開し、選択された方式ごとに Rust の本体を生成する。
`effect-stm-core` と `stm-workloads` は `no_std` のまま使える。試行でヒープを使わず、
固定部と公開区画に対して同じ STM の `Attempt` を使う。区画の予約、追加と再投入は
[ホスト所有者](../stm-host/guide.md)が取引の外で制御する。DSL の `free` はノードを空きに戻す。
[空の末尾区画の回収](../stm-host/guide.md#空の末尾区画の回収)はホスト側で `try_trim` を明示的に呼び出す。

## 使い方

DSL の `SegmentedPool<S,L,T>` は最大 S 区画、1区画 L 個、[ノード型 T](../../docs/spec/containers/README.md) を表す。
T は `u32` または同じモジュールで宣言した型で、省略できない。S と L は正、U = S × L は
2³¹ 未満。区画版 Pool は一つのストアに1個とし、追加の値や配列には `Fixed<L, T>` を使う。
固定部では Fixed の宣言順を保ち、区画版のヘッダをその末尾に置く。

例えば `stm-workloads` の `explicit-layout` と `indexed` を有効にして [seglist](../stm-workloads/src/seglist.rs)
の `ListIndexed` を選ぶ。以下は構築済みの型付きストアを借りる関数である。

```rust
use stm::{Indexed, Policy, PoolOwner, SegmentedPool, SegmentedReport};
use stm_workloads::explicit::seglist::{self, Record, push};

pub fn insert<O: PoolOwner<Pool = SegmentedPool<2,1,Indexed,seglist::Node>>>(
    db: &seglist::ListIndexedStore<O>, worker: usize, value: Record, policy: Policy,
) -> Result<SegmentedReport<u32>, stm::Error> {
    type B = push::Bounds<Indexed>;
    let mut cx = seglist::Context::<O::Backend,
        { B::READ_BOUND as usize }, { B::WRITE_BOUND as usize }>::new();
    let call = push::bind(db, db.pool_for_worker(worker), value)?;
    Ok(call.run(&mut cx, policy))
}
```

`db.nodes()` はワーカー0を選ぶ。別の所有者のハンドルは `bind` で拒否し、形状、値型、
管理方式、リスト数が合わない束縛はコンパイル時に拒否する。未選択の方式には `run` も
`Bounds<M>` の定数も生成しない。優先リストは入力として固定し、再試行では同じ位置から探索をやり直す。

`pool_for_worker(worker)` が返すハンドルは所有者の借用と論理ワーカー番号の2語。
`bind` は所有者の一致を調べた後、J を使って `usize` の剰余を計算する。Worker 以外では優先番号を0とする。
`LayoutOwner<N>` が初期化実装を固定し、構築時にヘッダの位置、束縛時に最大 S 区画の末尾までの
論理スロットが `usize` に収まることを確認する。所有者 ID は各要求の再試行ループの直前に1回取得する。

| Cargo 機能 | 型 | 空きの選択 | 区画末尾の管理語数 |
|---|---|---|---|
| `free-list` | `FreeList` | 共通の先頭から取り出す | 0 |
| `indexed` | `Indexed` | 空き番号配列 A の末尾 A[F−1] から取り出す | L |
| `bitmap` | `Bitmap` | 下位語から最初の1を探す | ⌈L/32⌉ |
| `hierarchical-bitmap` | `HierarchicalBitmap` | 最上位から子の非空語をたどる | 各段 d = 0..h−1 の ⌈L/32^(d+1)⌉ の和 |
| `worker-free-list` | `WorkerFreeList<J>` | worker % J を起点に巡回する | 0 |

Worker は共通ヘッダ14語の後に J−1 個の先頭を追加する。番号 x の所属は (x−1) % J。
既定は J = min(4,U)。DSL の `pub mod` の前に `#[worker_lists(3)]` を置くと J を固定できる。
1 ≤ J ≤ U を要求する。Indexed は区画専用。返却時には A[F] が0であることを調べて番号を入れる。
ビットマップでは段 d の通算語 q を、ゼロ始まりの位置 q × 32^(d+1) が属する区画に置く。
未公開の範囲と各段の最終語の余りは探索しない。配置は [Layout](../stm/src/segmented/layout.rs) を参照。

## 選択と再構成

- マクロで管理方式の指定がない場合、固定版は4方式、区画版は FreeList を生成する。
  `indexed` だけを選ぶと、固定版は4方式のままで区画版は Indexed になる。
  Cargo の機能は依存元間で統合される。選択したすべての方式で展開上限を満たす必要がある。
- `compile` は両方に FreeList、`compile_for` は指定された単一方式を適用する。
  固定 Pool のあるモジュールへの `compile_for(tokens, PoolPolicy::Indexed)` はエラーになる。
- マクロで明示した方式群を照合するには `compile_variants(tokens, &[...])` を使う。
  固定側の候補は Indexed を除いた指定順で、空なら従来の4方式。区画側は選択された FreeList を
  先頭に置く。片方の候補が尽きるとその先頭を再利用する。例えば `[Bitmap, FreeList]` は
  順に (固定 Bitmap, 区画 FreeList)、(固定 FreeList, 区画 Bitmap) を返す。
  `[Indexed]` は固定4方式のそれぞれと区画 Indexed を組み合わせる。非公開の helper も検査する。
  `Selection::WorkerLists` は属性か既定の J を使い、`PoolPolicy::WorkerFreeList(j)` では j を明示する。
- 区画版の取引直下にある従来の `K`、`READ_BOUND`、`WRITE_BOUND`、`PROGRAM_HASH` は
  FreeList 選択時はその値、他の場合は最初の方式の値になる。照合には具体的な方式の
  `Bounds::<M>` と同じ方式の `VerifiedProgram` を使う。

`effect-stm-ir` の列挙型を網羅的に `match` するツールでは、`PoolPolicy::Indexed` と、
`NodeStep` の `CheckCount`、`ReadIndex`、`CheckIndex`、`WriteIndex` を扱う分岐を追加する。
各命令の意味は [空き管理の命令定義](../stm-ir/src/pool.rs) にある。

## 上限と失敗

区画版の `READ_BOUND` には、各試行の開始時に所有者が表世代を照合するための1読取を含む。
この読取は下表の操作ごとの回数と DSL 本体の命令予算 K に含めない。
表世代の追加で区画版の `PROGRAM_HASH` が変わった。[旧版からの移行手順](../stm-host/guide.md#区画表のスナップショット)を参照。

試行中に最初に読んだ空き数を F₀ として保存する。解放が先でも同じである。
確保で F = 0 なら全書込を破棄し、`PoolExhausted` に所有者と必要数 F₀+1 を入れる。
F が正のときの候補欠落、未公開の番号、古い参照などは `InvalidRef`、
世代上限は `GenerationExhausted`。競合だけを初回込みの試行上限まで再試行する。
候補、F₀、終了理由は各試行で初期化する。

以下は理論上限。C は参照も含むノードの語数、a = 1+C、m = ⌈U/32⌉、h は U ≤ 32^h を満たす
最小の正整数で最大7。読書き回数はログでの重複排除前である。

| 方式 | 確保の読取 | 確保の書込 | 解放の読取 | 解放の書込 |
|---|---:|---:|---:|---:|
| FreeList | 5 | a+2 | 4 | 4 |
| WorkerFreeList | J+4 | a+2 | 4 | 4 |
| Indexed | 4 | a+2 | 4 | 3 |
| Bitmap | m+3 | a+2 | 4 | 3 |
| HierarchicalBitmap | h+3 | a+1+h | h+3 | 2+h |

各操作の検査、探索、更新、全フィールドのゼロ化を含む展開上限は1取引256命令、内部一時値を
含むレジスタは64個。単純なスカラー1確保と定数返却で、Bitmap は最大57語、Worker は
最大58リストに収まる。命令予算が静的上限 K 以上なら逐次課金しない。未満なら実行する
各命令の直前に課金する。部分経路でも空き数更新は探索・伝播から抜けた後に1回実行する。

共有領域は固定部 N と、公開区画ごとの L × a 語および表の管理帯を使う。管理操作や
バックエンドのメタデータは別途必要になる。ログ容量 R、W に対して、実行命令 I、読取 r、
書込 w の1試行の本体は O(I + r(R+W) + wW)。各段の位置計算には最大6個の下位段の
幅を加算する。初回込み A 試行なら本体の上限はその A 倍。ワーカーごとの作業領域は
O(R+W+1) で、管理配列のコピーは行わない。STM の検証、CAS、ロック保持と管理操作の
費用は [effect-stm-host](../stm-host/guide.md) に従う。

## ハンドルと呼出しのサイズ

Issue #24 移行前の x86_64 の release で `seglist` の2区画、各1ノード、2語の値を使って測定した。
FreeList 単独の7バックエンドと、5方式を同時に生成した35組で `Handle` は16バイト、
`push` と `sum` の `Call` は各32バイトだった。`bind` と `run` を呼ぶ測定用入口の
直接のスタック確保は各40バイトで、従来の FreeList 版と同じだった。戻り番地、呼出し先、
レッドゾーンは含めていない。別の ABI、最適化、値型、ログ容量でのスタック上限は別途確認する。

## 検査

ルートで次を実行する。TIR の不正入力、旧ハッシュとログ上限、内部命令、選択と型推論、
区画の配置・末尾語、混在マクロの Indexed 再構成を検査する。`segmented_api` は
外部所有者で大きな基点、`usize::MAX` の worker、不正なヘッダと全容量、ハンドルと
`Call` のサイズ、開始競合3回での所有者 ID 取得回数も検査する。

```sh
cargo +stable test --locked --all-features -p effect-stm-ir -p effect-stm-compiler -p effect-stm-macros -p effect-stm-core -p stm-workloads
for feature in free-list indexed bitmap hierarchical-bitmap worker-free-list
do
  cargo +stable test --locked -p stm-workloads --no-default-features --features "explicit-layout,$feature" --test segmented_api || exit 1
  for target in x86_64-unknown-none aarch64-unknown-none
  do
    cargo +stable check --locked -p stm-workloads --target "$target" --no-default-features --features "explicit-layout,$feature" || exit 1
  done
done
```

実行時の確定・中止、競合、各予算の照合は [stm-conformance](../stm-conformance/guide.md) を参照。
