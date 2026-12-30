# 中断した第3系列の特殊化診断

通常版と同じソース `0f9d369` を [diagnostic 有効](environment.json)でビルドした。
図6の80条件と図7の40条件をそれぞれ最大入力で1周ずつ実行した。全120周が完了し、時計異常と
取り直しはなかった。実行順と結果の検査は [observations.csv.gz](observations.csv.gz) と
[quality.csv.gz](quality.csv.gz) にある。元の比較の `mode` は取引時間だが、この診断では
個別計時を止めた（`actual_mode=task`）。診断の経過時間は速度比較に含めない。

[診断集計](diagnostics.csv) では、少なくとも1回の PF 適用があったのは Bayes と Intruder。
RO の適用があったのは Bayes、Genome、K-means、Labyrinth、Yada である。
単一語読取りは Vacation 以外の7本、単一語書込みは Intruder、K-means、Labyrinth、SSCA2、Yada で観測した。
設定を有効にしても適用機会のないアプリを含む。率の分母と計数箇所は[測定手順](../../../../../bench/paper/README.md#保存形式と利用範囲)を参照。
