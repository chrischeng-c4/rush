"""看過結果後追加的敏感度分析。用法：posthoc.py <工作目錄>（需先跑過 evaluate.py）

1. 配對比較：同一題誰命中、誰沒命中（雙尾符號檢定）。
2. 排除「查詢詞含答案函式名」的題目。
3. 合併搜尋改用題目原文做 BM25（完全不用人寫的關鍵字）。
"""
import json
import math
import pathlib
import sys

import numpy as np

from chunk import chunk_repo
from embed import Embedder, doc_text
from search import Bm25, rrf

work = pathlib.Path(sys.argv[1])
here = pathlib.Path(__file__).parent.parent
questions = [json.loads(x) for x in (here / "questions.jsonl").read_text().splitlines()]
rows = [json.loads(x) for x in (work / "results.jsonl").read_text().splitlines()]
rank = {(r["id"], r["method"]): r["rank"] for r in rows}

emb = Embedder(str(work / "models"), "qwen")
for repo in ("rush", "helix"):
    chunks = chunk_repo(str(work / repo))
    bm25 = Bm25([doc_text(c) for c in chunks])
    vecs = np.load(work / f"vec-qwen-{repo}.npy")
    qs = [q for q in questions if q["repo"] == repo]
    for q, v in zip(qs, emb([q["question"] for q in qs], "query")):
        sem = [int(i) for i in np.argsort(-(vecs @ v), kind="stable")[:200]]
        want = {tuple(a.split("::")) for a in q["answers"]}
        ranked = rrf(bm25.rank(q["question"]), sem)
        rank[q["id"], "hybrid-qwen-nokeywords"] = next(
            (p for p, i in enumerate(ranked, 1) if (chunks[i]["path"], chunks[i]["name"]) in want), None)


def hit(q, method, k):
    r = rank[q["id"], method]
    return bool(r and r <= k)


def leaked(q):
    text = " ".join(q["grep"]).lower()
    return any(a.split("::")[1].lower() in text for a in q["answers"])


purpose = [q for q in questions if q["category"] == "P"]
clean = [q for q in purpose if not leaked(q)]
methods = ["grep", "bm25-question", "bm25-keywords", "sem-qwen", "hybrid-qwen", "hybrid-qwen-nokeywords"]
for title, sel in [("全部", questions), ("只知道用途", purpose), ("只知道用途且查詢詞不含答案名", clean)]:
    print(f"\n### {title}（{len(sel)} 題）\n\n| 方法 | 前 1 | 前 5 | 前 10 |\n|---|---:|---:|---:|")
    for m in methods:
        print(f"| {m} | " + " | ".join(f"{sum(hit(q, m, k) for q in sel) / len(sel):.0%}" for k in (1, 5, 10)) + " |")

print("\n配對比較（A 獨中／B 獨中／雙尾 p）")
for title, sel in [("全部", questions), ("只知道用途", purpose)]:
    for a, b in [("hybrid-qwen", "grep"), ("hybrid-qwen", "bm25-keywords"),
                 ("hybrid-qwen-nokeywords", "bm25-question")]:
        for k in (1, 5):
            x = sum(hit(q, a, k) and not hit(q, b, k) for q in sel)
            y = sum(hit(q, b, k) and not hit(q, a, k) for q in sel)
            p = min(1, 2 * sum(math.comb(x + y, i) for i in range(min(x, y) + 1)) / 2 ** (x + y))
            print(f"{title} 前{k} {a} vs {b}: {x}/{y} p={p:.3f}")
print("查詢詞含答案名:", [q["id"] for q in questions if q["category"] == "P" and leaked(q)])
