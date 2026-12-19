"""準確度量測。用法：evaluate.py <工作目錄>（內含 rush/、helix/、models/）"""
import json
import pathlib
import subprocess
import sys
import time

import numpy as np

from chunk import chunk_repo
from embed import Embedder, doc_text
from search import Bm25, Grep, keywords, rrf

work = pathlib.Path(sys.argv[1])
here = pathlib.Path(__file__).parent.parent
questions = [json.loads(x) for x in (here / "questions.jsonl").read_text().splitlines()]
results = []


def listing(chunks, ids):
    out = ""
    for i in ids:
        c = chunks[i]
        sig = next((line.strip() for line in c["text"].splitlines() if " fn " in f" {line}"), "")
        out += f"{c['path']}:{c['start']}-{c['end']} {sig}\n"
    return len(out.encode())


def record(q, method, chunks, ranked, **extra):
    want = {tuple(a.split("::")) for a in q["answers"]}
    pos = next((p for p, i in enumerate(ranked, 1) if (chunks[i]["path"], chunks[i]["name"]) in want), None)
    results.append({"id": q["id"], "repo": q["repo"], "category": q["category"], "lang": q["lang"],
                    "split": q["split"], "method": method, "rank": pos,
                    "bytes": {k: listing(chunks, ranked[:k]) for k in (1, 5, 10)}, **extra})


data = {}
for repo in ("rush", "helix"):
    chunks = chunk_repo(str(work / repo))
    paths = subprocess.run(["git", "-C", str(work / repo), "ls-files", "-z", "--", "*.rs"],
                           capture_output=True, check=True).stdout.decode().split("\0")
    files = {p: (work / repo / p).read_text(errors="replace").splitlines() for p in sorted(paths) if p}
    data[repo] = (chunks, Bm25([doc_text(c) for c in chunks]), Grep(files, chunks))
    print(repo, len(files), "files", sum(map(len, files.values())), "lines", len(chunks), "chunks", flush=True)

for q in questions:
    chunks, bm25, grep = data[q["repo"]]
    record(q, "bm25-question", chunks, bm25.rank(q["question"]))
    record(q, "bm25-keywords", chunks, bm25.rank(keywords(q["grep"])))
    ranked, size, tried, found_at = [], 0, 0, None
    want = {tuple(a.split("::")) for a in q["answers"]}
    for query in q["grep"]:
        r, s = grep.run(query)
        tried += 1
        size += s
        seen = set(ranked)
        ranked += [i for i in r if i not in seen]
        if any((chunks[i]["path"], chunks[i]["name"]) in want for i in r):
            found_at = tried
            break
    record(q, "grep", chunks, ranked, tries=found_at, raw_bytes=size)

for model in ("e5", "qwen"):
    emb = Embedder(str(work / "models"), model)
    for repo, (chunks, bm25, _) in data.items():
        cache = work / f"vec-{model}-{repo}.npy"
        if cache.exists():
            vecs = np.load(cache)
        else:
            t = time.monotonic()
            vecs = emb([doc_text(c) for c in chunks], "doc")
            np.save(cache, vecs)
            print(model, repo, "embedded", f"{time.monotonic() - t:.0f}s", flush=True)
        qs = [q for q in questions if q["repo"] == repo]
        qv = emb([q["question"] for q in qs], "query")
        for q, v in zip(qs, qv):
            sem = [int(i) for i in np.argsort(-(vecs @ v), kind="stable")[:200]]
            record(q, f"sem-{model}", chunks, sem)
            record(q, f"hybrid-{model}", chunks, rrf(bm25.rank(keywords(q["grep"])), sem))
        print(model, repo, "done", flush=True)

(work / "results.jsonl").write_text("".join(json.dumps(r) + "\n" for r in results))
