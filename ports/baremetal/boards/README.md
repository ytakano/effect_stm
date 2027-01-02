# 固定長 STM の QEMU 起動試験

[設計と方式ごとの保護区間](../../../docs/spec/backends/execution_control.md)を3種類の仮想マシンで検査する。
このディレクトリは専用の Cargo ワークスペース。共通の Rust コードは
[送金](../src/lib.rs)、[固定長 Pool](src/lib.rs)、[制御](../src/control.rs)を使う。
起動、例外入口、特権命令、専用スタックは各ボードの `start.S` と `link.ld` にある。

## 再現手順

Linux で Python 3.9 以上、rustup と Stable、Clang、LLD、LLVM の
`llvm-nm`、`llvm-objdump`、`llvm-objcopy`、QEMU の
`qemu-system-arm`、`qemu-system-x86_64`、`qemu-system-aarch64` を PATH に置く。
リポジトリのルートから次を実行する。確認環境は x86_64 Linux、rustc 1.99.1、
Clang・LLD・LLVM ツール 18.1.3、QEMU 8.2.2。

```sh
set -eu
rustup target add --toolchain stable thumbv8m.main-none-eabi x86_64-unknown-none aarch64-unknown-none
runner=ports/baremetal/boards/run.py
python3 "$runner" --single
python3 "$runner"
python3 "$runner" --probes
python3 "$runner" --board x86_64 --width 32 --single
python3 "$runner" --board aarch64 --width 32 --single
python3 "$runner" --board x86_64 --width 32 --probes
python3 "$runner" --board aarch64 --width 32 --probes
```

`--single` は下表の基準幅で各方式を単独で起動する。引数なしは8方式を同時にリンクする。
`--board m55 --backend tl2` のように一つだけ指定してもよい。
`--probes` は制御比較、例外復帰とタイマー標本、第2 CPU の試験を追加する。

| ボード | Rust ターゲットと基準幅 | 起動と IRQ 制御 | 起床要求と標本用タイマー |
|---|---|---|---|
| [M55](m55/start.S) | `thumbv8m.main-none-eabi`、32 | `mps3-an547`、`-Ctarget-cpu=cortex-m55`、特権 Thread、PRIMASK | PendSV、SysTick |
| [x86_64](x86_64/start.S) | `x86_64-unknown-none`、64 | `pc`、`qemu64`、Multiboot から長モード、RFLAGS.IF | 自己 IPI、PIT |
| [AArch64](aarch64/start.S) | `aarch64-unknown-none`、64 | `virt,gic-version=2`、`cortex-a53`、EL1h、PSTATE.I | 自己 SGI、仮想タイマー |

M55 は soft-float 呼出規約を使い、CP10/11 を許可して試験中の FP 遅延退避を無効にする。
MVE やハード浮動小数点 ABI を前提にしない。x86_64 は通常 RAM を恒等写像し、
xAPIC を非キャッシュ属性で写像する。AArch64 は 4 KiB 粒度の変換表で先頭 1 GiB を
Device-nGnRnE、次の 1 GiB の RAM を Normal WBWA、Inner Shareable とする。
FP・SIMD を許可し、IRQ 入口で全 Q レジスタと FPCR、FPSR も退避する。

### M55 で版幅を64ビットにする場合

**特権実行・単一コアに限定する。** 通常の M55 は32ビット版で、64ビット atomic に依存しない。
以下は独立した追加試験である。

```sh
python3 ports/baremetal/boards/run.py --board m55 --width 64 --emulated-atomic64 --single
python3 ports/baremetal/boards/run.py --board m55 --width 64 --emulated-atomic64 --probes
```

[最終バイナリ](Cargo.toml)でのみ `portable-atomic` の `unsafe-assume-single-core` と
`fallback` を選ぶ。この仮定は依存グラフ全体に及ぶ。複数コア、非特権、NMI・HardFault、
別セキュリティ状態、DMA 等から同じメモリを更新し得る環境では使用しない。
`version64,emulated-atomic64` による各64ビット操作には PRIMASK の保存・復元が伴う。
無制御の取引にもこの費用がある。共有値は引き続き32ビットである。
`--probes` 時だけ [境界試験](src/boundaries.rs)で `test-hooks` を使い、上位語だけが異なる
CAS の失敗、32ビット境界越え、SS-STM の2セルで実幅の版枯渇、旧版復元、再読取と外側マスクの維持を検査する。

