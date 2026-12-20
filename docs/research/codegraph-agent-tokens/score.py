"""評分並彙整。用法：score.py <WORK>。只看 ANSWER 行，不看組別。輸出 runs.csv、pilot.csv。"""
import csv, json, re, sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
WORK = Path(sys.argv[1])
spec = {q["id"]: q for q in json.load(open(HERE / "questions.json"))["questions"]}


def norm(qid, item):
    s = str(item).strip().strip("`").strip()
    if "::" in s and ".rs" in s:
        path, rest = s.split(".rs", 1)
        name = re.sub(r"\(.*$|<.*$", "", rest.split("::")[-1]).strip()
        return path.removeprefix("./") + ".rs::" + name
    if qid == "a7":
        s = re.sub(r"^(rust-analyzer:\s*|RA_LOG=)", "", s, flags=re.I).lower()
    if qid == "a6":
        s = s.removeprefix("RA_LOG=")
    return s


def score(qid, text):
    lines = re.findall(r"ANSWER:\s*(\[.*\])", text or "")
    try:
        got = {norm(qid, x) for x in json.loads(lines[-1])}
    except (IndexError, ValueError):
        return 0.0, 0.0, 0.0, "no-answer"
    want = {norm(qid, x) for x in spec[qid]["answer"]}
    tp = len(got & want)
    p = tp / len(got) if got else 0.0
    r = tp / len(want)
    return p, r, (2 * p * r / (p + r) if tp else 0.0), "ok"


def row(path):
    qid, group, rep = path.stem.split("-")
    calls, cmds, msgs, result, init, timeout = [], [], [], {}, {}, False
    for line in path.read_text(errors="replace").splitlines():
        if not line.startswith("{"):
            continue
        j = json.loads(line)
        if j["type"] == "system" and j.get("subtype") == "init":
            init = j
        elif j["type"] == "assistant":
            for c in j["message"]["content"]:
                if c.get("type") == "tool_use":
                    calls.append(c["name"])
                    cmds.append(c["input"].get("command", ""))
                    msgs.append(j["message"]["id"])
        elif j["type"] == "result":
            result = j
        elif j["type"] == "timeout":
            timeout = True
    u = {}
    for m in result.get("modelUsage", {}).values():
        for k in ("inputTokens", "cacheCreationInputTokens", "cacheReadInputTokens", "outputTokens"):
            u[k] = u.get(k, 0) + m.get(k, 0)
    is_cg = [n.startswith("mcp__codegraph") or (n == "Bash" and bool(re.search(r"(^|[;&|]\s*)codegraph\s", c)))
             for n, c in zip(calls, cmds)]
    is_search = [n in ("Grep", "Glob") or (n == "Bash" and bool(re.search(r"(^|[;&|]\s*)(git )?(grep|rg|find)\b", c)))
                 for n, c in zip(calls, cmds)]
    first_cg = is_cg.index(True) if True in is_cg else None
    p, r, f1, status = score(qid, result.get("result"))
    if timeout:
        status = "timeout"
    elif not result or result.get("is_error"):
        status = "error:" + str(result.get("subtype", "no-result"))
    tokens = [u.get(k, 0) for k in ("inputTokens", "cacheCreationInputTokens", "cacheReadInputTokens", "outputTokens")]
    kinds = {}
    for n, cg in zip(calls, is_cg):
        k = "codegraph" if cg else n
        kinds[k] = kinds.get(k, 0) + 1
    return dict(question=qid, repo=spec[qid]["repo"], type=spec[qid]["type"], group=group, rep=rep, status=status,
                precision=round(p, 3), recall=round(r, 3), f1=round(f1, 3), correct=int(f1 == 1.0),
                input=tokens[0], cache_write=tokens[1], cache_read=tokens[2], output=tokens[3], total=sum(tokens),
                cost_usd=round(result.get("total_cost_usd", 0), 5), turns=result.get("num_turns", ""),
                duration_s=round(result.get("duration_ms", 0) / 1000, 1), tool_calls=len(calls),
                kinds=" ".join(f"{k}={v}" for k, v in sorted(kinds.items())), cg_calls=sum(is_cg),
                # 只算之後輪次：同一則回應平行發出的搜尋，當時還沒看到 codegraph 的結果
                search_after_cg=sum(s for s, m in zip(is_search, msgs) if msgs.index(m) > msgs.index(msgs[first_cg]))
                if first_cg is not None else "",
                denials=len(result.get("permission_denials", [])),
                mcp=" ".join(f"{s['name']}:{s['status']}" for s in init.get("mcp_servers", [])))


for phase, name in (("main", "runs.csv"), ("pilot", "pilot.csv")):
    rows = [row(f) for f in sorted((WORK / "runs" / phase).glob("*.jsonl"))]
    if rows:
        with open(HERE / name, "w", newline="") as f:
            w = csv.DictWriter(f, fieldnames=rows[0].keys(), lineterminator="\n")
            w.writeheader()
            w.writerows(rows)
        print(name, len(rows))
