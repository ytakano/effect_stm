# OPT1 区画版の短縮比較

Linux、Python 3.11 以上、Stable Rust、依存の Cargo キャッシュを使う。
ルートで以下を実行する。例は同じソースによる手順確認。候補の比較では
`--baseline` と `--candidate` に固定したソースのルートを指定する。

```sh
out=results/opt/segmented-check
python3 bench/opt/segmented/run.py compare --baseline . --candidate . --out "$out" --cpus 0,2 --control-cpu 4
python3 bench/opt/segmented/run.py summarize --out "$out"
python3 -B -m unittest discover -s bench/opt/segmented
rustfmt +stable --edition 2024 --check bench/opt/segmented/main.rs
cargo +stable clippy --offline --locked --manifest-path "$out/baseline/Cargo.toml" -- -D warnings
```

出力先は毎回新規とする。`--cpus` の既定は制御用 CPU（既定4）を除く実行可能な先頭2 CPU。
各ソースの Cargo.lock をコピーし、独立したドライバーの依存に合わせ Cargo が
オフラインで更新したロックファイルと release 実行ファイルを保存する。
実行単位は Global Lock（版幅適用外）、TL2・NOrec の各32・64ビット。
後者の64ビット型の ID は末尾が `-64` になる。両側とも seed 0 で全条件を
1回ずつウォームアップし、seed 1〜12 は奇数回を比較元先行、偶数回を候補先行とする。
同じ入力で1回分を再実行するには `"$out/baseline/driver" 1 4096 4 0 2`
の順に seed、要求数、制御用 CPU、ワーカー用 CPU 2個を渡す。並行実行順や所要時間は変動する。

## 測定範囲

- [型付きリスト](../../../crates/stm-workloads/src/seglist.rs) の FreeList、1区画1ノード、最大2区画。
  各要求の試行上限1・8、命令予算512、通常ログ容量 (14,10)。両フィールドに同じ値を入れる。
- 通常操作は2区画を先に公開し、先頭0、次を1億で初期化する。`sum` と `replace_pair`
  を別々に実行し、処理率測定と全要求の遅延測定も分ける。各実行の総要求数は
  `--requests`（既定4096、2〜100万の偶数）。指定 CPU の先頭から1・2人を固定し均等配分する。1人時の競合・失敗は拒否する。
  更新は先頭に seed × 総要求数 + ワーカー番号（0始まり）× 担当件数 + 要求番号（1始まり）、
  次に1億からその値を引いた数を書く。成功値、競合上限、最後に成功した各ワーカーの
  更新のいずれかと最終状態が一致すること、リンク、全セル、予算を検査する。
- 管理操作は先頭 CPU で各128回。初期1区画を満杯にして不足を起こし、予約、確保・初期化、
  公開、再投入を個別に計時する。追加したレコードを取り出してから末尾を回収する。
  Global Lock の `trim` は解放込み。TL2・NOrec は同じスレッドで旧表を保持した試行を用意し、
  `trim` で退役を確認、試行を中止後に `reclaim` で解放する。退役待ち時間は含めない。
  管理操作は競合のない成功経路のみを対象にする。共有予算と残存区画を照合する。
  並走時の管理操作や実割当数、スタック高水位はこの短縮比較の対象外。

## 保存と再集計

`metadata.json` に構成とハッシュ、`NN-側.jsonl` に入力、取引ハッシュ・静的上限、
ワーカー別の件数・遅延、管理操作の実測値を保存する。`summarize` は測定した24ファイルの
SHA-256、条件、試行数、標本数と所要時間を検査して `summary.csv` を再生成する。
メタデータ自体の真正性は別途保管した記録に依存する。

処理率は成功件数を最初のワーカー開始から最後の終了までの秒数で割る。成功率は成功件数を
要求数で割る。遅延は bind から再試行を含む応答までを ns で計り、成功・上限・全体別に
各反復の p99 を求める。管理操作は p50・p99 を求める。分位点は昇順の位置
`(n−1)q` で線形補間する。`ratio` は候補÷比較元、`difference` は候補−比較元。
同じ seed の対ごとに算出した後、反復を等重みとして第1四分位点、中央値、第3四分位点を出す。
標本なし、分母ゼロ、片側欠測の対は `missing` に数え、有効な対がなければ `NA` とする。
