# shared の型付きローカル変数の検証

[実装計画](../../plan/archive/shared_local_variables.md)の LV1〜LV9 を対象とする。
[利用ガイド](../user/transactions.md#反復間で値を引き継ぐ)には宣言と移行の例、
[測定記録](../../bench/opt/shared_local/README.md)には条件、コード量、スタックの見積もりと時間をまとめた。

## 仕様と移行

- [#52](https://github.com/ytakano/effect_stm/issues/52) の整数集計・構造体探索を
  `local { name: T = expr }` で実装した。試行ごとに初期化し、ループの前後から同じ変数を扱える。
  更新しない経路、複数の変数と代入を許す。内側のループごとに初期値へ戻すには、その直前で代入する。
- [#53](https://github.com/ytakano/effect_stm/issues/53) は宣言を `local` に統一した。
  既存の容器宣言を維持し、値変数と混在できる。shared の `let mut` は書換え例を添えて拒否する。
  `Queue::<T, N>::new()` 等を解釈する別の文法は導入していない。
- 補助関数の値変数は呼出しごとに独立する。`or_else` は変更し得る値を仮書込みとともに復元する。
  容器はこの復元の対象外で、補助関数経由も含めて併用できない。参照型、共有 Deque の変更、
  Pool の世代管理は範囲外である。明示レイアウトのループ規則は維持した。

## 試験結果

| 段階 | 確認した項目 |
|---|---|
| LV1 | [構文と診断](../../crates/stm-compiler/tests/shared_local.rs)、[不正な中間表現](../../crates/stm-ir/tests/shared_local.rs)で宣言順、初期化、純粋性、型、局所番号、添字、容量の境界を検査した。初期化式内の補助呼出しは展開前に拒否する |
| LV2〜LV4 | [型別試験](../../crates/stm-conformance/tests/shared_variables.rs)で整数8型、bool、浮動小数点、構造体、列挙型を逐次計算・参照実行と照合した。0回、1回、上限と超過、初回・途中・最終回の脱出と復帰、旧値の保存、符号付きゼロと NaN、仮書込み後の失敗を含む。[反復試験](../../crates/stm-conformance/tests/shared_loops.rs)と合わせて固定・動的の組合せと再試行を検査した |
| LV5 | [分岐試験](../../crates/stm-conformance/tests/or_else.rs)で両枝の読取依存、共有操作列、予算、各操作での競合と再試行を照合した。入れ子の内側・外側の復元、両枝の条件未成立、補助関数の同名変数も確認した |
| LV6〜LV8 | 移行時のコミット `43de6c7` で旧構文と新構文が同じ命令列になる集計のハッシュと上限を照合した。最終版から旧構文と `RepeatCarry` を削除した。固定32回で64成分になる集計と命令数境界、改名、非更新分岐、明示レイアウトの反復を確認した |
| LV9 | [型付き容器](../../crates/stm-conformance/tests/shared_variables.rs)で混在、複数語のキューの折返し、配列の初期化、満杯・空・範囲外・残件、失敗後の再利用を確認した。[探索](../../crates/stm-conformance/tests/shared_search.rs)で全4頂点無向グラフの既存辺192通り、競合、待機、委譲、区画追加を検査した。[距離の集計](../../crates/stm-conformance/tests/shared_components.rs)は全点対最短距離と照合した |

[版共有試験](../../crates/stm-conformance/tests/ss_shared_groups.rs)では、更新したローカル添字で
代表セル以外を読んでいる間に別ワーカーを進め、競合を返した後の再実行で新しい値を得た。
バックエンド、メモリ順序、ロック取得・解放の規則は変更していない。
履歴の長時間網羅探索とベアメタル実機での測定は行っていない。

## 上限と性能

- 局所値と容器への操作自体は共有セル数、ログの走査と再検証、CAS を増やさない。
  [移行前後の5,690回の比較](../../bench/opt/shared_local/README.md#移行前後の挙動)で失敗理由と共有操作列を照合した。
  主鎖、集計、BFS の順に K は 229,378、43、206、作業配列は 0、0、35語で、
  読取上限 6、8、4、書込上限 0、Context サイズも変更前と一致した。
  値の保持と読出しを含む `TEMP_WORDS` は各2語増えた。測定した関数入口のスタック確保量は変わらなかった。
- 固定展開で命令またはレジスタ上限を超えたときだけ、コンパイラは最大1回再解析する。
  分岐での代入や構造体のフィールド更新を含まない場合、局所変数を元の SSA 値で表せる。
  複数語の転送費用は `LocalTransfer` に残す。上限は256命令、64成分のままである。
- 要素幅 s 語、容量 N のとき、配列初期化は O(Ns)、空のキュー・スタック・Vec の初期化は O(1)、
  1要素の転送は O(s)。ワーカー P 個の作業配列はモジュール最大 M 語に対し 4PM バイト。
  共有ストア、ワーカー別ログ O(P(R+W))、スタックとパディングは別に必要となる。
  分岐の退避は書込分に加えて変更対象の値 H 語を使い、入口で 3H を課金する。
- 外と内の反復上限を I、J、ループ外・外側固有・内側1回の費用を E、B、C とすると、
  1試行の本体は O(E + I(B + JC))、最大 A 試行の要求ではその A 倍以内。
  Global Lock では初期化と退避の時間もロック保持時間に含まれる。
  [再投入とログの見積もり](../user/resource_limits.md#資源の見積もり)も参照。

## 主な再現コマンド

リポジトリのルートから実行する。構文試験、参照実行、生成コードの比較と、変更した利用側に絞った。

```sh
cargo +stable test --locked -p effect-stm-compiler --features version-groups --lib --test shared_local --test shared --test repeat --test repeat_codegen -p effect-stm-ir --test shared_verify --test or_else -p stm-reference --test shared
cargo +stable test --locked -p stm-conformance --features version-groups,version32,stm-backends/ss-pair-ro --test shared --test shared_loops --test shared_components --test shared_variables --test shared_search --test shared_local --test or_else --test ss_shared_groups --test shared_model
cargo +stable test --locked -p stm-conformance --doc shared
cargo +stable test --locked -p stm-conformance --doc or_else
cargo +stable check --locked -p stm-bench --features paper --bin paper
cargo +stable check --locked -p stm-conformance --example shared_search_cost
for target in x86_64-unknown-none aarch64-unknown-none; do
    cargo +stable check --locked -p stm-workloads -p effect-stm --target "$target"
    cargo +stable check --locked -p effect-stm --target "$target" --no-default-features --features alloc,tl2
done
bash bench/opt/shared_local/compare.sh
```
