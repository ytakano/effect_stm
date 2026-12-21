# GenMC での公開順序と TL2 の検査

[実装計画 §6.3](../../../plan/rust_stm_implementation_plan.md#メモリ順序の検証と最適化) の補助検査。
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
