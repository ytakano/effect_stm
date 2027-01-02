# 検証手順とマージ判定

[開発ガイド](README.md) · [試験一覧と再生](../../crates/stm-conformance/guide.md)

## 通常の変更

リポジトリのルートから、変更した挙動と影響する利用側を確認できる最小の検査を選ぶ。成功済みの同一構成は、その後の差分が影響しない限り繰り返さない。テスト名で絞った場合は対象が実行されたことを確認する。

| 変更 | 選ぶ検査 |
|---|---|
| 文書・コメント | [リンクと例の確認](documentation.md) |
| テストのみ | 変更した試験。補助関数の変更なら利用側も含める |
| クレート内部 | 正常系、境界値、失敗後の再利用。例として `cargo +stable test --locked -p effect-stm-spi --lib` |
| 公開 API | [利用側](../../crates/effect-stm/tests) の該当構成。例として `cargo +stable test --locked -p effect-stm --test fixed` |
| SPI・ログ・並行制御 | 下表の該当する共通試験と方式別試験。履歴に影響するなら opacity も選ぶ |
| DSL | `cargo +stable test --locked -p effect-stm-compiler --test shared` などの受理・拒否例と、該当する中間表現の検証。生成結果を変えたら参照実行との照合も行う |
| feature・依存関係・移植性 | 対象構成で `cargo +stable check --locked`。実行時依存を変えたら下記の依存検査も行う |
| 計測・集計 | 変更箇所の試験や既知の小さなデータで照合する。本測定は通常の検査に含めない |

書式と Clippy も対象クレートを指定する。例えば `cargo +stable fmt -p effect-stm-spi -- --check` と `cargo +stable clippy --locked -p effect-stm-spi --all-targets -- -D warnings` を使う。

## 取引の契約から試験を選ぶ

[統合試験](../../crates/stm-conformance/tests) は `cargo +stable test --locked -p stm-conformance --test common` の末尾の名前を置き換えて実行する。

| 試験名 | 判定する内容 |
|---|---|
| `transfer`、`common`、`generated` | 送金失敗後の全値、別名、ログ満杯、試行数、入力の評価回数、中止と再利用（C01〜C04、C08） |
| `opacity` | 更新消失、書き偏り、中止した試行の途中観測、保持者停止時の進行（C05〜C07、C10） |
| `sequential` | 要求ごとの結果と全セルを独立した配列モデルと比較（C09） |
| `differential` | 生成コードと参照実行で操作順、競合注入、命令予算の境界を照合（G02〜G04） |
| `exhaustion`、`rebase` | 版の枯渇、排他的保守と再開 |
| `retry`、`or_else`、`selective`、`delegation` | 条件待ち、代替分岐、起床対象、要求委譲 |

長時間の網羅探索は明示的な依頼時に限る。`stm-conformance` の `model` が有効なら `--all-features` の場合も通常は `-- --skip exhaustive_` を付ける。[trim_history](../../crates/stm-conformance/trim_history.md) も含む場合はさらに `--skip explore::` を加える。有限の検査結果には探索範囲と未確認の条件を記す。

## 広い変更のマージ判定

影響を絞れない場合や失敗の切り分けでは理由を示して順に範囲を広げる。以下は範囲別の候補であり、全体検査は全体への影響、マージ条件、明示的な依頼のいずれかがある場合に限る。

### ホストと機能の組み合わせ

```sh
cargo +stable fmt --all -- --check
cargo +stable clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo +stable test --workspace --locked
cargo +stable test --locked -p effect-stm-sync -p effect-stm-alloc --no-default-features
cargo +stable test --locked -p effect-stm --features alloc
cargo +stable test --locked -p effect-stm --features delegation
cargo +stable test --locked -p effect-stm --features std
cargo +stable test --locked -p effect-stm --no-default-features --features alloc,tl2
cargo +stable test --locked -p stm-conformance --test differential
cargo +stable test --locked -p stm-conformance --release --test differential
cargo +stable test --locked -p stm-conformance --features model --test opacity -- --skip exhaustive_
```

### 方式単独・ベアメタル・依存検査

方式単独の例は TL2。対象に応じて `global-try`、`norec-bounded`、`dctl-bounded`、`dcotl-bounded`、`2plsf-bounded`、`multiverse-bounded`、`ss-stm` へ置き換える。版幅に影響する場合は `version32`、`version64`、両幅の組み合わせも確認する。

```sh
cargo +stable test --locked -p effect-stm-backends --no-default-features --features tl2-bounded
for target in x86_64-unknown-none aarch64-unknown-none
do
  cargo +stable build --locked --target "$target" -p effect-stm-backends --no-default-features --features tl2-bounded
  cargo +stable check --locked --target "$target" -p effect-stm
  cargo +stable check --locked --target "$target" -p effect-stm --no-default-features --features alloc,tl2
  cargo +stable check --locked --target "$target" -p stm-workloads -p effect-stm-backends --no-default-features --features effect-stm-backends/all-backends
  cargo +stable tree --locked --target "$target" -p stm-workloads -p effect-stm-backends --no-default-features --features effect-stm-backends/all-backends --edges normal,no-proc-macro
done
cargo +stable tree --locked -p stm-bench --edges normal,no-proc-macro
cargo +stable tree --locked -p effect-stm-delegation --edges normal,no-proc-macro
```

変更した構成と同じ feature・ターゲットを `cargo tree` に指定する。通常依存に `stm-reference`、`effect-stm-compiler`、`effect-stm-ir`、`effect-stm-macros`、`stm-fixtures` が混入していないことを確認する。委譲を外した構成で `effect-stm-delegation` がなく、`no_std` の委譲で `effect-stm-host` がないことも確認する。

計測・移植用のバイナリを判定する場合は [証跡の収集](../../bench/README.md) に従い、リンクマップと逆アセンブリで参照実装の混入や中間命令の実行時ディスパッチがないことを確認する（G05）。報告には選んだ構成、実行件数、結果、未確認の範囲を含める。
