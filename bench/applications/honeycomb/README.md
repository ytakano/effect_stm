# Honeycomb の辺反転を比較する

[H1・H2 の計画](../../../plan/honeycomb_evaluation.md)に対応する Linux/x86-64 専用の独立した Cargo ワークスペース。
候補生成と逐次オラクルは [mesh.rs](src/mesh.rs)、取引は [effect.rs](src/effect.rs)、
上流との変換は [upstream.rs](src/upstream.rs) と [adapter.rs](integration/adapter.rs) にある。

| 実行ファイル | 入力と停止条件 | 変更の範囲 |
|---|---|---|
| `honeycomb-eval --case h1` | 入力時点の固定候補列を 1 度処理 | 同じ論理状態を 9 方式で比較 |
| `honeycomb-eval --case h2` | 走査ごとに候補を再生成し品質到達または 5 走査で停止 | 上流の swap 工程を切り出し、両方式で同じ候補・検査手順を用いる |
| `remesh` | 上流の VTK 読込み、捕捉、分類、三角形化、緩和、分割、縮約、反転、CMAP 出力 | [パッチ](integration/remesh.patch)で swap 工程だけを選択可能にし、属性の照合用出力を追加。指定した周回数で比較 |

## ビルドと照合

リポジトリのルートから実行する。CPU 番号は利用可能な物理コアに合わせる。
`check_cli.py` は 4×4 の成功・未達・初期達成と 3 候補分布で、全方式の要求数、最終状態、各走査の品質を照合する。
`--diagnostic` のときだけ各ワーカーで [TSC を校正](../instruments/src/lib.rs)し、全要求と成功要求の標本数、p50・p99 と時計の証跡を得る。

```sh
cd bench/applications/honeycomb
cargo +stable fmt --all -- --check
cargo +stable clippy --all-targets --locked -- -D warnings
cargo +stable test --locked
cargo +stable tree --locked --edges normal,no-proc-macro
cargo +stable build --release --locked
python3 check_cli.py 4
target/release/honeycomb-eval --case h1 --size 32 --shape jitter --distribution hot \
  --method ss-auto --workers 3 --cpus 2,4,6 --seed 123
target/release/honeycomb-eval --case h2 --size 32 --shape jitter --distribution adaptive \
  --method upstream --workers 1 --cpus 2 --seed 123
```

出力は 1 プロセス 1 行の JSON。指定 CPU を各 Rayon ワーカーで設定して読み戻す。
固定列をワーカー数で連続区間に等分する。逐次版は 1 ワーカーのみ。
`init_ns` は入力構築・ハッシュ・ストア構築・スレッド起動を含み、`convert_in_ns` はその中のストア構築区間。
H1 の `process_ns` はワーカーへの配布から全応答まで。H2 は初期品質、候補探索、配布、更新、停止時の論理配置への変換、各回の品質計算を含む。
`search_ns`、`update_ns`、`convert_out_ns` は累積。`verify_ns` は処理時間から除いた更新後の不変条件検査。
プロセス全体の時計にはこの検査、入力生成時の検査、最終ハッシュ、出力、終了処理も含まれる。

## 上流アプリへの組込み