## 検査内容と結果

- 基準の8方式は SS-STM、Global Lock、TL2、NOrec、DCTL、DCOTL、通常の 2PLSF、Multiverse。
  各方式で送金、明示中止後の再利用、命令予算超過、1枠の Pool の中止・確保・解放・再確保を検査する。
  DCTL と DCOTL では別の作業領域からの競合で DSL の `RetryLimit` とその後の再利用も検査する。
- `--probes` では全8方式を IRQ マスク付きで実行する。2PLSF のこの経路には
  `TwoPlsfNoWait` を使い、同型の無制御も実行する。通常の `TwoPlsf` は追加ポーリングを維持し、制御付きでの型検査を拒否する。
- [割り込み試験](src/probes.rs)は外側禁止、重複したガードの取得順での破棄、
  IRQ 復元後の保留通知を確認する。無制御の Multiverse を繰り返し、タイマー割り込みの
  復帰先 PC を最大512件保存する。`Attempt` の読書きとコミット両方のシンボル内での観測を要求する。
  コンパイラのインライン化やタイマーの位相で標本が得られないと検査は失敗する。
- [2タスク試験](src/tasks.rs)では低優先度側が Global Lock を保持中に1回だけ起床 IRQ を発生させる。
  ISR は通知と交代判定を行い、STM は例外復帰後かディスパッチャから別スタックで実行する。
  無制御では高優先度側の手動の開始試行3回すべてが競合し、解放後に成功する。
  交代抑制では通知だけ先に届き、マスク時は ISR 自体が遅れる。併用時を含めて解放後の1回の成功を確認する。
  タイマー標本用の IRQ と、順序を再現するための起床 IRQ は別である。
- [2 CPU 試験](src/smp.rs)では x86_64 は INIT/SIPI、AArch64 は PSCI CPU_ON で第2 CPU を起動する。
  起動 CPU が IRQ 許可中に第2 CPU が TL2 の2セルを更新し、起動 CPU のマスク付きコミットが
  `Conflict(Validation)` を返す。復元後に同じ作業領域で再試行して両値を照合する。
  マスク中に第2 CPU の進行を待つバリアは置かない。

次はリリースビルドの QEMU での一回の記録。全行でリンク、起動、制御試験が成功した。
単独列は無制御で個別にリンク・起動した方式数。標本列は512件中、読書きとコミットで観測した件数を示す。

| 対象・版幅 | 単独 | 標本（読書き / コミット） | 起動 CPU スタックの観測値 |
|---|---:|---:|---:|
| M55 32 | 8 | 109 / 49 | 1,832 B |
| M55 64 補完 | 8 | 118 / 130 | 2,408 B |
| x86_64 64 | 8 | 96 / 48 | 3,672 B |
| x86_64 32 | 8 | 91 / 73 | 3,096 B |
| AArch64 64 | 8 | 126 / 43 | 4,048 B |
| AArch64 32 | 8 | 152 / 50 | 3,408 B |

スタックは低優先度側の領域を起動時に塗り、IRQ フレームを含む最深の書込位置を検査した下限。
未書込領域や塗りつぶし値と一致した書込みは検出できない。高優先度側・第2 CPU は別スタック。
**全対象で実機動作、連続・累積マスク時間、高優先度 IRQ の応答遅延、WCET は未検証。**
PC の標本数は時間や実機性能の指標に使えない。Awkernel への組込みは対象外である。

## 結果の回収

[ランナー](run.py)は `cargo +stable build --release --locked` と
`cargo +stable tree --locked --edges normal,no-proc-macro` を実行し、依存先・選択方式と
リンク後のシンボルを検査する。単独構成では未選択の方式、制御用コード、試験用フック、
アロケータ、コンパイラや参照実装の混入を調べる。DCTL と DCOTL の区別には Cargo feature を使う。
QMP で結果ビットと完了語 `0xcafef00d` を照合する。ビット0〜7は上記8方式の順、
8〜10は復元・標本・交代、11は2 CPU、12は64ビット境界、13は制御付き8方式。
パニック等で完了しない場合は15秒で失敗する。

`target/images/<board>/<構成>/` に `dependencies.txt`、`link.map`、`assembly.txt`、
`symbols.txt`、ツール版と起動引数の `run.json`、成功時の `result.json` を保存する。
`--probes` は PC 一覧とスタックの `samples.json` も出力する。再実行すると同じ構成の記録を更新する。
