# 既読版の自動利用の検証

[結果](README.md) ｜ [再現手順](reproduction.md) ｜ [測定設計](protocol.md)

## 実験を分離する

起点は `fe755e9254117379533d88bfa51a15bb031aa9a5`。
通常のライブラリと既定の feature は変更していない。
初回、追加実験、計数専用ビルドは[再現手順](reproduction.md)に従って区別する。
計時に使う前に機能名、ビルド元のハッシュ、生成器、実行ファイル、STAMP のリンクマップ、
短い取引の実行時依存を照合する。手動の再読境界を付けた前回の再生コードは、
今回の測定では常に `normal` モードに固定する。

| 構成 | 参照する差分 |
|---|---|
| 初回の合成と再生 | [実験差分](experiment.patch) |
| 初回の STAMP 計時 | 実験差分と [Vacation のシード検査](../selection/vacation.patch) |
| 初回の STAMP 診断 | 実験差分と[計数用差分](activity.patch) |
| 追加実験の合成と再生 | 実験差分と[読取り中の検証を分けた差分](phase.patch) |
| 追加実験の STAMP 計時 | 上段と同じ Rust ソース、Vacation のシード検査、[4構成の指定と試験](phase-screen.patch) |
| 追加実験の STAMP 診断 | 実験差分、読取り中の検証を分けた差分の Rust 部分、計数用差分 |
| 選別後の追加測定 | 追加実験のバイナリを固定し、[測定用の差分](matrix.patch)を Python に適用 |
| 初読を分ける追加案 | 追加実験の選別用ソースに[最初の読取りの差分](first.patch)と[比較方法の差分](first-layout.patch)を適用 |
| 単一読取りの静的選択 | 上段に[静的選択の差分](single.patch)と[短い取引用の変更](single-layout.patch)を重ね、別に[合成・再生用の変更](single-probes.patch)を適用 |
| 静的選択での比較元の検査 | 静的選択に[2種類の2bを比較する差分](cross.patch)を重ね、同一の3構成を版共有とセル別で使う |
| 通常配置のファイルの比較 | [4ファイルの選択と再集計](copies.patch)を上段の比較ドライバに適用 |

## 既読版と確定時の検査

- 既読ログの未使用部と前回の試行に残った項目は照合しない。位置指定が外れた場合と
  ログが満杯の再読、異なる配列引数が同じセルに対応する場合、同じ添字と異なる添字、
  仮書込みから返した場合、反復途中の早期終了を確認する。
- 容量と実際の既読数が異なる場合を試す。初回のしきい値付近では
  既読セルが15個のとき、16個のとき、仮書込みが先に見つかるときの診断を分ける。
  同一セルの繰り返しや仮書込みを L の増加に数えない。
- 別ワーカーが同じセルを更新した場合は競合となり、生成した取引が同じ入力で再試行し、
  共有値への更新を1回だけ確定することを確認する。別セルの変更があっても、
  旧スナップショットの再読と、新しいセルを読むための検証は区別する。
- `only_final_validation_can_skip_the_observation_checked_by_cas` で、
  自分の CAS が成功した後にほかの既読セルが古いと判明する経路を検証する。
  書込みが残らないこと、ロックが解放されること、同じ作業領域を再利用できることを確認する。
- 初回の容量判定と既読数判定を同時に有効にすると後者を優先する。
  追加試作を含めた優先順位は prefix、capacity、matched、plain、phase の順。
  全機能を同時に有効にする検査だけでは全候補を通らないため、各機能を単独でも検査する。
- first では、既にロック済みの場合と、値を得た後に別試行が確定した場合の両方で、
  読取競合を返し、新たなログや共有値の上書きが残らず、同じ作業領域で再試行できることを確かめる。
  読取容量が0の場合と不正な添字の優先順、仮書込みの取消し後に先読みの残りがある場合も調べる。
  これらの検査は `ss-reuse-match` 単独と、版数の幅を変えた構成で行う。

## 計測の確認

