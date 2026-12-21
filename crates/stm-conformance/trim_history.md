# 空の末尾1区画を回収する並行履歴の検査

[試験本体](tests/trim_history.rs) は `SeqCst` の Global Lock、TL2、NOrec、DCTL、DCOTL、
2PLSF、Multiverse と、FreeList、`WorkerFreeList<2>`、Indexed、Bitmap、HierarchicalBitmap の
全35組で実際の `PoolStore` を動かす。並行実行する2要求の少なくとも一方は
`Spare::None` による回収または公開である。通常試行同士の重なりは[従来の履歴試験](README.md)、
大きい区画、世代上限、旧参照と複数回の再追加は[逐次試験](tests/segmented_matrix/trim.rs)で扱う。

## 試験と再生

リポジトリのルートで実行する。既定試験は各組・各ケースで両方の直列順と、
各ワーカーの2ステップ後に相手を動かす2列を使う。さらにワーカー0が回収する6ケースで、
最初のセルの破棄直後に相手へ交代する。計2,450列。これとは別に、退役中の残存区画の
読取と更新、予約の保留と保守、検査器の異常例を試す。

```sh
cargo +stable test --locked -p stm-conformance --test trim_history
cargo +stable test --release --locked -p stm-conformance --test trim_history
```

全列探索には `model` を指定する。方式を絞る場合は `explore::` を
`explore::two_plsf --exact` などに置き換える。

```sh
cargo +stable test --locked -p stm-conformance --features model --test trim_history -- explore:: --nocapture --test-threads=5
cargo +stable test --release --locked -p stm-conformance --features model --test trim_history -- explore:: --nocapture --test-threads=7
```

出力先は `target/stm-trim-history/{debug,release}/`。各組のファイルは再実行時に上書きする。
1行が1つの完了列で、`#` 行は初期像、途中交代0・1・2回別の集計、最大ステップ数や合計を示す。
`global-try-List reserve 0/72-2-4` はワーカー0を72ステップ、1を2ステップ、0を4ステップ進める列。
この例では1番目のセルを破棄した後の予約が `InProgress` となり、最後のセルの破棄を経て
退役分の計上が消える。任意の非コメント行を環境変数に渡して、1ステップずつ再生できる。

```sh
STM_TRIM_REPLAY='global-try-List reserve 0/72-2-4' cargo +stable test --release --locked -p stm-conformance --features model --test trim_history -- --ignored --exact explore::replay --nocapture
```

探索時にも各ケース・各交代数の初列を1ステップずつ再生し、全イベント・終端・最終像を比較する。
検査器が違反を検出した場合は、組ごとに最短の失敗接頭辞を `*.failure.txt` に保存する。
停止点に到達できない場合や検査自体の panic、実行中断はテスト失敗として扱う。
両ビルドの全列実行に成功した後、次の手順でファイル数、選択列の重複、件数とビルド間の一致を確認できる。

```sh
python3 - <<'PY'
from pathlib import Path
import re
root = Path("target/stm-trim-history")
files = sorted((root / "release").glob("*.txt"))
assert len(files) == 35
total = prefixes = 0
for path in files:
    data = path.read_bytes()
    assert data == (root / "debug" / path.name).read_bytes()
    lines = data.decode().splitlines()
    rows = [line for line in lines if not line.startswith("#")]
    assert len(rows) == len(set(rows))
    assert {row.split()[0] for row in rows} == {path.stem}
    assert len({row.split()[1] for row in rows}) == 16
    end = re.fullmatch(r"# completed=(\d+) prefixes=(\d+) cutoff=0 shortest_failure=None", lines[-1])
    assert end and int(end[1]) == len(rows)
    total += len(rows)
    prefixes += int(end[2])
print(total, prefixes)
PY
```

## 検査結果

I10 の実行では debug と release の全35ファイルが一致した。次はビルドごとの件数。
範囲内の打切りと違反は0件。途中交代0回が1,120列、1回が116,329列、2回が382,874列。
最長の選択列は356ステップ。探索とは別に1,680列を1ステップずつ再生して比較した。

| STM | 完了列 | 検査した接頭辞 |
|---|---:|---:|
| Global Lock | 46,643 | 5,097,995 |
| TL2 | 77,762 | 14,023,716 |
| NOrec | 57,845 | 7,721,928 |
| DCTL | 80,698 | 15,058,907 |
| DCOTL | 80,698 | 15,058,907 |
| 2PLSF | 94,662 | 20,262,491 |
| Multiverse | 62,015 | 8,919,190 |
| 合計 | 500,323 | 86,143,134 |

## 操作と初期像

[準備、実行、再使用](tests/trim_history/run.rs) は毎回、新しいストアに2区画を公開し、
生成された push で40と60を積む。ノード番号は1と2、世代はともに1。固定14語、1区画1ノード、
値とリンク各1語、最大33区画なので参照の番号部は6ビット。階層版は葉と親の双方を触り、
両方の語を第1区画に置く。区画幅はリスト2種が3語、配列と平坦なビットマップが4語、
階層版が5語。公開範囲は固定部を含め最大24語。初期像ごとに全公開語と最初の未公開スロットの
拒否を照合してから、2ワーカー各1要求、初回を含め各1試行を実行する。
通常・管理とも R=W=32、命令予算4,096、回収上限2区画。全語を読む検査用試行のみ R=24、W=0。

