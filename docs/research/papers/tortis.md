# アクセス集合を同期に使う場合と容量に使う場合

**TORTIS: Retry-Free Software Transactional Memory for Real-Time Systems**

Nord ら、RTSS 2021

[論文索引](README.md) · [実装計画](../../../plan/archive/rust_stm_implementation_plan.md) M2・M7 / §3.1・§8・C02–C03

手元の資料は `pdf/tortis.pdf`。[取得元](https://web.mit.edu/ha22286/www/papers/RTSS21.pdf)

## 論文の要点

Rust コンパイラで取引が触れ得る共有オブジェクトを保守的に求め、競合集合からロック処理を生成する。競合時の再試行をなくす一方、静的解析が余分な共有を見込むとロック競合や待ち時間に影響する。

## EffectSTM での使い方

EffectSTM は引数の和集合をログ容量の見積もりに使う。分岐ごとのアクセス集合を併合した後も、容量エラーは実際に新しい別セルを追加する時点で判定する。過大評価と実行時の消費の差を記録できる。

## 適用の限界

TORTIS の解析対象、ロック方式、プリエンプションの仮定を初版の try-lock に適用しない。K と最大試行数が有限でもスケジュール可能性や締切内の成功は導けない。

## 追加確認の場所

pp. 6–8、§IV の Rust コンパイラと競合集合。後半の §VI は資源グループ化。[実装](https://github.com/mit-ll/TORTIS)。
