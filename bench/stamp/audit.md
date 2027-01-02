# STAMP の release バイナリ検査

[実装計画の G05](../../plan/archive/rust_stm_implementation_plan.md#6-正しさの検査と比較への参加条件) のうち、
依存、リンク、生成された取引の呼出しを STAMP 用に検査する。
[runner.py](runner.py) は計測の事前検査で [audit.py](audit.py) を呼び、不一致時には開始しない。
Linux x86-64 の Stable Rust、LLD のリンクマップ、GNU nm・objdump の復号済みシンボルを対象とする。

リポジトリのルートで単独でも検査できる。リンクマップは [build.rs](../../crates/stm-bench/build.rs) が
release 時に `target/release/stm-bench.map` に生成する。別の feature でビルドした場合や
成果物を複数に分けて扱う場合には同じビルドの実行ファイルとマップを組にしておく。

```sh
cargo +stable build --release -p stm-bench --features stamp --locked
python3 -m unittest bench.stamp.test_audit
python3 -c 'from pathlib import Path; from bench.stamp.audit import audit; print(audit(Path("target/release/stm-bench")))'
```

## 判定条件

- `cargo +stable tree --locked -p stm-bench --features stamp --edges normal,no-proc-macro --prefix none`、
  リンクマップ、`nm -nSC --defined-only` と `objdump -dC --no-show-raw-insn` の全出力に、
  `stm-reference`、`effect-stm-ir`、`effect-stm-compiler`、`effect-stm-macros`、
  `stm-conformance`、`stm-fixtures` のパッケージ名または Rust のライブラリ名（`stm_ir` など）があれば拒否する。通常依存の木にはベンチ、STM、SPI、バックエンド、委譲を要求する。
- 各アプリで Global Lock、TL2、NOrec、DCTL、DCOTL、2PLSF、Multiverse、SS-STM の
  `run_with` と、生成された `Store::run` の計64関数を照合する。単一 Mutex は Global Lock と入口を共用する。
  17取引に対して NOrec と SS-STM の単一キー・複数キー委譲の `RuntimeWorker::run_report` も計68関数を確認する。
- 上の132関数に加え、独立した `Call::run` が残る取引については、同じ方式の `Store::run` の
  アドレス範囲内から当該取引への直接呼出しを要求する。復元用4取引も含めて最大168か所。
  関数の有無は nm とリンクマップの和集合で判定し、1つも確認できなければ失敗とする。
  検査数 `direct_calls` はビルドごとのインライン化で変わる。要求種別ごとの分岐は生成された
  [取引ディスパッチ](../../crates/stm-compiler/src/generate/dispatch.rs) で行う。
- いずれもリンクマップと nm の名前・アドレス・非ゼロサイズを照合し、逆アセンブリのラベルと先頭命令を確認する。
  LLD の末尾の `(.llvm.数字)` は除く。空、重複、欠落、検査途中の実行ファイル・マップ変更を拒否する。
  検査結果には `entries`、`direct_calls`、実行ファイルと上記4出力の SHA-256 を返す。
  検査の実行は計測の外で、結果に逆アセンブリ全文は含めない。出力にはパスとツールの版が影響する。

## 判定の限界

[4つのアプリ](../../crates/stm-bench/src/stamp/) は各取引の静的な命令上限 K が
アプリの予算以下になることをコンパイル時に検査する。
[実行部](../../crates/stm-bench/src/stamp.rs) は直接実行、委譲、復元にこの予算を設定し、
[生成器](../../crates/stm-compiler/src/generate.rs) は上限以上の予算で命令単位の課金を無効にする。
実行ファイルには低予算用のコードも残り得る。

シンボルの照合で直接確認できるのは名前を保った関数と明示的な呼出しまでである。
インライン化された本体の完全性、すべての間接呼出しの行き先、実行時に選ばれた分岐、
命令解釈や予算検査に相当する処理が機械語に一切存在しないことまでは証明しない。
現作業ツリーの通常依存と既存バイナリのソースが同一であることも、これだけでは保証できない。
別構成用の [G05 収集・レビュー](../g05.py) や実行時の時計・常駐・割当検査はそれぞれ別に扱う。
