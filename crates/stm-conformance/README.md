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
