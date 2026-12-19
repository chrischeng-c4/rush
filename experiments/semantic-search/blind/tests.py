"""由 rows.json 重算命中率、猜中答案名題數與配對檢定。用法：python tests.py [rows.json]"""
import json
import math
import pathlib
import statistics
import sys

here = pathlib.Path(__file__).parent
rows = json.loads(pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else here / "rows.json").read_text())


def hit(r, m, k):
    return bool(r[m] and r[m] <= k)


def paired(x, y):
    """同一題配對：x 獨中／y 獨中，雙尾精確符號檢定（McNemar），未做多重比較校正。"""
    out = []
    for k in (1, 5, 10):
        w = sum(hit(r, x, k) and not hit(r, y, k) for r in rows)
        l = sum(hit(r, y, k) and not hit(r, x, k) for r in rows)
        p = min(1, 2 * sum(math.comb(w + l, i) for i in range(min(w, l) + 1)) / 2 ** (w + l))
        out.append(f"top{k} {w}/{l} p={p:.3f}")
    print(f"  {x} vs {y}: " + "; ".join(out))


methods = ["sem-qwen", "author:bm25", "author:hybrid"]
methods += [f"{a}:{m}" for a in "ab" for m in ("grep", "bm25", "sem-keywords", "hybrid")]
for title, key, val in [("all", None, None), ("english", "lang", "en"), ("chinese", "lang", "zh"),
                        ("rush", "repo", "rush"), ("helix", "repo", "helix")]:
    sel = [r for r in rows if key is None or (r["id"].split("-")[0] if key == "repo" else r[key]) == val]
    print("==", title, len(sel))
    for m in methods:
        print(f"{m:16}", " ".join(f"{sum(hit(r, m, k) for r in sel) / len(sel):4.0%}" for k in (1, 5, 10)))

for a in "ab":
    print(f"== author {a}: name guessed {sum(r[f'{a}:leak'] for r in rows)}, "
          f"grep found {sum(bool(r[f'{a}:tries']) for r in rows)}, first try {sum(r[f'{a}:tries'] == 1 for r in rows)}, "
          f"output bytes median {statistics.median(r[f'{a}:bytes'] for r in rows)}")
    for x in ("sem-qwen", f"{a}:sem-keywords", f"{a}:hybrid", f"{a}:bm25"):
        paired(x, f"{a}:grep")
    for x in ("author:bm25", "sem-qwen", f"{a}:sem-keywords", f"{a}:hybrid"):
        paired(x, f"{a}:bm25")
