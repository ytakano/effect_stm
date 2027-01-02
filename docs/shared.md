# 共有状態 DSL の使い方

`stm_module!` の `pub shared` に名前、型、初期値をまとめる。取引はワーカーが借りているストアの値を読み書きする。
同じモジュールから二つのストアを作れば、値、空き領域、版、ロックはそれぞれ独立する。
`pub` は構築、取引、回収の API を公開する。生のセルや書換え用の参照は公開しない。

## 最小構成

Stable Rust、Edition 2024 を使う。例えばリポジトリ直下に独立した利用クレートを置く場合は
その `Cargo.toml` に以下を加える。既定の SS-STM を固定容量で使う。アロケータは不要である。

```toml
[workspace]

[dependencies]
effect-stm = { path = "../crates/effect-stm" }
```

次の例を `src/main.rs` に保存して `cargo +stable run` で実行する。

```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod counter {
        pub shared { count: u32 = 41 }
        pub transaction increment() -> u32 {
            let n = read(count) + 1;
            write(count, n);
            n
        }
    }
}

fn main() -> Result<(), Failure> {
    let db = counter::new()?;
    let other = counter::new()?;
    let mut worker = db.worker();
    assert_eq!(worker.increment()?, 42);
    assert_eq!(db.into_values().count, 42);
    assert_eq!(other.into_values().count, 41);
    Ok(())
}
```

固定容量のストアを直接使うときは、各スレッドで `db.worker()` を一度呼ぶ。
ワーカーは取引の作業領域 `Context` を持ち、成功時も失敗時も次の呼び出しで再利用する。
競合した場合だけ、同じ入力で初回を含め最大3回試行する。各試行の命令予算は取引ごとの上限 `K` である。
通知、ファイル入出力、任意の Rust 関数は取引の外で実行する。外部への通知は確定した結果を見て行う。

## 一緒に書き込むセルで版を共有する

