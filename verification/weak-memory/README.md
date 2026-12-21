# EffectSTM の弱メモリ検証

[WM1 のイベント対応表](../../plan/weak_memory.md)で定めた公開操作を一つずつ変更する。
通常の Cargo ワークスペースからはこのディレクトリを参照しない。
特記しないコマンドはリポジトリのルートで実行する。

## WM1 のツールと対照試験

```sh
uv pip install --target results/wm/python z3-solver==4.13.4.0
export PYTHONPATH="$PWD/results/wm/python"
python3 -B verification/weak-memory/smt/test_memory.py -v
cargo +stable test --manifest-path verification/weak-memory/loom/Cargo.toml --locked -- --nocapture
```

- Python 3.14.7、[Z3 4.13.4.0](https://pypi.org/project/z3-solver/4.13.4.0/)。
  [6 試験](smt/test_memory.py)でメッセージ公開、store buffering、同じ値の再出現、RMW の排他、
  読取の一貫性、循環した同期を確認した。双方が別の位置に 1 を書き相手の位置を SC で読むとき、
  両方が 0 を読む制約は SC store で unsat、Release store で sat になる。
- Rust 1.99.1、[Loom 0.7.3](https://docs.rs/crate/loom/0.7.3/source/README.md)。
  [TL2 の 1 セルへの公開](loom/src/lib.rs)で SC 128 回、Release 194 回の探索が完了し、
  Relaxed まで弱める対照で新版・旧値・新版を検出した。
  Loom は SC アクセスを AcqRel として扱い、一部の load buffering を探索しないため補助検査に限る。
- [GenMC の導入、対照試験と実行手順](genmc/README.md)。C の RC11 と Rust のモデルの差は
  個々の読取り元と同期関係を照合する。ツール間の合意だけで検証範囲を広げない。

## Z3 で検査する規則

[実装](smt/memory.py)は [Rust の atomic 操作](https://doc.rust-lang.org/core/sync/atomic/)
が参照する C++20 のうち、独立した同幅の atomic 位置、2 スレッド、固定された有限の操作列を扱う。
フェンス、consume、混合幅の重複、非 atomic アクセス、コンパイラや CPU 固有の変換は扱わない。
候補の非 SC 操作は Release store のみ。Relaxed store は対照に限る。

1. 各位置の初期書込みを順位 0、後続の変更を 1 からの順列にする。load の `mo` は読取り元の
   順位、書込みの `mo` は自身の順位。RMW は直前の順位を読む。成功 CAS は期待値を要求する
   RMW、失敗 CAS は不一致を要求する load とする。値が同じでも順位をまとめない。
2. 各イベントの `hb` は happens-before で先行する相手の最後のイベント番号（なければ 0）。
   自スレッドの直前の番号を継承し、相手の Release または SC 書込みを読めばその番号との最大を取る。
   全 RMW は SC なので release sequence を延ばす各 RMW も先行書込みを acquire する。
   2 スレッドで相手から自分を経由して相手へ戻る経路は、相手のプログラム順に含まれるか、
   循環として拒否される。自分の未来の書込みは読めない。
3. [同一位置の一貫性](https://timsong-cpp.github.io/cppwp/n4861/intro.races)に従い、
   HB で並ぶアクセスの順位は非減少、後者が変更なら狭義増加とする。
   [SC 全順序](https://timsong-cpp.github.io/cppwp/n4861/atomics.order)は別の異なる整数 `sc` で表す。
   SC 同士のプログラム順、直接の同期、プログラム順で HB を両側から挟む関係を課し、
   同一位置で順位が小さい SC 操作と、同じ順位を読む SC load に対する書込みを先に置く。
   Release には SC 順位を与えない。
4. sat は指定した経路と制約の充足、unsat はその観測が対象グラフに存在しないことを示す。
   sat の場合は読取り元、変更順、実装での分岐条件と照合する。未モデル化の処理による追加の
   同期、到達不能経路、実時間順を確認するまで実装の反例として扱わない。