- 診断と計時は別実行。合成では全ての要求の戻り値、試行数と競合数、最終共有値を逐次モデルに照合する。
  同じ条件の連続した要求で作業領域を再利用する。条件ごとに128要求のウォームアップを別に行う。
  タイマーには引数の束縛、STM の実行、結果の保存を含め、逐次モデルと照合する時間を含めない。
- 操作列の変換では、元の共有操作の数、読み値の検査値、重複を除いた書込先の数、
  既読集合の長さから求めた再検証の削減数を確認する。
  位置予測に失敗するよう明示的に位置を指定したテストでは、plain は通常の読取りと異なる。
  位置指定なしでは再利用4回、再検証8回で7項目、位置を指定すると再利用0回、再検証12回で17項目になる。
- 同じ2bを別順で測った対照を置き、条件ごとにブロック内で比較する。
  コード配置を変えるときは同じ方式の依存ライブラリと手続きマクロのハッシュを照合する。
  個々の速度比のばらつきと、同じ条件の配置による中央値の違いは区別する。
- STAMP は各構成100件の動作確認を経てから計時する。対の左右、入力とシード、
  計測順序、バイナリ、計測環境、欠測、実行時間帯の重なりを再検査する。
  処理率を測る実行と、個々の STM 呼出の時間を測る実行では左右の順を逆にする。
  主条件の経路予約で追加の版再利用がないことも位置的中数から検査する。

## 領域の実測

x86-64、64ビット版数、計数なしの `SsStm` で、通常配置の初回4構成、追加5構成、初読を分けた first、静的選択の single の
`size_of` が全て一致した。単位はバイト。作業領域はワーカー1人分。
`Tx` は1試行の型のサイズで、スタック全体の最大使用量は測っていない。

| 用途 | N | R | W | Store | Scratch | Tx |
|---|---:|---:|---:|---:|---:|---:|
| 4セルを8回 | 128 | 8 | 64 | 2,056 | 2,256 | 72 |
| 昇順・重複の2周更新 | 128 | 128 | 64 | 2,056 | 5,136 | 72 |
| 共有操作の再生 | 1,024 | 1,024 | 256 | 16,392 | 32,784 | 72 |
| Vacation | 147,456 | 65 | 65 | 2,359,304 | 3,656 | 72 |
| Intruder | 24,579 | 7 | 7 | 393,272 | 408 | 72 |
| Labyrinth | 3,248 | 648 | 216 | 51,976 | 22,480 | 72 |
| K-means | 2,731 | 18 | 18 | 43,704 | 1,024 | 72 |

[再現手順](reproduction.md)の通常配置と追加実験のビルド出力から、同じ計算を実行できる。

```bash
cat > "$T/layout.rs" <<'RS'
#![forbid(unsafe_code)]
use std::mem::size_of;
use stm::Backend;
use stm_backends::SsStm;

fn measure<const N: usize, const R: usize, const W: usize>() {
    println!(
        "{N},{R},{W},{},{},{}",
        size_of::<<SsStm as Backend>::Store<N>>(),
        size_of::<<SsStm as Backend>::Scratch<R, W>>(),
        size_of::<<SsStm as Backend>::Tx<'static, N, R, W>>(),
    );
}

fn main() {
    measure::<128, 8, 64>();
    measure::<128, 128, 64>();
    measure::<1024, 1024, 256>();
    measure::<147456, 65, 65>();
    measure::<24579, 7, 7>();
    measure::<3248, 648, 216>();
    measure::<2731, 18, 18>();
}
RS
for dep in "$T"/{normal,phase-normal,first-probes/normal,single-probes/normal}/target-*/release/deps
do
    rustc +stable --edition=2024 -D warnings -O -L "dependency=$dep" \
        --extern stm="$(ls "$dep"/libstm-*.rlib)" \
        --extern stm_backends="$(ls "$dep"/libstm_backends-*.rlib)" \
        "$T/layout.rs" -o "$T/layout"
    "$T/layout"
done
```

## 実行ファイルのサイズ

ホスト用の各バイナリを `size -A` で調べた。表は `.text` のバイト数。
短い取引には `ss_search` を、STAMP には `stm-bench` を使う。
初回と追加実験の ordered は同じサイズだが、`.text` のハッシュは異なる。
各実験の速度比と対照には同じ実験でビルドした ordered を使った。

