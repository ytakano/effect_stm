# GenMC での各方式の公開と復旧の検査

[実装計画 §6.3](../../../plan/archive/rust_stm_implementation_plan.md#メモリ順序の検証と最適化) の補助検査。
GenMC v0.20.0 が C11 入力から作る LLVM IR を RC11 で探索する。モデルの自動選択、
探索数の推定、スピンの仮定への変換を無効にした。スレッド数と操作列を入力側で
固定し、スケジュールの切替回数や時間に上限を設けていない。
Rust のコード生成、CPU 命令、Rust と RC11 の許容実行の包含関係は検証していない。

## 構築と再実行

Ubuntu 24.04 x86_64、CMake 3.28.3、Ninja、GCC 14.2.0、LLVM/Clang 19.1.1。
[GenMC の固定ソース](https://github.com/MPI-SWS/genmc/tree/fab5bba7d9efaf76990227c2f59d62c11c7ea2a3)
を取得した。アーカイブからビルドしたため版表示のコミットは `unknown` になる。
ソースを含めて一時ディレクトリを残す。既存のビルド用パッケージに加えたものは
下記のとおりで、システム全体へのインストールは不要。

リポジトリのルートで Bash を使う。最初のブロックを実行したシェルを使い続ける。

```bash
set -eu
repo=$PWD
tool=$(mktemp -d /tmp/effect-genmc.XXXXXX)
cd "$tool"
commit=fab5bba7d9efaf76990227c2f59d62c11c7ea2a3
curl -fSL "https://codeload.github.com/MPI-SWS/genmc/tar.gz/$commit" -o genmc.tar.gz
echo '548a3d740b7f613ffd1738a594258ca321f64e6a69aadddf735e2d6e9c4fed90  genmc.tar.gz' | sha256sum -c -
mkdir src
tar xzf genmc.tar.gz --strip-components=1 -C src
apt-get download clang-19 libclang-common-19-dev libclang-cpp19 libclang1-19 \
  libllvm19 llvm-19-dev llvm-19-linker-tools llvm-19-runtime llvm-19-tools llvm-19 \
  cpp-14-x86-64-linux-gnu g++-14-x86-64-linux-gnu gcc-14-x86-64-linux-gnu \
  libgcc-14-dev libstdc++-14-dev
for file in *.deb; do dpkg-deb -x "$file" apt; done
export LD_LIBRARY_PATH="$tool/apt/usr/lib/x86_64-linux-gnu:$tool/apt/usr/lib/llvm-19/lib"
export GENMC="$tool/build/bin/genmc"
cmake -G Ninja -S src -B build -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_CXX_FLAGS_RELEASE="-O0 -DNDEBUG" \
  -DCMAKE_C_COMPILER="$tool/apt/usr/bin/x86_64-linux-gnu-gcc-14" \
  -DCMAKE_CXX_COMPILER="$tool/apt/usr/bin/x86_64-linux-gnu-g++-14" \
  -DCMAKE_PREFIX_PATH="$tool/apt/usr/lib/llvm-19"
cmake --build build -j 4
cd "$repo"
```

## WM1 動作確認

```bash
bash verification/weak-memory/genmc/run.sh smoke "$tool/smoke"
```

[publication.c](publication.c) で 32 bit の値と版を 0 で初期化する。
書き手は値 1 を Relaxed で保存し、次に版 2 を公開する。
読み手は版、値、版の順に Acquire、Relaxed、Acquire で読む。
公開が Relaxed なら、版を 2 と 2、値を 0 と読むことができる。
公開が Release なら、最初の版読取が公開と同期し、先行する値保存が値読取に
happens-before で先行するため、旧値は許されない。同じ条件で新値に到達することも別に検査する。
これは検査器と判定スクリプトを確認するための操作列で、TL2 の値操作とは順序が異なる。

[run.sh](run.sh) は新規ディレクトリに版、コマンド、ログ、変換後の IR、到達時の
実行グラフ、集計を保存する。通常検査は成功終了、探索完了、正の実行数を要求し、
ブロックや上限超過の報告を拒否する。到達確認では意図した式の assertion 違反と
終了コード 42、実行グラフの生成を要求する。到達で打ち切った探索は完了数に含めない。

実行結果は Relaxed で旧値に到達、Release で 5 実行完了・旧値なし、Release の新値に到達。
Relaxed のグラフでは読み手の版読取 2 回とも書き手の第 2 操作を読み、間の値読取は
初期書込を読んだ。値保存と値読取を結ぶスレッド間同期がない。これは動作確認の期待例である。

## WM2 固定長 TL2

```bash
bash verification/weak-memory/genmc/run.sh tl2 "$tool/tl2"
cmp "$tool/smoke/summary.tsv" verification/weak-memory/genmc/smoke.tsv
cmp "$tool/tl2/summary.tsv" verification/weak-memory/genmc/tl2.tsv
```

[tl2.c](tl2.c) は [Rust の試験](../../../crates/stm-conformance/tests/opacity/explore.rs)
の先頭 5 ケースを対象とする。2 ワーカー、2 セル、各 1 試行、各 3 操作以内、
再試行なし。時計・ロック語はすべて 0 から始める。値は 32 bit、時計とロック語は
同一幅 M（32 または 64 bit）を使う。表中の SC は SeqCst を表す。

| [tl2.rs](../../../crates/stm-backends/src/tl2.rs) | C の共有操作 | 基準・候補で要求する関係 |
|---|---|---|
| `begin` | `clock_word` の M bit SC load | 読取版の上限を決める |
| `read` | `read_cell` が `locks[i]`、`value[i]`、`locks[i]` を順に SC load | 同じ未ロック語かつ版が開始時計以下のときだけ返す |
| `prepare` | `locks` の昇順、次いで `clock_word` に M bit SC load と強い CAS | 成功 SC、失敗 SC。ロック取得が時計予約に先行する。弱い CAS はない |
| `prepare` の再検証 | `locks` を SC load | 自分のロックでは取得直前の版、他方は未ロックの読取版と照合する |
| `rollback` | 取得した各 `locks` に旧版を SC store | 予約は消費し、未確定値は書き込まない |
| `publish` の第 1 ループ | `value` へ SC store | 全値の保存が各新版公開に先行する |
| `publish` の第 2 ループ | `locks` へ `wv << 1` を store | **この箇所だけ** SC から Release へ変更。新版から読む最初の SC load と同期し、先行する値保存より古い値を返さない |

C05 は `(0,0)` から双方が x を増分する。C06 は `(1,1)` から自分、相手の順に読み、
相手が 1 なら自分を 0 にする。C07 の書き手は `(60,40)` を `(30,70)` に変更する。
逆方向は初期値と更新値を交換する。読者は x、y の順に読み、個々の受理時に値と版を照合し、
2 個目が返った時点で合計 100 を要求する。明示中止版でも合計の検査は中止より前に行う。
このケースの書き手は 1 人なので第 2 ロックの取得成功を要求する。

各ワーカーは自分専用の領域に、返した読取値、結果、予約版を記録する。ワーカー間に
追加の同期を設けず、両方の join 後に親が検査する。失敗した試行の読取も含め、
どちらかの逐次順で返却値と最終値を再現できるかを調べる。競合や明示中止に終わった
試行を再生するときは書き込まない。予約数と最終時計、成功した更新の予約版と最終ロック語を
照合する。失敗した CAS からの復元や自己ロック下の検証失敗を含む。

### 結果と限界

[動作確認](smoke.tsv) と [TL2 のログ要約](tl2.tsv) の列は実行 ID、完了または到達、
完了数または到達確認の式。各幅・各順序で以下の結果を得た。

| 通常検査 | C05 | C06 | C07 | 逆方向 | 明示中止 |
|---|---:|---:|---:|---:|---:|
| 32 bit SC | 36 | 42 | 26 | 26 | 26 |
| 32 bit Release | 36 | 42 | 26 | 26 | 26 |
| 64 bit SC | 36 | 42 | 26 | 26 | 26 |
| 64 bit Release | 36 | 42 | 26 | 26 | 26 |

20 探索、計 624 実行が完了。違反、ブロック、上限超過の報告はなかった。
別の到達確認は各設定で 8 件すべてに到達した。C05 でロック CAS 失敗と検証失敗、
C06 で時計 CAS 失敗と検証失敗、C07 の 3 種で新値の組、明示中止版で中止応答を確認した。
例えば 32 bit Release の `c07-new` では、読者が予約 CAS の 1 を読み、
両セルとも公開 store の 2 を前後で読み、値はそれぞれ書き手の 30、70 を読んだ。

固定入力ではセル参照が有効でログ容量は十分、時計予約は最大 2 回で飽和しない。
このためアドレス解決、ログ管理、時計限界検査を省き、既知の読書き集合を展開した。
開始・終了の実時間順は記録しておらず、全接頭辞の opacity、任意の実装違反がこの投影にも
現れること、試行後の作業領域再利用、第 2 ロックの部分取得失敗、複数回の更新、区画版は
この探索では検証していない。完了数が同じでも許容実行の一致を意味しない。

## 更新直後の別要求で増える実行

```bash
bash verification/weak-memory/genmc/run.sh next "$tool/next"
cmp "$tool/next/summary.tsv" verification/weak-memory/genmc/next.tsv
```

[追加の TL2 モデル](next.c) は各ワーカーが別々のセルを 100 に変更し、
直後に次の要求で相手のセルを読む。各要求 1 試行。初期値は x=60、y=40。
更新が時計 CAS 競合で失敗すれば復元して終了する。
読取が成功した場合は、受理した版と値が一致しなければならない。
`PROBE_BUSY` は、両者とも最初のロック読取がロック中なら停止させる到達確認である。

[各幅](next.tsv)で SC はこの観測に到達せず 82 実行が完了した。
Release は 210 実行が完了し、別に両者がロック中を読む実行に到達した。
両幅の到達例を [Z3 の next-witness](../smt/scenarios.py) でも照合した。

| 位置 | 変更順（初期値を除く） | 読取り元 |
|---|---|---|
| clock | ワーカー 1 の CAS で 1、次に 0 の CAS で 2 | 1 の開始・予約前は初期値、0 の開始・予約前は 1、次の開始は両者とも 2 |
| 各 lock | 所有者の CAS で 1、その後 Release で x は 4、y は 2 | CAS 前は初期値。相手の読取の前後とも CAS の 1 |
| 値 | x と y にそれぞれ SC で 100 | 0 は初期の y=40、1 は 0 が書いた x=100 |

SC 公開なら各自の公開が次の読取に先行し、読取は相手の公開より前になるので
全順序が循環する。Release では双方とも相手の公開を読んでおらず、時計予約も値保存も
公開より前にあるため、相手の公開から読取への同期は生じない。SC の値アクセスは
y の旧値読取、y の保存の順、x は保存、読取の順に並べられる。
[読取バリア](../../../crates/stm-backends/src/tl2.rs#L386) は両者とも仮読取値を破棄し
`Conflict(Read)` を返す。新たに起こり得る競合であり、誤った読取応答はない。
この到達例から実機での発生頻度や速度への影響は推定できない。

## 部分取得・復旧・区画表

```bash
for suite in recovery rights table
do
  bash verification/weak-memory/genmc/run.sh "$suite" "$tool/$suite"
  cmp "$tool/$suite/summary.tsv" "verification/weak-memory/genmc/$suite.tsv"
done
```

いずれも 2 ワーカー。別の [NOrec と Multiverse](../sequence/README.md)、
[DCTL と DCOTL](../owner/README.md) の検査も同じ版の GenMC を使う。
以下の到達確認はすべて成立し、通常検査に打切り、違反はなかった。

### TL2 の再試行

[recovery.c](recovery.c) では (60,40) から一方が y を読み、(y,y+2) を書き、
相手が y に 41 を書く。前者だけ競合時に 1 回再試行できる。時計は 0 または
各幅の上限の一つ手前から開始する。全更新は y をロックしてから時計を予約するので、
この例で予約 CAS の失敗は許さない。受理した y の版と値、予約済みで検証に失敗した
回数を含む最終時計、復元されたロック語、確定順に対応する最終値を検査する。
[結果](recovery.tsv)は両幅・両順序で初期時計ごとに 70 実行、計 560 実行。
両幅・両順序で、初期時計 0 では第 2 ロックの CAS 失敗後の再試行成功と、
予約後の検証失敗からの再試行成功に到達した。上限の一つ手前からは両ロック取得後の
版枯渇に到達した。以前のログを消す実装、破棄した値を再利用しないことは Rust 側も検査する。

### 2PLSF の権利

[rights.c](rights.c) は異なる参加ビットを持つ 2 人を置く。一方が x、y の順に書込権を
取得して (60,40) を (30,70) にする間に、他方が y、x の順で読み、昇格ありの場合は x を
1 増やす。取得時の CAS と読者マスク検査、読者登録と writer 検査、値の組と最終状態、
部分取得の解放と終了時の権利を確認する。失敗中の当該セルに対する SC の復元は維持する。
[結果](rights.tsv)は SC、固定長の解放、区画の失敗時解放、区画の成功時解放の 4 設定で
通常各 15、昇格各 19、計 136 実行。各設定で部分取得後の解放と昇格成功に到達した。
値と権利は両幅とも 32 ビット。最初の検査で取得または撤退し、待機の反復、順位、
参加枠、実際の区画の借用は省いた。読者の解放順は既読ログに合わせて y、x とした。

### Global Lock の区画回収と再追加

[table.c](table.c) では表の (世代, K) を (1,1) → (2,0) → (3,1) と遷移させる。
管理者が旧末尾の論理回収後に users=0 を確認し、値を 17 から 23 に再初期化して公開する。
取消し版では仮置き後に取り下げる。読者は表の取得、登録 CAS と再確認、Global Lock の
取得とヘッダ世代照合を行い、受理した値と表の対応を調べる。
[結果](table.tsv)は各順序で再追加 13、取消し 11、計 48 実行。各順序で旧表を初読し、再確認時に
同じ K の新世代を見て拒否する経路と、新値の受理に到達した。登録 CAS 自体は空表の期間にも
実行できる。再公開後に登録 CAS を限定した検査は [Z3 の delayed_registration](../smt/scenarios.py#L320) を参照。空表の読者は登録を省く。管理者は 1 人、
表は 64 ビット、users は uintptr_t。実体を 1 個の atomic で代用し、借用や確保・解放、
世代以外のヘッダ、ノード、予約権、取消しの STM 処理を省略した。

## 公開を Relaxed にした対照

```bash
bash verification/weak-memory/genmc/run.sh controls "$tool/controls"
cmp "$tool/controls/summary.tsv" verification/weak-memory/genmc/controls.tsv
```

[Global Lock の 2 セル](global.c)では SC と Release で各 4 実行が完了し、新値にも到達した。
[対照の集計](controls.tsv)には次の 8 件の意図的な停止も含む。初期値は (60,40)、
確定後は (30,70)。成功時の公開だけを Relaxed にする。TL2 の `PAIR_ONLY` では単一の版と値の
検査だけを外し、2 個目の読取応答の直後に混在を検出する。読者の中止でも救えない接頭辞である。

| 方式 | 観測 | 変更順序、読取り元と SC 順序の例 |
|---|---|---|
| Global Lock | (60,70) | lock の変更順は初期、書き手の CAS、解放、読者の CAS。後者が解放を読んでも同期しない。S で両 CAS、旧 x の読取、x と y の更新、新 y の読取の順が可能 |
| TL2 両幅 | (60,70) | 両 lock は初期、取得、版 2 の順。読者は予約済み時計 1、両セルとも前後で版 2 を読む。予約 CAS の後、S で読者の開始と旧 x の読取を x 保存の前、新 y の読取を y 保存の後に置ける |
| DCTL・DCOTL 両幅 | (60,70) | [PAIR](../owner/owner.c) の初回は旧 x を返し、y の再確認で LOCKED を読んで時計を 1 から 2 に進める。書き手の時計読取 1 はその CAS より前。両 owner は初期、LOCKED、ID 1 の順。再試行は各前後で公開 ID 1 を読む。S で x の値と版の読取を x 保存より前、y の値と版の読取を y 保存と版保存の間に置くと、両版とも初期 0 を読み通過する |
| 2PLSF | (30,40) | 両 writer は初期、取得、解放の順。読者マスク検査を両登録より前に置く。読者は y、x の順で解放の 0 を読むが、S では y の読取を y 保存より前、x の読取を x 保存より後に置ける |

各例で読者の最初の旧値は初期書込み、新値は更新側の SC store に由来する。
新値を読む位置の同期は先行する旧値読取には及ばない。公開が Release なら、
読者が上記の解放を読んだ後の旧値読取は同一位置の一貫性に反する。
[NOrec と Multiverse の対照](../sequence/README.md#到達と対照)も同様に独立に照合した。
2PLSF の失敗時解放だけを Relaxed にする場合や別のフェンスを加える場合は扱っていない。
