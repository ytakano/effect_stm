# I27　公開セル API の廃止と型付き Layout への移行

> [保存資料](../README.md) · 当時の計画と記録です。本文中の作業指示や未完了項目は現在の予定に含みません。

[Issue #27](https://github.com/ytakano/effect_stm/issues/27) を [実装計画 第9.2節](rust_stm_implementation_plan.md#92-実装順) の I21 に続く作業とする。
専用ブランチで I27-1〜8 を実装した。[PR #31](https://github.com/ytakano/effect_stm/pull/31) をマージし、ローカルの `main` に反映した。
続く[共有状態 DSL の実装と利用ドキュメント整備](shared.md)（SH1〜SH7）も完了した。以降は[実装計画 第9.2節](rust_stm_implementation_plan.md#92-実装順)に従う。

アプリケーションは型付きの値、領域、領域内の論理添字だけを扱う。`u32` は通常の値型として残す。
バックエンドの `AtomicU32`、`SeqCst`、セル単位のログ、コミット手順と `stm-spi` の契約は維持する。
一つのストアには複数の固定長領域と、必要に応じて一つの Arena または Pool を置く。
複数 Pool への一般化は対象外とする。

## 1. 公開 API

[実行できる移行例](../../docs/user/advanced/typed_layout.md)と[段階別の検証記録](../../docs/validation/typed_layout.md)を参照。
`stm_module!` の通常の取引と補助関数の両方で、共有領域の要素型を必須にする。
省略時に `u32` を補う互換構文は残さない。要素型が欠けている箇所でマクロが診断し、修正例を表示する。

| 拒否する DSL | 移行例 | 用途 |
|---|---|---|
| `Var` | `Var<u32>`、`Var<Account>` | 1要素 |
| `Array<8>` | `Array<8, u32>`、`Array<8, Account>` | 連続する8要素 |
| `Arena<32>` | `Arena<32, u32>`、`Arena<32, ListNode>` | 固定配置したノードとルート |
| `Pool<64>` | `Pool<64, u32>`、`Pool<64, Node>` | 最大64ノードの確保と解放 |
| `SegmentedPool<4, 64>` | `SegmentedPool<4, 64, u32>`、`SegmentedPool<4, 64, Node>` | 最大4区画、各64ノードの確保と解放 |

### 単一値と送金

単一の `u32` は `bank::Stm::<B>::with_layout(bank::Layout::fixed::<u32, 1>([10]))?` で構築する。
送金では同じ領域から二つのハンドルを取得する。DSL の引数を
`transfer(from: Var<u32>, to: Var<u32>, amount: u32)` に変更し、既存の本体と `bind → run` を維持する。

```text
let db = bank::Stm::<B>::with_layout(bank::Layout::fixed::<u32, 2>([1000, 500]))?;
let from = db.values().at(0)?;
let to = db.values().at(1)?;
let report = bank::transfer::bind(&db, from, to, 100)?.run(&mut cx, policy);
assert_eq!(report.result?, 900);
assert_eq!(db.into_values(), [900, 600]);
```

`at(i)` は領域内の0始まりの要素を選ぶ。`array()` は領域全体、`slice::<L>(start)` は連続する L 要素を借用する。
配列と要素の重なりは同じ型の要素境界で許し、`same_slot` とログの重複排除を維持する。
ハンドルの寿命はストアの借用に結び付ける。所有者を `bind` で照合し、同じ型の別ストアは `ForeignStore` で0試行のまま拒否する。
取得時の範囲違反は試行開始前、DSL の動的な添字の違反はその試行中に `OutOfBounds` とする。

### 名前付きの固定長領域

`stm_module!` 内の `pub layout` から初期値の型と領域ごとのアクセサを生成する。次の二つは独立した宣言例である。

```text
pub struct Account { balance: u64, frozen: bool }

pub layout Accounts {
    accounts: Fixed<2, Account>,
}

pub layout Ring {
    queue: Fixed<256, u32>,
    head: Fixed<1, u32>,
    tail: Fixed<1, u32>,
}
```

```text
let db = accounts::Stm::<B>::with_layout(accounts::Accounts {
    accounts: [
        accounts::Account { balance: 1000, frozen: false },
        accounts::Account { balance: 500, frozen: true },
    ],
})?;
let account = db.accounts().at(0)?;
let report = accounts::deposit::bind(&db, account, 100)?.run(&mut cx, policy);
```

`deposit(account: Var<Account>, amount: u64)` は `read(account)` で値を取り出し、凍結を確認してから
`write(account, Account { ... })` で値全体を更新する。2口座で内部は6セルを使う。`balance` の片側や
`frozen` の格納語を `Var<u32>` として取り出せないようにする。
Ring は `queue`、`head`、`tail` をそれぞれ型付き配列で初期化し、`db.queue().array()`、
`db.head().at(0)?`、`db.tail().at(0)?` を `bind` に渡す。

`Fixed<L, T>` には DSL の整数、真偽値、参照を含まない構造体と列挙型を格納できる。
ルート、リンク、世代、空き管理語は追加しない。参照を含む型には [Arena または Pool の規則](node_references.md)を適用する。
Arena の初期値には値と接続関係を与える。ルートと各参照は初期化専用の `Option` と論理ノード添字で表し、
範囲と領域を検査してから内部表現に変換する。試行中の参照は外に持ち出せない。

### 固定長 Pool と区画版 Pool

```text
pub struct Node { value: u32, next: Ref<Node> }

pub layout FixedList {
    nodes: Pool<1024, Node, FreeList>,
}

pub layout GrowingList {
    nodes: SegmentedPool<16, 256, Node, FreeList>,
}
```

```text
let fixed = list::Stm::<B>::with_layout(list::FixedList::empty())?;
let layout = list::GrowingList::new()
    .initial_segments(2)
    .byte_budget(1024 * 1024);
let growing = list::Stm::<B>::with_layout(stm_host::segmented(layout))?;
```

要素型、容量と空き管理方式はレイアウト宣言に含める。取引引数は表の形で方式から独立させる。
`db.nodes()` から対応する型のハンドルを得る。ワーカー別の方式では優先リストを選ぶ既存の機能を維持する。
両版で `alloc` と `free` を共通にし、固定長は FreeList・WorkerFreeList・Bitmap・HierarchicalBitmap、
区画版はさらに Indexed を選べるようにする。固定長は満杯時に `WouldBlock` で終了する。

区画版の例は初期512ノード、最大4,096ノードである。初期区画数は0から最大区画数までとし、
[共有予算](../../crates/stm-host/README.md#世代履歴と共有予算)に収まることを構築時と追加時に検査する。
初期費用には所有者、記述子と初期区画を含める。予約中・退役中の実体や回収後の世代履歴も計上する。
上限までの領域を一括で確保しない。追加、末尾回収、再追加、排他的リセットの契約を維持する。

## 2. 実装の境界

- **配置と生成**　`stm-compiler` が領域名、型、長さ、方式を検査し、具体的な宣言ごとに固定部のセル数 N と各領域の位置を決める。
  要素幅を C とすると Fixed は `L × C`、Arena は `1 + L × C`、固定 Pool は `2 + L × (1 + C) + 管理語数`。
  区画版には[既存のヘッダと方式別の区画配置](../../crates/stm-host/README.md#区画の配置と管理領域の決め方)を使う。
  長さ0、積・和・添字変換のオーバーフロー、不適合な方式や型を拒否する。
- **Stable Rust**　`B::Store<N>` の N は生成した具体的な定数とする。一般の型引数と長さの積を const 引数で計算する必要がないようにする。
  1語の `u32` 配列は `B::Store<L>` を直接使える。`Stm::<B>::with_layout` の戻り値はレイアウトに応じた型にし、アプリに N を指定させない。
  区画の所有と確保は `stm-host` に置く。ターゲット向け4クレートは `no_std`、unsafe 禁止、ヒープ割り当てゼロを維持する。
- **型検査と TIR**　`Argument::Cell`、`Argument::Array(L)` を `Var(Type)`、`Array(L, Type)` に統一する。
  `stm-ir` が型の同一性、添字、読み書きと比較を検証し、内部の語への展開を検証済みの操作に限定する。
  [整数・構造体](dsl_value_types.md)と[列挙型](enum_nodes.md)の符号化を再利用する。`u32` も同じ型検査を通す。
  全語の読み書きは同じ試行に含め、書き戻し開始前に検査を終える。命令・レジスタ・ログ上限を再計算する。
- **公開範囲**　生成したハンドルのフィールドとコンストラクタを非公開にする。生の `new([u32; N])`、`tvar(slot)`、
  `array(base)`、`arena(base)`、基点や生配列を受ける Arena・Pool 構築と生の `into_values` を公開 API から外す。
  単一の Fixed は `[T; L]`、複合配置は名前付きの型付き結果で回収する。Pool の管理情報は公開しない。
  区画版の `PoolOwner`、`Handle::bind`、コンテナの `LAYOUT`、`TOTAL` や管理用 API からも内部ストアや物理位置を取り出せないようにする。
  `#[doc(hidden)]` だけに頼らず、低水準 SPI を使う実体を非公開の所有者に包む。生セルの別名や破損画像の試験は内部へ移す。
- **参照実行と計測**　`stm-reference` で同じ型付き TIR を独立に評価する。既存 `u32` 取引は操作順、予算、ログ上限とハッシュの差を調べ、
  変更が必要な場合は根拠を記録して検査用一覧を更新する。異なる配置・プログラムの測定結果を混用しない。

## 3. ホスト側の自動拡張

区画版でも `call.run(&mut cx, policy)` は自動拡張しない。手動追加を残し、次の呼出しでのみ自動拡張する。

```text
let growth = GrowthPolicy { max_additions: 2, max_resubmissions: 3 };
let report = stm_host::run_with_growth(call, &mut cx, policy, &mut manager, growth);
```

領域を引数に取る通常の DSL では `run(self, ...)` が `Call` を消費する。
コンテナの `run(&self, ...)` は `Call` を借用する。
`run_with_growth` はどちらの `Call` も消費し、内部で同じ束縛済み入力を借用して再投入ごとに独立した要求を開始する。
任意のコールバックを取引本体に渡さない。
[区画追加と再投入](../../crates/stm-host/README.md#空き不足からの拡張と再投入)を次の順で利用する。

1. 各要求は初回の `begin` から数え、競合だけを `max_attempts` まで再試行する。
   実際の `alloc` が `PoolExhausted { owner, required }` で終了し、仮書込と試行資源を破棄した場合だけ管理処理に進む。
   `required` は途中の `free` を反映した既存の必要空き数をそのまま使う。コンテナでも実際の不足情報を要求する。
   公開エラーの合成で起動できないよう、生成した実行経路から直接受け取る。`WouldBlock`、明示中止、容量・算術・予算・世代の失敗では拡張しない。
2. 再投入枠がなければ予約せず終了する。残っていれば同じ所有者の `reserve` が空きを再確認する。
   空きが回復済みなら追加せず再投入する。追加枠を使い切った場合も空きの再確認を許し、新規予約を禁止する。
   不足が続けば他ワーカーの予約中は `InProgress`、区画上限は `Capacity`、予算上限は `ByteBudget` とし、実行器の上限到達と区別する。待機や無制限の再要求はしない。
3. 予約権を得たら取引外で1区画を `prepare` し、管理取引で `publish` する。公開成功時だけ追加数を増やし、同じ入力を再投入する。
   再投入ごとに再投入数を増やし、新しい試行で区画表と参照を読み直す。公開後に利用者取引が失敗しても公開済み区画は残る。利用者取引の部分更新は残さない。
4. 準備失敗時は既存の取消し結果を返す。公開失敗時は `Prepared` を保持して返し、同じ実体の再公開または明示取消しを可能にする。
   取消し失敗時は `Cancellation` と原因を返し、予約予算を維持する。`Drop` で管理取引を開始しない。
   [保守時の退避と再開](../../crates/stm-host/README.md#区画版の排他保守と再開)も検査する。

戻り値は `#[must_use]` とし、利用者取引の最終結果、管理処理の終了理由と未完了の権利、追加数、再投入数、
利用者要求と管理要求それぞれの試行数・競合数を区別する。集計時の整数の周回を防ぐ。

### 資源上限

以下は理論上の見積もり。1試行の命令数 K、物理読取回数 r、書込回数 w、ログ容量 R・W に対して
本体は `O(K + r(R+W) + wW)`。方式別の再検証、CAS、ロック保持とコミットの費用は別に評価する。
型付き1要素の変換は `O(C)`、ハンドル取得は `O(1)`。通常試行ではストア全体をコピーしない。
固定部は共有 `O(N)`、ワーカー P 人のログは `O(P(R+W))`。変換の一時値と区画版の借用領域、初期化・回収時の配列コピーは分けて調べる。

試行上限 A、追加上限 G、再投入上限 U で、利用者取引は1要求あたり最大 A 試行、自動拡張を含めて最大 `A × (1 + U)` 試行。
上の例で A が4なら最大16試行、追加成功は最大 `min(G, U)` の2区画。空き再確認を含む予約判定は最大 U 回。
管理要求ごとの試行上限と `growth_bounds()`、区画の初期化・取消し費用を別に計上する。実時間、コードサイズ、スタック高水位は実測と区別する。

## 4. 実装順と受入条件

同じ専用ブランチで以下の順に進める。構文の変更と既存 DSL の機械的な書換えは同じ段階で行い、旧構文を再導入しない。

| 完了 | 段階 | 作業と受入条件 |
|---|---|---|
| [x] | I27-1　固定長の基礎 | 全領域の要素型を必須にし、型省略の拒否を検査。単一の `u32`、送金、配列の範囲・別ストア・同一要素の別名を確認 |
| [x] | I27-2　値型と TIR | 整数、真偽値、構造体、列挙型を両予算経路で参照実行と照合。同じ幅の異なる型、部分語への迂回、途中失敗、競合と中止試行の全観測を検査 |
| [x] | I27-3　複合配置と Arena | ring、array-sum8、list8 を移行。部分配列の境界、ルートとリンクの初期化、不正参照、複数領域の一括更新・中止を確認 |
| [x] | I27-4　固定長 Pool | 7バックエンド × 4管理方式で確保・解放、世代、枯渇時に増えないこと、失敗後の再利用を検査 |
| [x] | I27-5　区画版 Pool | 7バックエンド × 5管理方式で初期0区画、上限、予算境界、固定部と区画の一括更新、回収・再追加、保守を検査 |
| [x] | I27-6　自動拡張 | 無効時、実際の不足以外、途中解放、他ワーカーによる空き回復と予約、両上限の0・境界、準備・公開・取消し失敗を検査。権利、予算、計数と再開後の再利用を確認 |
| [x] | I27-7　公開 API の移行 | コンテナ、既存データ構造、全ワークロード、ベンチ、試験、利用例、実装計画第2節を更新。旧 API と生セルへの抜け道を外部クレートから使えないことを検査 |
| [x] | I27-8　統合検証 | 下記の検査と両観点のレビューを完了し、回帰結果、資源差、未検証範囲を記録。Issue の完了条件を照合 |

[開発ガイド](../../AGENTS.md)と[第9.3節](rust_stm_implementation_plan.md#93-ciと測定のコマンド仕様)に従い、fmt、Clippy、ワークスペース試験、
両ターゲットのチェック、方式別ビルド、両版幅の回帰、差分試験、有限履歴、G05 と短縮試験を行う。
`model` 有効時は明示依頼がない限り `-- --skip exhaustive_` を付ける。依存を変更した場合は通常依存も検査する。
短縮試験は標準3方式120行・7方式280行・拡張3方式96行を照合し、欠落・重複・除外がないことを確認する。
既存の測定条件を保つための余白や配置の検査はベンチ内部に限定する。HX90 の本測定は後続工程で行う。

## 5. ブランチからマージ後の確認まで

1. 最新の `main` を基点に Issue #27 専用の別ブランチ（例 `feature/typed-layout`）を作る。開始時にローカルの差分と追跡先を確認し、無関係な変更を PR に含めない。
2. 専用ブランチで I27-1〜8 を実装し、テスト、移行例、検証結果をそろえる。コード生成と再試行の変更は開発ガイドに従い、正しさ・安全性と性能・計算量を独立にレビューし、修正後に再検査する。
3. 実装完了後にブランチを push し、`main` 向けの PR を作成する。本文に `Closes #27`、破壊的変更と移行方法、各段階の検証結果と未確認事項を記載する。
4. PR のレビューと必要な検査を通して `main` にマージする。PR のマージ先とマージ後のコミット、Issue #27 のクローズを確認する。
5. ローカルで `git switch main`、`git pull --ff-only origin main` を順に実行する。マージ後のコミットがローカルの `main` に含まれることと作業ツリーを確認し、PR と反映結果を報告する。ここまでを I27 の完了条件とする。
