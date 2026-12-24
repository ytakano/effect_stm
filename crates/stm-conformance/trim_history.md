# 空の末尾1区画を回収する並行履歴の検査

[試験本体](tests/trim_history.rs) は `SeqCst` の Global Lock、TL2、NOrec、DCTL、DCOTL、
2PLSF、Multiverse と、FreeList、`WorkerFreeList<2>`、Indexed、Bitmap、HierarchicalBitmap の
全35組で実際の `PoolStore` を動かす。並行実行する2要求の少なくとも一方は
`Spare::None` による回収または公開である。通常試行同士の重なりは[従来の履歴試験](README.md)、
大きい区画、世代上限、旧参照と複数回の再追加は[逐次試験](tests/segmented_matrix/trim.rs)で扱う。

## 試験と再生

リポジトリのルートで実行する。既定は64ビット版と Global Lock で、通常試験は `version32` を指定すると32ビット版も検査する。
既定試験は各組・各ケースで両方の直列順と、
各ワーカーの2ステップ後に相手を動かす2列を使う。さらにワーカー0が回収する6ケースで、
最初のセルの破棄直後に相手へ交代する。計2,450列。これとは別に、旧表を取得した生成取引の再試行、退役中の残存区画の
読取と更新、予約の保留と保守、検査器の異常例を試す。

```sh
cargo +stable test --locked -p stm-conformance --test trim_history
cargo +stable test --release --locked -p stm-conformance --features version32 --test trim_history
```

通常の検査で `model` が有効な場合は `-- --skip exhaustive_ --skip explore::` を付ける。
この試験の全列探索は `explore::` で始まり、実行すると保存済みの探索ログを上書きする。

全列探索を明示的に行う場合は `model` を指定する。方式を絞る場合は `explore::` を
`explore::two_plsf --exact` などに置き換える。

```sh
cargo +stable test --locked -p stm-conformance --features model --test trim_history -- explore:: --nocapture --test-threads=5
cargo +stable test --release --locked -p stm-conformance --features model --test trim_history -- explore:: --nocapture --test-threads=7
```

出力先は `target/stm-trim-history/{debug,release}/`。各組のファイルは再実行時に上書きする。
1行が1つの完了列で、`#` 行は初期像、途中交代0・1・2回別の集計、最大ステップ数や合計を示す。
`global-try-List reserve 0/78-2-4` はワーカー0を78ステップ、1を2ステップ、0を4ステップ進める列。
この例では1番目のセルを破棄した後の予約が `InProgress` となり、最後のセルの破棄を経て
退役分の計上が消える。任意の非コメント行を環境変数に渡して、1ステップずつ再生できる。

```sh
STM_TRIM_REPLAY='global-try-List reserve 0/78-2-4' cargo +stable test --release --locked -p stm-conformance --features model --test trim_history -- --ignored --exact explore::replay --nocapture
```

探索時にも各ケース・各交代数の初列を1ステップずつ再生し、全イベント・終端・最終像を比較する。
検査器が違反を検出した場合は、組ごとに最短の失敗接頭辞を `*.failure.txt` に保存する。
停止点に到達できない場合や検査自体の panic、実行中断はテスト失敗として扱う。
以下の集計は release の全35組と debug の Global Lock 5組を使う。両ビルドで全列を実行した場合は
ファイル比較の条件を外して全35組の一致を調べられる。

```sh
python3 - <<'PY'
from pathlib import Path
import re
root = Path("target/stm-trim-history")
files = sorted((root / "release").glob("*.txt"))
assert len(files) == 35
total = prefixes = maximum = 0
switches = [0] * 3
for path in files:
    data = path.read_bytes()
    if path.stem.startswith("global-try-"):
        assert data == (root / "debug" / path.name).read_bytes()
    lines = data.decode().splitlines()
    rows = [line for line in lines if not line.startswith("#")]
    assert len(rows) == len(set(rows))
    assert {row.split()[0] for row in rows} == {path.stem}
    assert len({row.split()[1] for row in rows}) == 16
    end = re.fullmatch(r"# completed=(\d+) prefixes=(\d+) cutoff=0 shortest_failure=None", lines[-1])
    assert end and int(end[1]) == len(rows)
    cases = re.findall(r"by_switches=\[(\d+), (\d+), (\d+)\] max_steps=(\d+)", data.decode())
    assert len(cases) == 16
    for i in range(3):
        count = sum(int(case[i]) for case in cases)
        assert count == sum(row.split()[2].count("-") == i + 1 for row in rows)
        switches[i] += count
    maximum = max(maximum, max(int(case[3]) for case in cases))
    total += len(rows)
    prefixes += int(end[2])
print(total, prefixes, switches, maximum)
PY
```

