# 中止を遅らせても読み取りの整合性は必要

**µSTM: A Lightweight and Efficient STM Supporting General Types and Deferred Aborts**

Kent・Blelloch・Costa、SPAA 2026、保存版は arXiv v1

[論文索引](README.md) · [実装計画](../../../plan/archive/rust_stm_implementation_plan.md) M1・M5・M6 / §3.3・§4.3・§10

手元の資料は `pdf/ustm.pdf`。[取得元](https://arxiv.org/pdf/2607.18178v1)

## 論文の要点

多版管理とタイムスタンプの更新を分割する仕組みにより、中止する取引にも整合した状態を見せ、本体を最後まで実行させる。書込値用の領域を確保してコミット時に値を交換し、旧値は読者が使い終えるまで回収を遅らせる。

## EffectSTM での使い方

本体を途中で抜ける費用と、続行して捨てる作業の費用を分けて考える。競合の後に算術異常が起きる例では、計画は最初の失敗で終了する。遅延中止を導入すると終了理由、G03 の操作列、G04 の予算消費も変わり得る。

## 適用の限界

論文の早期中止比較には longjmp が含まれる。Rust の Result に速度差を移せない。遅延中止でも外部 I/O は戻せず、ヒープなしで一般型を扱うには退避領域と回収上限の再設計が要る。

## 追加確認の場所

pp. 1–2、表1と方式概要。pp. 10–11、§5.3–5.4 と図7・8。時計の仮定は p. 12、§6.1。[公開実装](https://github.com/cmuparlay/ustm)。
