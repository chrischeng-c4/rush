#!/usr/bin/env python3
"""Replay anonymised git forms against a throwaway repo and see which ones rush
runs in-process (RUSH_TOOL_STRICT=1 exits 125 for the others).

Usage: python3 replay.py RUSH_BIN USAGE.json WORKDIR OUT.json
WORKDIR must not exist. The global config is a minimal temporary file, so the
result is the best case: no include, log.*, diff.*, filter.* or CRLF settings.
Set REPLAY_CONFIG=typical to add a few common settings (still without include).
"""
import collections
import json
import os
import shlex
import shutil
import subprocess
import sys

rush, usage_path, work, out_path = sys.argv[1:5]
os.makedirs(work)
home = os.path.join(work, "home")
os.makedirs(home)
with open(os.path.join(home, ".gitconfig"), "w") as fh:
    fh.write("[user]\n\tname = Bench\n\temail = bench@example.invalid\n[init]\n\tdefaultBranch = main\n")
    # A config that many developer machines have: Git LFS plus a few preferences.
    if os.environ.get("REPLAY_CONFIG") == "typical":
        fh.write("[core]\n\tautocrlf = input\n\texcludesfile = ~/ignore\n[diff]\n\talgorithm = patience\n"
                 "[log]\n\tdate = local\n[filter \"lfs\"]\n\tclean = git-lfs clean -- %f\n"
                 "\tsmudge = git-lfs smudge -- %f\n\trequired = true\n")


ENV = {k: v for k, v in os.environ.items() if not k.startswith(("RUSH_", "HANGAR_", "RUSTERM_", "GIT_"))}
ENV.update(HOME=home, GIT_CONFIG_NOSYSTEM="1", LC_ALL="en_US.UTF-8",
           RUSH_DAEMON_DIR=os.path.join(work, "no-daemon"),  # keep telemetry away from a real daemon
           XDG_CONFIG_HOME=os.path.join(home, "xdg"),
           PATH="/opt/homebrew/bin:/usr/bin:/bin")


def git(cwd, *args):
    subprocess.run(["git", *args], cwd=cwd, env=ENV, check=True, capture_output=True)


fixture = os.path.join(work, "fixture")
os.makedirs(os.path.join(fixture, "repo/src"))
repo = os.path.join(fixture, "repo")
git(fixture, "init", "-q", "--bare", "remote.git")
git(repo, "init", "-q")
for n in range(4):
    for name in "ab":
        with open(os.path.join(repo, f"src/{name}.txt"), "a") as fh:
            fh.write(f"word line {n}\n")
    git(repo, "add", "-A")
    git(repo, "commit", "-qm", f"c{n}")
git(repo, "branch", "side", "HEAD~1")
git(repo, "remote", "add", "origin", "../remote.git")
git(repo, "push", "-q", "-u", "origin", "main", "side")
# one modified, one staged and one untracked file
for name, text in (("src/a.txt", "edit\n"), ("src/b.txt", "staged\n"), ("new.txt", "new\n")):
    with open(os.path.join(repo, name), "a") as fh:
        fh.write(text)
git(repo, "add", "src/b.txt")


