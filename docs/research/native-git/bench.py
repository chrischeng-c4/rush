#!/usr/bin/env python3
"""CPU and wall time of git commands: real git, rush in-process, rush forcing the
external git, git with faster settings, and (optionally) a gix probe.

Usage: python3 bench.py RUSH_BIN WORKDIR OUT.json [--gix PROBE] [--sizes small,medium,large]
WORKDIR is created if missing and is meant to be under /tmp; repos are generated
with `git fast-import` and reused on the next run. Variants are interleaved in a
random order in every round. CPU is user+system of the child and its waited
children (wait4), so work done by a git fsmonitor daemon is NOT included.
"""
import argparse
import concurrent.futures
import json
import os
import random
import shlex
import shutil
import statistics
import subprocess
import tempfile
import time

parser = argparse.ArgumentParser()
parser.add_argument("rush")
parser.add_argument("work")
parser.add_argument("out")
parser.add_argument("--gix")
parser.add_argument("--git", default="/opt/homebrew/bin/git")
parser.add_argument("--sizes", default="small,medium,large")
parser.add_argument("--writes", help="comma separated write labels; skips every other measurement")
opts = parser.parse_args()

# files, history commits
SIZES = {"small": (250, 100), "medium": (5000, 2000), "large": (60000, 5000), "bigfile": (3000, 50)}
ROUNDS = {"small": 30, "medium": 20, "large": 8, "bigfile": 20}

work = os.path.realpath(opts.work)
marker = os.path.join(work, ".rush-git-bench")
# build_repo and clone_tree delete directories below WORKDIR, so only take our own.
if os.path.isdir(work) and os.listdir(work) and not os.path.exists(marker):
    raise SystemExit(f"{work} is not empty and was not made by this script")
os.makedirs(work, exist_ok=True)
open(marker, "w").close()
home = os.path.join(work, "home")
os.makedirs(home, exist_ok=True)
with open(os.path.join(home, ".gitconfig"), "w") as fh:
    fh.write("[user]\n\tname = Bench\n\temail = bench@example.invalid\n[init]\n\tdefaultBranch = main\n")
ENV = {k: v for k, v in os.environ.items() if not k.startswith(("RUSH_", "HANGAR_", "RUSTERM_", "GIT_"))}
ENV.update(HOME=home, XDG_CONFIG_HOME=os.path.join(home, "xdg"), GIT_CONFIG_NOSYSTEM="1", LC_ALL="en_US.UTF-8",
           RUSH_DAEMON_DIR=os.path.join(work, "no-daemon"),  # keep telemetry away from a real daemon
           PATH=os.path.dirname(opts.git) + ":/usr/bin:/bin")
GIT = opts.git


def git(cwd, *args, stdin=None):
    return subprocess.run([GIT, *args], cwd=cwd, env=ENV, check=True, capture_output=True, input=stdin).stdout


def measure(argv, cwd, extra=None):
    start = time.perf_counter()
    with tempfile.TemporaryFile() as err:
        proc = subprocess.Popen(argv, cwd=cwd, env={**ENV, **(extra or {})}, stdin=subprocess.DEVNULL,
                                stdout=subprocess.DEVNULL, stderr=err)
        _, status, usage = os.wait4(proc.pid, 0)
        wall = time.perf_counter() - start
        proc.returncode = os.waitstatus_to_exitcode(status)
        if proc.returncode not in (0, 1):
            err.seek(0)
            raise RuntimeError(f"{argv} in {cwd}: {proc.returncode} {err.read().decode()[:300]}")
    return (usage.ru_utime + usage.ru_stime) * 1000, wall * 1000


