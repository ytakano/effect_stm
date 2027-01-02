# 同じエンジンでも API の表現で費用が変わる

**Performance Evaluation of Software Transactional Memory Implementations**

Urbán・Fazekas、ICSEA 2025

[論文索引](README.md) · [実装計画](../../../plan/archive/rust_stm_implementation_plan.md) M6 / §7・生成器と方式の比較

手元の資料は `pdf/lee.pdf`。[取得元](https://www.thinkmind.org/articles/icsea_2025_1_60_10048.pdf)

## 論文の要点

経路探索問題を Scala の10通りの STM API と Kotlin の1実装で比較する。関数型と命令型の API を同じ系統で比べても実行時間に差があり、小さなオブジェクトの割当や実行基盤の違いが原因候補として挙げられる。

## EffectSTM での使い方

まず同じ TIR、生成設定、入力、ログ表現でバックエンドを比較する。次に一つの方式に絞って生成器の最適化を評価する。外部 API との比較では失敗時の待機、非同期スケジューラ、割当の範囲を記す。

## 適用の限界

原因候補と測定事実は分ける。JVM の GC やコルーチンによる影響をヒープのない Rust 実行に当てはめない。整合性を弱めた構成が同じ評価条件を満たすかも確認する。

## 追加確認の場所

pp. 1–3 の Lee の経路探索と比較対象、pp. 6–7 の実験と §VI。
