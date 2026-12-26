# 1 つの解を並列で改善する実験

[実験計画](../../../docs/local_search_evaluation.html) ｜ [無線の仕様](radio.md) ｜ [配送の仕様](routing.md) ｜ [計測区間](harness.md)

Rust のステップ関数、計時・検査、予定表と集計をこのディレクトリにまとめた。
アプリケーション向けのホスト専用 Cargo ワークスペースで、依存は手元の EffectSTM、
既存の [計時用クレート](../instruments) と [Cargo.lock](Cargo.lock) で固定したライブラリを使う。
両入力はこのリポジトリ内で生成する。外部データとサービスは不要。
コマンドはリポジトリのルートで実行する。

## 準備と計画

Stable Rust、Python 3.11 以降、Linux、binutils を使う。計画 HTML の再生成には
`markdown-it-py` 3 を使う。先行実験と同じ [HX90 の手順](../../hx90.md)を参照する。
ビルドと試験は測定に入る前に行う。通常版と計数版には異なる出力先を使い、
開発・リリース両設定のテスト、Clippy、実行時依存、機能、リンクマップと逆アセンブリを検査する。

```sh
python3 -B -m bench.applications.local plan
python3 -B -m bench.applications.local schedule
python3 -B -m unittest bench.applications.local.test_local bench.applications.local.test_reuse
bash bench/applications/local/audit.sh results/applications/hx90-local-new-validation/approved
python3 -B bench/hx90.py check --expect-clocksource hpet
```

監査の出力先には未使用のディレクトリを指定する。x86-64 の逆アセンブリから方式選択関数の
スタック調整も調べる。これは STM の初期化で使う大きな領域が直接版の呼び出しに戻っていないかを
検出する回帰検査である。スタック全体の使用量は測っていない。作成した `target/application-local/audit.json` は
ソース・依存・コンパイラ・設定・各実行ファイルを対応させる。監査後に変更した場合は新しくビルドする。
測定側の CPU を使う他の作業、ビルド、試験を終了してから測定を始める。

## 測定と再開

制御側を CPU 0、ワーカーを 2、4、6、8、10、12、14 に固定する。
制御プロセスや CLI を 0 に固定してもワーカー側の CPU が実効 cpuset に含まれる必要がある。
いずれのコマンドもホストの起動設定や clocksource を変更しない。

```sh
set -eu
prefix=hx90-local-new
for stage in smoke verify pilot
do
  taskset --cpu-list 0 python3 -B -m bench.applications.local collect --prefix "$prefix" --stage "$stage"
done
python3 -B -m bench.applications.local estimate --prefix "$prefix"
for stage in full diagnostic counts
do
  taskset --cpu-list 0 python3 -B -m bench.applications.local collect --prefix "$prefix" --stage "$stage"
done
python3 -B -m bench.applications.local report --prefix "$prefix" --recheck-clocks
for stage in pilot full
do
  taskset --cpu-list 0 python3 -B -m bench.applications.local.reuse collect --prefix "$prefix" --stage "$stage"
  python3 -B -m bench.applications.local.reuse report --prefix "$prefix" --stage "$stage"
done
python3 -B -m bench.applications.local overview --prefix "$prefix" --out target/local-overview
```