`effect-stm` の既定機能には `version-groups` が含まれる。固定長と `#[growable]` の両方で、
`points::new()?` や `points::with_initial(initial)?` を使えば自動的に有効になる。
[座標を集計する例](../crates/effect-stm/examples/version_groups.rs)を次のコマンドで試せる。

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
[従来のセル別探索に戻す方法](../crates/effect-stm/README.md#セル別-ss-stm-のログ探索)も参照。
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
全体の共有を仮定しない。[推論の条件と上限](../plan/ss_version_groups.md#ビルド時の解析)を参照。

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
待機の上限については[ホストでの拡張と回復](#ホストでの拡張と回復)を参照。

更新ごとのロック取得は減り得るが、読取時には版の代表を引く費用がかかる。
[判定の根拠、費用、実測と反例](../plan/ss_version_groups.md)を参照。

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
  [反復と構造体の実例](../crates/stm-workloads/src/shared.rs)も参照。
- 実行時に回数が決まるときは `for i in 0..bounded(count, 216) { ... }` と書く。
  第2引数には1〜32,768の整数リテラルを指定する。ループに入るたびに `u32` 式 `count` を一度評価し、
  0なら本体を実行せず、上限を超えると `Failure::Stm(Fault::OutOfBounds)` で試行全体を中止する。
  各反復の添字 `i` は0から始まる `u32` で、本体内の変数とともにその反復でのみ使える。
  本体の `if` から `return` すると、その取引または補助関数が終了する。
  [2回の走査と早期終了の例](../crates/stm-conformance/tests/shared_model.rs)では、全件を確認してから書き込む。

### 反復間で値を引き継ぐ

取引の先頭に `local { 名前: 型 = 初期値, ... }` を置く。各変数は1試行の間だけ有効で、
ループの前後でも条件分岐の中でも更新できる。整数8型、`bool`、`f32`、`f64` と
参照を含まない構造体・列挙型のほか、[共有ノードの参照](#共有ノードの確保と解放)を使える。初期値には引数、定数、検査付きの演算・変換・構築式を使う。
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
[主鎖と隣接サイトの走査](../crates/stm-conformance/tests/shared_loops.rs)では内側が終了しても外側は続く。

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
| `[T; N]` | `get(i)`、`set(i, x)`、`len()`、[配列値との変換](#配列をまとめてキューに渡す) | Ns | Ns |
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

[辺を削除した後の到達判定](../crates/stm-conformance/tests/shared_search.rs)、
[最短距離の計算・連結成分の付け替え](../crates/stm-workloads/src/search.rs)、
[構造体のキューと64ビット配列を使った距離の集計](../crates/stm-workloads/src/search.rs)、
[初期化時間とピークメモリの実測](shared_search_validation.md)、
[型付き変数と容器の検証記録](shared_local_variables_validation.md)も参照。

## 8・16ビット整数

[センサーの例](../crates/stm-workloads/src/telemetry.rs)では、電池残量を `u8`、温度を `i16` とする。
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
[検証結果と資源の内訳](small_integers_validation.md)も参照。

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

[`calibration`](../crates/stm-workloads/src/calibration.rs) は `f32` の瞬時値と `f64` の積算値をまとめて更新する。
`record` は更新前の積算値を `previous` に残す。積算値の上位語でログが尽きると、先に書いた瞬時値も元に戻る。
`f32` は1セル、`f64` は下位語から2セルを使う。引数や戻り値のビット列は取引の外で `to_bits()` で調べられる。
ベアメタルでは[演算環境の条件](floating_point_validation.md#実行環境)も確認する。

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

[優先順位の例](../crates/stm-workloads/src/priority.rs)では `Rank { level: i16, ticket: u64 }` をキーにする。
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
比較関数を取引に渡す API は設けていない。[検証と資源の記録](comparison_validation.md)も参照。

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

[二つの始点から同じ終点を指す例](../crates/stm-workloads/src/shared_graph.rs)と
[資源・競合の検証記録](shared_node_references_validation.md)も参照。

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
[範囲と上限の契約](../plan/transactional_containers.md#利用例)を参照。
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
新規追加は `true` を返す。[辞書と固定長文字列の例](../crates/stm-conformance/examples/dispatch.rs)では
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
  [検証記録](shared_container_arrays_validation.md)を参照。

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
  [検証記録](shared_deque_index_validation.md)にストアとワーカーの容量、スタック使用量を示す。

## 試行上限の変更と実行結果の確認

試行上限を変えるには、`db.worker_with(policy)` を使う。
`Policy::max_attempts` は0を拒否する。1を指定すると競合時に再試行しない。
`worker_with` は指定した命令予算を全取引に適用する。`Policy` の初期値は1試行256命令なので、
長い取引には `with_instruction_budget` で必要な上限を指定する。

試行回数や競合理由を調べる場合は、同じ取引を `bind` と `run` で実行する。
`bind` が入力を拒否した場合は試行を開始しない。`run` の返すレポートには失敗時にも試行回数が残る。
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

他の方式を使うときは[バックエンドを有効にし](../crates/effect-stm/README.md#バックエンドを選ぶ)、
`counter::Stm::<Tl2>::new()?` のように構築時に型を指定する。`db.worker()` は方式をストアから引き継ぐ。

## ホストでの拡張と回復

既定の SS-STM で区画を追加するには `alloc` を有効にする。`std` を指定した場合も利用できる。
64ビット atomic とアロケータを備えた環境で使える。

```toml
effect-stm = { path = "../crates/effect-stm", features = ["alloc"] }
```

`#[growable(initial = I)]` は初期に I 件分の空きを見込む。要素の投入は取引で行う。
`#[growable]` は I=0 と同じで、許容範囲は 0〜N。拡張対象は空きノードを共有する。

### 宣言だけで自動拡張する

`new()` は宣言から最大バイト数を求め、初期区画だけを公開する。ワーカーは空き不足で試行を取り消した後、
必要な区画を追加し、同じ入力で取引をやり直す。

```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod journal {
        pub shared {
            #[growable]
            events: List<u32, 65>,
        }
        pub transaction append(id: u32) -> u32 {
            events.push_back(id);
            events.len()
        }
    }
}

fn main() {
    let db = journal::new().unwrap();
    let mut worker = db.worker().unwrap();
    assert_eq!(worker.append(42).unwrap(), 1);
    assert!(db.into_values().unwrap().events().eq([42]));
}
```

- バイト数を制限する場合は `journal::builder().memory_budget(1024 * 1024).build()?` を使う。
  予算はストア用で、ワーカーや待機・委譲用の領域は別に必要になる。
- 実行時の初期値は `with_initial(initial)` で渡す。必須の初期値があれば `build(initial)`、
  `SymbolId` を使えば最後の引数にシンボル表への参照を渡す。
- 構築とワーカーの初期化は `client::SetupError`、取引は `client::ExecutionError` を返し得る。
  `ExecutionError::Growth(status)` には回復に必要な権利も含まれる。下記の `Prepare` と `Publish` の場合は、
  ストアを消費する前に処理する。権利を破棄しても予約は解除されない。

### 追加上限を指定して実行報告を受け取る

通常の `run` は領域を追加しない。次の例では先にカウンターを書き、空き不足でその書込みも戻ることを確認する。

```rust
use effect_stm::{Policy, containers::Failure, stm_module};
use effect_stm::backends::SsStm;
use effect_stm::alloc::{GrowthPolicy, GrowthStatus, Host, Manager, run_with_growth};

stm_module! {
    pub mod journal {
        pub shared {
            count: u32 = 0,
            #[growable]
            events: List<u32, 65>,
        }
        pub transaction append(id: u32) -> u32 {
            write(count, read(count) + 1);
            events.push_back(id);
            read(count)
        }
    }
}

fn main() {
    let builder = journal::Stm::<SsStm>::hosted(Host);
    let budget = builder.maximum_bytes().unwrap();
    assert!(builder.initial_bytes().unwrap() < budget);
    let db = builder.budget(budget).new().unwrap();
    let mut cx = journal::Context::<SsStm>::new();
    let p = Policy::max_attempts(3).unwrap().with_instruction_budget(journal::append::K);
    let call = journal::append::bind(&db, 42).unwrap();
    assert_eq!(call.run(&mut cx, p).result, Err(Failure::PoolExhausted));
    assert_eq!(db.management().storage_info().unwrap().published, 0);
    let mut manager = Manager::<SsStm>::new(Policy::max_attempts(3).unwrap()).unwrap();
    let limit = GrowthPolicy { max_additions: 1, max_resubmissions: 1 };
    let run = run_with_growth(call, &mut cx, p, &mut manager, limit);
    assert!(matches!(run.status, GrowthStatus::Complete));
    assert_eq!((run.additions, run.resubmissions), (1, 1));
    assert_eq!(run.user.result, Ok(1));
    let state = db.into_values().unwrap();
    assert_eq!(state.count, 1);
    assert!(state.events().eq([42]));
}
```

初期予算を下回る構築は `InitError::Budget` になる。最大予算未満で始めると、論理上限に届く前に
追加が `GrowthError::ByteBudget` で止まり得る。管理処理は不足を所有者に照合し、空きが戻っていれば追加を省く。
公開した区画は再投入後の取引が中止されても残る。

- `run.user` は最後の利用者取引、`run.status` は管理処理の結果である。`Complete` のときも `user.result` を確認する。
  `user_counts` と `management_counts` で試行回数と競合回数を別々に集計する。
- `AdditionLimit`、`ResubmissionLimit`、`Reserve` では上限や予算と不足情報を確認する。
  `Prepare` や `Publish` の失敗が返した権利を保持し、[再公開・取消しの手順](../crates/stm-host/README.md#手動の予約と再投入)に従う。
- 末尾の空き区画は [明示的に回収](../crates/stm-host/README.md#空の末尾区画の回収)できる。
  版の上限で止まった場合は全利用者を停止し、[排他保守と予約の再開](rebase.md)を行う。

### 動的ストアで要求を委譲する

`features = ["delegation"]` で [委譲](../crates/stm-delegation/README.md) を使える。`std` もこの機能を含む。
複数のスレッドで一つの `Runtime` を共有し、ワーカーと管理用の作業領域はスレッドごとに作る。
以下はホスト上で1ワーカーを使って空き不足からの再投入を確認する例である。
`no_std` で委譲するときは `std::thread::yield_now` を[実行環境の待機関数](../crates/stm-delegation/README.md#no_std-での利用)に置き換える。

```rust
use effect_stm::prelude::*;
use effect_stm::alloc::{GrowthPolicy, GrowthStatus, Host, Manager};
use effect_stm::delegation::{Role, Runtime};

stm_module! {
    pub mod jobs {
        pub shared {
            #[growable]
            items: List<u32, 65>,
        }
        pub transaction append(id: u32) -> u32 {
            items.push_back(id);
            items.len()
        }
    }
}

let builder = jobs::Stm::<SsStm>::hosted(Host);
let budget = builder.maximum_bytes().unwrap();
let db = builder.budget(budget).new().unwrap();
let rt = Runtime::builder(&db)
    .max_attempts(8)
    .yield_hook(std::thread::yield_now)
    .instruction_budget(jobs::append::K)
    .build().unwrap();
let mut worker = rt.worker().unwrap();
let mut manager = Manager::<SsStm>::new(Policy::max_attempts(8).unwrap()).unwrap();
let growth = GrowthPolicy { max_additions: 1, max_resubmissions: 1 };
let call = jobs::append::bind(&db, 42).unwrap();
let run = worker.run_with_growth(call, &mut manager, growth).unwrap();
assert!(matches!(run.status, GrowthStatus::Complete));
assert_eq!((run.additions, run.resubmissions), (1, 1));
assert_eq!((run.user.result, run.user.role), (Ok(1), Role::Solo));
```

競合時に委譲された試行で空きが不足すると、担当者は不足情報を返す。
発行元が空きを再確認し、必要な区画を追加して同じ入力で再投入する。
`run.user.role` は最後の要求での役割を示す。`worker.run` と `worker.run_report` は区画を追加しない。

## 状態の回収と失敗理由

全ワーカーが終了して借用がなくなったら `db.into_values()` でストアを消費する。
単一の値も宣言名を持つ。コンテナは回収した `Values` を借用する読取り専用イテレータで走査する。
拡張版は `Result` を返す。未処理の予約は `GrowthError::InProgress` となるため、消費する前に解決しておく。
回収時に失敗してもストアの所有権は戻らない。

| 取引結果の `Failure` | 発生条件と呼出し側の対応 |
|---|---|
| `Empty`、`Missing`、`Limit` | 空からの取出し、対象なし、走査上限。データや探索条件を確認する |
| `Full` | 各宣言の上限に達した。取り出して空きを作るか宣言容量を再検討する |
| `StillReferenced` | 解放対象に向かう辺が残っている。ルートと参照欄を確認する |
| `PoolExhausted` | 公開済みノードの不足。拡張可能な場合は `shortage` と追加上限を確認する |
| `Stm(Fault::WouldBlock)` | 通常の `run` で `retry()` または偽の `check` が取引全体の終了理由になった。待機対応ストアの受付停止中にも0試行で返る |
| `Stm(Fault::Aborted(code))` | 明示中止。アプリケーションのコードを確認する |
| `Stm(Fault::OutOfBounds)`、`Stm(Fault::Arithmetic)` | 動的添字、変換、演算の失敗。入力を確認する |
| `Stm(Fault::Budget)`、`Stm(Fault::ReadFull)`、`Stm(Fault::WriteFull)` | 命令予算、読取ログ、書込ログの不足。生成定数を確認する |
| `RetryLimit { last }` | 競合で試行上限に達した。最後の理由と `reasons` を確認する |
| `Stm(Fault::WriterIdExhausted)` | DCTL・DCOTL の ID 発行不能。発行済みの作業領域を再利用する。版の保守では復旧できない |
| `Stm(Fault::VersionExhausted)`、`Stm(Fault::GenerationExhausted)` | 版またはノード世代の枯渇。版の保守でノード世代は巻き戻らない |
| `Invalid`、`Poisoned`、`Stm(Fault::InvalidRef)` | 所属、内部状態、ホスト管理状態を確認する |

`std` の既定の SS-STM で条件を待つには、`builder().waiters(n).build()` と
[`worker.wait()` または `worker.wait_async()`](retry.md) を使う。
独自ポートやイベントループで待つ場合は、共有する前に `with_waiters(port)` を呼び、`bind` で取引を束縛する。
通常の `run` による更新も通知される。固定長版では[実際に読んだセルに応じて起床先を絞る](retry.md#どの更新で起きるか)。
空や満杯のエラーで待つには、操作前に
`check` で対応する条件を明示する。同じ試行で別の処理を試すには [`or_else`](or_else.md) を使う。
区画の自動拡張は待機とは別に設定する。

## 資源の見積もり

- `CELLS` は全区画を含む最大物理セル数、`FIXED_CELLS` は区画管理ヘッダを含む固定部のセル数。
  共有値は1セル4バイトで、方式別のロック、版、区画表、世代履歴は別に数える。
  `INITIAL_SEGMENTS`、`SEGMENTS`、`PER_SEGMENT` は初期公開数、最大区画数、1区画のノード数を示す。
- `Context<B>` の読取・書込容量はモジュール内でそれぞれ最大の `READ_BOUND` と `WRITE_BOUND`。
  ワーカー数 P に対するログ領域は O(P×(R+W))。計測などで `Context<B,R,W>` と明記するときは、
  実行する全取引の上限を満たすことを確認する。管理取引には `growth_bounds()`、`trim_bounds(k)` を使う。
- `alloc` と64ビット版 SS-STM では、[ワーカー別のログ拡張](ss_growing_logs.md)を選べる。
  `builder().log_growth::<R, W>(limits)` の R と W はインライン件数。追加領域は各ワーカーが保持し、
  `release_log_blocks()` で解放する。区画ストアでは最大8,192区画。参照表のスタックも見積もる。
- 作業領域があれば、上記のログとは別に全ワーカーで 4×P×`LOCAL_WORDS` バイトの配列を持つ。
  [型ごとの語数と初期化費用](#試行だけに使う作業領域)を参照。
- 直接実行の `worker()` は各取引の `K`、委譲版はモジュール内の最大 `K` を命令予算にする。`Policy::max_attempts` の命令予算は初期値が256で、
  取引の `K` 以上なら逐次の残量検査を省き、未満なら実行経路に従って消費する。
  `run_metered` は常に残量を検査する。`TEMP_WORDS` は値変換、レジスタ、分岐の退避領域の保守的な語数で、
  機械語のスタック高水位は別に測る。試行上限 A、条件待ちの再投入上限 U、拡張の再投入上限 G なら
  利用者試行は最大 A×(1+U+G) 回。ワーカーの既定値は A=3、条件を待つ場合は U=64、自動拡張では
  G=`SEGMENTS` で、使わない機能の上限は0と数える。区画の追加上限も `SEGMENTS` である。
  ログも自動拡張する場合、利用者試行の上限は A×(1+U+G+`limits.max_resubmissions`) 回となる。
- 初期化と回収には固定配列の符号化・復号がある。固定部にコンテナを含む場合、回収した物理画像と復号した値・配列が共存する。
  委譲版の構築では固定部を値渡しする。固定配列が大きい場合は特にデバッグビルドで、構築時の
  スタック使用量を実行時のワーカー領域とは別に確認する。
  ホスト回収では区画ごとに履歴バッファを拡げて値を移すため、構築予算の外に一時領域を要し、確保失敗もあり得る。
  [配置の計算](../plan/shared.md#必要ノード数)と[検証記録](shared_validation.md)に詳細を示す。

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
Arena の参照、従来の `Pool<L, T>` や管理方式の比較には [明示レイアウト](typed_layout.md)を使う。
`stm` で `macros` と `explicit-layout` を有効にする。旧ワークロードは
`stm-workloads/explicit-layout` を有効にして `stm_workloads::explicit` から読み込む。
二つの API は別々のモジュールで併用できる。Cargo で feature が統合されるため、標準だけの構成も独立に検査する。
