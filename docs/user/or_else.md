# `or_else` で複数のキューから選ぶ

緊急用と通常用のキューに仕事が届く。緊急の仕事を優先し、両方が空のときだけ待ちたい。
このときは [`pub shared`](shared.md) の取引内に `or_else({ ... }, { ... })` を書く。
左で `check` の条件が偽になるか `retry()` に到達すると、**同じ試行で右を実行する**。
取出しと処理件数の更新を一緒に確定できる。

## 実行例

[最小構成](getting-started.md#最小構成)の依存関係で、以下を `src/main.rs` として実行できる。
試行上限を1にしても、緊急用が空なら通常用の仕事を取り出せる。

```rust
use effect_stm::{Fault, Policy, containers::Failure, stm_module};
use effect_stm::backends::SsStm;

stm_module! {
    pub mod jobs {
        pub shared {
            urgent: Queue<u32, 8>,
            normal: Queue<u32, 8>,
            taken: u32 = 0,
        }

        pub transaction put_pair(high: u32, low: u32) -> u32 {
            urgent.push_back(high);
            normal.push_back(low);
            urgent.len() + normal.len()
        }

        pub transaction take() -> u32 {
            let job = or_else({
                check(urgent.len() > 0);
                urgent.pop_front()
            }, {
                check(normal.len() > 0);
                normal.pop_front()
            });
            write(taken, read(taken) + 1);
            job
        }
    }
}

fn main() {
    let db = jobs::Stm::<SsStm>::new().unwrap();
    let mut cx = jobs::Context::<SsStm>::new();
    let policy = Policy::max_attempts(1).unwrap();
    let put = jobs::put_pair::bind(&db, 42, 17).unwrap();
    assert_eq!(put.run(&mut cx, policy).result, Ok(2));

    let take = jobs::take::bind(&db).unwrap();
    for job in [42, 17] {
        let report = take.run(&mut cx, policy);
        assert_eq!(report.result, Ok(job));
        assert_eq!((report.attempts, report.conflicts), (1, 0));
    }
    let empty = take.run(&mut cx, policy);
    assert_eq!(empty.result, Err(Failure::Stm(Fault::WouldBlock)));
    assert_eq!(db.into_values().taken, 2);
}
```

## 何をやり直すか

| 発生したこと | 動作 |
|---|---|
| 左が値を返す | 右を実行せず、左の結果と仮書込みを使って先へ進む。左が成立し続けると右は選ばれない |
| 左で条件未成立 | 式に入った時点の仮書込みと値変数に戻し、右を試す。左で読んだ共有値も引き続き検証する |
| 両側で条件未成立 | 両側の変更を取り消して外側に伝える。取引本体を抜けると通常の `run` は `WouldBlock` を返す |
| 競合 | 試行全体を中止する。試行枠が残っていれば同じ入力で先頭から実行し、再び左を優先する |
| `abort(code)`、算術エラー、容量不足など | 理由を保持して試行全体を中止する。空のキューで `check` を省くと `pop_front()` は `Empty` で終わる |

例えば、式に入る前に `write(x, 10)` を実行し、左で `write(x, 20)` の後に `retry()` した場合、
右の `read(x)` は10を返す。コンテナの仮確保・解放も巻き戻す。
式の後の処理が失敗した場合、選び直しは行わない。例の `taken + 1` があふれると、
取出しも取り消して `Arithmetic` で終わる。後続の `retry()` も選択済みの式には戻らない。

## 枝の書き方

- 各枝の最後に、同じ型の値を返す式を書く。値が不要なら両方の末尾に `0` を置ける。
  `retry();` や `abort(code);` で終わる枝の値は不要。どちらにも結果がなければ終端でだけ使える。
- 左右から入口の束縛を参照できる。枝の中の `let` はその枝の中でだけ有効。
  枝から外へ `return` することはできない。DSL の補助関数内の `return` は関数呼出しに戻り、
  `retry()` は呼出し元の枝に伝わる。
- 選択式は入れ子にできる。`or_else({ or_else({ a() }, { b() }) }, { c() })` は
  条件未成立のたびに a、b、c の順で次を試す。2ブロックを取る構文は `pub shared` 専用。
  既存の補助関数呼出し `or_else(x, y)` は従来どおり使える。

## 待機と資源

両方が空なら [`poll`、`run_wait`、`run_async`](retry.md#実行方法を選ぶ) で更新を待てる。
登録は1呼出しにつき最大1枠。取引の先頭から両枝で実際に読んだ共有セルを依存先とし、
[その依存に対応する更新](retry.md#どの更新で起きるか)を受けて先頭から再確認する。
右だけに仕事が来ても毎回左を先に調べる。巻き戻した枝の書込先は、最終的に書かなければ通知の対象から外れる。
仮書込みの読戻しや区画表の開始時検査だけでは待てず、`EmptyReadSet` になる。
切替自体は試行数、競合数、`WaitStats::retries`、再投入数を増やさない。

[試行内の値変数](transactions.md#反復間で値を引き継ぐ)は、両枝のどちらかで変更し得るものだけを退避する。
フィールドの更新でも変数全体を保存する。対象が合計 H 語なら入口で保存と最大2回の復元のために
3H を課金する。試行専用の配列・容器を持つ取引では、補助関数を介しても `or_else` は使えない。

両枝で消費した命令予算と共有読取は累積する。書込枠は巻き戻した分を再利用できる。
生成された取引の `K`、`READ_BOUND`、`WRITE_BOUND` と、退避領域を含む `TEMP_WORDS` を確認する。
既定の `Context<B>` はモジュール内の全取引を実行できる容量を取る。
固定長・区画版の全8方式で利用できる。外部方式では選択式を使う取引の試行型に
[`BranchWrites`](../../crates/stm-spi/src/attempt_log.rs) が必要になる。
[仕様と上限の計算](../spec/waiting/README.md)、[検証と測定結果](../validation/or_else.md)も参照。
