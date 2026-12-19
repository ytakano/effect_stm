# EffectSTM の論文索引

実装・検証を引き継ぐエージェント向けの索引。[実装計画](../../plan/rust_stm_implementation_plan.md)の作業番号から必要な解説を選べる。各解説は論文の主張、計画での使い方、適用できない条件、原文の確認箇所に分けた。研究全体の比較や Rust ライブラリは [関連研究](../related_work.md) にまとめている。

手順を変更するときは、原典から変えた箇所と守るべき性質を分けて確認する。たとえば NOrec の再検証回数は計画で制限した値で、再検証後に候補値を読み直す手順は原典にもある。論文に由来する性質を実装の保証として扱う前に、前提と該当箇所を確認する。

## 作業別の入口

| 作業 | 最初に読む解説 | 判断すること |
|---|---|---|
| M0–M2、G01、C04 | [Haskell STM](haskell.md)・[N4514](n4514.md) | 自動再試行の範囲、禁止した効果が間接的に入る経路 |
| M1–M2、C02–C03 | [静的取引](stm.md)・[TORTIS](tortis.md) | 引数の集合、実際のセル集合、ログの容量の違い |
| M2、G02–G05 | [Csmith](csmith.md)・[ログ最適化](optimize.md) | 比較する操作順、競合注入、参照実装と共有する仮定 |
| M3、C05–C07 | [有限接頭辞](prefix.md)・[Opacity](opacity.md) | どの応答を観測と数え、どう未完了の履歴を補完するか |
| M4、M5 | [TL2](tl2.md)・[NOrec](norec.md) | 自己ロックの検証、再検証後の再読、原典から変更した上限 |
| 方式の追加、§2.4・§4 | [DCTL](dctl.md)・[TLF](tlf.md) | 時計を進める条件、保護区間と書込順を既存のログで表せるか |
| M6、モデル検査 | [有限モデル](model.md)・[NOrec の抽象化](reduction.md) | 有限な探索結果をどこまで一般化できるか |
| M6、計測 | [EigenBench](eigenbench.md)・[PIM-STM](pim.md)・[Multiverse](multiverse.md) | 競合の発生位置と失敗率、長い読取の標本数 |
| M7、C10 | [実時間解析](realtime.md)・[2PLSF](2plsf.md) | 失敗を含む終了、成功の保証、応答時間の区別 |

## 収録状況

2026年12月19日確認。**論文26本と仕様草案1件を PDF で保存**した。関連研究で引用した論文26本のうち25本について本文を取得し、別途 NestedBTO の会議版を追加した。掲載誌と著者公開原稿ではページや定義が異なる場合がある。ページ番号は保存 PDF の先頭を1とする。

- **DCTL、TLF** は手動で取得した ACM 掲載版を収録した。再取得方法は末尾に記載した。
- **NestedBTO** は2026年の雑誌版の要旨と、取得できた2025年の会議版を別項目にした。
- **配置サーベイ** は掲載版の代わりに著者の arXiv v2 を保存した。各解説に保存版の情報を記した。

### 同期方式とログ

| 解説 | 確認したい論点 | ローカル資料 |
|---|---|---|
| [Shavit–Touitou](./stm.md) | 静的なアクセス列とログの静的上限 | `pdf/stm.pdf`（10頁） |
| [TL2](./tl2.md) | 自己ロックで古い読み取りを見逃さない | `pdf/tl2.pdf`（15頁） |
| [NOrec](./norec.md) | 再検証後に仮読みを捨てる理由 | `pdf/norec.pdf`（11頁） |
| [DCTL / DCOTL](./dctl.md) | 共有時計の更新を減らせる条件 | `pdf/dctl.pdf`（15頁） |
| [2PLSF](./2plsf.md) | 試行回数の上限と飢餓回避の違い | `pdf/2plsf.pdf`（13頁） |
| [Multiverse](./multiverse.md) | 低頻度の長い読取が失敗し続ける条件 | `pdf/multiverse.pdf`（23頁） |
| [µSTM](./ustm.md) | 中止を遅らせても読み取りの整合性は必要 | `pdf/ustm.pdf`（17頁） |

### 言語・合成・コード生成

