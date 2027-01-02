# EffectSTM ドキュメント

| 目的 | 入口 |
|---|---|
| アプリケーションを書く | [利用ガイド](user/README.md)で[最小例](user/getting-started.md)を動かし、[取引の仕組み](user/concepts.md)と[失敗時の扱い](user/errors.md)を確認する |
| 英語でクレートの用途を確認する | [アプリ向けの effect-stm](../crates/effect-stm/README.md)と[クレート一覧](developer/crates.md) |
| ライブラリを開発する | [開発ガイド](developer/README.md)で対象クレート、守るべき性質、変更別の検査を選ぶ |
| 変更を提案する | [貢献方法](../CONTRIBUTING.md)と[エージェントの作業規則](../AGENTS.md)（いずれも英語） |
| 実装が守る契約を確認する | [現行仕様](spec/README.md)で DSL、並行制御、SPI、待機と委譲の各規則を調べる |
| 検証済みの範囲を調べる | [検証記録](validation/README.md)で機能ごとの検査と測定条件を確認する |
| 評価を再現する | [研究資料](research/README.md)から論文、実験データ、関連研究をたどる |
| 適合性や並行履歴を調べる | [試験と反例の再生](../crates/stm-conformance/guide.md)、[履歴の縮小](../crates/stm-conformance/trim_history.md) |
| 別の環境で動かす | [ベアメタル](../ports/baremetal/README.md)、[ボード別の設定](../ports/baremetal/boards/README.md)、[Awkernel](../ports/awkernel/README.md) |

## API リファレンス

リポジトリ直下で次のコマンドを実行し、生成された [effect-stm の公開 API](../crates/effect-stm/README.md)（英語）
に対応する `target/doc/effect_stm/index.html` をブラウザで開く。
利用する機能に応じて、たとえばホストの待機機能を含めるには `--features std` を加える。

```sh
cargo +stable doc --locked --no-deps -p effect-stm
```

マクロが個々の宣言から生成する型やメソッドは利用クレート側に現れる。
取引名や引数はそのクレートの `stm_module!` 宣言で確認する。

## 当時の設計や実験条件を追う

[開発と評価の履歴](../plan/README.md)には、採用を見送った案や未実施の評価も保存している。
現行の仕様や検証済みの範囲は上の表から確認できる。
