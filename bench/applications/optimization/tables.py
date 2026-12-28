"""Fields exposed by the offline condition explorer. The CSVs retain full precision."""
FILES = {
    "verdict": (2, "候補ごとの結論"), "decisions": (180, "条件ごとの判定"), "precision-12": (60, "初回の A/A"),
    "stamp": (144, "STAMP の全工程"), "short": (36, "短い取引と高競合"),
    "sensitivity": (48, "STAMP の補足 A/A"), "environment": (7, "環境記録の差分"),
    "controls": (543, "合成読取の対照"), "reserve": (12, "予約の語数と適用回数"),
    "position": (2, "案Aの比較件数モデル"), "footprint": (24, "領域と実測スタック"), "code": (6, "実行コード"),
    "locks": (24, "ロックの取得と解放"), "stages": (3, "測定件数"), "artifacts": (3, "実行 ID と SHA-256"),
}
NAMES = {"aa": "A/A", "quiet": "補足 A/A", "baseline": "現行", "reread": "再読", "index": "索引",
         "read8": "8語の読取", "private-inc": "別々の語の増分", "hot-inc": "同じ語の増分",
         "stamp": "STAMP", "short": "短い取引",
         "index-slot": "論理表", "index-group": "代表表", "index-both": "両表",
         "ss": "セル別", "ss-grouped": "版共有", "ss-stm-64": "セル別", "ss-stm-grouped-64": "版共有",
         "vacation": "Vacation", "intruder": "Intruder",
         "labyrinth": "Labyrinth", "kmeans": "K-means", "primary": "主比較",
         "regression": "回帰", "precision": "精度", "True": "はい", "False": "いいえ",
         "linear": "連続", "collision": "衝突", "spread": "分散", "reversed-bits": "ビット反転",
         "four": "4語1版", "none": "なし", "hints": "両表とヒント"}
CONFIG = ("comparison", "比較")
APP = ("app", "負荷")
WORKERS = ("workers", "人数")
METHOD = ("method", "方式")
INPUT = ("input", "入力")
SPEED = ("speed", "速度比", "ci")
P99 = ("p99", "p99 比", "ci")
DECISION = ("decision", "判定")
LAYOUT = [("version_groups", "共有群"), ("grouped_words", "共有語")]
TIME = [("left_p99_ns", "現行 p99 ns"), ("right_p99_ns", "右 p99 ns"), P99,
        ("left_latency_calls", "現行 標本"), ("right_latency_calls", "右 標本")]


def table(rows, title, axes, filters, views):
    keys = dict.fromkeys(f[0] for f in filters)
    for name, _, *unit in [*axes, *(col for columns in views.values() for col in columns)]:
        if unit and unit[0] in ("ci", "delta"):
            keys.update(dict.fromkeys(name+"_"+s for s in ("median", "low", "high", "n")))
        else:
            keys[name] = None
    return dict(title=title, axes=axes, filters=filters, views=views, keys=list(keys),
                rows=[[row[k] for k in keys] for row in rows])


def both(*fields):
    return [(side+"_"+key, label+" "+title, *unit)
            for key, title, *unit in fields for side, label in (("left", "現行"), ("right", "右"))]


def stamp(rows):
    return table(rows, "STAMP の全工程", [CONFIG, APP, ("input", "入力"), METHOD, WORKERS],
                 [(*CONFIG, "index"), APP, ("input", "入力"), METHOD, WORKERS], {
        "処理率と速度比": [*both(("rate", "件/秒")), SPEED, P99],
        "完了周と復元": [*both(("completed_round_rate", "復元除外 件/秒"), ("rounds", "完了周"),
                             ("reset_ns", "復元 ns")), ("units_per_round", "件/周"), ("reset_calls", "復元単位")],
        "実効設定と復元の影響": [*both(("setting", "最適化設定")), SPEED,
                            ("completed_speed", "復元除外の速度比", "ci"), ("reset_ratio", "総復元時間比", "ci")],
        "全取引の遅延": TIME,
        "業務の成功": [*both(("units", "業務"), ("success", "成功"), ("success_rate", "成功/秒"),
                           ("success_fraction", "成功割合", "pct")), ("success", "差 pt", "delta")],
        "競合と再試行": both(("calls", "呼出し"), ("attempts", "試行"), ("conflicts", "競合"),
                          ("conflict_fraction", "競合率", "pct"), ("retries", "再試行")),
        "試行上限": [*both(("limits", "上限件数"), ("limit_fraction", "上限率", "pct")), ("limit", "差 pt", "delta")],
        "再探索と版共有": [*both(("detail_searches", "探索"), ("detail_reroutes", "再探索")), *LAYOUT],
        "業務1件あたり": [*both(("calls_per_unit", "呼出し")), ("calls_per_unit_ratio", "呼出し比", "ci"),
                      *both(("reroutes_per_unit", "再探索")), ("reroutes_per_unit_ratio", "再探索比", "ci")],
    })


def short(rows):
    return table(rows, "短い取引", [CONFIG, APP, METHOD, WORKERS], [CONFIG, APP, METHOD, WORKERS], {
        "処理率と速度比": [*both(("rate", "成功/秒")), SPEED, P99],
        "全要求の遅延": TIME,
        "試行と競合": both(("committed", "成功"), ("attempts", "試行"), ("conflicts", "競合"), ("limits", "上限")),
    })


def decisions(rows):
    return table(rows, "判定の内訳", [CONFIG, APP, INPUT, METHOD, WORKERS, DECISION],
                 [(*CONFIG, "reread"), ("role", "用途"), APP, METHOD, WORKERS, DECISION], {
        "比と差の区間": [("accurate", "A/A 合格"), SPEED, P99,
                      ("success", "成功差 pt", "delta"), ("limit", "上限差 pt", "delta")],
        "各基準の判定": [("role", "用途"), ("accurate", "A/A 合格"), ("applied", "主比較で適用"),
                       ("speed_status", "速度比"), ("p99_status", "p99 比"), ("success_status", "成功差"),
                       ("limit_status", "上限差")],
    })


def controls(rows):
    axes = [("engine", "方式"), ("variant", "構成"), ("capacity", "容量 R"), ("writes", "容量 W"),
            ("pattern", "配置・順序"), ("words", "異なる語"), ("passes", "周")]
    return table(rows, "合成読取", axes, [axes[0], axes[1], (*axes[2], 1024), (*axes[4], "linear"),
                                      axes[5], (*axes[6], 2)], {
        "初期化と時間": [("speedup", "速度比"), ("ns", "試行 ns"), ("empty_per_attempt_ns", "空試行 ns"),
                      ("scratch_bytes", "領域 B"), ("reps", "試行/反復")],
        "走査と検証": [("groups", "版数"), ("validations", "検証"), ("validation_entries", "検証項目"),
                      ("slot_entries", "論理項目"), ("group_entries", "代表項目"), ("fast_rereads", "再読省略")],
        "衝突と命中": [("slot_collisions", "論理 衝突"), ("group_collisions", "代表 衝突"),
                      ("slot_filtered", "論理 不在"), ("group_filtered", "代表 不在"),
                      ("slot_hints", "論理 命中"), ("group_hints", "代表 命中")],
    })


def payload(data):
    builders = (stamp, short, decisions, controls)
    return dict(labels=NAMES, tables={f.__name__+"-view": f(data[f.__name__]) for f in builders})