def argv_for(global_flags, sub, flags, pos, case_dir):
    args = ["git"]
    for g in global_flags:
        args += {"-C": ["-C", "."], "-c": ["-c", "core.quotePath=true"],
                 "--git-dir": ["--git-dir", ".git"], "--work-tree": ["--work-tree", "."]}.get(g, [g])
    if sub == "(none)":
        return args
    words = sub.split()
    args += words
    msg_flags = {"-m", "--message", "-qm", "-qam", "-am"}
    dashdash = False
    for f in flags:
        if f == "--":
            dashdash = True
            continue
        if f.endswith("<N>"):
            args.append(f.replace("<N>", "3"))
        elif f.endswith("="):
            args.append(f + {"--format=": "%h %s", "--pretty=": "%h %s", "--porcelain=": "v1",
                             "--untracked-files=": "no", "--sort=": "refname"}.get(f, "1"))
        else:
            args.append(f)
            if f in msg_flags and words[0] in {"commit", "merge", "tag"}:
                args.append("msg")
            elif f in {"-b", "-B"} or (f == "-c" and words[0] == "switch"):
                args.append("new-branch")
            elif f == "-F":
                args.append(os.path.join(repo_of(case_dir), "new.txt"))
            elif f == "-e":
                args.append("word")
    counts = collections.Counter()
    out = []
    for i, kind in enumerate(pos):
        counts[kind] += 1
        if words[0] == "grep" and i == 0 and "-e" not in flags:
            value = "word"
        elif words == ["worktree", "add"] and i == 0:
            value = os.path.join(case_dir, "wt")
        elif words == ["worktree", "remove"] and i == 0:
            value = os.path.join(case_dir, "linked")
        elif kind == "rev":
            value = "HEAD" if counts[kind] > 1 else "HEAD~1"
            if words[0] in {"switch", "checkout"} and not any(f in flags for f in ("--detach", "-b", "-c")):
                value = "side"
            if words[0] in {"push", "fetch"}:
                value = "main"
        else:
            value = {"range": "HEAD~2..HEAD", "range3": "HEAD~2...HEAD", "rev:path": "HEAD:src/a.txt",
                     "path": "src/a.txt", "remote": "origin", "var": "HEAD",
                     "word": "side" if words[0] not in {"add", "ls-files", "rm"} else "src"}[kind]
            if words[0] in {"push", "fetch"} and kind == "word":
                value = "main" if i else "origin"
        out.append((kind, value))
    if dashdash:
        head = [v for k, v in out if k != "path"]
        args += head + ["--"] + [v for k, v in out if k == "path"]
    else:
        args += [v for _, v in out]
    return args


def repo_of(case_dir):
    return os.path.join(case_dir, "repo")


usage = json.load(open(usage_path))
totals = collections.Counter()
for agent in usage.values():
    for key, count in agent["forms"]:
        totals[key] += count

results = []
for n, (key, count) in enumerate(totals.most_common()):
    if count < 5:
        break
    global_flags, sub, flags, pos = json.loads(key)
    case = os.path.join(work, f"case{n}")
    subprocess.run(["cp", "-cR", fixture, case], check=True)
    if sub.split()[0] == "worktree" and sub != "worktree add":
        git(repo_of(case), "worktree", "add", "-q", os.path.join(case, "linked"), "side")
    if sub.split()[0] in {"switch", "checkout", "worktree"}:  # rush only takes these on a clean tree
        git(repo_of(case), "reset", "-q", "--hard")
        os.remove(os.path.join(repo_of(case), "new.txt"))
    # refresh the index so stat data matches this copy
    subprocess.run(["git", "status"], cwd=repo_of(case), env=ENV, capture_output=True)
    command = shlex.join(argv_for(global_flags, sub, flags, pos, case))
    try:
        run = subprocess.run([rush, "-c", command], cwd=repo_of(case), capture_output=True, timeout=30,
                             env={**ENV, "RUSH_TOOL_STRICT": "1", "RUSH_GUARD": "1"}, stdin=subprocess.DEVNULL)
        native = not (run.returncode == 125 and b"not an in-process form" in run.stderr)
        if b"blocked" in run.stderr.lower() and run.returncode != 0:
            native = None
    except subprocess.TimeoutExpired:
        native = None
    results.append([key, count, native])
    shutil.rmtree(case)

all_calls = sum(totals.values())
by_sub = collections.defaultdict(collections.Counter)
for key, count, native in results:
    by_sub[json.loads(key)[1]][str(native)] += count
tested = sum(c for _, c, _ in results)
native = sum(c for _, c, v in results if v)
print(f"calls={all_calls} replayed={tested} native={native} "
      f"native/replayed={native / tested:.1%} native/all={native / all_calls:.1%}")
for sub, c in sorted(by_sub.items(), key=lambda kv: -sum(kv[1].values()))[:30]:
    print(f"{sub:18} calls={sum(c.values()):6} native={c['True']:6} external={c['False']:6} other={c['None']}")
json.dump({"all_calls": all_calls, "results": results}, open(out_path, "w"))
shutil.rmtree(work)
