# I18　合成可能なトランザクション対応データ構造

> [保存資料](../README.md) · 当時の計画と記録です。本文中の作業指示や未完了項目は現在の予定に含みません。

[Issue #18](https://github.com/ytakano/effect_stm/issues/18) と
[実装計画第9節](rust_stm_implementation_plan.md#92-実装順) に従う。

## 実装順と受入条件

|段階|変更と確認項目|
|---|---|
|I18-1|専用ストア宣言から領域を連続配置する。DSL・TIR の検証、命令予算、参照実行、ログ容量と一時領域の上限を照合する。|
|I18-2|固定 RingQueue と RingDeque の空・満杯・折返しと移動を検査する。|
|I18-3|型付き List の走査、挿入、削除、同じ Pool 内での付替を検査する。|
|I18-4|自動伸縮 VecDeque の両端でブロックを追加・解放し、途中中止と再利用を検査する。|
|I18-5|B+木の点操作、葉リンク、分割と根の成長、昇順走査を照合する。|
|I18-6|削除時の再配分、併合、根の縮退、区切りキーの伝播を検査する。|
|I18-7|型付き値、凍結した辞書の SymbolId、固定容量 UTF-8 の変換と比較を検査する。|
|I18-8|区画の境界と拡張・再利用、別コンテナを更新した後の中止を検査する。|
|I18-9|共通適合試験、逐次モデル、差分検査、並行履歴、資源上限を照合する。|
|I18-10|通常起動での比較結果を検査・再集計し、利用例、制約、結果を PR に記載する。|

## ストアと操作の契約

コンテナ名をストア宣言内で束縛し、先頭から宣言順にヘッダと固定領域を割り当てる。
別ストアのハンドルや生の添字は受け取らない。`Var<u32>` も同じ配置に含める。
全操作は同じ試行のログを使う。後段の失敗ではノードの管理情報と前段の更新も破棄する。
競合だけを同じ入力で再試行する。区画が必要な場合は取引外で管理操作を済ませてから再投入する。

固定リングの容量 C は公開要素数で、head と len のほかに C スロットを持つ。
旧 ring 負荷の実効容量は物理スロット数から1を引いた値である。
同一リングへの移動を拒否する。VecDeque は両端で必要な固定長ブロックだけを確保し、
既存要素を移動せず、空ブロックは即座に返す。反対端に空きがあっても対象端の拡張は失敗し得る。
List はリンクの変更だけで別リストへ移動できる。

Pool は型ごとの最大ノード幅 D を共用する FreeList とする。固定部 P 語の後に区画ヘッダ14語、
各ノードに状態、D 語のデータ、所属、空きリンクを置く。最大ノード数 L のとき
全体は P + 14 + L × (D + 3) 語。
区画版は[ノード参照の配置](node_references.md)に合わせ、データと所属、空きリンクを合わせた D + 2 語を
`Payload<D>::CELLS` として扱う。世代、公開範囲、所属の一致を確認してから参照する。
B+木の最大子数 F は4・8・16、最大高さ H は根を含む。分割と併合は親経路を保持して伝播させる。
重複キーは Map で置換し、Set では重複登録しない。範囲は下端を含み上端を含まない。
走査件数の上限に達しても続きを要する場合は打ち切りと終端を区別する。

## 比較条件

通常起動の Linux、32ビット版、SeqCst で Global Lock・TL2・NOrec と単一 Mutex・分割 Mutex を比較する。
分割方式は必要なロックを固定順で取る。負荷、容量、初期値、入力列をそろえる。
物理コア数を上限に1から2の累乗と最大値、試行上限1・8、seed 1〜12 を使用する。
処理率、遅延、競合理由を分けて記録し、TL2 時計予約とセル競合、論理的な失敗を区別する。
HX90 専用起動での本測定は後続工程で行う。

## 利用例

[dispatch](../../crates/stm-workloads/src/dispatch.rs) の `pub store` は、受信キュー
`incoming: RingQueue<u32, 4>`、登録先 `active: TreeMap<u32, u32, 4, 5>`、
`count: Var<u32>` などを同じモジュールで宣言する。次はそこから抜粋した取引である。

```rust
pub transaction register(value: u32, cancel: bool) -> u32 {
    let key = incoming.pop_front();
    active.insert(key, value);
    write(count, read(count) + 1);
    if cancel { abort(7); }
    key
}
```

[呼出し側](../../crates/stm-conformance/examples/dispatch.rs)は
`Stm::<Tl2>::new()` で空のストアを作り、ワーカーごとに `Context::<Tl2, R, W>::new()` を用意する。
`register::bind(&db, 99, true)` が返す呼出しに `run(&mut cx, policy)` を使うと、
中止コード7で3操作をすべて取り消す。次に `false` で呼ぶと同じ仕事を登録し、件数が1増える。
登録件数は置換でも増える。試すにはルートで `cargo +stable run --locked -p stm-conformance --example dispatch` を実行する。

コンテナ用の `stm_module!` では宣言済みの型、定数、引数、先行する式の結果を使う。
直列の操作、フィールド参照、検査付き演算、条件付きの早期中止などを検証して生成する。
任意の Rust 式やコールバックは受け付けない。通常の型付き領域を引数に取る DSL とはモジュールを分ける。
全コンテナは `len()` を持つ。添字は0始まりで、走査上限は DSL の整数リテラルで指定する。

|宣言|利用できる操作と結果|
|---|---|
|`RingQueue<T,C>`|`push_back(x)`、`pop_front()`、`peek_front()`。固定リング間の `move_to(dst)` は先頭を相手の末尾へ移す。移動先が満杯なら元も不変。|
|`RingDeque<T,C>`|固定キューの操作と `push_front(x)`、`pop_back()`、`peek_back()`。|
|`VecDeque<T,B>`|両端の push・pop・peek。正の B はブロックの要素数。空ブロックの保持数は0。|
|`List<T>`|両端操作と `contains(x,m)`、`at(i,m)`、`insert(i,x,m)`、`remove(i,m)`、`move_to(dst,i,m)`。末尾挿入には走査不要。移動先は別の同型リストの末尾。|
|`TreeMap<K,V,F,H>`|`get(k)`、`contains(k)`、`insert(k,v)`、`remove(k)`。挿入の戻り値は新規なら true、置換なら false。削除は旧値を返す。|
|`TreeSet<K,F,H>`|`contains(k)`、`insert(k)`、`remove(k)`。重複挿入は false。削除の戻り値は単位型。|
|両方の木|`at(i,m)` は昇順のキー、`range(lo,hi,m)` は範囲内の件数、`range_at(lo,hi,i,m)` は範囲内のキー。空または逆順の区間は0件。別の取引に分けた走査は同一スナップショットを保証しない。|

[辞書の例](../../crates/stm-workloads/src/dictionary.rs)のように整数、真偽値、スカラーを持つ構造体・列挙型を使える。
構造体はフィールド順、列挙型は宣言順とその中のフィールド順で比較する。
[列挙型の配置](enum_nodes.md)は型付きノードと共通で、コンテナの不正な表現は `Invalid` になる。
[取引例](../../crates/stm-conformance/tests/container_match.rs)のように、`match pending.pop_front()`
や `match by_key.get(key)` で全バリアントを1回ずつ指定する。
名前付きフィールドは `amount: prior` のように別名を付けられる。
選んだアームだけを実行し、合流するアームは同じ型の値を返す。
分岐と通常の合流で各1命令を数える。各経路の予算とログ上限は最大を取り、
一時領域の上限には全アームの結果を含める。
`stm::containers::Symbols::new(["z", "a"])` で重複のない表を取引外で作り、
`Stm::<B>::with_symbols(&table)` に渡す。`table.id("a")` と `table.get(id)` で変換する。
`SymbolId` は表内の登録順に並び、別表の ID は bind で拒否する。文字列を引く間は表を保持する。
内容順のキーには `FixedStr::<N>::new(s)` を使う。N は1〜124バイトで、超過は `Full`。
UTF-8 を途中で切らず、正規化せずバイト列順に比較する。

## 失敗と再投入

`Report.result` は確定した結果または `Failure` を返す。初回 begin を含む `attempts`、
競合総数 `conflicts` と理由別の `reasons` を確認できる。失敗後も同じ Context を再利用できる。

|失敗|意味と呼出し側の処理|
|---|---|
|`Empty`、`Full`、`Missing`|空の端操作、固定容量超過、該当キー・要素なし。入力や状態が変わるまで自動再試行しない。|
|`Limit`|走査上限内で結果が決まらない、または根の成長に高さが不足。部分結果は返さない。|
|`PoolExhausted`|公開済みノードが不足。固定版では宣言容量を見直す。区画版では下記の管理操作を行える。|
|`RetryLimit { last }`|競合で試行上限に到達。最後の理由を保持する。|
|`Stm(fault)`|明示中止、演算・予算・ログ容量・版・世代の上限など。世代は折り返さない。|
|`Invalid`、`Poisoned`|束縛・配置・内容の不整合、または使用できないストア。原因を調べる。|

[区画を使う試験](../../crates/stm-conformance/tests/containers.rs)では
`Stm::<B>::segmented::<16, 2, _>(stm_host::Host, 1, 1 << 22)` で1区画を公開する。
辞書付きは `segmented_with_symbols` を使う。最大区画数と区画当たりのノード数の積を
宣言の `Pool<32, ContainerNode>` に合わせる。`ContainerNode` は複数種類のコンテナが共有する
内部ノードを表す予約名で、利用者は個々のコンテナの要素型を指定する。
[自動拡張](../../crates/stm-host/README.md#自動拡張)では
`stm_host::run_with_growth(call, &mut cx, policy, &mut manager, growth)` が
実際の確保で空きが足りない場合だけ、上限内で追加と再投入を行う。
手動で追加する場合は `run` の終了報告の `shortage` を `db.management().reserve` に渡す。
予約できたら取引外で prepare・publish し、必要なら複数回に分けて要求全体を再投入する。
予約不要、予算不足、管理操作の競合や取消しは[既存の管理契約](../../crates/stm-host/README.md)に従う。
末尾区画は try_trim・try_reclaim で回収する。版の排他保守をまたいだ予約は resume_growth で再開する。

## 資源上限

語は32ビット。値幅 t、キー幅 k、格納値幅 v は各1〜64語で、集合の v は1と数える。
B+木の H は1〜32、非根は F/2〜F 件。内部の各項目は子の最小キーと参照を持つ。
[配置と上限計算](../../crates/stm-ir/src/containers.rs)で D はリストの 2+t、ブロックの 4+B×t、
木の 2+F×(k+v) と1の最大値。確保時は D 語を初期化する。固定リングは 2+C×t 語、ほかの各コンテナは3語を固定部に使う。

- 1試行のセル操作数はリング両端で O(t)、List と VecDeque の両端で O(t+D)、上限 m のリスト検索で O(1+m×t)。
  木の点検索は O(H×F×k+v)、分割・併合を含む更新は O(H×D)、範囲走査は O((H×F+m+1)×k)。
  中止時もそれまでの処理が必要になる。
- 各取引で `READ_BOUND`・`WRITE_BOUND` は異なるセル数の保守的上限、`K` は予算上限、
  `TEMP_WORDS` は論理的な一時データの語数を表す。実スタックはコンパイラと ABI にも依存する。
  R・W を上限より小さく設定すると入力によりログ不足で中止し得る。予算が K 以上なら逐次減算を省く。
- 固定長の基本3方式では N 語の共有ストアに O(N)、p ワーカー分のログに O(p×(R+W)) を使う。
  セル操作数を a とすると線形ログ探索の上限は O(a×(R+W))。Global Lock は試行中に全体を占有する。
  TL2 は最大 W セルのロックと時計予約を行い、並べ替えと読取検証に保守的に O(W²+R×(W+1)) を見込む。
  NOrec は時計変更時に最大 R 項目を再検証する。試行上限 A なら1要求の上限は1試行分の A 倍で、
  ホストによる再投入は別要求として扱う。

## 検証と測定の範囲

[共通試験](../../crates/stm-conformance/tests/containers.rs)は7方式、版管理語を持つ6方式では両幅を対象にした。
基本3方式で各100 seed × 1,000要求を[標準コレクションのモデル](../../crates/stm-reference/src/containers.rs)に照合した。
[dispatch の差分試験](../../crates/stm-conformance/tests/containers/oracle.rs)と
[辞書の試験](../../crates/stm-conformance/tests/container_dictionary.rs)では TIR を再構築して生成時のハッシュ・K を照合し、
予算境界、競合注入、再試行と中止後の状態を検査する。dispatch の物理トレース照合では
セル操作の実装と tick の減算を生成側と共有する。論理モデルは独立しており、辞書の1キーのケースでは
セル値と予算も独立に計算する。[並行履歴](../../crates/stm-conformance/tests/opacity/containers.rs)の確認は有限の探索範囲に限る。
[通常起動の測定結果と再現方法](../../bench/containers/README.md)に、実際のログ使用量とスタックの計測値を示す。
