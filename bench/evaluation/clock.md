# I19 と I20 の個別計時の影響を測る

[Issue #38 の計時仕様](../../plan/benchmark_clock.md)を検査する Linux 用の短縮実験。
同じ入力を使って、一括計時だけの場合、全要求の遅延を測る場合、各人の要求の 1/8 を事前抽出する場合を比較する。
[一晩の本測定](../../plan/overnight_evaluation.md)の予備判断に使う。既存の v1 の結果と混ぜない。

## 実行例

リポジトリのルートで実行する。通常版を使い、出力ごとに新しい名前を付ける。
制御用に1物理コア、ワーカー用に指定人数分の別の物理コア、64バイトのキャッシュラインが必要。
I19 では予熱後の仮想メモリをロックできる `RLIMIT_MEMLOCK` も必要。
自動配置の代わりに `--control-cpu` とカンマ区切りの `--worker-cpus` を同時に渡せる。

```sh
set -eu
cargo +stable build --release --locked -p stm-bench --features pool-evaluation
bin=target/release/stm-bench
root=$(mktemp -d target/clock.XXXXXXXX)
"$bin" controlled clock run --workers 2 --clock instant --out "$root/instant"
"$bin" controlled clock verify "$root/instant"
"$bin" controlled clock summarize "$root/instant" --out "$root/again.json"
cmp "$root/instant/summary.json" "$root/again.json"
```

`--clock instant` は比較用の単調時計。独立した時計による検査は行わず、時計検査の失敗率は `null` とする。
既定の `--clock tsc` は Linux/x86-64 の実機専用。現在の clocksource が `hpet` または `acpi_pm` で、
現ブートのカーネルログを `journalctl` で読めることを確認する。コマンドは OS 設定を変更しない。

```sh
"$bin" controlled clock run --workers 2 --clock tsc --out "$root/tsc"
"$bin" controlled clock verify "$root/tsc"
"$bin" controlled clock run --suite pool --repetitions 1 --out "$root/pool"
"$bin" controlled clock verify "$root/pool"
```

| `--suite` | 1 seed の条件 | 各条件・各系列の比較単位 |
|---|---|---|
| `smoke`（既定） | 1人非重複、または `--workers 2`〜`7` の W–W 100%。U=16、w=1、I=0 | STM 8方式（SS-STM を含む）× 試行上限1・8 と Mutex 2方式で18行 |
| `compare` | 1人非重複 w=1、7人 W–W 100% w=1・16 | 各18行 |
| `matrix` | [I19 の54条件](../../plan/controlled_evaluation.md#3-条件の選定と実行順) | 各18行 |
| `pool` | I20 系列 A の均等・空き4件・上限8、7人、1・7・8バックエンド | バックエンドごとに空き管理5方式 |

- `--suite pool` では `--backends legacy`（既定の7方式）、`ss-stm`（SS-STM 単独）、`all`（全8方式）を選ぶ。
  [I20 の予定表](pool.md)と同じ方式集合を指定する。`check_clock.py` にも同じオプションを渡せる。
- `pool` 以外は `--features explicit-layout` だけでもビルドできる。診断版は使わない。
- `--repetitions` は1〜6。既定は smoke が1、ほかは6。seed 301〜306 に3系列の全6順列を割り当てる。
  各 seed の方式順、入力、測定件数を系列間でそろえる。抽出は各人の q 件から ⌊q/8⌋ 件を重複なく選ぶ。
- `--requests` は各人8〜100,000件、8の倍数。既定は smoke が4,096件、pool は2,048件固定、
  ほかは100,000件。matrix では指定値を[取引長別の件数表](../../plan/controlled_evaluation.md#固定要求数による測定)に対する上限とする。
  compare、matrix、pool には7ワーカー分の CPU が必要。matrix は最大17,496行になるため、まず smoke で試す。

## 計時と検査

TSC 版の一括計時には全 CPU 共通の `CLOCK_MONOTONIC_RAW` を使う。制御側の開始から最後のワーカーの完了までを測る。
各ワーカーの両端の検査で、共通の開始時刻と各完了時刻が検査範囲内にあることを照合する。
個別遅延には同じ CPU 上の TSC 差分だけを使う。ワーカー別に25 ms の4区間で校正し、最初の3区間の中央値を残りの区間でも検査する。
読み取りの前後にフェンスを置き、CPU、逆行、経過時間、CPU 間のずれの変化を検査する。
読み取り費用は各人2,048対の度数で保存し、測定結果から差し引かない。

| オプション | 既定 | 範囲 |
|---|---:|---:|
| `--interval-ms` | 100 | 1〜1,000 |
| `--max-width-ns` | 10,000 | 1〜100,000 |
| `--tolerance-ppm` | 100 | 1〜1,000 |
| `--fixed-error-ns` | 500 | 1〜10,000 |

これらは TSC 用の暫定値。32要求ごとに検査期限を確認する。開始・終了を含めて各人256点、各点最大3読取まで。
周期の2倍を超える空白、容量超過、独立性を確認できない場合は検査不能とする。
過去に watchdog が TSC を不安定と判定した場合は、その後に現在の独立時計に切り替わった履歴が必要。
起動時の警告は `kernel_clock_warning` とログに残る。切替後の警告、履歴の欠落、測定中の履歴変更は受け付けない。
検査点の間だけ発生して元に戻るずれは検出できないことがある。合格は当該測定区間での照合結果に限る。

## 保存と再開

`plan.json` にバイナリ・条件・配置、`environment.json` と `session.json` に時計の履歴・校正・費用、
`case-番号-系列/` に校正、行別圧縮記録、組前後の時計の履歴と検査用のハッシュを保存する。
各行の保存後に時計を検査し、異常時は停止する。途中終了や破損があれば元の出力を残し、同じバイナリで
`controlled clock resume 旧ディレクトリ --out 新ディレクトリ` を実行する。
再校正し、同一起動・同じ時計で再検査に合格した組だけを再利用する。

`summary.json` の `groups` の各系列は 0 が一括のみ、1 が全件、8 が抽出。
成功毎秒、成功率、競合中止率、再試行した要求の割合、再試行数、要求あたりの再試行数、上限到達率、
全結果と成功のみの標本数・p50・p95・p99 を区別する。標本なしや適用外は `null`。
`paired` は3系列がすべて有効な場合に限り、一括のみを基準とした比や差を出す。
`excluded_groups` は未測定を含む。時計検査失敗率の分母は読み出して検査できた行数。
`failures_by_reason` は検査不能（`uncheckable`）、基準時計異常（`reference`）、時刻不整合（`inconsistent`）、
その他の測定失敗（`measurement`）の件数と割合を示す。組全体の異常があればその理由を優先する。
`session_pair_costs` は今回の起動時に測った時計読取対の p50 と p99。再利用した組の元の度数は組内の `session.json` に残す。
`summarize` は除外があるときも理由を保存し、非ゼロで終了する。

次の試験は新規に作った短縮記録の1行に破損を注入し、組単位の除外、再開、他の組の保存内容を検査する。
`--clock tsc` では、保存した時計履歴に切替を模擬し、除外理由と失敗率も検査する。

```sh
python3 bench/evaluation/check_clock.py "$bin" "$root/check" --clock instant
```

この CLI は時計比較専用。G05 の本測定承認、8時間の自動打切り、要求委譲、区画増減、診断版は対象外。
Pool は I19 のページ常駐・フォルト検査を適用していない。Pool の新しい呼出し経路も本測定前に別途監査する。

## 短縮試験の記録

2026年12月24日、通常起動の HX90 で `pool-evaluation` の release 版を検査した。
バイナリの SHA-256 は `ba400539b8d3c9fcd18e22673fbf5ec9a3e036376c164507c388b2bfdd7bd919`。
起動時に watchdog が TSC を不安定と判定し、その後 HPET に切り替わった環境で、警告を記録して既定の閾値を使った。
制御 CPU は14、ワーカーは 0・2・4・6・8・10・12 の順。両系列とも seed 301、各人2,048件で実行した。

| 検査 | 有効組 / 予定組 | 検査行 | 時計検査失敗 |
|---|---:|---:|---:|
| I19 直接の3条件（compare） | 9 / 9 | 162 | 0 |
| I20 系列 A の35構成（pool） | 21 / 21 | 105 | 0 |

I19 のこの試験では、各 CPU の連続読取対の中央値は TSC が40 ns、Instant が1,466〜1,886 ns だった。
他のテストも動作中の機能検証であり、方式別の性能や専用起動での完走時間の推定には使わない。
2人の smoke と pool で、保存した検査履歴に時計の切替を注入すると、それぞれ18/54行、5/105行が
基準時計異常となり、該当する組の対比較が空になった。圧縮記録の破損では組単位で取り直し、他の組のバイト列の一致を確認した。
校正幅を1 ns に制限した試験では検査不能として事前に停止し、理由を `preflight-error.txt` に保存した。
1人・10万要求の smoke で検査周期を20 ms にすると、54行で開始・終了各54件に加えて途中の検査48件が残り、再検査に合格した。
