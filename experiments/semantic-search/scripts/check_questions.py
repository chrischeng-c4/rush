"""確認每題的答案在固定 commit 中存在。用法：check_questions.py <rush 目錄> <helix 目錄>"""
import collections
import json
import pathlib
import sys

from chunk import chunk_repo

repos = {"rush": sys.argv[1], "helix": sys.argv[2]}
index = {r: collections.Counter((c["path"], c["name"]) for c in chunk_repo(d)) for r, d in repos.items()}
bad = 0
for line in (pathlib.Path(__file__).parent.parent / "questions.jsonl").read_text().splitlines():
    q = json.loads(line)
    for a in q["answers"]:
        key = tuple(a.split("::"))
        if index[q["repo"]][key] == 0:
            bad += 1
            print("missing", q["id"], a)
print("missing answers:", bad)