## 検査結果

I11 の release で全35組を探索した。各組16ケース、2ワーカー各1試行、途中交代は最大2回。
途中交代0回が1,120列、1回が124,874列、2回が9,102,523列。最長は393ステップ。
境界内の打切り、重複した選択列、違反はいずれも0件だった。

| STM | 完了列 | 検査した接頭辞 |
|---|---:|---:|
| Global Lock | 91,056 | 10,270,748 |
| TL2 | 1,395,012 | 325,080,315 |
| NOrec | 846,582 | 149,140,595 |
| DCTL | 1,957,665 | 547,476,008 |
| DCOTL | 1,957,665 | 547,811,606 |
| 2PLSF | 2,078,643 | 625,808,720 |
| Multiverse | 901,894 | 163,570,274 |
| 合計 | 9,228,517 | 2,369,158,266 |

debug の全列探索は Global Lock の5組を完了し、出力は release とバイト単位で一致した。
残り30組の debug 全列探索は途中で停止した。
探索開始後に指定交代試験を追加し、検査器での配列の複製を減らした。
変更後は全35組の既定試験と指定交代試験を debug と release で実行した。
また両ビルドで各組・各ケース・各交代数から1列ずつ計1,680列を再生し、
全イベント、戻り値、最終像、退役状態の一致を確認した。選択列はワーカー1を2ステップで
止める最初の列を優先し、該当する列がなければ各交代数の先頭を使った。

I10 の旧方式では debug・release とも全35組で500,323列、86,143,134接頭辞だった。

## 操作と初期像

[準備、実行、再使用](tests/trim_history/run.rs) は毎回、新しいストアに2区画を公開し、
生成された push で40と60を積む。ノード番号は1と2、世代はともに1。固定15語、1区画1ノード、
値とリンク各1語、最大33区画なので参照の番号部は6ビット。階層版は葉と親の双方を触り、
両方の語を第1区画に置く。区画幅はリスト2種が3語、配列と平坦なビットマップが4語、
階層版が5語。公開範囲は固定部を含め最大25語。初期像ごとに全公開語と最初の未公開スロットの
拒否を照合してから、2ワーカー各1要求、初回を含め各1試行を実行する。
通常・管理とも R=W=32、命令予算4,096、回収上限2区画。全語を読む検査用試行のみ R=25、W=0。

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
表の世代を含む全ヘッダ、全ノードの状態・値・リンク、各管理語と未使用の帯を組み立てる。
公開前に候補へ付けた世代は、失敗後も次の候補に割り当てない。
使用額は所有者の実サイズと33組の記述子（借用状態と利用者数を含む）、
過去最大2区画分の保存世代各4バイト、
公開数分の区画実体を足した額。区画実体には識別情報を含む試験用セルの実サイズを使う。
予算は3区画分の実体と履歴まで。第3区画の予約にだけ新しい履歴代を加える。

1. [所有者の検査](tests/trim_history/check.rs) は表取得時に全オフセットの識別番号を確認する。
   未公開候補を含めてよいのは公開要求だけ。通常試行は旧表を保持したまま管理側と重なり得る。
   別の管理要求が管理ロックを取れなければ開始競合となる。退役中に管理ロックを取れた場合は
   STM に入らず `InProgress` となる。試行数、競合数、結果を区別する。
2. 1回ごとの SPI の呼出し・応答とバックエンドの全 `Step` を記録する。
   通常試行は表世代の読取から始め、取得済みの表と一致しなければ本体に入らず中止する。
   内部の `Candidate` は各試行が取得した表での到達範囲を検査し、実際に返した値だけを読取として扱う。
   先行する確定状態と自分の最新書込から値を求める。確定時は全書込を反映した像と
   独立モデルが予測した遷移を比較する。失敗時は書込を渡さない。