| 構成 | STAMP | 短い取引 |
|---|---:|---:|
| ordered | 9,518,983 | 823,542 |
| always | 9,518,983 | 824,150 |
| capacity | 9,517,511 | 825,846 |
| prefix | 9,519,431 | 826,038 |
| phase | 9,515,079 | 822,534 |
| matched | 9,515,207 | 823,334 |
| plain | 9,515,847 | 823,142 |

matched のサイズは2bに対して STAMP で3,776バイト、短い取引で208バイト小さかった。
phase から再利用を加えた差はそれぞれ128バイトと800バイトの増加だった。
これらは今回の実行ファイル全体の差で、関数単体や組込み向けのコードサイズを表していない。

### 短い取引の命令列

同じ計時用バイナリで、[既存の照合処理](../reread/layout.py)を使い、
`ss_search` の生成済み `Call::run` の入口を比較した。
4構成とも各行のサイズ、命令数、命令名の順序は同じだった。
末尾4列は関数の開始アドレスを64で割った余り。単位はバイト。

| 方式 | 呼出 | サイズ | 命令数 | 2b | phase | matched | plain |
|---|---|---:|---:|---:|---:|---:|---:|
| セル別 | increment | 1,839 | 390 | 48 | 16 | 16 | 16 |
| セル別 | read8 | 3,696 | 775 | 32 | 16 | 48 | 0 |
| 版共有 | increment | 3,345 | 705 | 16 | 48 | 48 | 48 |
| 版共有 | read8 | 4,066 | 865 | 48 | 32 | 0 | 16 |

hot-inc と private-inc は同じ `increment` を呼び、1ワーカーのときはどちらも添字0を渡す。
この照合では命令のオペランド、呼出先、実行経路やサイクル数の一致を検査していない。
版共有の経路でも配置が変わるため、時間差だけから原因を特定できない。

```bash
python3 -B - "$PC" <<'PY'
from pathlib import Path
from bench.applications.reread import layout
import sys
base=Path(sys.argv[1]) / "bin"
calls=list(layout.names("ss_search"))
for mode in ("ordered","phase","matched","plain"):
    binary=base / mode / "ss_search"
    rows=layout.entries(binary,{s for _,_,_,s in calls})
    for _,method,tx,name in calls:
        v=rows.get(name)
        print(mode,method,tx, (v['size'],v['instructions'],v['offset64'],v['mnemonic_sha256'][:12]) if v else '-')
PY
```

### 初読を分けた場合の変化

[初読を分けた案](first.patch)は、通常の読取りでログと先読みが空かを調べる。
再検証の対象数、値と版の読込み回数、作業領域、確定時のロック範囲は matched と同じ。
`ss_search` の `.text` は827,750バイトで、matched より4,416バイト増えた。
上の確認方法で入力を `$FX/first/original`、構成を `matched` のみにすると、
セル別の increment は1,935バイト、418命令。版共有は2,973バイト、645命令だった。
対応する開始アドレスの64での余りはそれぞれ16と48。双方の read8 は元の matched と
サイズ・命令数が同じだった。静的な命令数は1要求で実行される命令数とは異なる。

初読を分けた案も実行時には `matched` と表示される。
[ビルド元とリンク記録](data/first/source.json)を固定し、既存の2方式の全配置は
[以前の記録](data/short-layout/provenance.json)と、追加案は[新しいリンク記録](data/first/matched.json)と照合する。
旧方式の別配置を追加案として扱うことも許さない。
[合成と操作列の検査](first_probe.py)ではバックエンドのハッシュを限定し、
診断用と計時用の出力から、時間以外の全項目を先の試作に照合する。
[保存表の再検査](test_records.py)にはビルドや外部の操作列ファイルを必要としない。

### 単一読取りの静的選択

