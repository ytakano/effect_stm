# D5a　区画の回復と固定長 Pool の回帰試験

[区画追加の合格条件](../../plan/archive/segmented_pool.md#5-実装順とマージ条件)のうち、
共有予算、停止時の回収、再利用と固定長版の回帰を検査した。
対象は `SeqCst` の Global Lock、TL2、NOrec。後者2方式は32・64ビットの両方を使う。
Global Lock には版数の枯渇やリセットがない。

## 再実行

Linux x86_64、Stable Rust 1.99.1 で、リポジトリのルートから実行した。
以下は移行前のコマンドである。現行版で区画管理の単体試験を再実行する場合は `-p stm-host --features version64 --lib` を `-p effect-stm-alloc --features version64 --lib` に置き換える。

```sh
cargo +stable test --locked -p stm-host --features version64 --lib
cargo +stable test --locked -p stm-conformance \
  --test pool_matrix --test pool_faults --test growth --test seglist --test segmented -- --show-output
cargo +stable test --locked -p stm-conformance --features version64 --release \
  --test pool_matrix --test pool_faults --test growth --test seglist --test segmented -- --show-output
```

ホスト単体試験47件と適合試験の debug・release 各45件が合格した。
次の追加検査ではテスト実行時に `libasan.so.8` を読み込み、ホスト単体試験47件を再実行した。
解放漏れや二重解放の報告はなかった。検査には LeakSanitizer がプロセスを調べられる環境が必要。
対象はアロケータ経由の確保と解放で、Rust の全メモリアクセスへの計装は行っていない。

```sh
env CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER='env LD_PRELOAD=libasan.so.8 ASAN_OPTIONS=detect_leaks=1' \
  cargo +stable test --locked -p stm-host --features version64 --lib -- --test-threads=1
```

[固定長版](../../crates/stm-conformance/tests/pool_matrix.rs)は FreeList、Bitmap、
HierarchicalBitmap、WorkerFreeList と3方式の全12組を検査した。版幅を追加すると計20組。
容量1と4で各17要求を実行し、戻り値、試行・競合回数、世代と管理情報を含む全セルを
独立モデルと照合する。1組あたり成功は容量1で7件、容量4で14件で、残りは期待した失敗。
[書込後の失敗注入](../../crates/stm-conformance/tests/pool_faults.rs)も実行した。

## 回復時に照合した状態

[ホストの管理試験](../../crates/stm-alloc/src/pool/growth/tests.rs)は固定部14セル、
最大2区画、1区画2ノードで各ノード3セルを使う。最初の区画の空き2件に対して
必要数3を渡す。管理要求の上限は最初の開始を含め2試行。

- 予約額は実体6セルと履歴8バイト。使用額と予約額の合計が上限ちょうどなら予約でき、
  1バイト足りなければ `ByteBudget` で1試行、競合0回、全セル不変で終わる。
- 実体の確保と、実体を初期化した後の履歴の確保を別々に失敗させる。
  `try_reserve_exact` には表現不能な長さを渡す。取消しが2試行とも競合すると、
  原因は `Allocation`、未公開枠は空、予約額と予約世代は維持される。
  同じ作業領域で取消しを再開し、同じ枠を新しい予約世代で使える。古い権利は拒否される。
- 公開のコミット直前に2回競合を注入し、権利を持つワーカーを終了させる。
  実体・履歴の確保要求は各1回。仮置きは残らず、他者の予約は `InProgress` になる。
  全員の停止後に所有者を消費する `into_values` で未完了の予約を含む固定部と
  公開済みの全セルだけを回収した。権利を捨てると自動取消しは行われない。
- [旧表の利用者がいる末尾回収](../../crates/stm-alloc/src/pool/growth/tests/snapshots.rs)では、
  退役中の実体を予算に残す。解放は利用者の退出後に1回だけ成功する。
  退避した履歴を再利用する予約額は実体6セル分のみ。準備後に明示取消しを挟んでも、
  同じ予算と履歴で再追加でき、表世代は公開・回収の成功に対応する。
- [保守試験](../../crates/stm-alloc/src/pool/growth/maintenance/tests.rs)では
  TL2・NOrec の時計を上限手前から実際に進め、予約、公開、取消しの版数枯渇を検査する。
  全利用者を止めて権利を退避し、排他保守後に別要求で再開する。
  公開なら同じ実体、取消しなら元の原因と取消し専用の権利を保持する。

## 型付きリストのサイズ

[seglist_sizes_and_exact_budget](../../crates/stm-conformance/tests/segmented.rs) の release 実行で得た
通常型の `size_of` に基づくバイト数。D4 のリストは固定部14セル、最大2区画、
1区画1ノード4セルで、履歴は1区画4バイト。最大共有予算で初期化が成功し、1バイト不足で拒否された。
利用者は `Scratch<14,10>`、管理は `Scratch<12,10>` を含む Manager を使う。

| 方式 | 固定費 | 区画実体 | 最大共有予算 | 利用者 | 管理 |
|---|---:|---:|---:|---:|---:|
| Global Lock | 432 | 16 | 472 | 400 | 376 |
| TL2 32ビット | 488 | 32 | 560 | 400 | 376 |
| TL2 64ビット | 600 | 64 | 736 | 592 | 552 |
| NOrec 32・64ビット | 432 | 16 | 472 | 400 | 376 |

## ソースから求めた上限

区画表の容量を S、公開数を K、過去最大の公開数を H、1区画のノード数を L、
セル数を M、実体のバイト数を B とする。予約数 Q と退役中の実体数 D は各0か1で、
Q + D ≤ 1。固定費 F は所有者と S 件ずつの区画・履歴記述子を含む。
[共有予算](../../crates/stm-host/guide.md#世代履歴と共有予算)は次の合計である。

| 内訳 | バイト数 |
|---|---:|
| 使用中 | F + KB + 4HL |
| 予約中 | K = H なら Q(B + 4L)、それ以外は QB |
| 退役中 | DB |

ワーカー P 人が各自で通常用と管理用の作業領域を持つ場合は
`P × (size_of::<Scratch<R,W>>() + size_of::<Manager>())` が別に必要になる。
管理ログは Manager に含まれる。入力、権利、最大 W 件の書戻し先の参照と借用、
初期化時の履歴の一時配列32語、スタック、アロケータ固有の間接費は共有予算の外にある。

1試行の命令数 I、読書き回数 r と w、ログ容量 R と W に対し、
本体とログ探索は O(I + r(R+W) + wW)。区画版の通常操作は表登録の強い CAS が最大1回で、
表の取得と各セルの解決は O(1)。
[方式別の追加費用](../../crates/stm-host/guide.md#計算量とメモリの上限)は次のとおり。

| 方式 | STM 側の CAS 上限 | 更新時の処理 |
|---|---:|---|
| Global Lock | 1 | 試行全体をロックし、書戻しは O(W) |
| TL2 | W + 1 | 整列と検証は O((W+R) log(W+2))。ロック保持中に検証と宛先確定 |
| NOrec | 2 | 再検証は O((r+1)R)。宛先を確定し、奇数の間に最大 W セルを書戻し |

[FreeList の管理取引](../../crates/stm-host/guide.md#管理操作の上限)は予約・公開・取消しの順に
最大23・32・15命令。1要求では競合時の再試行を含め試行上限を掛ける。
[自動拡張](../../crates/stm-alloc/src/hosted.rs)で再投入上限を U、追加上限を G とすると、
利用者要求は最大 U+1 件、予約の再確認は最大 U 件、準備は最大 min(U,G) 件。
各準備に取引外の O(M) 初期化と確保・解放費用、公開または確保失敗後の取消しが加わる。
公開失敗後の明示取消しや保守後の再開は別要求で、呼出し側の上限が必要になる。

[排他保守](../../crates/stm-host/guide.md#保守費用と確認方法)は固定部 N セルに対し
TL2 が O(1+N+S+H+(K+Q)M)、NOrec が O(1+S+H+QL)。追加領域はどちらも O(1)。
これらは処理量の見積もりである。検査はホスト上の有限の失敗・交代条件に限り、
実メモリ枯渇、強制終了からの自動復旧、すべての並行履歴、HX90 での本測定は対象外とした。
