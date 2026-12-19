# 並行実行の検査と再生

ルートで以下を実行する。通常のテストでも、停止点を使った C05〜C07 と C10、履歴検査器の単体テスト、
追加の同期ログを使わない C07 を実行する。`model` で有限探索が加わる。

```sh
cargo +stable test --locked -p stm-conformance --features model --test opacity
```

対象は `tests/opacity/explore.rs` の取引の組で、ワーカー 2、セル 2、各 1 試行、
試行ごとの読書き合計は最大 3 回。実行可能なワーカー間の途中交代を最大 2 回とする。
最初の選択と相手の終了に伴う交代は数えない。この境界内で選択列を全探索する。
結果の適用範囲はこの取引集合と `SeqCst` の境界内に限られる。

`target/stm-opacity/<方式ID>.txt` の `#` 行に条件と件数を、他の行にケース名と選択列を記録する。
各桁は実行するワーカー兼試行 ID で、SPI 操作の呼出、応答、バックエンドの load・store・CAS を
それぞれ 1 ステップとして進める。通信やローカル計算は選択の対象外とする。
各ケースの交代回数ごとに最初の選択列を自動再生し、履歴・要求結果・最終値を照合する。
個別に確認するには、記録した行を `STM_REPLAY` に指定する。

```sh
STM_REPLAY="$(grep '^c05 ' target/stm-opacity/global-try.txt | head -n 1)" \
  cargo +stable test --locked -p stm-conformance --features model --test opacity \
    replay_global -- --ignored --nocapture
STM_REPLAY="$(grep '^c05 ' target/stm-opacity/tl2-bounded.txt | head -n 1)" \
  cargo +stable test --locked -p stm-conformance --features model --test opacity \
    replay_tl2 -- --ignored --nocapture
STM_REPLAY="$(grep '^c05 ' target/stm-opacity/norec-bounded.txt | head -n 1)" \
  cargo +stable test --locked -p stm-conformance --features model --test opacity \
    replay_norec -- --ignored --nocapture
```

TL2 では時計と版付きロックの読取も `Load` として 1 ステップずつ実行する。
C10 では更新先のロック取得直後に保持者を止め、同じセルの読取競合を確認する。
NOrec では番号の読取を `Load`、既読値の再検証と候補の再読をそれぞれ `Candidate` として記録する。
C10 では更新者が CAS で奇数を取得した直後に止め、競合側が開始時に試行上限に達することを確認する。

検査器は各接頭辞で両方の逐次順を試し、実時間順と本体に返した値を照合する。
`Candidate` は未検証の値で、読取値としては `ReadOut(Ok(...))` を使う。
コミットの応答待ちは成功・中止の両方を許す。全試行の終了後には共有値も照合する。
違反時は同じディレクトリの `<方式ID>.failure.txt` に再生用の完全な選択列と最短の失敗接頭辞を保存する。
最後の応答の次に最終値、さらにその次に要求結果と各試行の終了理由・計数の一致を検査する。

## DSL 拡張の試験

`cargo +stable test --locked -p stm-conformance --test differential -- --show-output`
の `bounds` 行には取引、プログラムハッシュ、仮想レジスタ数、静的な命令・読取・書込上限、
試験時の容量、基準経路の結果と命令数を出力する。`observed` は中止と競合を含めて
各試行で観測した命令数・読取ログ長・書込ログ長の組で、重複を除いている。
命令数は参照実行で数え、各予算で AOT の操作列と結果も照合する。
`--release` でも同じ検査を行う。`--test sequential` は各方式と独立モデルで
100 seed × 1,000 要求を実行し、試験専用の SPI ラッパーから毎回全セルを再読する。

拡張取引の有限探索も `--features model --test opacity` で実行する。
`target/stm-opacity/<試験名>-<方式ID>.txt` にセル数、操作数上限、初期値、選択列、
完了件数と打切り件数を残す。交代上限、失敗接頭辞の記録と再生は標準試験と共通。
例えば `bits-global-try.txt` の `bit-flip` 行を `STM_REPLAY` に指定すると同じビットを
2要求が反転する履歴を `replay_global` で再生できる。

