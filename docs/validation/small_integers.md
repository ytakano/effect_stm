# 小幅整数 S1〜S4 の検証記録

[仕様](../../plan/archive/dsl_small_integers.md)と[センサーの更新例](../../crates/stm-workloads/src/telemetry.rs)に対応する。
基準は `d2b2a61`。Stable Rust 1.99.1、x86_64 Linux で検査した。

## 型と演算

- S1 では両 DSL、両 TIR の検証器で型とリテラルを検査した。同じ幅で符号が異なる場合や
  `u32` 以外のシフト量も拒否する。共有初期値は従来の宣言型による検査を維持した。
- S2 の[演算試験](../../crates/stm-conformance/tests/small_integers/arithmetic.rs)は同じ取引を
  通常 DSL と `pub shared` で展開し、それぞれの生成 Rust と参照実行を独立の `i128` モデルと照合する。
  `u8` と `i8` は各65,536組で加減乗除、剰余、AND・OR・XOR、等値と大小を検査した。
  各256値のビット反転、符号付きの単項負号、符号なしの0からの減算、
  0から幅+1と `u32::MAX` の両方向シフトを含む。16ビットは境界8項目と
  固定 seed `0x12345678` の64項目を組み合わせた。変換は同型を含む8×8組で、
  元の型で表せる変換先の上下限とその隣、元の型の上下限、−1・0・1を試した。
- S3 では [Codec](../../crates/stm/src/containers/codec.rs) と[ノードの参照実装](../../crates/stm-reference/src/lib.rs)
  で4型の全値を符号化・復元した。未使用ビット、配列、構造体、列挙型、Queue、符号付きキーの Map、
  [Fixed、Arena、Pool](../../crates/stm-conformance/tests/differential/small.rs)を検査した。
  全語を読み終える前の `ReadFull` を維持し、不正な上位ビットは共有 DSL で `Invalid`、
  通常 TIR で `OutOfBounds` とした。
- S4 の[全7方式の試験](../../crates/stm-conformance/tests/small_integers/storage.rs)では
  先行書込後の加算失敗、読書きログ不足、予算0から K、各書込直後の競合注入を検査した。
  上限1と2の終了理由、試行数、競合数、失敗後の全セル、同じ作業領域での回復を確認した。
  通常 TIR の差分試験は模擬 SPI 上で開始、読書き、コミット準備の各地点に競合を注入し、
  予算0〜K+1で全試行の履歴と最終値を照合する。これは入力の全数検査と有限の失敗注入であり、
  並行履歴の全探索は行っていない。

[既存取引の回帰試験](../../crates/stm-conformance/tests/legacy.rs)では明示レイアウトの既存固定値に加え、
基準コミットから取得した共有状態 DSL の52取引のハッシュ、K、読書き上限、一時語数と一致した。
標準と `explicit-layout` の両方を検査する。実行時の依存関係、バックエンドとメモリ順序の変更はない。
`x86_64-unknown-none` と `aarch64-unknown-none` では、標準 API でセンサー取引を
7方式に展開する一時的な `no_std` 静的ライブラリを release で作成し、検査対象関数を残して
`ld.lld --gc-sections` でリンクした。両 ELF に未解決シンボルとアロケータ参照はなかった。
この検査には起動コードと実機での実行を含めていない。

## 資源

1試行の小幅演算・変換・符号化・復元を Q 回とすると追加の計算は O(Q)、上限 A 試行で O(AQ)。
本体の読書き呼出数 r・w、ログ枠 R・W では線形探索込みで O(K + r(R+W) + wW)。
同じ操作列なら共有セル数、再検証と CAS の上限は変わらない。
共有値 N セルは 4N バイト、P 人のログは O(P(R+W))。各方式の共有メタデータは別に必要になる。
1セルの共有値の読書きでは、直接アクセスする `u32` の一時語数1に対し、小幅整数と `i32` は
Codec の固定バッファを含め65語を見込む。配列の初期化・回収では物理画像と型付き配列が共存し得る。
試行中にストア全体をコピーする処理やターゲット側のヒープ確保は追加していない。

[計測例](../../crates/stm-conformance/examples/value_resources.rs)は同じ2セルを更新する `i16` と
`i32` の release ビルドを比較した。両型で K=11、R=W=2、一時語数70、呼出し値16バイト、
報告値56バイト。ストアと作業領域のサイズは同じだった。以下の単位はバイト。
スタックは [GDB](../../bench/value_watermark.gdb) で戻り番地より下の書き込まれた最深部を測った。
呼出元や書き込まれない予約領域を含まず、最悪値の保証はない。

| 方式 | ストア | 作業領域 | 成功・再利用 i16 / i32 | 算術失敗 i16 / i32 |
|---|---:|---:|---:|---:|
| Global Lock | 12 | 80 | 280 / 520 | 280 / 520 |
| TL2 | 20 | 80 | 376 / 584 | 328 / 536 |
| DCTL・DCOTL | 28 | 120 | 312 / 552 | 312 / 552 |
| 2PLSF | 160 | 80 | 392 / 600 | 360 / 568 |
| Multiverse | 100 | 120 | 392 / 600 | 328 / 536 |
| NOrec | 12 | 80 | 328 / 552 | 328 / 552 |

Global Lock は別実行で、取得 CAS 直後から解放直後までを単独ワーカーで観測した。
1,000回のウォームアップ後に各10,000回、交互に ±1 を加算した。両型とも中央値1,397 ns、
99パーセンタイル1,886 ns だった。サンドボックス内の時計と計測処理を含み、実運用の保持時間や
性能差は判定できない。HX90 専用起動での本測定は別工程である。

## 再現

```sh
cargo +stable test --locked -p stm-conformance --test small_integers --test differential --test legacy
cargo +stable test --locked --release -p stm-conformance --test small_integers --test differential
cargo +stable test --locked -p stm-conformance --features version64 --test small_integers
repo="$PWD"
out=$(mktemp -d)
cargo +stable run --locked --release -p stm-conformance --example value_resources > "$out/value-layout.csv"
(cd "$out" && gdb -nx --batch -q -x "$repo/bench/value_watermark.gdb" "$repo/target/release/examples/value_resources")
target/release/examples/value_resources --timing
```

[第9.3節](../../plan/archive/rust_stm_implementation_plan.md#93-ciと測定のコマンド仕様)の書式、Clippy と
ワークスペース試験（983件）が成功した。通常版の差分試験106件と小幅整数16件は
debug と release の両方で成功し、`version64` でも同じ122件が成功した。
通常版の opacity は長時間の `exhaustive_` を除いて89件が成功した。
両ターゲットで標準 API と明示レイアウトの検査、7方式の単独ビルド、通常依存の照合を行った。
独立した baremetal と Awkernel の各ポートでも Global Lock、TL2、NOrec の
ホスト試験と両ターゲットのビルド検査を通した。