本測定は `--case radio` または `--case routing` で片方だけを実行できる。
[配送の追試](../../../plan/local_search_reuse.md)は、本測定の配送と同一ビルド・同一環境のまま実施する。
別の seed と 4 通りのラウンド数を使い、`<prefix>-reuse-<stage>/routing/` に分けて保存する。
予備と本番で独立逐次照合を行い、共通の初期状態と費用列の先頭部分の一致を検査する。
予備完了後に各条件で完走した試行の平均実時間から本番の時間を見積もる。
保存容量は条件ごとに一番長い記録を本番の反復数だけ保存したときの値。
監査証跡、診断の生標本、検査記録、起動間の制御時間はこの予算の外にある。
本測定は短縮・逐次照合・予備の記録とビルド・環境・入力規則が一致したときに進める。
実験終了時に [HX90 の設定確認と復帰](../../hx90.md#6-ubuntu-の標準設定に戻す) を行う。

- `collect` は開始前に候補列・対照を固定し、各入力で 2 種類の逐次実装を照合する。
  測定中は `results/applications/.measurement.lock` で起動を直列化し、監督プロセスにもロックを継承する。
- 既定は 60 秒を過ぎて同じ入力の全方式が終わったときに区切る。`--segment-seconds 120 --once` は
  1 区間だけ処理し、残りがあれば終了コード 75 を返す。再度同じコマンドを実行すると続きから測定する。
  区間ごとに前後のホスト設定・時計・起動 ID と記録のハッシュを照合する。
- 区間の途中で中断した場合は、次の起動時に書き終えた行を検査し、
  その区間の元のバイト列を `checks/interrupted-*.jsonl` に保存する。閉じた区間だけを採用する。
  反例を発見したときは停止し、修正・検査後に別の `--prefix` を使う。
  完了した段階で再び `collect` を呼ぶと測定せず既存記録を検査する。

## 保存記録の確認

`results/applications/<prefix>-<stage>/{radio,routing}/` ごとに `manifest.json` が予定と実行環境、
`runs.jsonl` が全起動の記録、`checks/` が逐次照合・区間・時計と最終検査の証跡である。
`report.html` は段階別の表で、`samples.csv` が測定点、`summary.csv` が条件ごとの集計である。

```sh
python3 -B -m bench.applications.local verify --prefix hx90-local-02
python3 -B -m bench.applications.local report --prefix hx90-local-02 --out target/local-replay
python3 -B -m bench.applications.local.reuse verify --prefix hx90-local-02 --stage full
python3 -B -m bench.applications.local.replay --prefix hx90-local-02 --recheck-clocks --archive verify
```

最後のコマンドは公開した測定 ID 用である。一時ディレクトリに再生成した全 14 組の CSV・HTML と
`docs/local_search_{evaluation,results}.html` をバイト単位で照合する。
`--archive create` で記録一式を初めてまとめる場合は、監査記録を
`<prefix>-validation/approved/` に置く。検査ログも同梱するため、アーカイブ作成後は変更しない。

保存記録からの再集計は CPU 配置や現在の実行ファイルに依存しない。
`--recheck-clocks` を指定すると、さらに `target/application-local/release/app-measure verify` を使って
全 TSC 記録を再判定し、保存された判定と照合する。

- 時間は `process_ms` が候補生成・起動・同期・終了込み、`kernel_ms` が準備後から最終応答まで、
  `wall_ms` が起動からプロセス終了まで。`init_ms`、`generation_ms`、`post_ms` は各区間の実測。
  `setup_ms` は処理から候補生成と更新区間を差し引いた残りである。
- `speedup` は同じ方式の 1 人、`seq_x` は逐次 Rust、`direct_x` は同人数の直接版、
  `cell_x` と `identity_x` は同人数の SS セル別版と恒等表版が分子。分母はいずれも該当行の方式である。
  `kernel_`、`init_process_`、`wall_` の接頭辞は区間を変えた比を示す。
- `_q1` と `_q3` は包含的四分位、`_n` は双方が完了した組数、`_wins` は比が 1 より大きい組数。
  `retry_limit` と `capacity` は失敗した起動数、`retry_limit_requests` と `capacity_failure_requests` は
  時間切れ以外の `observed_runs` 回で記録できた失敗要求の合計。`NA` は適用外または欠測。
- `read_words` はソース上の読取語数の上限、`read_calls` は仮書込みからの読出しを含む延べ回数。
  `counts` の `distinct_words_per_request` は無線では d+1、配送では恒等表・自動版の検証回数から
  [距離表の重複を除いた語数](routing.md)を逆算して加えた値。`scanned_per_request` はログの検索・検証で
  調べた項目数であり、異なる語数と区別する。
