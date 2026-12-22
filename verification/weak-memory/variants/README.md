# WM2 の Rust 実装回帰

ルートで Python 3 と Stable Rust を使う。引数なしで基準版と8候補を検査する。
既存の証跡の上書きを避けるため、再実行時は新しい出力先を `--out results/wm/replay` のように指定する。
候補を絞る場合は `run.py baseline tl2` のように ID を並べる。

```sh
python3 -B verification/weak-memory/variants/test_run.py
CARGO_BUILD_JOBS=4 RUST_TEST_THREADS=4 python3 -B verification/weak-memory/variants/run.py --out results/wm/expanded
```

一時ディレクトリに Cargo.toml、Cargo.lock、crates をコピーし、全構成に
[検査用モジュール](replay.rs) を追加する。ビルド成果物は再利用し、方式のソースは
毎回基準版に戻す。各候補で一つの呼出しだけを専用の `Release` store に替える。
従来の `SeqCst` 関数、CAS、Observer の通知と ID の表示規則は維持する。

### 実行入力の照合

基本検査は `<ID>/inputs.json`、追加検査は `<ID>/{debug,release}.inputs.json` に
一時コピーの SHA-256 を保存する。`copied` はコピー直後、`tested` は検査用モジュールと
候補の差分を適用した実行直前の状態で、終了時に再照合する。対象はルートの
`Cargo.toml`・`Cargo.lock` と `crates/` 内の全ファイル。各 `files` は
ルート相対パスからファイル内容の SHA-256 への対応表、`sha256` はその表を
Python の `json.dumps(files, sort_keys=True, separators=(",", ":"))` で
ASCII に直列化したバイト列の SHA-256 とする。
旧 WM2 で記録した `copied.sha256` は
`f5a127e6e5affa95841782cd7b6dd67b107437f76919e429c83bbd3ac74a18bd`。

同じ引数に `--check-inputs` を加えると、現在のソースから一時コピーを再構成し、
Cargo を起動せずに両状態を照合する。記録の欠落や不一致はエラーになる。
同じ候補なら基本・追加検査の JSON はファイル全体を比較できる。
入力の一致だけではテストの完了や合否は判定できない。

### 候補と試験範囲

| ID | 対象 |
|---|---|
| `baseline` | 変更なし |
| `global` | 成功・失敗で共有する release の lock |
| `tl2` | publish の新版 lock |
| `norec` | commit_with_limit の最終 seq |
| `dctl` / `dcotl` | publish の writer を OVERWRITE がそれぞれ false / true のときだけ変更 |
| `2plsf-release` | release の取得済み writer。固定長の成功と両ストアの部分取得後の解放を含む |
| `2plsf-segmented` | publish_segmented の成功時の writer |
| `multiverse` | publish の最終 seq |

`version64` を有効にして32・64ビット版を同じバイナリで検査する。
Global に版幅はなく、2PLSF の writer は両幅とも32ビット。
DCTL・DCOTL の [writer](../../../crates/stm-backends/src/dctl/writer.rs) は現在、版と同幅である。
以下の旧 WM2 の結果は両幅とも ID 32 のもの。ID 64 は再検証まで WM3 から除外する。
方式別・ホスト単体試験、C01〜C10、区画、保守、失敗・再利用と共有履歴を
記録しない並行試験を含む。実行したテスト名と絞り込みは
`results/wm/expanded/<ID>/test.log`、実装差分は同じ場所の `candidate.patch` に保存する。
保守をまたぐ借用と異なる版幅の混用を拒否する既存のコンパイル試験は
`visibility.log` に記録する。借用例は固定長 TL2 と区画版 NOrec、版幅の混用は全6方式を使う。

[既存の履歴検査器](../../../crates/stm-conformance/README.md) で基準版は全方式、
各候補は対象方式を検査する。2ワーカー各1試行、再試行なし、強制交代を除き途中交代は最大2回。

- `stm-opacity/` は固定長2セル、C05〜C07 と逆方向・中止を含む6ケースの全選択列。
  初期値・完了数・打切りは各ファイルの `#` 行にある。
- `wm-d4/` は区画版22セル、13ケース各6列。両方の開始順で、途中交代なし、
  先発の途中で1回、さらに後発の途中で計2回の列を採る。交代位置は走行中の
  ワーカーが残りのステップの半分を終えた時点とする。各列を1ステップずつ再生して
  全履歴と結果の一致を検査し、公開・取消しと検査読者の観測件数も保存する。

基準版を含めて実行すると同じ方式・版幅の選択列ファイルを照合する。今回、基準版は
固定長45,756列・区画1,014列、8候補は固定長57,208列・区画1,170列で全ファイルが一致した。
候補側の合計には `2plsf-segmented` の変更箇所を通らない固定長の回帰も含む。

スケジューラが各ステップを直列化するため、候補のログにある `SeqCst` は探索の意味を示す。
弱い順序でのみ可能な実行はこの探索では検査できない。区画版の全列、保守前後の全列、
候補の組合せも対象外で、実装回帰の合格だけでは性能比較に進めない。

## プール・区画と参照実行の追加検査

```sh
CARGO_BUILD_JOBS=4 RUST_TEST_THREADS=4 python3 -B verification/weak-memory/variants/extra.py --profile release
CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=4 python3 -B verification/weak-memory/variants/extra.py --profile debug
```

[extra.py](extra.py) は同じ生成器を使い、8候補を一つずつ独立に検査する。
各プロファイルの一時コピー内で Cargo の増分ビルドを再利用する。
どちらも `version64` を有効にし、`differential` は debug と release、
`pool_matrix`・`segmented_matrix`・`trim_history`・`seglist` は release で全テストを実行する。
候補によるテスト名の絞り込みは行わない。個別の試験が呼び出す実装には次の制限がある。

- `pool_matrix` は固定長 Global・TL2・NOrec のみ。`segmented_matrix` と `seglist` は
  全方式と両幅を含む。Global は版幅と保守操作を持たない。
- `trim_history` の通常試験は全方式の32ビット版と Global を使う。
  `model` を必要とする全列探索と64ビット版の回収履歴はここでは検査しない。
- `differential` は固定長の通常要求と物理区画の seglist で全方式を呼ぶ。
  模擬バックエンドへの競合注入や Global だけの試験は他の方式に対する証拠に含めない。

実装差分と実行記録は `results/wm/extra/<ID>/{debug,release}.{patch,log}` に保存する。
再実行時は `--out` に新しいディレクトリを指定する。Cargo のビルド時間、
各テストバイナリの実行時間、利用できる環境では GNU time の経過秒・CPU 秒・最大 RSS を記録する。
Rust 1.99.1 で全8候補とも debug 93件、release 126件が合格した。無視・除外は各0件。
今回の release 全候補は計測機能を追加する前に開始したため、Cargo とテストの時間だけを記録した。
8候補分の表示値の合計はビルド約1,093秒、テスト126.54秒。debug は GNU time で、
ビルドを含む経過時間の合計342.28秒、最大 RSS の最大値1,479,768 KiB だった。
初回ビルドと増分ビルドが混在するため、方式間の性能比較には使えない。
