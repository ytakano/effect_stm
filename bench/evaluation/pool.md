# I20　区画版 Pool の比較を再生する

以下は旧プロトコル v1 の再現手順。[STAMP の本実験](../stamp/README.md)は専用の CLI を使う。
[個別計時の比較と時計検査](clock.md)は別の CLI で実行し、予定表を共用しない。

[仕様](../../plan/archive/pool_evaluation.md)と[検証記録](../../docs/validation/pool_evaluation.md)を参照。
Linux 上で `stm-bench pool` を使う。[設定](pool.toml)を基準に方式集合を選択する。各バックエンドで FreeList、Indexed、Bitmap、WorkerFreeList〈7〉、HierarchicalBitmap を比較する。
通常の確保・解放を系列 A、管理者による区画の追加・回収を系列 B とする。

`pool plan`、`pool estimate`、`check_pool.py` は `--backends` で同じ方式集合を選択する。
省略時は `legacy`。`pool.toml` は従来7方式の基準設定のまま使う。選択に応じて方式数と行数だけを変更する。
SS-STM は直接実行で区画を利用し、固定長用のバックオフと委譲は使わない。

| 選択 | 構成 | 短縮の行数（処理率・遅延・診断） | 代表測定の行数（A・B） |
|---|---:|---:|---:|
| `legacy` | 従来7方式 × 5 | 420・700・700 | 12,600・5,600 |
| `ss-stm` | SS-STM × 5 | 60・100・100 | 1,800・800 |
| `all` | 全8方式 × 5 | 480・800・800 | 14,400・6,400 |

測定記録は `pool-v4`。予定表と追加測定の選定条件に方式集合を保存し、異なる集合の混在を拒否する。
版幅と書き手 ID 幅は64に固定する。
予定表の組、保存行、集計キー、詳細条件の `writer_id_bits` は DCTL・DCOTL で64、ほかの方式で `null`。
幅の異なる計画は再開・集計できない。旧形式の再生には測定時のバイナリを使う。
発行数の上限は5方式分を合算する。系列 A は予熱と本番のそれぞれで、初期化・状態の読取りと各ワーカー分を数える。
系列 B は予熱1件を含む試料ごとに、読者数に加えて追加で5個、回収で7個を数える。
この個数には毎回作る追加・回収用の両管理者、回収前の区画追加と状態確認を含む。

## 通常起動での短縮試験

リポジトリのルートで実行する。64バイトのキャッシュライン、2個以上の同種の物理コアを使う。
各出力先は新規ディレクトリとし、固定9負荷の保存予算ルートの外に置く。

```sh
set -eu
cargo +stable build --locked --release -p stm-bench --features pool-evaluation --target-dir target/pool
cargo +stable build --locked --release -p stm-bench --features pool-evaluation,diagnostic --target-dir target/pool-diagnostic
root=$(mktemp -d target/i20.XXXXXXXX)
python3 -B bench/evaluation/check_pool.py "$root/check" --backends all
```

[検査スクリプト](check_pool.py)には zstd と GNU time が必要。スクリプトは3モードの実行、保存、再検査、2回の集計結果の照合と破損時の復旧を行う。
7物理コア以上では `python3 -B bench/evaluation/check_pool.py "$root/check7" --workers 7` も使える。
短縮時は seed 101 のみ。系列 A は単独・均等・偏りのいずれも合計16要求、7人設定では56要求。
系列 B は管理者単独と1人または6人の読者並走で各2試料。方式集合ごとの行数は上表を参照。
この件数は手順確認用であり、方式の優劣は判定しない。

処理率だけの例を示す。遅延では `--mode latency`、診断では `--mode diagnostic` と診断バイナリを使う。

```sh
bin=target/pool/release/stm-bench
"$bin" pool plan --config bench/evaluation/pool.toml --backends ss-stm --mode throughput --out "$root/plan"
"$bin" pool verify-plan "$root/plan"
"$bin" pool run --plan "$root/plan" --out "$root/run"
"$bin" pool verify "$root/run"
"$bin" pool resume "$root/run" --out "$root/recovered"
"$bin" pool summarize "$root/recovered" --out "$root/tables"
```

## 保存と再集計

- `plan.json` に元設定、配置、実行順、入力ハッシュ、TIR の識別子と上限、ビルド、実行ファイルと G05 判定を残す。
  論理 ID は初期化時に1から、要求列で1,000から割り当てる。ワーカー別に SplitMix64 を使い、
  2要求ごとに push と pop の順を決める。0番の最初の操作は push に固定する。
- バックエンド・条件・試行上限・モード・seed ごとに5方式を1組とする。
  `group-NNNN/raw-0.json.zst` から `raw-4.json.zst` に入力、応答、停止後の状態と資源量を一時保存する。
  5行を読み直して入力と状態を検査し、再計算した値を実行直後の集計と照合する。
  `0.json.zst` から `4.json.zst` に集計と原記録の長さ・ハッシュを保存して再読し、
  圧縮前後の長さと SHA-256 の一覧 `complete.json` まで同期してから原記録を削除する。
  検査に失敗した場合は作成済みの原記録を残す。削除途中の中断で原記録が残った組も未完了とする。
  再開時は元記録を保持し、正常な組をコピーして未完了・破損組の全5行を取り直す。
  `run.json` に再開元と取り直し理由が残る。入力ディレクトリ内への出力は拒否する。
