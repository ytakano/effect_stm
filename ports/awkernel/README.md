# Awkernel 向けアダプタ

Awkernel 上でトランザクションを実行するタスクと、時計・結果回収の処理をここに置く予定です。ルートの Cargo ワークスペースから独立してビルドします。

初期構成と検査項目は[実装計画の第8節](../../plan/rust_stm_implementation_plan.md#8-no_stdとawkernelへの移植)を参照してください。
実機評価にはLinux用のHX90とは別に、[Awkernel専用のx86マシン](../../plan/rust_stm_implementation_plan.md#awkernel専用のx86マシン)を用意します。
移植後は固定長メモリプールとタスク間メッセージキューを候補に、[Awkernelの実機能への適用評価（RQ3）](../../plan/rust_stm_implementation_plan.md#77-awkernelの実機能への適用評価)を行う予定です。
[リアルタイム性の本測定](../../plan/rust_stm_implementation_plan.md#710-リアルタイム性の評価)では、実機で周期タスクの優先度と競合条件を変え、応答時間、期限内成功率、締切超過率を比較します。