`pub shared` 形式では検査済みのコンテナ操作、明示レイアウトでは検証済みの命令列を調べる。
両方で、共有読取りの位置が1つだけ、対象の値が単純な `u32`、先行書込みがないことを確認する。
処理できる命令を限定しており、その他の取引には従来の生成方式を使う。
命令数を I とすると、ビルドホストでは追加の判定に時間 `O(I)`、領域 `O(1)` を要する。
`read_bound` は同一変数の複数回の読取りも1変数として集計するため、単独の判定には使わない。

- 生成器は [bank の increment と read8](../../../crates/stm-workloads/src/shared/bank.rs) に対応する
  取引で、前者は `read_single` 1回、後者は通常の `read` 8回を出力する。
  明示レイアウトでも1回の読取りは対象になる。同じ変数の反復、先行書込み、ループ、
  ノードやプールを使う場合は元の処理を保つ。
- SPI の追加メソッドは既定では通常読取りに委譲し、`Tx` は同じ1回分の命令予算を消費する。
  ヒントを誤って渡しても仮書込みや有効な先読みを無視しない。
  読取ログが満杯の場合、更新が競合した場合も含め、ヒント用の入口から試験を行った。
  通常の読取りには first の空ログ判定がない。ヒントを生成する取引では1試行につき最大1回調べる。
- 機械語でもセル別の increment が `Attempt::read_single` を呼ぶことを確認した。
  呼出しの入口は1,839バイト、390命令で、開始位置を64で割った余りは48。
  セル別 read8 は3,696バイト、775命令で余りは48だった。
  初読の分離と同じ確認方法で、入力を `$SX/single/original` にする。
- single の `ss_search` の `.text` は823,494バイト、STAMP は9,516,615バイト。
  同じ実験の2bはそれぞれ823,542バイトと9,518,087バイト。
  短い取引用にビルドした single の通常配置が、アプリの選別時にもバイト単位で同じことを照合した。
  実験用の同じ機能名を使う first・matched とは別のバイナリである。

### 単一読取りのヒントを出力した位置

[ビルドホスト用の集計](single_sites.rs)で、それぞれのソースの `stm_module!` を
静的選択のコンパイラに渡し、生成コードに現れる `read_single` の箇所を数えた。
[全28取引の確認結果](data/single/sites.csv)には、適用のなかったものも含めた。
トップレベルのマクロを使う今回の6ファイルが対象である。ビルドホストでの静的な個数なので、
ループの反復回数、実際に到達した回数、空ログ用の処理に入った回数を表してはいない。