- `verify` は欠落・破損を検出すると失敗する。`summarize` は同じ段階・配置・ビルドの結果を
  1モード1ディレクトリまで受け取る。通常版で診断版も再集計できる。
  `report.md` に除外理由、`paired.jsonl` に各 seed の測定値と対 FreeList の比較、
  `summary.jsonl` に予定・有効・欠測数と四分位点、`backends.jsonl` に共通 seed による比の比と差の差を出す。
  時間の単位は ns、成功率は0〜1の割合。分位点は昇順の位置 (n−1)q を線形補間する。未定義値は null。
- 系列 A では成功・不足・空・上限到達を分ける。診断では既存の STM アクセスを観測し、
  成功後の空き数を各ワーカーの進捗で4期に分ける。各期80%以上が所定範囲に入るときに持続とし、
  空の期があるときは不明とする。競合位置やバックエンド内部の値が得られない場合は欠測にする。
- 系列 B の追加は再投入成功、回収は論理回収成功で数える。管理操作別の成功・失敗と解放の完了・未完了を別記する。
  並走時は全読者の実行区間が管理操作または解放確認と交差し、読者の上限にも達していない試料を使う。
  不成立分は `unconfirmed_overlap` に分ける。1方式でも有効試料がなければ5方式ともその seed を対比較に使わない。
  診断版は内部イベント直後に時計を読み、通常版は API 応答で解放を確認した時刻を使う。

正常終了後に再現できるのは保存した件数、診断・資源量、各遅延の p50・p95・p99（補間値を 1/100 ns 単位の整数で保持）と、
これらから作る表・選定結果。要求別の応答、終端状態の再検証、任意の分位点の再計算はできない。

## 保存容量の見積もり

```sh
target/pool/release/stm-bench pool estimate --config bench/evaluation/pool.toml --stage detail --mode diagnostic
```

`pilot`・`main`・`detail` の各モードで実行する。`detail` の見積もりは選定前なら全条件を仮定する。
選定後は `estimate` と `plan` に同じ `--selection FILE` を渡す。
集計行の圧縮上限は32 KiB、展開上限は512 KiB。原記録には別の上限を設け、最大1組と超過1行の差額を計上する。
[予約額の内訳と実測](../../docs/validation/evaluation_storage.md)を参照。

## 専用起動での予定表

1. 通常版と診断版にそれぞれ[証跡の収集・確認・承認](../README.md#証跡の収集と判定)を行う。
   `bench/g05.py collect` と `approve` に `--pool` を指定し、診断版には `--diagnostic` も付ける。
   展開した16取引の予算分岐、全40構成のシンボルと実行経路、計時位置、診断の有無を確認する。

   ```sh
   audit=$(mktemp -d target/i20-audit.XXXXXXXX)
   python3 -B bench/g05.py collect "$audit/normal" --pool
   python3 -B bench/g05.py collect "$audit/diagnostic" --pool --diagnostic
   for dir in "$audit/normal" "$audit/diagnostic"
   do
     rg 'pool::engine::bindings::execute::<' "$dir/symbols.txt"
     rg 'instruction_budget|run_inner|const K' "$dir/expanded.rs"
   done
   ```

   承認後に予定表を作成する。実行時と再開時は、実行ファイルと承認が予定表の記録に一致する必要がある。
2. [HX90 の専用起動](../hx90.md)で SMT、物理 CPU 列、割り込み、周波数、温度を検査する。
   短縮例の `plan` に `--stage pilot --control-cpu 0 --worker-cpus 2,4,6,8,10,12,14 --storage-bytes BYTES`
   を追加する。CPU 番号は実機に合わせ、段階・モードごとに出力先を分ける。
   BYTES は当該予定表への割当額。通常実行と再開1回分の圧縮後の上限を見積もり、
   展開時の上限を別に検査する。再々開や G05、再集計も含めた全体の空き容量は別途確保する。
3. 予備 seed 101・102 で時間・容量・重なりを確認する。代表測定は `--stage main` で seed 1〜10 を測る。
   各モードの行数は短縮時の10倍。全体の集計には3モードの出力を一緒に渡す。
4. 代表表で10組が有効な条件から、対 FreeList の処理率比（A）または応答 p95 比（B）が
   1から10%以上離れるか、成功率差が5ポイント以上の条件を `selection.json` にまとめる。
   選択結果の各項目に `version_bits = 64` が必要で、旧32ビット測定の選択結果は使えない。
   いずれも seed 間の中央値で判定する。追加測定は `--stage detail --selection FILE` で同じ選定ファイルを渡し、
   seed 201〜210、要求数・試料数8倍で別に保存する。選定が空のモードは実行しない。

## スタックの独立測定

x86_64 Linux の通常版で、[GDB スクリプト](pool_stack.gdb)を新しい出力先から実行する。
全40構成で単独の確保・解放、追加、回収の初期化と実行を分け、戻り番地の下512 KiB の書換え範囲を記録する。
この観測は呼出し側のフレームや他スレッドを含まず、最悪値の証明には使えない。

```sh
repo=$PWD
mkdir "$root/stack"
(cd "$root/stack" && gdb -q --batch -x "$repo/bench/evaluation/pool_stack.gdb" "$repo/target/pool/release/stm-bench")
```