### 取引と上限

表の `K` は最長経路、`R` と `W` は異なるセルの静的上限。容量が下回る場合も、
実際に新しいログ枠が必要になった命令まで実行できる。
標準5負荷は `transfer.rs` で基礎となる取引の上限を固定している。

| モジュール | 取引 | K | R | W |
|---|---|---:|---:|---:|
| bank | read8 | 16 | 8 | 0 |
| bank | increment | 4 | 1 | 1 |
| bank | transfer | 11 | 2 | 2 |
| bits | test_and_set, bit_flip | 7 | 1 | 1 |
| bits | after_write | 23 | 0 | 1 |
| bits | guarded | 12 | 0 | 0 |
| ring | enqueue, enqueue3 | 16 | 2 | 2 |
| ring | dequeue, dequeue3 | 16 | 3 | 1 |
| ring | copy_at | 8 | 3 | 1 |
| ring | alias | 10 | 2 | 2 |
| loops | sum8 | 26 | 8 | 0 |
| loops | find8 | 35 | 8 | 0 |
| loops | fill8 | 25 | 0 | 8 |
| loops | stop | 38 | 0 | 3 |
| nodes | contains8 | 69 | 17 | 0 |
| nodes | pop_front | 14 | 3 | 2 |
| nodes | swap_front | 19 | 3 | 3 |
| nodes | child | 10 | 4 | 0 |
| nodes | edit | 16 | 3 | 3 |

`ring` は配列の後に先頭と末尾を置く。長さ256と3のそれぞれについて挿入と取出しを
各 seed で1,000件ずつ混ぜ、独立した `VecDeque` と突き合わせる。長さ3の並行試験では
空・満杯・折返しから各1件を試す。SPI 履歴を説明できる同じ逐次順で、FIFO の結果と
全5セルが一致することを求める。観測用のフックを使わない2スレッド試験も別に行う。

`loops` の `sum8` は初期値1命令、場所解決・読取・加算の8組と返却1命令で
26命令、仮想レジスタ25個。補助関数で探索する `find8` の先頭一致は7命令で終了する。
`sum8-fill8` は同じ8セルの総和と一括書込を並行させる。別に最後の読取直前で停止し、
競合時に引継ぎ変数と予算を初期化して先頭から再開する経路を確認する。

`nodes` の逐次試験では順序を入れ替えた0〜12個のノードに対し、先頭交換、探索、
先頭の切離しを各 seed で1,000組実行する。各操作後に独立した順序列から65セルを
復元し、切り離したノードの値とリンクも照合する。8件目での一致には16セル、
続きの有無の判定には17セルが必要になる。左右の子は3ノードの木で別に確認する。
`child` の静的上限は左右両方の命令を合算して4読取、実行時は片側の最大2読取。
`edit` は単一セルと右リンクまたは値の位置を重ねる。不正な符号を自分で書いた場合も
参照の読取時に拒否し、先行するルート更新ごと破棄する。

`nodes-<方式ID>.txt` は同じ先頭の切離し、先頭2個の交換と探索、不正な末尾リンクに
達する探索と切離しを記録する。初期リストは2件、各試行は読書き合計最大6回。
失敗した試行についても、呼び出したスロットの列が逐次実行の接頭辞であることを検査する。
別の試験で探索中に先頭を切り離し、楽観方式の再試行と Global Lock の競合上限を確認する。

`pop_front` と `swap_front` は非循環リストを前提にする。`swap_front` は異なる先頭2ノードが
ない場合（空、1件、先頭の自己リンク）に `WouldBlock` を返す。長い循環や複数親の検出は
行わない。`contains8` は循環時にも最大8件で探索を終え、続きがあれば `Aborted(3)` を返す。