[再現手順](reproduction.md#単一読取りの静的選択)で用意した作業用ソースとコンパイラを使う。

```bash
L="$SB/normal/target-matched/release/deps"
(
 cd "$SO"
 set -- "$L"/libstm_compiler-*.rlib "$L"/libproc_macro2-*.rlib
 test "$#" = 2 || exit 1
 rustc +stable --edition 2024 -D warnings -L "dependency=$L" \
   --extern "stm_compiler=$1" --extern "proc_macro2=$2" \
   "$U/single_sites.rs" -o "$T/single_sites"
 "$T/single_sites" crates/stm-bench/src/stamp/{labyrinth,kmeans,vacation,intruder}.rs \
    crates/stm-workloads/src/shared/bank.rs bench/applications/reuse/probe.rs
) > "$D/sites.csv"
cmp "$D/sites.csv" "$U/data/single/sites.csv"
```

### 通常配置の比較元とファイルの検査

[新しい2bのリンク記録](data/single/generated.json)に対し、
[旧2b](data/short-layout/ordered.json)と [single](data/single/matched.json)の
各3配置を含む9バイナリ全てが異なること、別に測った元の配置がそれぞれ通常配置と同じことを検査した。
新しい2bと single の通常配置は同じソースからの選別の2構成とも一致した。

旧2bと新2bの `.text` はともに823,542バイトだが内容は異なった。
次は短い取引の `Call::run` の開始アドレスとサイズ。
3構成で命令名の順序と命令数は各行で一致した。
旧2bと新2bでは read8 のこの範囲のバイト列は一致し、increment では異なった。
関数内の呼出先アドレスや分岐距離もバイト列に影響する。

| 方式 | 取引 | サイズ | 旧2b | 新2b | single |
|---|---|---:|---:|---:|---:|
| セル別 | read8 | 3,696 | 0x94520 | 0x94520 | 0xa1830 |
| セル別 | increment | 1,839 | 0x7ca70 | 0x7ca70 | 0x7cbb0 |
| 版共有 | read8 | 4,066 | 0x93530 | 0x93530 | 0xa0840 |
| 版共有 | increment | 3,345 | 0x7bd50 | 0x7bd50 | 0x7be90 |

```bash
python3 -B - "$SX" <<'PY'
from pathlib import Path
from hashlib import sha256
from bench.applications.reread import layout
import subprocess, sys
p = Path(sys.argv[1])
calls = list(layout.names('ss_search'))
for mode,base,variant in (("ordered",p,"ordered"), ("generated",p/"generated","ordered"), ("single",p/"single","matched")):
    exe = base/"normal"/"bin"/variant/"ss_search"
    symbols = layout.entries(exe, {s for _,_,_,s in calls})
    info = subprocess.check_output(['objdump', '-h', str(exe)],text=True)
    [section] = [x.split() for x in info.splitlines() if len(x.split())>=6 and x.split()[1]=='.text']
    length, address, offset = (int(section[k],16) for k in (2,3,5))
    code = exe.read_bytes()[offset:offset+length]
    print(mode, length, sha256(code).hexdigest()[:16], end=" ")
    for _,method,tx,name in calls:
        row=symbols[name]
        start=int(row["address"],16)-address
        assert 0<=start<start+row["size"]<=len(code)
        print((method,tx,row["address"],row["offset64"],sha256(code[start:start+row["size"]]).hexdigest()[:12]), end=" ")
    print()
PY
```

### ファイルの取り違えを防ぐ

2つのコピーを同時に測る場合、同じ方式ではハッシュのみで元の選別と12条件の実行ファイルを区別できない。
[2組の照合表](data/single/copies/files.json)は、計時前に元の保存先から別に作成した。
2bと single の2構成に対して SHA-256 で方式を固定した上で、実際のファイルをデバイス番号と
inode 番号の組で区別した。全てのパスのバイト数が同じであることも確認した。
実行前後の4ファイルと、セル別・版共有の両方の記録にある合計8件をこの表に照合した。
同じブロック内の4実行から6通りの比を記録する。6つが独立な標本であるとは扱わない。

追加した[新しい8組の照合表](data/single/new-copies/files.json)も計時前に作り、
保存した4回分の記録と照合した。各組は初回の2bまたは single のコピーである。
計時の再現に必要なのは同じ条件と同じ内容のファイルであり、デバイス番号や inode 番号は
別の環境で変わる。どちらの記録も試験中に実行したファイルの物理メモリ上の位置までは表さない。

## 実行した検査

通常のツリー、初回の選別用、追加実験の選別用、初読を分けた追加案、静的選択の5つで、
Stable の書式検査、全機能・全ターゲットの Clippy（警告をエラー扱い）、
ワークスペースのテスト、既定機能を外した `stm-alloc`、`std` 付きの `effect-stm` を確認した。
実験用はビルド出力を分け、ワークスペースのテストのデバッグ情報と増分ビルドを無効にした。
追加実験、初読を分けた案、静的選択は `stm-backends/ss-reuse-match` を指定したワークスペースも別に試した。

[リポジトリの検査手順](../../../AGENTS.md#検証)の2つのベアメタルターゲットで、
全バックエンドとワークロード、`effect-stm` の既定と `alloc,tl2` の組合せを検査した。
`cargo tree --edges normal,no-proc-macro` で実行時のコンパイラ・参照実装への依存がないこと、
両ターゲットで既定機能を外した委譲処理にホスト用依存がないことを確認した。

| ソース | ワークスペース既定で通った試験 | `ss-reuse-match` 指定で通った試験 |
|---|---:|---:|
| 通常のツリー | 1,531 | 対象外 |
| 初回の選別 | 1,535 | 対象外 |
| 追加実験の選別 | 1,536 | 1,536 |
| 初読の分離 | 1,539 | 1,539 |
| 単一読取りの静的選択 | 1,542 | 1,542 |

各回で通常は除外される CPU 固定の時計試験1件は、同じテスト実行ファイルを使い CPU 14 で別途実行し、
8回とも通った。最初は CPU を1つに制限したことで、既存の2ワーカー試験が要求する物理コアを確保できなかった。
中断した検査も含め、最終結果には複数コアを使って最初から完了した実行のみを用いた。
全ての性能測定はビルドやテストと時間を分けて実施した。

### 実験機能の検査

| 実験用ソース | それぞれ単独で試した構成 | バックエンドの試験数（各構成） | 同クレートの全機能同時 |
|---|---|---:|---:|
| 初回 | always、capacity、prefix | 71 | 306 |
| 追加実験 | always、phase、matched、plain | 73 | 308 |
| 初読の分離 | first | 79 | 314 |
| 静的選択 | single | 81 | 316 |

各構成の単体試験は32・64ビット版数を同時に使った。
同じ9構成それぞれで `ss_reread` 9件、`ss_shared_groups` 10件、
`opacity` 109件の計128件が通った。いずれもモデル試験では `exhaustive_` を除外し、
無効化されている45件も数えていない。2つのベアメタルターゲットで各構成のビルド検査も通った。

次の例は[追加実験の選別用ソース](reproduction.md#stamp-の選別)での matched の検査。
初読を分けた案も `PH` を `FS` に置き換えて同じ指定で検査できる。静的選択では `SO` を使う。

```bash
(
    cd "$PH"
    cargo +stable test --locked -p stm-backends --no-default-features \
        --features ss-reuse-match,version32,version64 --lib
    cargo +stable test --locked -p stm-conformance \
        --features model,version-groups,version32,stm-backends/ss-reuse-match \
        --test ss_reread --test ss_shared_groups --test opacity -- --skip exhaustive_
    for target in x86_64-unknown-none aarch64-unknown-none
    do
        cargo +stable check --locked --target "$target" --no-default-features \
            -p stm-workloads -p stm-backends \
            --features stm-backends/ss-reuse-match,stm-backends/version64,stm-backends/version32
    done
)
```

### 計測記録と表示の検査

- 公開する測定記録158ファイルの[検査値](data.sha256)を照合した。
  Python の `bench` 全体の試験は481件のうち459件が通過し、
  実験用の差分などを要する22件はスキップした。
  このうち `bench/applications/reuse` は103件中96件が通過し、
  計測用のソースに依存する7件は通常のツリーでは除外した。
- 静的選択の実験用ソースでは、`bench` 全体の379件のうち364件が通過し15件をスキップした。
  元のリビジョンから[手順](reproduction.md)に沿って差分を適用し、
  計時に使った Rust と Python のディレクトリを照合した。
  さらに測定用の差分を適用したソースで、計測と集計の関連試験57件を実行した。
  見ているソースと対象が異なるため、これらの件数を合算しない。
- [3条件の実測](data/single/focus/)は、生記録から再び集計して、生成された全ファイルが
  公開する表と同じであることを確認した。同じ2b同士を先に計時し、その後 single を計時した。
  先行測定との時間帯、出力先、完了記録の重複がないことと、
  ワーカー0の経過時間が短い選別の150 msより長く、2秒以内にあることを検査した。
  生記録では2秒用の設定を直接照合している。
- [図](../../../docs/reread_reuse.html)は6系列の測定結果702行を埋め込んでいる。
  [生成処理](figure.py)で計時、診断、中央値、勝数を照合し、
  方式と計測回の選択21通り、表示範囲4通り、指標3通りの計252通りを検査した。
  Firefox で横幅390 px と1,240 px のレイアウトを目視確認した。

## 適用範囲

命令の再配置には x86-64 上の LLD と2個のシードを使った。
同じ結果がほかの CPU やコンパイラでも得られるかは未確認。
ベアメタルの検査はコンパイルまでで、実機の速度は測っていない。
メモリ順序を変更していない。長時間の網羅探索は実施していない。