| 解説 | 確認したい論点 | ローカル資料 |
|---|---|---|
| [Haskell STM](./haskell.md) | 条件待ち、代替分岐と外部効果 | `pdf/haskell.pdf`（13頁） |
| [C++ TM TS 草案](./n4514.md) | 暗黙の呼び出しも副作用の入口になる | `pdf/n4514.pdf`（38頁） |
| [Optimizing Memory Transactions](./optimize.md) | ログの重複除去と読取そのものの除去 | `pdf/optimize.pdf`（12頁） |
| [Csmith](./csmith.md) | 比較可能な入力だけを生成する差分試験 | `pdf/csmith.pdf`（12頁） |
| [TLF / Fuse](./tlf.md) | 既存のデータ構造の操作を取引に合成する | `pdf/tlf.pdf`（15頁） |
| [NestedBTO 会議版](./nestedbto-sss.md) | 子のコミットを親の外へ公開しない | `pdf/nestedbto-sss.pdf`（22頁） |
| [NestedBTO 雑誌版](./nestedbto.md) | 閉じた入れ子の競合順と整合性を扱う雑誌版 | 本文未取得 |

### 履歴検査と形式検証

| 解説 | 確認したい論点 | ローカル資料 |
|---|---|---|
| [Opacity](./opacity.md) | なぜ中止した読み取りも検査するか | `pdf/opacity.pdf`（10頁） |
| [Attiya–Hans](./prefix.md) | 各接頭辞で全試行を同時に説明する | `pdf/prefix.pdf`（7頁） |
| [Model Checking Transactional Memories](./model.md) | 2ワーカー・2セルから何を一般化できるか | `pdf/model.pdf`（11頁） |
| [Reducing Opacity to Linearizability](./reduction.md) | NOrec の抽象仕様と実装の検証を分ける | `pdf/reduction.pdf`（25頁） |
| [Safe Privatization](./privatization.md) | 共有から外した値をいつ通常アクセスに戻せるか | `pdf/privatization.pdf`（13頁） |
| [計測用 STM](./measurement.md) | モデルと実装のどの層を確認したか記録する | `pdf/measurement.pdf`（15頁） |

### 実時間性・移植・評価

| 解説 | 確認したい論点 | ローカル資料 |
|---|---|---|
| [TORTIS](./tortis.md) | アクセス集合を同期に使う場合と容量に使う場合 | `pdf/tortis.pdf`（13頁） |
| [El-Shambakey–Ravindran](./realtime.md) | 再試行の総費用を応答時間に結び付ける仮定 | `pdf/realtime.pdf`（8頁） |
| [EigenBench](./eigenbench.md) | 取引の長さ、異なるセル数、競合を切り分ける | `pdf/eigenbench.pdf`（11頁） |
| [STAMP](./stamp.md) | マイクロベンチで欠けている負荷を探す | `pdf/stamp.pdf`（12頁） |
| [STAMP-Rust](./stamp-rust.md) | Rust への移植で取引の粒度が変わる | `pdf/stamp-rust.pdf`（17頁） |
| [PIM-STM](./pim.md) | 中止率が近くても中止までの損失は異なる | `pdf/pim.pdf`（15頁） |
| [Thread and Data Mapping](./mapping.md) | スレッドとデータの配置を交絡要因として扱う | `pdf/mapping.pdf`（14頁） |
| [Lee の配線問題](./lee.md) | 同じエンジンでも API の表現で費用が変わる | `pdf/lee.pdf`（8頁） |

## 原文を部分的に確認する方法

例えば TL2 のコミット手順を再確認する場合は、リポジトリ直下で該当ページだけを抽出できる。

```sh
pdftotext -layout -f 6 -l 8 docs/papers/pdf/tl2.pdf -
```

## 別環境での PDF の復元

PDF はローカル保存とし、Git の対象から外した。空の保存先で [取得設定](sources.curl) を使うと25件を取得できる。

```sh
cd docs/papers
curl -q --config sources.curl
```

残り2件は [DCTL](https://doi.org/10.1145/3627535.3638472)（`3627535.3638472.pdf`）を `pdf/dctl.pdf` に、[TLF](https://doi.org/10.1145/3694906.3743341)（`3694906.3743341.pdf`）を `pdf/tlf.pdf` に保存する。

全27件の確認には `docs/papers/` で `sha256sum -c SHA256SUMS` を実行する。[チェックサム](SHA256SUMS) が異なるときは、紹介ページへの転送や原稿の改訂を疑い、タイトル、版、引用箇所を確認する。
