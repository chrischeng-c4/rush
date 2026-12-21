#!/usr/bin/env python3
"""Upper bound of CPU saved if every observed git call ran in-process.

Usage: python3 savings.py USAGE.json BENCH.json BENCH_WRITES.json [REPLAY.json [REPLAY_TYPICAL.json]]
Saving per call = CPU(rush forcing external git) - CPU(rush in-process), from the
benchmark. A second total per size uses git run directly (no rush) as the baseline.
Per-day figures use results/daily.json. Commands that were not measured get the rev-parse difference, which is
roughly the cost of starting one git process. Negative values are kept.
"""
import collections
import json
import os
import sys

usage, reads, writes = (json.load(open(p)) for p in sys.argv[1:4])
calls = collections.Counter()
for agent in usage.values():
    if "subcommands" in agent:  # published results: full totals, rare forms removed
        calls.update(agent["subcommands"])
    else:
        for key, n in agent["forms"]:
            calls[json.loads(key)[1]] += n

READ = {"status": "status", "diff": "diff", "log": "log", "show": "show rev:path",
        "ls-files": "ls-files", "grep": "grep"}
WRITE = {"add": (reads, "add one file"), "commit": (writes, "commit -q -m"), "switch": (reads, "switch"),
         "checkout": (reads, "switch"), "worktree add": (writes, "worktree add")}
NETWORK = {"fetch", "push", "ls-remote", "pull", "clone"}


BASELINE = "rush-external"
daily = json.load(open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "results", "daily.json")))


def delta(row):
    return row[BASELINE]["cpu_ms"] - row["rush-native"]["cpu_ms"]


total_calls = sum(calls.values())
print(f"git calls: {total_calls}")
for BASELINE, title in (("rush-external", "vs rush running official git"), ("git", "vs running official git directly")):
    print(f"== {title}")
    for size in ("small", "medium", "large"):
        base = delta(reads["sizes"][size]["read"]["rev-parse"])
        groups = collections.Counter()
        top = collections.Counter()
        per_call = {}
        for sub, n in calls.items():
            if sub in READ:
                each = delta(reads["sizes"][size]["read"][READ[sub]])
            elif sub in WRITE:
                data, label = WRITE[sub]
                each = delta(data["sizes"][size]["write"][label])
            else:
                each = base
            per_call[sub] = each
            group = "network" if sub in NETWORK else "write" if sub in WRITE else "grep" if sub == "grep" else "read/other"
            groups[group] += n * each / 1000
            top[sub] += n * each / 1000
        total = sum(groups.values())
        print(f"{size}: total {total:.0f} CPU s, {total * 1000 / total_calls:.1f} ms/call; "
              + ", ".join(f"{g} {v:.0f}" for g, v in groups.most_common()))
        for window in ("last_30_days", "last_7_days"):
            per_day = daily[window]["mean"]
            print(f"   per day at {per_day} calls ({window} mean): {total * per_day / total_calls:.0f} CPU s")
        for label, path in zip(("clean config", "typical config"), sys.argv[4:]):
            got = 0.0
            for key, n, native in json.load(open(path))["results"]:
                sub = json.loads(key)[1]
                if native and sub not in NETWORK:
                    got += n * per_call[sub] / 1000
            print(f"   already saved with {label} (local commands only): {got:.0f} CPU s")
        print("   top:", ", ".join(f"{s} {v:.0f}" for s, v in top.most_common(8)))

# Native share of all calls, and without the commands handed to official git until
# they are fixed (decision 2).
GATED = {"switch", "checkout", "worktree remove", "commit", "fetch"}
print("== replay: native share of all calls")
for label, path in zip(("clean config", "typical config"), sys.argv[4:]):
    native = [(json.loads(key)[1], n) for key, n, ok in json.load(open(path))["results"] if ok]
    now = sum(n for _, n in native)
    open_only = sum(n for sub, n in native if sub not in GATED)
    print(f"{label}: {now / total_calls:.1%}; without gated commands {open_only / total_calls:.1%}")