3. [共通の履歴検査器](tests/opacity/history.rs) に SPI 履歴を渡し、中止・実行中を含む
   各接頭辞で実時間順と両方の逐次順を調べる。未応答のコミットは成功・中止を許す。
   所有者だけのイベントではこの射影は変わらない。未公開の末尾は配列に残すが、
   物理的に読める範囲を別に検査する。最後に、両方の逐次順のうち少なくとも一方で全 SPI 履歴と
   両要求の戻り値、各更新後の全語、最終状態を同時に説明できることを要求する。
4. 回収の STM コミットを論理非公開点とする。管理ロック保持中、即時回収での破棄開始前、
   各セルの破棄直後、管理 API 復帰時に `storage_info` と保存世代を照合する。
   管理ロック保持中は `storage_info` が `InProgress` を返す。回収対象を含む表を保持する試行が
   残っていれば、物理解放せず `Retired` で戻る。退役中は実体1区画分が計上され続ける。
   合流後に `try_reclaim` で全セルを一度ずつ破棄し、計上の解除と再度の回収要求での
   `Ok(None)` を確認する。
5. DCTL・DCOTL では直前に別の試行が同一時計値で書いた語の読取競合を照合する。
   別の指定交代試験で退役中にこの競合を経て残存区画を読み、更新できることも確かめる。
6. 生成された `push` の試行を表取得直後、バックエンド開始前で止める。全35組について
   別スレッドで公開と論理回収のそれぞれを完了させる。回収時は再予約と物理解放の拒否も調べる。
   最初の試行は世代不一致か同一時計値での競合で中止する。新表での再試行だけが本体に入り、
   公開後は確保成功、回収後は空き不足となることを、表・SPI 操作列と最終像で照合する。
7. 保守可能な6方式×5組では、回収の最初の仮読取で停止し、別スレッドで準備済み権利を
   park する。回収拒否後に合流し、保守・再開・公開・同じ番号の再確保を確認する。
   別の試験で旧表の登録だけを意図的に残し、公開・次の予約の park 後に `rebase` と
   `resume_growth` が `Locked` で拒否することを確認する。通常の保持終了後に退役分だけが
   残った場合は両 API が `Mismatch` で拒否し、物理解放後に保守・再開・更新できる。

混在した空き数、未公開候補の仮読取、空き番号の二重登録、世代の保存漏れ、世代不一致後の本体実行、
早すぎる破棄・二重破棄、退役費の早期解除や予約の先取りを実履歴に混ぜ、検査器が拒否することも試す。

## 探索境界

[スケジューラ](tests/trim_history/schedule.rs) は1ワーカーだけに実行許可を与える。
両者が未完の間の交代は2回までで、完了に伴う交代を含めない。
[探索](tests/trim_history/explore.rs) は両方の開始順と、各ステップで新たに選べる相手側の
接頭辞を深さ優先で列挙する。指定した次の交代までは連続実行しても全イベントを残す。
検査用の表照会は該当イベントで両者を止めて行い、照会も接頭辞に数えるが選択列には加えない。

管理要求同士は直列化するが、通常試行の STM 本体と管理側の STM 本体は重なり得る。
表取得直後、バックエンドの各ステップ、管理コミットの応答と表の切替の間にも交代できる。
表の読込・利用者登録・再確認の内部、世代退避と表の切替の内部、管理ロックの内部、
取引外の初期化、合流後の物理解放、保守、検査用の再投入は列挙しない。
指定交代による生成取引の再試行と保守試験も全列探索の件数には含めない。
許可の通信、識別用のアドレス照合と表照会は同期を追加する。
通常ビルドの性能、割当器内部の解放、弱いメモリ順序、3者以上や境界外の実行はこの検査から結論できない。

試験専用の履歴長を E、読み書き数を A、像の語数を C とする。
1列の履歴と照合用の配列は O(E+C)、共通の逐次順検査は各接頭辞で2順を試し
O(E(A+C)) 時間。未探索の選択列を接頭辞ごとに複製するため、深さ優先探索で保持する
選択列の合計は最大 O(E²)。計測用セル、通信、履歴配列、ログファイルは通常試行に含まれない。
