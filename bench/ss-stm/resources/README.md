# 版共有の資源測定

[専用の利用側クレート](consumer/Cargo.toml)で、固定長のカウンターと最終値を持つストア、および
同じ固定部に `List<u64, 65>` を加えた拡張ストアを別々の実行ファイルにする。
どちらも `std`、64ビット版 SS-STM を使用し、次の3構成で同じ操作を検証する。

| 構成 | 依存側の既定機能 | 構築 |
|---|---|---|
| `off` | 無効 | `builder()` |
| `opt-out` | 有効 | `builder().without_version_groups()` |
| `default` | 有効 | `builder()` |

## 再現手順

Linux x86-64、Stable Rust、Python 3.11以上、GNU size、Python対応GDBが必要。
GDBからローカルの子プロセスを追跡できる環境を使う。依存関係は事前にCargoキャッシュに用意する。
リポジトリのルートで実行し、出力先に未使用のパスを選ぶ。ビルド中は他の測定やテストを並走させない。

```sh
python3 -B -m unittest discover -s bench/ss-stm/resources
taskset -c 0,2,4,6,8,10,12,14 python3 -B bench/ss-stm/resources/measure.py results/default-resources
```

`--smoke` は既定構成を1回検査し、時間の集計を省く。失敗時は完了分の記録を
`trials.jsonl` に残す。本測定は新しい出力先で全構成を取り直す。

## 出力と読み方

- `environment.json` に実装のコミット、Rust、CPU集合、初回の実行ファイルの SHA-256 を保存する。
- `builds.csv` は各構成5回の構築時間。構成の実行順を巡回させる。毎回専用の空の
  `target` に2バイナリをまとめて `cargo +stable build --release --frozen --bins` で構築する。
  次に一時コピー内の両方の DSL の加算式に `+ 0` を追加して再構築する。Cargoの
  `compiler-artifact` でバイナリ2本が再構築され、依存が再利用されたことを確認する。
  Rustのインクリメンタルコンパイルを無効にし、OSのファイルキャッシュを維持する。
  Cargoプロセスの起動から終了までの単調時計の差を ns で記録する。DSLの編集、実行検査、
  GDBと集計の時間は除く。`compile.csv` に各5回の最小、中央値、最大を示す。
- `resources.csv` は初回の編集前の値で、サイズはバイト単位。5回の型とELFセクションの
  サイズが一致することを確認する。`text` 等は標準ライブラリ、測定用コードも含む実行ファイル全体。
  `store` はストア本体、`initial` と `maximum` は固定長ではバックエンドの固定配列を含む型サイズ、
  拡張ストアでは管理側が計上する初期・最大予算。`segment` は世代履歴を含む区画単価。
  `context` には `scratch` を含み、`worker`、`wait_worker`、`delegate_worker` は生成された
  直接実行・待機・委譲用ワーカーの型サイズをそれぞれ示す。`manager` は拡張用の管理領域。
  `runtime` はストア込みの委譲ランタイム、`issuer` は委譲ワーカー内部の発行元、
  `coordination_heap` は2枠の委譲制御用バッファで、ストアと返信ポートの確保領域は含まない。
  これらは互いに重なるため合算しない。
- `stack_*` は [GDB のウォーターマーク](watermark.gdb)により、各区間でマーカーの戻り番地より
  下に書いた最深部を測った値。呼出し側のローカル領域、戻り値の格納先、未使用の予約領域は含まない。
  ストアとワーカーの初期化、初回追加、読取、2回目の追加を分ける。拡張ストアでは初回追加で
  区画が増える。`suspend` と `resume` は空のストアで非同期の条件待機に入り、別ワーカーの追加後に
  復帰する各 poll。`register` と `submit` は委譲有効時のワーカー登録と初回投入で、単独実行となる。
  別ワーカーへの実際の引き渡しや最悪時のスタック上限は測っていない。
