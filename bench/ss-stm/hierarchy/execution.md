# uniform の参加条件を固定した実行方式の比較

[参加条件](loss.md) · [集約と返信の実装](../../../crates/stm-bench/examples/ss_stm_paths/hierarchy/dispatch.rs) · [更新式と試験](../../../crates/stm-bench/examples/ss_stm_paths.rs) · [別負荷でのG・H](../join/README.md)

**18人集中で処理率が安定して上がったのは、次の収集を早める F だった。**
8人集中では上限8で10.34%、上限16で18.06%低下し、いずれも0勝6敗。
18人の再集中（change の区間4）でも両上限で診断p99が約15%増えた。標準設定は維持した。

## 18人が1セルを共有した場合

同一系列の同一巡で求めた成功要求/秒の相対変化、処理率で勝った巡数、試行上限到達率の差（ポイント）。
D は返信形式を揃えた distributed 比。E と F の対照は各系列で測り直した uniform。

| 方式 | 上限 | 処理率 | 勝数 / 6 | 到達率差 |
|---|---:|---:|---:|---:|
| E compact | 8 | +1.69% | 4 | +0.0077 |
| E compact | 16 | −2.15% | 2 | +0.0136 |
| E distributed | 8 | −2.98% | 2 | +0.0488 |
| E distributed | 16 | +0.43% | 3 | +0.0154 |
| D composed | 8 | +0.88% | 6 | +0.0339 |
| D composed | 16 | −2.47% | 1 | −0.0099 |
| F pipeline | 8 | +4.09% | 6 | −0.0077 |
| F pipeline | 16 | +2.41% | 6 | +0.0032 |

上限4では F の処理率が3.47%上がったが到達率は0.0402ポイント増え、診断p99も48.25%増えた。
D は上限8でも同系列の uniform 比では処理率が3.19%低い。返信方式を含めた採用の根拠は弱い。

### E　成功返信を圧縮する

[集計](replies/summary.csv) · [対比較](replies/paired.csv)

compact は担当者が従来どおり各結果を再計算し、更新前の値32ビット、剰余16ビット、試行数と競合数を各5ビットで返す。
成功時の依頼者1人あたりの SeqCst store は通知込みで3回から2回になる。失敗時は元の形式。
distributed は DSL から初期値と各増分の下位情報を返し、担当者は各人に順位も渡す。
第 i 要求の増分は 1 + tᵢ、tᵢ は剰余の下位1ビット。各人は初期値に i と下位 i ビットの popcount を足し、
自分の入力から剰余を復元する。対象は全剰余を受理し全中間和が収まる既存の測定領域に限る。

### D　隣接する2件の依存を短くする

[集計](composition/summary.csv) · [対比較](composition/paired.csv)

先頭値を v、後続要求の入力を s とすると、後続の剰余は (s + v + 1 + t₀) mod 65521。
先に (s + v + 1) mod 65521 を計算できる。t₀ が1なら偶奇を反転するが、65520から0への折返し時は反転しない。
加算のあふれ検査を残し、奇数幅の末尾は元の1件更新を使う。剰余演算の回数は変わらない。
幅2〜8の全508通りの増分列、境界・失敗・作業領域の再利用を試験した。

### F　収集と更新の重なりを許す

[集計](pipeline/summary.csv) · [対比較](pipeline/paired.csv)

E の uniform 診断で、18人集中の上限8・16とも収集÷（収集＋更新）が25%以上かつ引受待ちが更新以上なら F を試すとした。

| 上限 | 収集 ns/組 | 更新 ns/組 | 収集の割合 | 引受待ち ns/件 |
|---:|---:|---:|---:|---:|
| 8 | 571 | 143 | 80.05% | 1,512 |
| 16 | 597 | 141 | 81.97% | 1,554 |

収集は2件以上の組の探索開始から入力回収まで。更新は bind と run。引受待ちは公開から依頼者が引受を認識するまでで、
取り下げは別集計。返信、注入遅延、F の引き継ぎは収集・更新の両区間から外れる。この割合は要求全体に占める時間や実際の重なりを表さない。

F は入力回収後に更新用フラグを取得できると収集用フラグを解放する。最大64スピンで空かなければ収集権を持ったまま STM に進む。
先行更新と競合し得るが、引受済みの要求を再送せず STM の検証・公開順に従う。単独実行には適用しない。
pass_pct は引き継ぎ成功率、busy_pct は最初の読取りで使用中だった割合。両方に数える組があり、uniform の0は対象外。
election_cas_per_request は選出だけを数え、更新用フラグの CAS を含めない。

## 費用と再現

幅 k ≤ 8、上限 A とすると、集約更新は1試行 O(k)、1要求の更新は最大 O(Ak)。ログは1セルで書込CASは各試行最大1回。
E・D の担当者による返信は O(k)、受信者は O(1)。固定長の会員番号と入力各8要素を使い、返信領域の追加確保はない。
F は2件以上の組ごとに最大65 load、64スピン、1 CAS と取得時の解放 store を追加する。選出用128バイト内にフラグが収まる。
引受後の担当者停止に対する返信時間の上限はない。スタック高水位やキャッシュライン競合は未測定。

[前回と同じ環境・負荷](loss.md)で E → D → F、各系列は上限16 → 8 → 4、速度6巡（6,144要求/人）と診断（3,072要求/人）。
診断は E・D 各3巡、F は4巡。入力番号は E・D が40から、F は46から。速度計測では区間別の時計を読まない。
全20,202行で検証を行った。集計値は各巡の中央値、対比較は各巡の比・差の中央値。CPU固定なしで、順序やスケジューリングの影響が残る。
計測バイナリの SHA-256 は E・D が `1749e16652fe9cace3335c025f021ab1e01a953a4015a3a6307085b10c16097b`、
F が `312f1690c269ff23e5337bc077c38ae69d6ba2d3eb20f073d28b05b6a3027e9a`。

保存済みデータはリポジトリ直下で `python3 -B bench/ss-stm/hierarchy/budget.py replies` の末尾を
`replies`、`composition`、`pipeline` に変えて再集計できる。別ディレクトリで再測定する手順を示す。

```sh
set -eu
cargo +stable build --release --locked -p stm-bench --features ss-stm --example ss_stm_paths
out=$(mktemp -d target/execution.XXXXXX)
cp bench/ss-stm/hierarchy/budget.py bench/ss-stm/hierarchy/summarize.py "$out/"
for series in replies composition pipeline
do
  mkdir "$out/$series"
  for a in 16 8 4
  do
    target/release/examples/ss_stm_paths --hierarchy "$series" "$a" > "$out/$series/$a-speed.csv"
    target/release/examples/ss_stm_paths --hierarchy "$series-diagnostic" "$a" > "$out/$series/$a-diagnostic.csv"
  done
  python3 -B "$out/budget.py" "$series"
done
```
