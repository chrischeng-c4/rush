"""讀 runs.csv，以題目為單位做配對比較（bootstrap 95% CI），印出 Markdown 表格。"""
import csv, random
from collections import Counter
from pathlib import Path

rows = list(csv.DictReader(open(Path(__file__).resolve().parent / "runs.csv")))
METRICS = ["input", "cache_write", "cache_read", "output", "total", "cost_usd", "tool_calls", "turns", "correct", "f1"]
qs = sorted({r["question"] for r in rows})


def num(v):
    return float(v or 0)


def mean(xs):
    xs = list(xs)
    return sum(xs) / len(xs)


def per_q(group, metric, sub):
    return {q: mean(num(r[metric]) for r in rows if r["group"] == group and r["question"] == q) for q in sub}


def fmt(v, m):
    if m in ("cost_usd", "f1"):
        return f"{v:.4f}" if m == "cost_usd" else f"{v:.3f}"
    if m == "correct":
        return f"{v * 100:.0f}%"
    return f"{v:,.0f}" if abs(v) >= 100 else f"{v:.1f}"


print("## 各組每次執行的平均\n\n| 指標 | A | B | C |\n|---|---:|---:|---:|")
for m in METRICS:
    print(f"| {m} | " + " | ".join(fmt(mean(per_q(g, m, qs).values()), m) for g in "ABC") + " |")


def paired(sub, title):
    rng = random.Random(120)
    print(f"\n## 配對比較：{title}（{len(sub)} 題）\n\n| 指標 | B − A（95% CI） | 相對 A | C − A（95% CI） | 相對 A |\n|---|---|---:|---|---:|")
    for m in METRICS:
        a = per_q("A", m, sub)
        line = f"| {m} "
        for g in "BC":
            x = per_q(g, m, sub)
            d = [x[q] - a[q] for q in sub]
            boot = sorted(mean(rng.choices(d, k=len(d))) for _ in range(20000))
            scale = (lambda v: f"{v * 100:+.0f} 點") if m == "correct" else (lambda v: ("+" if v >= 0 else "−") + fmt(abs(v), m))
            base = mean(a.values())
            rel = f"{mean(d) / base * 100:+.0f}%" if base and m not in ("correct", "f1") else "—"
            line += f"| {scale(mean(d))}（{scale(boot[500])} 到 {scale(boot[19499])}） | {rel} "
        print(line + "|")


paired(qs, "全部")
for repo in ("rush", "ra"):
    paired([q for q in qs if q[0] == {"rush": "r", "ra": "a"}[repo]], repo)

print("\n## 各題（每組 2 次平均：total token／費用／正確次數）\n\n| 題 | 題型 | A | B | C |\n|---|---|---|---|---|")
for q in qs:
    cells = []
    for g in "ABC":
        s = [r for r in rows if r["group"] == g and r["question"] == q]
        cells.append(f"{mean(num(r['total']) for r in s) / 1000:.0f}k／${mean(num(r['cost_usd']) for r in s):.3f}／{sum(int(r['correct']) for r in s)}/{len(s)}")
    print(f"| {q} | {next(r['type'] for r in rows if r['question'] == q)} | " + " | ".join(cells) + " |")

print("\n## 工具使用\n")
for g in "ABC":
    s = [r for r in rows if r["group"] == g]
    kinds = Counter()
    for r in s:
        for part in r["kinds"].split():
            k, v = part.rsplit("=", 1)
            kinds[k] += int(v)
    used = [r for r in s if int(r["cg_calls"])]
    print(f"- {g}：{len(s)} 次執行；工具 {dict(kinds)}；用到 codegraph {len(used)}/{len(s)}；"
          f"之後輪次又 grep/find {sum(1 for r in used if int(r['search_after_cg'] or 0))}/{len(used)}；"
          f"權限拒絕 {sum(int(r['denials']) for r in s)}；非 ok {[(r['question'], r['rep'], r['status']) for r in s if r['status'] != 'ok']}；"
          f"總費用 ${sum(num(r['cost_usd']) for r in s):.2f}")
