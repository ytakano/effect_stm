# OPT1 のホスト資源比較

x86-64 Linux、GNU nm・objdump、Python 3.11 以上、Python 3 対応の GDB（子プロセスの追跡を許可）、Stable Rust を使う。
G05 検査済みの通常版と同じソースのルートで実行し、比較対象ごとに新しい出力先を指定する。

```sh
python3 -B bench/opt/resources/measure.py results/vw/final-wide/stm-bench results/opt/resources-dev
```

- `symbols.csv` は指定した実行ファイルの G05 対象全関数について、nm のシンボル長と
  objdump で入口から連続する push と rsp の即値減算の合計をバイトで記録する。
  途中の調整、red zone、呼出先、戻り番地を含めない静的な推定で、単一方式ビルドの総量は別途測る。
- `layout.csv` と `stack.csv` は手元のソースから作る別の計測用実行ファイルによる。
  物理配置を指定するこのプローブでは、`stm-workloads/explicit-layout` がある版では同 feature を有効化し、
  `stm_workloads::explicit::bank` を使う。G05 対象の標準版とはビルドを分ける。
  `metadata.txt` に両実行ファイルの SHA-256 と rustc の情報を残す。Global Lock は版幅適用外、
  残りは接尾辞 `-64` が64ビット、なしが32ビット。型のサイズとアラインメントはバイト単位。
  ストアのセル単価は store1024 と store256 の差を768で、store256 と store64 の差を192で割る。
  Context は Scratch を含む。区画はセル単体の型だけを測る。
- 高水位は固定長の N=1024、R=16、W=8、単一スレッドで各方式を1回ずつ観測する。
  初期化は配列の作成から Stm と Context の構築まで、送金はセル0から1への1単位の
  束縛・実行・結果確認まで（試行上限1）。最後に全セルを照合する。GDB が各区間の直前に
  マーカー入口の rsp より下の512 KiB を 0xa5 で埋め、直後に最も深く変更されたバイトまでの距離を測る。
  事前に1 MiB のスタックを使ってページを準備する。観測範囲末端の4 KiB に変更があれば失敗する。
  呼出側に確保済みの状態、戻り番地の8バイト、未書込みや同じ値に戻った領域は検出対象外。
  実際のベンチ全体や競合・再試行・区画操作の最大使用量はこの値から推定できない。