[Honeycomb](https://github.com/LIHPC-Computational-Geometry/honeycomb) の crates.io 版 0.12.0 の
`.cargo_vcs_info.json` でコミット `8519ed2f5b587bf2a7a628eaba730001ef4e2089` を特定した。
[アプリの呼出し箇所](https://github.com/LIHPC-Computational-Geometry/honeycomb/blob/8519ed2f5b587bf2a7a628eaba730001ef4e2089/applications/remesh/internals.rs#L398-L451)は
[swap_edge](https://github.com/LIHPC-Computational-Geometry/honeycomb/blob/8519ed2f5b587bf2a7a628eaba730001ef4e2089/honeycomb-kernels/src/remeshing/swap.rs) と向きの確認を `atomically_with_err` で囲む。
コードは MIT または Apache-2.0 で公開されている。移植箇所に [MIT 表記](LICENSE-HONEYCOMB)を添えた。
[付属の shape.vtk](https://github.com/LIHPC-Computational-Geometry/honeycomb/blob/8519ed2f5b587bf2a7a628eaba730001ef4e2089/applications/shape.vtk) は C5_2D 境界 88 点。
ヘッダーによると Apache-2.0 の [Geometries](https://github.com/claireroche/Geometries) の .geo を Gmsh 4.12.2 で変換したもの。入力は上流から取得し、ビルド先にのみ展開する。

```sh
# Run in bench/applications/honeycomb.
git clone https://github.com/LIHPC-Computational-Geometry/honeycomb /tmp/upstream-honeycomb
integration/build.sh /tmp/upstream-honeycomb
integration/check.sh 4
```

[build.sh](integration/build.sh) は固定コミットを `git archive` で `target/remesh/` に展開する。
上流の checkout には書き込まない。アプリ本体、共通処理と facade は上流ソース、core と kernels は各 0.12.0 を使う。
[専用マニフェスト](integration/Cargo.toml)と [lock](integration/Cargo.lock) はその展開先用。
上流の他アプリ用依存、GPU、描画、hwloc による自動配置は使用しない。上流の Rayon 並列内部処理は有効。
`RAYON_NUM_THREADS` と `taskset` でプロセス全体にコア集合を指定する。複数ワーカー時の個別スレッドの配置は OS に従う。上流の CMAP 出力はこの集合で補助スレッドも使う。

[check.sh](integration/check.sh) は次の条件を 1 ワーカーで 3 方式とも実行し、標準出力、標準エラー、CMAP、アンカーを `target/remesh-check.*/` に保存する。
入力の SHA-256、2 回の swap 呼出しと 114・119 回の成功反転を確認し、原版とのバイト一致を `cmp` で検査する。
環境変数 `HONEYCOMB_SWAP` が未設定なら元の処理を実行する。
`ss-auto` または `ss-cell` で置換し、各周の `versions` と `swap` 行を標準エラーに記録する。
`HONEYCOMB_ANCHORS` は照合時だけ指定する。CMAP に含まれない頂点・辺・面の全アンカーを ID 順に保存する。

```sh
base=$PWD/target
mkdir -p "$base/manual"
cd "$base/manual"
env RAYON_NUM_THREADS=1 HONEYCOMB_SWAP=ss-auto HONEYCOMB_ANCHORS=anchors.txt \
  taskset -c 4 "$base/release/remesh" "$base/remesh/applications/shape.vtk" 1 1 \
  --clip right --target-length 1 --n-rounds 2 --n-relax-rounds 1 --save-as cmap
```

| 照合済みファイル | SHA-256 |
|---|---|
| shape.vtk | `71a1cc9b1c50e0bf8bf99fdf3f9b3cd8d71d53b48b13d5171b888a709bee1a46` |
| out.cmap | `6a5ca29032acdeb8dc224c955ef41102d7f34a74b381224ec2c714df4db3ca8d` |
| anchors.txt（頂点 316、辺 822、面 506） | `6ce3b59f7e52a9e706c75af77fdc5335554cad89e913593bf0cfc70adc9b4787` |

アプリの SS 版は `&mut CMap2` を保持して全利用者が停止した境界で有効な dart を詰め直す。
交換時は EffectSTM のみが所有し、候補を処理直前に読み出す。取引では両三角形と全頂点が候補と一致することを再確認する。
結果を検査し、新しい CMap2 に未使用スロット、座標、全アンカーを復元し、再検査後に 1 度だけ置き換える。
動的な探索が上流の順序を保つため、1 人の照合では入力直後の候補を固定する手法と異なる。
並列時は上流の緩和や縮約も結果に影響する。1 人の完全一致を並列結果の判定に流用しない。
`encode_ns` は正規化と入力検査、`update_ns` はストア作成・探索・更新・取出し、`decode_ns` は変換・検査・復元を含む。
実アプリの置換は f64、使用 dart 数 131,072 以下、上流の 3 アンカー型に限定する。任意属性の結合や分割処理の差し替えは対象外。
取得・更新が試行上限に達した場合は元の地図の置換前に終了する。

## 評価器の入力と品質

- `regular` と `jitter` は一辺 n の正方形を n² 個に分割し、各区画を左下から右上へ分割する。座標は f64。
  `jitter` の内点は各軸に −2048〜2048 の整数を 8192 で割った値を加える。
  留保用 `irregular` は同じ摂動に加え、各区画で確率 1/4 で中心頂点を追加して 4 面に分割し、残りは対角線を等確率に選ぶ。いずれも本評価用に生成する。
- 乱数は SplitMix64 と剰余の偏りを除く棄却法。頂点と区画の生成に seed、候補に seed と `0x368b0705cc2c1ea1` の XOR を使う。
  H1 の `uniform` は内部辺数と同じ件数を復元抽出。通常格子で 3n²−2n 件。
  `hot` は各回に確率 0.8 で中点が中央の一辺 n/4 の正方形にある内部辺、残りは全域から選ぶ。
  `disjoint` は頂点を共有しない有効な候補を dart 番号順に貪欲に取る。
- `input_hash` は頂点座標と正規化した各 dart の前後・反対・頂点・面・曲面番号、H1 の各候補の 6 dart、4 頂点、幾何条件の順にリトルエンディアンで SHA-256 を取る。
  `state_hash` は最終メッシュのみ。候補列は生成器・seed・入力条件から再現できる。
  `adjacent_overlap/adjacent_pairs` は隣り合う要求が 1 個以上の dart を共有する割合で、並行実行中の同時競合率とは異なる。
- H2 は各走査開始時に同じ規則で内部辺を列挙する。目標辺長 1、相対偏差が 0.2 より大きく、置換後の偏差が厳密に小さくなり、両面の符号付き面積が正なら反転する。
  初期と各走査の `quality` で全内角の最小値と昇順の添字 ⌊(角数−1)/20⌋ の値を度で、最小角 30° 未満の面数を `below` として示す。
  `degenerate` は面積が 0 以下の面数。反転・退化を許容しない。
- `excess` は全内部辺について max(0, |長さ−1|−0.2) の総和。
  初期値の 70% 以下を到達とし、同値は許容、追加の丸めや許容幅は設けない。
  正方格子では対角線の交換で改善できないため目標を初期値とし、`initial` を到達時間の比から外す。
  競合や古い候補で変化しなかった辺も次の走査で探索する。5 回後に未達なら `unreached`。

## 同期方法と資源

`seq` は 2 面の外周から新しい 2 周期を組み立て、`mutex` はその更新を 1 個のロックで囲う。
`fast` は dart ごとに 1 個の TVar とし、同じ論理配置で同じ先行条件を確認する。
`upstream` は CMap2、FaceAnchor と VertexAnchor、実際の `swap_edge` を使う。
両 fast-stm 方式は 0.7.1 の hash-registers で `atomically_with_err` の自動再実行に従い、試行上限なし。計数はクロージャ呼出し回数で、外部の打切りを要する。
このため、8 試行に限定した方式の比較とは区別する。

`ss-auto` は推論、`ss-cell` はセル別、`ss-identity` は同じグループ実装に恒等写像を与える対照。
`tl2` と `norec` を含む EffectSTM は 64 ビット版、初回を含め最大 8 試行。
安定した頂点番号が座標・頂点属性を参照し、固定の反対リンクと不変の座標を共有する。面識別子は移動する面スロットとし、抽出時に最小 dart に正規化する。
両面の前後リンク、4 頂点、面識別子と曲面を再読し、曲面を取り出してからの拒否、接続解除、再接続、属性更新を 1 取引で行う。
`stale` は先行条件の不一致、`geometry` は幾何条件、`surface` は曲面の相違。内部競合、試行上限、容量・予算失敗は別に数える。

- 取引の命令上限 K=147、ログ上限 R=12、W=24。書込み命令は 24、異なる宛先は最大 18 語。
  近傍は 6 dart に固定。1 試行は線形ログ検索・検証を含め保守的に O((R+W)²)、1 要求は最大 8 倍。
  SS と TL2 は書込み先の取得と解放が O(W)、検証は既読集合と書込み集合に依存する。NOrec は共有時計を取得し既読集合を再検証する。
  既存バックエンドの CAS、順序、ロック保持区間は変更していない。Mutex の待ち時間と外部 STM の再試行には固定上限がない。
  CMap2 は最小頂点 ID の計算時に頂点の軌道をたどるため、1 回の探索は最大次数 Δ に対して平均的なハッシュ検索を仮定して O(Δ)。入力を途中で切り捨てない。
- D を使用 dart 数、N を容量、Q を要求数、P をワーカー数とすると、共有ストアは 6N 語と方式別メタデータ、初期化は O(N)。
  格子生成・スナップショット・検査の論理配列は O(D)、固定候補は O(Q)、作業領域は O(P(R+W))。診断時だけ全標本 O(Q) を保存する。
  生成器のハッシュ表は平均的な検索時間を仮定。H2 の角度抽出用に O(D) の配列を持つ。
  `N=8193,131073,1572865` のうち null スロットを含めて収まる最小容量を使用する。収まらなければ `unsupported`。
  推論は各スロットの前後 2 語をまとめるため、未使用枠を含め N 群、2N 語。報告値はコンパイラが出力した表から求める。
- 固定配列の構築中は作業コピーがあり、評価器は構築用スレッドに仮想スタック 2 GiB、実アプリ変換は 256 MiB を予約する。
  ピーク RSS と予約量は異なる。`store_bytes` と `scratch_bytes` は型サイズであり、変換中の配列や Rayon のスレッドスタックを含まない。
  実アプリでは入力地図と置換先の地図を同時に持つ。

## 移植量と確認範囲

空行・コメント込みの行数で分類した。DSL は 1 定義を 3 容量に展開する。
`cargo +stable expand --locked --bin honeycomb-eval effect::small::tx` などで生成コードを確認できる。
cargo-expand 1.0.114 では small、medium、large の合計 7,579 行、295,973 バイト。実行ファイルのサイズとは異なる。

| 範囲 | 手書き行数と主な変更 |
|---|---|
| 評価器の同期と格納 | `src/effect.rs` 158 行、うち DSL 58 行。比較用 `src/store.rs` 111 行 |
| 表現・生成・幾何・検査 | `src/mesh.rs` 395 行 |
| 上流カーネル呼出し | `src/upstream.rs` 150 行 |
| 実アプリ差分 | パッチ追加 14 行、`integration/adapter.rs` 232 行。辺の探索と置換、ID・属性変換、照合出力を含む |

[単体試験](src/tests.rs) は非三角形、境界、退化、曲面の相違、命令予算・ログ不足、4 地点の中止と作業領域再利用を調べる。
SS 自動版の競合試験は 2・6・14・24 番目の仮書込み直後に書き手を止める。
観測者が変更前の値を読み、別の書き手が同じ辺を確定した後に元の書き手を再開し、競合、古い候補の拒否、次の成功までを検査する。
3 要求は開始・完了順を記録し、実時間順を守るいずれかの逐次履歴に一致することを調べる。
小入力での検査であり、任意の並行履歴の証明ではない。