| ケース | 準備と2要求 |
|---|---|
| `free`、`abort-free` | 満杯から最後の pop と回収。後者は解放の書込記録後に明示中止 |
| `alloc`、`update` | 60を取り出した状態で再確保または残存値の加算と回収 |
| `read`、`abort-read` | 同じ状態から公開数と全語を読む検査用試行と回収。後者は読取後に明示中止 |
| `both`、`reserve` | 同じ状態から回収同士、または回収と新規予約。2件の alloc が返した実際の不足量2を使用 |
| `cancel` | 第3区画を予約・準備済み。仮区画の破棄と予約解除を行う取消し対回収 |
| `publish`、`withdraw` | 第2区画を一度回収し同じ枠を予約・準備済み。再公開対回収。後者は公開コミットを失敗させる |
| `republish-read`、`withdraw-read`、`republish-alloc` | 同じ再追加候補の公開、公開失敗と読取の各組、公開と確保の組 |
| `trim-write-fault`、`trim-commit-fault` | 空の末尾を回収する途中で、方式ごとの管理語への書込に `WriteFull` を返すか、コミットを失敗させる。相手は全語を読む |

コミット失敗の注入は実 STM を abort して `Conflict(Validation)` を返す。
書込失敗の注入先はリストの先頭、ワーカー1の先頭、配列の先頭、各ビットマップの葉。
読取・書込と公開・回収には実ストアを使い、注入処理は試験用 SPI ラッパーに限定する。
要求終了後に保有している権利を確認し、公開に失敗した同じ実体で再試行するか、取消しだけを完了する。
同じ作業領域での読取や `KeepOne` による再検査も行う。

## 観測と合否

[計測用バックエンド](tests/trim_history/instrument.rs) は各セルを初期化順に識別し、
最初の表照合後のアドレス変更を検出する。再追加で同じ物理アドレスが戻るかは問わない。
[独立モデル](tests/trim_history/oracle.rs) は番号1を底とし、空きは番号2だけになり得る。
全ヘッダ、全ノードの状態・値・リンク、各管理語と未使用の帯を組み立てる。
使用額は所有者の実サイズと33組の記述子、過去最大2区画分の保存世代各4バイト、
公開数分の区画実体を足した額。区画実体には識別情報を含む試験用セルの実サイズを使う。
予算は3区画分の実体と履歴まで。第3区画の予約にだけ新しい履歴代を加える。

1. [所有者の検査](tests/trim_history/check.rs) は表取得時に全オフセットの識別番号を確認する。
   未公開候補を含めてよいのは専有中の公開要求だけ。保持中の相手は開始競合となり、
   退役中の管理操作は表取得後に STM を始めず `InProgress` となる。試行数、競合数、結果を区別する。
2. 1回ごとの SPI の呼出し・応答とバックエンドの全 `Step` を記録する。
   内部の `Candidate` はスロットの到達範囲を検査し、実際に返した値だけを読取として扱う。
   先行する確定状態と自分の最新書込から値を求める。確定時は全書込を反映した像と
   独立モデルが予測した遷移を比較する。失敗時は書込を渡さない。
3. [共通の履歴検査器](tests/opacity/history.rs) に SPI 履歴を渡し、中止・実行中を含む
   各接頭辞で実時間順と両方の逐次順を調べる。未応答のコミットは成功・中止を許す。
   所有者だけのイベントではこの射影は変わらない。未公開の末尾は配列に残すが、
   物理的に読める範囲を別に検査する。最後に表取得または開始拒否の順でも同じ結果になることを要求する。
4. 回収の STM コミットを論理非公開点とする。管理側が表を専有したままの時点、
   表・履歴の解放後で最初の実セルの破棄前、各実セルの破棄直後、管理 API 復帰時に
   `storage_info` と保存世代を照合する。専有中は表を観測できない。
   退役中は非公開の実体1区画分が計上され続け、全セルを一度ずつ破棄した後に計上が消える。
   表解放前の保存・取り外しの各代入と Vec のアロケータ呼出し自体は停止点の外にある。
5. DCTL・DCOTL では直前に別の試行が同一時計値で書いた語の読取競合を照合する。
   別の指定交代試験で退役中にこの競合を経て残存区画を読み、更新できることも確かめる。
   保守可能な6方式×5組では、回収の最初の仮読取で停止し、別スレッドで準備済み権利を
   park する。回収拒否後に合流し、保守・再開・公開・同じ番号の再確保を確認する。

混在した空き数、未公開候補の仮読取、空き番号の二重登録、世代の保存漏れ、
早すぎる破棄・二重破棄、退役費の早期解除や予約の先取りを実履歴に混ぜ、検査器が拒否することも試す。

## 探索境界

[スケジューラ](tests/trim_history/schedule.rs) は1ワーカーだけに実行許可を与える。
両者が未完の間の交代は2回までで、完了に伴う交代を含めない。
[探索](tests/trim_history/explore.rs) は両方の開始順と、各ステップで新たに選べる相手側の
接頭辞を深さ優先で列挙する。指定した次の交代までは連続実行しても全イベントを残す。
検査用の表照会は該当イベントで両者を止めて行い、照会も接頭辞に数えるが選択列には加えない。

全ケースで少なくとも一方が表の排他を必要とし、両者の STM 本体は重ならない。
表取得と開始前の検査・仮置き、公開確定または撤回と表解放、末尾の世代退避と取り外しは、
各区間内で相手が管理途中の表を取得できないため、区間の端で観測する。
ロック内部の命令、取引外の初期化、保守、検査用の再投入は列挙しない。
許可の通信、識別用のアドレス照合と表照会は同期を追加する。
通常ビルドの性能、割当器内部の解放、弱いメモリ順序、3者以上や境界外の実行はこの検査から結論できない。

試験専用の履歴長を E、読み書き数を A、像の語数を C とする。
1列の履歴と照合用の配列は O(E+C)、共通の逐次順検査は各接頭辞で2順を試し
O(E(A+C)) 時間。未探索の選択列を接頭辞ごとに複製するため、深さ優先探索で保持する
選択列の合計は最大 O(E²)。計測用セル、通信、履歴配列、ログファイルは通常試行に含まれない。
