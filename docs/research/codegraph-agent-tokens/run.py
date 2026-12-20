"""跑實驗。用法：run.py <pilot|main> <WORK>（WORK 見 README.md）。原始輸出留在 WORK/runs，不進版控。"""
import json, os, random, signal, subprocess, sys, threading
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
phase, WORK = sys.argv[1], Path(sys.argv[2])
RUNS = WORK / "runs" / phase
RUNS.mkdir(parents=True, exist_ok=True)
CAP_USD, TIMEOUT_S, PARALLEL = 30.0, 600, 3
spec = json.load(open(HERE / "questions.json"))

READONLY = ["grep", "rg", "find", "ls", "cat", "head", "tail", "wc", "sed -n", "sort", "uniq", "cut", "tr",
            "git grep", "git ls-files", "git log", "pwd", "file", "which", "echo", "cd", "awk", "nl"]
CODEGRAPH = ["explore", "node", "query", "callers", "callees", "impact", "implementations", "files", "status", "--help"]
DIRS = {("rush", False): "r-a", ("rush", True): "r-b", ("ra", False): "a-a", ("ra", True): "a-b"}


def command(group, question):
    path = "/opt/homebrew/bin:/usr/bin:/bin"
    if group == "B":
        path = f"{WORK}/bin:{path}"
    env = ["env", "-i", f"HOME={os.environ['HOME']}", f"USER={os.environ['USER']}", "LANG=en_US.UTF-8",
           f"TMPDIR={WORK}", "SHELL=/bin/zsh", f"ZDOTDIR={WORK}/zdot", f"PATH={path}",
           "CLAUDE_CODE_DISABLE_CLAUDE_MDS=1", "CLAUDE_CODE_DISABLE_AUTO_MEMORY=1", "ENABLE_TOOL_SEARCH=false"]
    allowed = [f"Bash({c}:*)" for c in READONLY] + ["Read", "Grep", "Glob"]
    if group == "B":
        allowed += [f"Bash(codegraph {c}:*)" for c in CODEGRAPH]
    mcp = {"mcpServers": {}}
    if group == "C":
        allowed.append("mcp__codegraph__codegraph_explore")
        mcp["mcpServers"]["codegraph"] = {"command": f"{WORK}/bin/codegraph", "args": ["serve", "--mcp"]}
    mcp_file = WORK / f"mcp-{group}.json"
    mcp_file.write_text(json.dumps(mcp))
    cmd = env + [str(Path.home() / ".local/bin/claude"), "-p", "--model", "claude-sonnet-5-5",
                 "--output-format", "stream-json", "--verbose", "--setting-sources", "",
                 "--disable-slash-commands", "--no-session-persistence", "--strict-mcp-config",
                 "--mcp-config", str(mcp_file), "--tools", "Bash,Read,Grep,Glob",
                 "--permission-mode", "dontAsk", "--max-budget-usd", "2", "--allowedTools", *allowed]
    if group != "A":
        cmd += ["--append-system-prompt", (HERE / f"instructions-{group.lower()}.md").read_text()]
    return cmd + ["--", question["prompt"] + spec["suffix"]]


def cost_of(f):
    for line in f.read_text(errors="replace").splitlines():
        if '"type":"result"' in line:
            return json.loads(line).get("total_cost_usd", 0)
    return 0


def spent():
    return sum(cost_of(f) for f in (WORK / "runs").rglob("*.jsonl"))


lock = threading.Lock()


def one(job):
    qn, group, rep = job
    out = RUNS / f"{qn['id']}-{group}-{rep}.jsonl"
    if out.exists():
        return
    with lock:
        total = spent()
    # 保留同時執行中的餘裕
    if total > CAP_USD - 3:
        print("STOP: cost cap", total, flush=True)
        return
    cwd = WORK / "w" / DIRS[(qn["repo"], group != "A")]
    with open(out, "w") as f:
        p = subprocess.Popen(command(group, qn), cwd=cwd, stdin=subprocess.DEVNULL, stdout=f,
                             stderr=subprocess.DEVNULL, start_new_session=True)
        try:
            p.wait(TIMEOUT_S)
        except subprocess.TimeoutExpired:
            os.killpg(p.pid, signal.SIGTERM)
            p.wait()
            f.write('\n{"type":"timeout"}\n')
    print(out.name, p.returncode, round(cost_of(out), 4), flush=True)


by_id = {x["id"]: x for x in spec["questions"]}
rng = random.Random(120)
if phase == "pilot":
    jobs = [(by_id[i], g, 0) for i in ("r2", "a4") for g in "ABC"]
else:
    jobs = []
    for rep in range(1, int(os.environ.get("REPS", "2")) + 1):
        block = list(spec["questions"])
        rng.shuffle(block)
        for qn in block:
            groups = list("ABC")
            rng.shuffle(groups)
            jobs += [(qn, g, rep) for g in groups]
with ThreadPoolExecutor(PARALLEL) as ex:
    list(ex.map(one, jobs))
print("spent", round(spent(), 3))
