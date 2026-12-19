# Same data, chunks, BM25, grep and vectors as the experiment; only the query words come from authors who saw no source.
import json, pathlib, re, statistics, subprocess, sys
import numpy as np
exp, work, out = map(pathlib.Path, sys.argv[1:4])
sys.path.insert(0, str(exp / "scripts"))
from chunk import chunk_repo
from embed import Embedder, doc_text
from search import Bm25, Grep, keywords, rrf
qs = [q for q in map(json.loads, (exp / "questions.jsonl").read_text().splitlines()) if q["category"] == "P"]
blind = {a: {x["id"]: x for x in json.load(open(out / a / "queries.json"))} for a in "ab"}
emb = Embedder(str(work / "models"), "qwen")
rows = []
def pos(ranked, chunks, q):
    want = {tuple(a.split("::")) for a in q["answers"]}
    return next((p for p, i in enumerate(ranked, 1) if (chunks[i]["path"], chunks[i]["name"]) in want), None)
for repo in ("rush", "helix"):
    chunks = chunk_repo(str(work / repo))
    paths = subprocess.run(["git", "-C", str(work / repo), "ls-files", "-z", "--", "*.rs"], capture_output=True, check=True).stdout.decode().split("\0")
    files = {p: (work / repo / p).read_text(errors="replace").splitlines() for p in sorted(paths) if p}
    vecs = np.load(work / f"vec-qwen-{repo}.npy"); assert len(vecs) == len(chunks)
    bm, gr = Bm25([doc_text(c) for c in chunks]), Grep(files, chunks)
    sel = [q for q in qs if q["repo"] == repo]
    qv = emb([q["question"] for q in sel], "query")
    for q, v in zip(sel, qv):
        sem = [int(i) for i in np.argsort(-(vecs @ v), kind="stable")[:200]]
        own = bm.rank(keywords(q["grep"]))
        r = {"id": q["id"], "lang": q["lang"], "sem-qwen": pos(sem, chunks, q), "author:bm25": pos(own, chunks, q), "author:hybrid": pos(rrf(own, sem), chunks, q)}
        for a in "ab":
            b = blind[a][q["id"]]; names = {x.split("::")[1] for x in q["answers"]}
            kw = bm.rank(b["keywords"]); ranked, size, tries = [], 0, None
            for n, pat in enumerate(b["grep"][:3], 1):
                try: hit, s = gr.run(pat)
                except re.error: continue
                size += s; seen = set(ranked); ranked += [i for i in hit if i not in seen]
                if pos(hit, chunks, q): tries = n; break
            ev = emb([b["keywords"]], "query")[0]
            sk = [int(i) for i in np.argsort(-(vecs @ ev), kind="stable")[:200]]
            r |= {f"{a}:bm25": pos(kw, chunks, q), f"{a}:hybrid": pos(rrf(kw, sem), chunks, q), f"{a}:sem-keywords": pos(sk, chunks, q), f"{a}:grep": pos(ranked, chunks, q), f"{a}:tries": tries, f"{a}:bytes": size,
                  f"{a}:leak": any(n.lower() in (b["keywords"] + " " + " ".join(b["grep"])).lower() for n in names)}
        rows.append(r)
json.dump(rows, open(out / "rows.json", "w"))
def line(name, sel):
    x = [r[name] for r in sel]; return f"{name:16}" + "  ".join(f"top{k} {sum(1 for p in x if p and p <= k) / len(x):4.0%}" for k in (1, 5, 10))
M = ["sem-qwen", "author:bm25", "author:hybrid"] + [f"{a}:{m}" for a in "ab" for m in ("grep", "bm25", "sem-keywords", "hybrid")]
for title, sel in (("all 40", rows), ("english", [r for r in rows if r["lang"] == "en"]), ("chinese", [r for r in rows if r["lang"] == "zh"])):
    print("==", title, len(sel)); [print(line(m, sel)) for m in M]
for a in "ab":
    f = [r[f"{a}:tries"] for r in rows]; print(a, "grep found in 3 tries", sum(1 for t in f if t), "/", len(f), "first try", f.count(1), "output bytes median", statistics.median(r[f"{a}:bytes"] for r in rows), "name guessed", sum(r[f"{a}:leak"] for r in rows))
    w = sum(1 for r in rows if (r[f"{a}:hybrid"] or 999) <= 5 < (r[f"{a}:bm25"] or 999)); l = sum(1 for r in rows if (r[f"{a}:bm25"] or 999) <= 5 < (r[f"{a}:hybrid"] or 999)); print("  top5 hybrid only", w, "bm25 only", l)
