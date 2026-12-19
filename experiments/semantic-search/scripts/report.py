"""把 results.jsonl 整理成 Markdown 表。用法：report.py <results.jsonl>"""
import json
import statistics
import sys

rows = [json.loads(x) for x in open(sys.argv[1])]
METHODS = ["grep", "bm25-question", "bm25-keywords", "sem-e5", "sem-qwen", "hybrid-e5", "hybrid-qwen"]


def table(title, keep):
    sel = [r for r in rows if keep(r)]
    n = len([r for r in sel if r["method"] == "grep"])
    print(f"\n### {title}（{n} 題）\n\n| 方法 | 前 1 | 前 5 | 前 10 | 前 5 輸出 bytes（中位數） |\n|---|---:|---:|---:|---:|")
    for m in METHODS:
        x = [r for r in sel if r["method"] == m]
        hit = [sum(1 for r in x if r["rank"] and r["rank"] <= k) / len(x) for k in (1, 5, 10)]
        size = statistics.median(r["bytes"]["5"] for r in x)
        print(f"| {m} | " + " | ".join(f"{h:.0%}" for h in hit) + f" | {size:,.0f} |")


table("全部", lambda r: True)
for key, val, name in [("split", "heldout", "保留題"), ("split", "dev", "開發題"),
                       ("category", "S", "知道符號名"), ("category", "P", "只知道用途"),
                       ("lang", "en", "英文題"), ("lang", "zh", "中文題"),
                       ("repo", "rush", "rush"), ("repo", "helix", "helix")]:
    table(name, lambda r: r[key] == val)
table("只知道用途 × 保留題", lambda r: r["category"] == "P" and r["split"] == "heldout")

g = [r for r in rows if r["method"] == "grep"]
for cat in "SP":
    x = [r for r in g if r["category"] == cat]
    found = [r for r in x if r["tries"]]
    print(f"\ngrep {cat}: 三次內輸出含答案 {len(found)}/{len(x)}；找到時平均 {statistics.mean(r['tries'] for r in found):.2f} 次；"
          f"完整輸出 bytes 中位數 {statistics.median(r['raw_bytes'] for r in x):,.0f}，平均 {statistics.mean(r['raw_bytes'] for r in x):,.0f}")
