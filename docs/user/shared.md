# 共有状態の宣言と初期化

[最小構成](getting-started.md)の依存設定を使う。名前と型を `pub shared` に宣言し、
初期値を宣言時に決めるか、ストアの構築時に与える。
[反復と作業領域](transactions.md#反復間で値を引き継ぐ)、
[コンテナとノード](containers.md)も同じ取引から利用できる。

## 送金と実行時初期化

`Initial` の各フィールドは宣言と同じ型を持つ。配列の添字は0始まりの `u32`。
ここでは口座を実行時に与え、件数の既定値だけを使う。入金先でのオーバーフローは先行する出金も取り消す。

```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod bank {
        pub shared {
            accounts: [u32; 3] = [1000, 500, 0],
            transfers: u32 = 0,
        }

        pub transaction transfer(from: u32, to: u32, amount: u32) -> u32 {
            if from == to { abort(1); }
            let a = read(accounts[from]);
            if a < amount { abort(2); }
            let b = read(accounts[to]);
            let left = a - amount;
            write(accounts[from], left);
            write(accounts[to], b + amount);
            write(transfers, read(transfers) + 1);
            left
        }
    }
}

fn main() -> Result<(), Failure> {
    let balances = [1000, 500, u32::MAX];
    let db = bank::with_initial(bank::Initial {
        accounts: balances,
        ..Default::default()
    })?;
    let mut worker = db.worker();
    assert_eq!(worker.transfer(0, 0, 100), Err(Failure::Stm(Fault::Aborted(1))));
    assert_eq!(worker.transfer(0, 3, 100), Err(Failure::Stm(Fault::OutOfBounds)));
    assert_eq!(worker.transfer(0, 2, 100), Err(Failure::Stm(Fault::Arithmetic)));
    assert_eq!(worker.transfer(0, 1, 100)?, 900);
    let state = db.into_values();
    assert_eq!(state.accounts, [900, 600, u32::MAX]);
    assert_eq!(state.transfers, 1);
    Ok(())
}
```

- 値は `u8`、`i8`、`u16`、`i16`、`u32`、`i32`、`u64`、`i64`、`f32`、`f64`、`bool`、モジュール内の参照を含まない構造体・列挙型と、その固定長配列を使える。
  初期値は型の合う定数、構築式、配列リテラル、`[value; N]` を受け付ける。長さ1の配列にも添字が要る。
- 一つでも値の `=` を省くと `new`、`Stm::new`、`Initial::default` は生成されない。
  `with_initial` に通常の共有値と配列をすべて渡す。初期値の検査と符号化は構築時に一度だけ行う。
- 整数定数、検査に成功する定数演算・型変換、構築した構造体のフィールド、分岐のない補助関数の戻り値から
  範囲外と分かる添字はコンパイルエラーになる。入力や共有値、制御フローに依存する添字はその式の実行時に検査する。
  `write(rows[i].amount, n)` 後の `read(rows[i])` には新しい金額が見える。全体を書いて個別フィールドを読んでも同様である。
- 共有名を引数、局所変数、パターンで再定義できない。整数の算術は検査付きで、整数の幅を変えるときは
  `cast::<u64>(x)` を使う。`if` と早期 `return`、網羅的な `match`、非再帰の補助関数、
  `for i in 0..8` のような固定回数の反復を使える。固定回数は1〜32回で、コンパイル時に展開する。
  [反復と構造体の実例](../../crates/stm-workloads/src/shared.rs)も参照。
- 実行時に回数が決まるときは `for i in 0..bounded(count, 216) { ... }` と書く。
  第2引数には1〜32,768の整数リテラルを指定する。ループに入るたびに `u32` 式 `count` を一度評価し、
  0なら本体を実行せず、上限を超えると `Failure::Stm(Fault::OutOfBounds)` で試行全体を中止する。
  各反復の添字 `i` は0から始まる `u32` で、本体内の変数とともにその反復でのみ使える。
  本体の `if` から `return` すると、その取引または補助関数が終了する。
  [2回の走査と早期終了の例](../../crates/stm-conformance/tests/shared_model.rs)では、全件を確認してから書き込む。

## 8・16ビット整数

[センサーの例](../../crates/stm-workloads/src/telemetry.rs)では、電池残量を `u8`、温度を `i16` とする。
`adjust(1, 1)` は電池残量を1から0に下げた後、温度の 32,767 + 1 で
`Failure::Stm(Fault::Arithmetic)` を返す。両方の値が元のままなので、同じ
`Context` で `adjust(1, -1)` を実行すると電池残量0、温度32,766になる。

式の整数リテラルはサフィックスを省くと `u32` になる。例えば `battery - 1u8` と書く。
宣言時の定数初期値では、従来どおりサフィックスなしの値を宣言型の範囲で検査する。
符号や幅を変えるときは `cast::<i16>(battery)` のように書く。変換先に収まらない場合や
符号付き最小値の符号反転、最小値と −1 の除算・剰余も `Arithmetic` になる。
シフト量は `u32` で指定し、左辺の幅以上なら失敗する。右シフトは符号付きだけ符号を拡張する。

各値は1セルを使う。たとえば `-1i8` は `0x000000ff` として格納し、読取時に上位24ビットを検査する。
同じ個数の `u32` と共有セル数は同じで、隣の値を読まずに個別に更新できる。
[検証結果と資源の内訳](../validation/small_integers.md)も参照。

## 浮動小数点

十進定数には初期値を含めて `1f32`、`0.5f64`、`2e-3f32` のように幅を付ける。
ビルド時に指定した幅へ直接丸める。無限大になる定数はコンパイルエラーになる。
式の `1` は `u32` なので、`f32` の変数に足すときは `x + 1f32` と書く。
整数や別の幅との混用、浮動小数点を含む `cast`、剰余・ビット演算・シフト、Rust のメソッド呼出しは使えない。

同じ型の四則演算は各段階で最近接偶数丸めを行う。ゼロ除算やオーバーフローでも
結果は NaN または符号付きの無限大になり得る。浮動小数点の例外で取引は中止しない。
四則演算で生じた NaN はその都度 `0x7fc0_0000` または `0x7ff8_0000_0000_0000` にそろえる。
コピー・入出力・格納は NaN を含む全ビットを保ち、単項 `-` は符号ビットだけを反転する。

```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod ratio {
        pub shared { last: f64 = -0f64 }
        pub transaction divide(x: f64, y: f64) -> f64 {
            write(last, x / y);
            read(last)
        }
    }
}

fn main() -> Result<(), Failure> {
    let db = ratio::new()?;
    let mut worker = db.worker();
    let nan = 0x7ff8_0000_0000_0000;
    assert_eq!(worker.divide(0.0, 0.0)?.to_bits(), nan);
    assert_eq!(db.into_values().last.to_bits(), nan);
    Ok(())
}
```

[`calibration`](../../crates/stm-workloads/src/calibration.rs) は `f32` の瞬時値と `f64` の積算値をまとめて更新する。
`record` は更新前の積算値を `previous` に残す。積算値の上位語でログが尽きると、先に書いた瞬時値も元に戻る。
`f32` は1セル、`f64` は下位語から2セルを使う。引数や戻り値のビット列は取引の外で `to_bits()` で調べられる。
ベアメタルでは[演算環境の条件](../validation/floating_point.md#実行環境)も確認する。

## 比較と木のキー

左右の型をそろえて `==`、`!=`、`<`、`<=`、`>`、`>=` を書く。結果は `bool` になる。
左辺と右辺をこの順で各1回評価し、比較に1命令を使う。異なる整数型の比較には明示的な変換が必要になる。
同じ形でも別々に宣言した型や、容量の違う固定長文字列同士は比較できない。
比較を重ねるときは `(x < y) == enabled` のように括弧を付ける。
コンテナ DSL は括弧のない比較を左から解釈するが、通常 DSL では比較の連鎖を拒否する。

| 型 | 比較規則 | Map・Set のキー |
|---|---|---|
| 符号付き・符号なしの8整数型 | 同じ型の数値順。負数と64ビット値も復号して判定 | 可 |
| `bool` | `false < true` | 可 |
| `f32`、`f64` | 同型で6演算。±0 は等しく、NaN が片方でもあれば `!=` だけが真 | 不可 |
| 浮動小数点を含み、全成分を比較できる構造体・列挙型 | `==` と `!=` のみ。列挙型は同じタグのときに有効なフィールドを比較 | 不可 |
| 全フィールドが全順序を持つ構造体 | フィールドの宣言順で最初に異なる値を使う | 可 |
| 全バリアントの全フィールドが全順序を持つ列挙型 | バリアントの宣言順。同じなら有効なフィールドの宣言順 | 可 |
| `SymbolId` | 辞書の登録順。異なる辞書の入力は `bind` が拒否 | 可 |
| `FixedStr<N>` | 正規化せず、有効な UTF-8 バイト列の辞書順 | 可 |
| 参照、参照を含む型、単位型 | 値としての比較は不可 | 不可 |

[優先順位の例](../../crates/stm-workloads/src/priority.rs)では `Rank { level: i16, ticket: u64 }` をキーにする。
`level` が小さい順に、同じなら `ticket` の小さい順に取り出す。
`promote` は `Rank { ticket, level }` と逆順で構築しても同じ規則で比較する。
順位が上がらない場合や移動先のキーが既にある場合は、先に取り出したジョブも元に戻る。

**宣言順を変更するとき**は、変更前の木から論理値を取り出し、新しい型に移して木を作り直す。
順序と範囲検索の結果が変わり、列挙型ではタグも変わり得る。
未使用の領域とパディングは比較に使わない。不正な格納表現は復号時に拒否する。

汎用コードでは `T: Codec` が保証する上位境界は `Copy` になった。
等値を使う関数と List の `contains` には `T: Codec + PartialEq`、
木のキーには `K: Codec + Ord` を明記する。Map の値は `V: Codec` のままでよい。
浮動小数点数は列の要素、Map の値に使える。`List.contains` で NaN は自身にも一致しない。
比較関数を取引に渡す API は設けていない。[検証と資源の記録](../validation/comparison.md)も参照。

## 一緒に書き込むセルで版を共有する

`effect-stm` の既定機能には `version-groups` が含まれる。固定長と `#[growable]` の両方で、
`points::new()?` や `points::with_initial(initial)?` を使えば自動的に有効になる。
[座標を集計する例](../../crates/effect-stm/examples/version_groups.rs)を次のコマンドで試せる。

```sh
cargo +stable run --locked -p effect-stm --example version_groups
```

ストアごとに無効化するには `points::new_ungrouped()?`、`points::with_initial_ungrouped(initial)?`、
またはビルダーの `.without_version_groups()` を使う。
`.version_groups()` で再び有効にでき、最後に指定した方が適用される。
従来の `Stm::new_grouped()` と `Stm::with_initial_grouped(...)` も使える。
`points::Stm::<SsStm>::new()?` のように明示したバックエンドは変わらない。

版共有だけを依存宣言で一括して外す場合は `default-features = false` と
`features = ["ss-pair-ro", "version64"]` を指定する。
[従来のセル別探索に戻す方法](../../crates/effect-stm/guide.md#セル別-ss-stm-のログ探索)も参照。
拡張や委譲を使う場合は以前と同じ `alloc` や `std` も指定する。
依存グラフの別経路から同じパッケージで `version-groups` が有効になる場合はストアごとの指定を使う。

この例の `add(i, x, y)` は、同じ添字の件数、X 座標の合計、Y 座標の合計を更新する。
コンパイラは同じ行の3セルに1個の版付きロックを割り当て、異なる行の版は分ける。
件数だけを読む `count_at` があってもこの関係は保たれる。
後から件数だけを変更する取引を加えれば、再コンパイル時に件数の版が独立する。
呼び出す順序や入力値について利用者が保証する条件はない。

件数を長さ N の配列に置き、各行の集計値を長さ 6N の別の配列に並べてもよい。
例えば、件数 `counts[i]` と `total[6*i+j]` の6要素（j は0から5）を必ず一緒に更新すると、
コンパイラは異なる配列の7セルを同じ行としてまとめられる。
反復回数が静的に分かる単純な `bounded` ループを解析し、途中終了や個別の書込みがある場合は
全体の共有を仮定しない。[推論の条件と上限](../spec/backends/ss_stm.md)を参照。

- 実行時の初期値には `points::with_initial(initial)?` を使う。
  シンボル表が必要な宣言では通常と同じ位置に表も渡す。
  既定ストアの型注釈は `points::Stm<SsStm>` から `effect_stm::DefaultStm<points::Initial>` に移行する。
  明示的に推論を選んだ場合は `effect_stm::GroupedStm<points::Initial>` を使える。
- `db.worker()`、取引の引数、算術の検査、失敗時の扱い、試行上限、論理セルごとのログ容量は従来と同じ。
  版を共有できる組が見つからなければ、この構築方法は通常の64ビット版 SS-STM を選ぶ。
- 値と固定長配列のほか、拡張するコンテナの要素も対象になる。同じ空きノードを再利用する
  全コンテナで、一緒に書き込むと分かる語だけをまとめる。リンク、世代、所有者、管理用の語と
  固定コンテナ内部はセル別のまま。明示レイアウトと32ビット版には適用しない。
- 自動拡張には `alloc`、条件待機と委譲を選ぶビルダーには `std` も有効にする。
  ビルダーで `.version_groups()` を呼ぶ位置は、各オプションの前後のどちらでもよい。
  `no_std` 環境で委譲するときは `delegation` 機能と明示的なポートを使う。

例えば `features = ["std"]` で、次のストアは件数と最後の番号に1版、
リストの各番号の2語に1版ずつを割り当てる。最初の追加時に区画を確保する。

```rust
# #[cfg(feature = "version-groups")]
# fn main() {
use effect_stm::prelude::*;

stm_module! {
    pub mod history {
        pub shared {
            count: u32 = 0,
            last: u64 = 0,
            #[growable]
            events: List<u64, 65>,
        }
        pub transaction append(id: u64) -> u32 {
            write(count, read(count) + 1);
            write(last, id);
            events.push_back(id);
            read(count)
        }
        pub transaction take() -> u64 {
            check(events.len() > 0);
            events.pop_front()
        }
    }
}

let db = history::builder()
    .memory_budget(1024 * 1024)
    .waiters(2)
    .delegation(2)
    .build().unwrap();
let mut worker = db.worker().unwrap();
assert_eq!(worker.append(42).unwrap(), 1);
assert_eq!(worker.wait().take().unwrap(), 42);
# }
# #[cfg(not(feature = "version-groups"))]
# fn main() {}
```

非同期の待機には `worker.wait_async().take().await` を使う。拡張の予算、失敗後の復旧、
待機の上限については[ホストでの拡張と回復](growth.md#ホストでの拡張と回復)を参照。

更新ごとのロック取得は減り得るが、読取時には版の代表を引く費用がかかる。
[版共有の判定と費用](../spec/backends/ss_stm.md)を参照。

## 明示レイアウトからの移行

| 従来の指定 | 標準の書き方 |
|---|---|
| `Fixed<1, T>`、`Fixed<N, T>` | `T`、`[T; N]` |
| `Var<T>`、`Array<N, T>` の引数 | 共有名を直接使い、選択する添字や先頭位置を入力にする |
| `pub store`、`RingQueue`、`RingDeque` | `pub shared`、`Queue`、`Deque` |
| `VecDeque<T, B>`、`TreeMap<K,V,F,H>`、`TreeSet<K,F,H>` | 最大要素数 N を決めて `Deque<T,N>`、`Map<K,V,N>`、`Set<K,N>`。拡張は `#[growable]` で選ぶ |
| `with_layout` と領域ハンドル | `new` または `with_initial`、`bind(&db, 入力…)` |
| `Context<B,R,W>` | 通常は `Context<B>`。計測や境界試験では明記可能 |

`Failure` を網羅する `match` には `Failure::StillReferenced` の処理を追加する。
`pub shared` の `Pool<T, L>` では入辺が残るノードを解放できない。
Arena の参照、従来の `Pool<L, T>` や管理方式の比較には [明示レイアウト](advanced/typed_layout.md)を使う。
`effect-stm-core` で `macros` と `explicit-layout` を有効にする。旧ワークロードは
`stm-workloads/explicit-layout` を有効にして `stm_workloads::explicit` から読み込む。
二つの API は別々のモジュールで併用できる。Cargo で feature が統合されるため、標準だけの構成も独立に検査する。
