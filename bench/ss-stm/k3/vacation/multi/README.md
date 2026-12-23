# Vacation 簡略版での Multi-key K3

**各種類の在庫を1件に絞ると、Multi-key は Conflict-aware に対して4・8・16ワーカーでそれぞれ7.5%、6.5%、5.1%速かった。**
各10件では約1%以内の差で、車固定を下回った。今回の条件では標準方式の変更を見送る。

## 比較方法

[前回と同じ要求生成・検査・計時](../README.md#条件)で、各方式を同じ実行ファイルから再測定した。
[Vacation の実行例](../../../../../crates/stm-bench/examples/k3_vacation.rs)で
`--multi-key` を指定すると `tracked-car` の枠を `multi` に変更する。
ほかの5構成は Double 直接、顧客固定、車固定、Conflict-aware、NOrec＋顧客固定。
すべて同じ69,632件を処理する。K3 は uniform、各呼出しは初回を含めて16試行まで。
上限到達時には同じ要求を再発行し、完了までの時間を測る。

[Multi-key の手順](../../../../../crates/stm-k3/README.md)では、Conflict-aware と同じ
`SsStmDoubleConflict` を使う。予約と取消の初回競合後、競合セルを先頭に車、航空便、ホテルの順で
重複を飛ばして受付欄を読む。顧客は各ワーカーに専属であり、共有在庫の3欄が探索対象になる。
補充は車だけを更新するため従来と同じ。加入の試行は1欄に限り、加入先が見つからなければ先頭のキーで通常の受付を行う。

## 結果

各方式の処理率は百万要求/秒の中央値。速度比は同一起動・同巡の時間比を求めた後の中央値で、
1より大きいと Multi-key が速い。勝数は Conflict-aware に対する36対のうち Multi-key が速かった回数。

| 在庫の選択範囲 | 人数 | Multi-key | Conflict-aware | 車固定 | 対 Conflict-aware | 対 車固定 | 勝数 |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 922 | 4 | 33.20 | 33.16 | 33.14 | 1.001 | 1.000 | 20 |
| 922 | 8 | 35.31 | 35.51 | 35.68 | 1.000 | 0.989 | 18 |
| 922 | 16 | 40.86 | 41.08 | 41.39 | 1.003 | 0.988 | 19 |
| 10 | 4 | 7.12 | 7.12 | 7.47 | 0.998 | 0.955 | 15 |
| 10 | 8 | 4.45 | 4.49 | 4.67 | 0.990 | 0.955 | 10 |
| 10 | 16 | 3.97 | 3.94 | 4.09 | 1.009 | 0.973 | 36 |
| 1 | 4 | 5.00 | 4.56 | 3.89 | 1.075 | 1.281 | 31 |
| 1 | 8 | 2.49 | 2.45 | 2.27 | 1.065 | 1.139 | 25 |
| 1 | 16 | 1.60 | 1.53 | 1.46 | 1.051 | 1.109 | 28 |

各1件・16人で Conflict-aware から Multi-key にすると、1要求あたり競合数は25.43から18.04、
再発行回数は1.57から1.11に減った。合流率も3.67%から2.92%に低下した。
合流率はどの受付欄でも一度以上担当者または加入者になった論理要求の割合で、代替欄への加入数は未計測。
Multi-key は先頭の欄でも募集状態を先に読み、加入可能なら担当者選出の CAS を省く。
測定差にはこの手順と追加探索の両方が含まれる。各1件・16人で NOrec＋顧客固定は4.30百万要求/秒だった。

macOS 27.0.1、aarch64、Rust 1.100.1、release、CPU 固定なし。
各起動で予熱1巡と測定12巡。方式の実行位置を均等化しているが、12巡のうち10巡で
Multi-key の直後に Conflict-aware が来る。小差は実行順や実行環境の影響を含み得る。
固定長の簡略版であり、原版 STAMP の時間、p99、ワーカー別の公平性は未測定。

## 再現

[起動1](runs1.csv)・[起動2](runs2.csv)・[起動3](runs3.csv)から[集計表](summary.csv)を再生成できる。
リポジトリのルートで次を実行する。

```bash
set -eu
dir=bench/ss-stm/k3/vacation
python3 "$dir/summarize.py" --multi-key "$dir"/multi/runs{1,2,3}.csv | cmp - "$dir/multi/summary.csv"
cargo +stable build --release --locked -p stm-bench --features ss-stm --example k3_vacation
for n in 1 2 3
do
  target/release/examples/k3_vacation --multi-key > "target/multi-$n.csv"
done
python3 "$dir/summarize.py" --multi-key target/multi-{1,2,3}.csv > target/multi-summary.csv
```