def build_repo(name):
    files, commits = SIZES[name]
    path = os.path.join(work, name)
    if os.path.exists(path + ".done"):
        return path
    shutil.rmtree(path, ignore_errors=True)
    os.makedirs(path)
    git(path, "init", "-q")
    rng = random.Random(1)
    paths = [f"mod{i // 2000:02}/dir{i // 100:04}/file{i:06}.rs" for i in range(files)]
    stream = []

    def body(i, version):
        return "".join(f"fn item_{i}_{n}() {{ /* version {version if n == 7 else 0} word{n % 13} */ }}\n" for n in range(40 if name != "bigfile" else 1200))  # bigfile: about 50 KB each

    for c in range(commits):
        message = f"commit {c}\n"
        stream.append(f"commit refs/heads/main\ncommitter Bench <bench@example.invalid> {1700000000 + c} +0000\n"
                      f"data {len(message)}\n{message}")
        changed = range(files) if c == 0 else rng.sample(range(files), 5)
        for i in changed:
            data = body(i, c)
            stream.append(f"M 100644 inline {paths[i]}\ndata {len(data)}\n{data}\n")
    stream.append("done\n")
    git(path, "fast-import", "--quiet", "--done", stdin="".join(stream).encode())
    git(path, "checkout", "-q", "-f", "main")
    git(path, "gc", "-q")
    # a branch that differs from main in 20 files
    git(path, "switch", "-q", "-c", "other")
    for i in range(0, 20):
        with open(os.path.join(path, paths[i * (files // 20)]), "a") as fh:
            fh.write("// other\n")
    git(path, "commit", "-qam", "other")
    git(path, "switch", "-q", "main")
    git(os.path.dirname(path), "clone", "-q", "--bare", path, path + ".remote.git")
    git(path, "remote", "add", "origin", path + ".remote.git")
    git(path, "fetch", "-q", "origin")
    open(path + ".done", "w").close()
    return path


def clone_tree(src, dst):
    shutil.rmtree(dst, ignore_errors=True)
    subprocess.run(["cp", "-cRp", src, dst], check=True)


def prepare(base, variant):
    """Copy of the repo for one settings variant, with a fresh index."""
    path = f"{base}.{variant}"
    clone_tree(base, path)
    if variant == "tuned":
        git(path, "config", "core.untrackedCache", "true")
        git(path, "config", "index.version", "4")
        git(path, "update-index", "--index-version", "4", "--untracked-cache")
        git(path, "commit-graph", "write", "--reachable", "--changed-paths")
    if variant == "fsmonitor":
        git(path, "config", "core.fsmonitor", "true")
        git(path, "config", "core.untrackedCache", "true")
        git(path, "update-index", "--untracked-cache", "--fsmonitor")
    return path


def dirty(path):
    """Ten modified files and one untracked file, then settle the index."""
    names = git(path, "ls-files").decode().split("\n")[:-1]
    for name in names[::max(1, len(names) // 10)][:10]:
        with open(os.path.join(path, name), "a") as fh:
            fh.write("// edited\n")
    open(os.path.join(path, "untracked.txt"), "w").write("new\n")
    time.sleep(1.1)  # keep the index newer than every file (racy git)
    for _ in range(2):
        git(path, "status", "--short")
    return names


def rush(command):
    return [opts.rush, "-c", command]


def read_commands(names):
    one = names[len(names) // 2]
    return {
        "rev-parse": "rev-parse HEAD",
        "status": "status --short",
        "status -uno": "status --short -uno",
        "diff": "diff",
        "diff --stat": "diff --stat",
        "log": "log --oneline -20",
        "show rev:path": f"show HEAD:{one}",
        "ls-files": "ls-files",
        "grep": "grep -n word12",
    }


def read_variants(repos, command):
    words = shlex.split(command)
    result = {
        "git": ([GIT, *words], repos["plain"], None),
        "rush-native": (rush("git " + command), repos["plain"], {"RUSH_TOOL_STRICT": "1"}),
        "rush-external": (rush("git " + command), repos["plain"], {"RUSH_EXTERNAL": "1"}),
        "git-tuned": ([GIT, *words], repos["tuned"], None),
        "git-fsmonitor": ([GIT, *words], repos["fsmonitor"], None),
    }
    if command == "rev-parse HEAD":
        result["apple-git-shim"] = (["/usr/bin/git", *words], repos["plain"], None)
    if opts.gix and command.split()[0] in {"rev-parse", "status", "log"} and "-uno" not in command:
        result["gix-probe"] = ([opts.gix, command.split()[0]], repos["plain"], None)
    return result


def summarize(samples):
    cpu, wall = zip(*samples)
    return {"n": len(samples), "cpu_ms": round(statistics.median(cpu), 2), "wall_ms": round(statistics.median(wall), 2),
            "cpu_min_ms": round(min(cpu), 2), "wall_p90_ms": round(sorted(wall)[int(len(wall) * 0.9)], 2)}


def interleave(variants, rounds, reset=None):
    samples = {name: [] for name in variants}
    errors = {}
    for r in range(rounds + 1):
        order = list(variants)
        random.shuffle(order)
        for name in order:
            if name in errors:
                continue
            argv, cwd, extra = variants[name]
            try:
                sample = measure(argv, cwd, extra)
            except RuntimeError as exc:
                errors[name] = str(exc)[-200:]
                continue
            if reset:
                reset(name, cwd)
            if r:  # first round warms caches
                samples[name].append(sample)
    out = {name: summarize(s) for name, s in samples.items() if s}
    out.update({name: {"error": e} for name, e in errors.items()})
    return out


results = {"git": git(work, "--version").decode().strip(), "load_start": os.getloadavg(), "sizes": {}}
for size in opts.sizes.split(","):
    print("building", size, flush=True)
    base = build_repo(size)
    repos = {v: prepare(base, v) for v in (("plain",) if opts.writes else ("plain", "tuned", "fsmonitor"))}
    names = [dirty(p) for p in repos.values()][0]
    data = results["sizes"][size] = {"files": SIZES[size][0], "commits": SIZES[size][1], "read": {}, "write": {},
                                     "load": os.getloadavg()}
    rounds = ROUNDS[size]
    if not opts.writes:
        for label, command in read_commands(names).items():
            data["read"][label] = interleave(read_variants(repos, command), rounds)
            print(size, label, data["read"][label], flush=True)

        # Where the time goes inside real git.
        trace = os.path.join(work, "trace.json")
        if os.path.exists(trace):
            os.remove(trace)
        for _ in range(5):
            measure([GIT, "status", "--short"], repos["plain"], {"GIT_TRACE2_PERF": trace})
        regions = {}
        for line in open(trace):
            cols = [c.strip() for c in line.split("|")]
            if len(cols) > 8 and cols[3] == "region_leave":
                regions.setdefault(f"{cols[-2]}:{cols[-1].lstrip('. ')}", []).append(float(cols[6]) * 1000)
        data["status_regions_wall_ms"] = {k: round(statistics.median(v), 2) for k, v in regions.items()}

        # Stat data invalidated (same content, new mtime): real git rewrites the index
        # once; an implementation that never writes it re-hashes every time.
        stale = f"{base}.stale"
        clone_tree(base, stale)
        time.sleep(1.1)
        git(stale, "status", "--short")
        stale_names = git(stale, "ls-files").decode().split("\n")[:-1]
        later = time.time() - 5
        for name in stale_names:
            os.utime(os.path.join(stale, name), (later, later))
        data["read"]["status after touch"] = interleave({
            "rush-native": (rush("git status --short"), stale, {"RUSH_TOOL_STRICT": "1"}),
        }, max(3, rounds // 3))
        first = measure([GIT, "status", "--short"], stale)
        data["read"]["status after touch"]["git first run"] = {"n": 1, "cpu_ms": round(first[0], 2), "wall_ms": round(first[1], 2)}
        data["read"]["status after touch"].update(interleave({"git later runs": ([GIT, "status", "--short"], stale, None)}, 3))
        print(size, "stale", data["read"]["status after touch"], flush=True)

    # Writes, each variant on its own clean copy, reset with real git after each run.
    target = names[1]

    def writes(label, command, before=None, after=None, native=True, rounds=rounds):
        if opts.writes and label not in opts.writes.split(","):
            return
        variants = {}
        dirs = {}
        for name in ("git", "rush-native", "rush-external"):
            if name == "rush-native" and not native:
                continue
            path = f"{base}.w-{name}"
            clone_tree(base, path)
            time.sleep(1.1)
            git(path, "status", "--short")
            git(path, "config", "remote.origin.url", base + ".remote.git")
            dirs[path] = name
            words = shlex.split(command.format(wt=path + ".wt"))
            if name == "git":
                variants[name] = ([GIT, *words], path, None)
            else:
                flag = {"RUSH_TOOL_STRICT": "1"} if name == "rush-native" else {"RUSH_EXTERNAL": "1"}
                variants[name] = (rush("git " + shlex.join(words)), path, flag)
        if label == "worktree add":
            path = f"{base}.w-rush-native"
            variants["rush-native no-apfs"] = (variants["rush-native"][0], path,
                                               {"RUSH_TOOL_STRICT": "1", "RUSH_WORKTREE_APFS": "0"})
            variants["git checkout.workers=0"] = (
                [GIT, "-c", "checkout.workers=0", *shlex.split(command.format(wt=f"{base}.w-git.wt"))], f"{base}.w-git", None)
        if before:
            for path in dirs:
                before(path)

        def reset(name, cwd):
            if after:
                after(cwd)
            if before:
                before(cwd)

        data["write"][label] = interleave(variants, rounds, reset)
        if label == "worktree add" and "rush-native" in variants:
            trace = os.path.join(work, "apfs-trace")
            if os.path.exists(trace):
                os.remove(trace)
            argv, cwd, extra = variants["rush-native"]
            measure(argv, cwd, {**extra, "RUSH_WORKTREE_APFS_TRACE": trace})
            data["apfs_trace"] = open(trace).read().strip() if os.path.exists(trace) else "none"
            print(size, "apfs", data["apfs_trace"], flush=True)
            reset("rush-native", cwd)
        print(size, label, data["write"][label], flush=True)
        for path in dirs:
            shutil.rmtree(path + ".wt", ignore_errors=True)
            shutil.rmtree(path, ignore_errors=True)

    def edit(path):
        with open(os.path.join(path, target), "a") as fh:
            fh.write("// w\n")

    def staged(path):
        edit(path)
        git(path, "add", target)

    writes("add one file", f"add {target}", before=edit, after=lambda p: git(p, "reset", "-q", "--hard"))
    writes("commit -q -m", "commit -q -m msg", before=staged, after=lambda p: git(p, "reset", "-q", "--hard", "HEAD~1"))
    writes("switch", "switch -q other", after=lambda p: git(p, "switch", "-q", "main"), rounds=max(4, rounds // 3))
    writes("fetch (local, up to date)", "fetch -q origin")

    def drop_worktree(path):
        git(path, "worktree", "remove", "--force", path + ".wt")
        git(path, "branch", "-q", "-D", "wtb")

    writes("worktree add", "worktree add -q -b wtb {wt}", after=drop_worktree, rounds=max(3, rounds // 4))

    # Many agents at once: a mix of status, diff and log.
    mix = ["status --short", "diff --stat", "log --oneline -20"]
    data["parallel"] = {}
    for agents in (() if opts.writes else (8, 32)):
        for label in ("git", "rush-native", "rush-external", "git-tuned"):
            repo = repos["tuned" if label == "git-tuned" else "plain"]
            jobs = []
            for i in range(agents * (6 if size != "large" else 2)):
                command = mix[i % 3]
                if label.startswith("git"):
                    jobs.append(([GIT, *shlex.split(command)], repo, None))
                else:
                    flag = {"RUSH_TOOL_STRICT": "1"} if label == "rush-native" else {"RUSH_EXTERNAL": "1"}
                    jobs.append((rush("git " + command), repo, flag))
            start = time.perf_counter()
            with concurrent.futures.ThreadPoolExecutor(agents) as pool:
                got = list(pool.map(lambda j: measure(*j), jobs))
            wall = time.perf_counter() - start
            data["parallel"][f"{label} x{agents}"] = {
                "calls": len(jobs), "cpu_s": round(sum(c for c, _ in got) / 1000, 2), "wall_s": round(wall, 2),
                "calls_per_s": round(len(jobs) / wall, 1),
                "p95_wall_ms": round(sorted(w for _, w in got)[int(len(got) * 0.95)], 1)}
            print(size, label, agents, data["parallel"][f"{label} x{agents}"], flush=True)

    # Stop only the fsmonitor daemon this script caused to start.
    if "fsmonitor" in repos:
        subprocess.run([GIT, "fsmonitor--daemon", "stop"], cwd=repos["fsmonitor"], env=ENV, capture_output=True)
    data["load_end"] = os.getloadavg()
    with open(opts.out, "w") as fh:
        json.dump(results, fh, indent=1)
