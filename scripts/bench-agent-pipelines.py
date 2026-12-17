#!/usr/bin/env python3
"""Compare release binaries on synthetic macOS agent pipelines, without a live daemon."""

import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import random
import shutil
from statistics import mean
import subprocess
import tempfile
import time

FIXTURES = Path(__file__).resolve().parents[1] / "tests/fixtures"
FIND = "find data -type f -name '*.json' -print0 | xargs -0 jq -r '.name' | grep '^a' | sort"
GREP = "grep -l TODO src/**/*.rs | sort"
JQ = "jq -r '.name' data/*.json | grep '^a' | sort"
CASES = [
    ("find+jq", FIND, False, 40),
    ("find+jq/snapshot", FIND, True, 32),
    ("glob+grep/snapshot", GREP, True, 40),
    ("glob+jq/snapshot", JQ, True, 40),
    ("glob+grep", GREP, False, 48),
    ("short", "true", False, 120),
    ("short/snapshot", "true", True, 96),
]


# Issue 023. Both builds already know the component commands. Use absolute
# paths for intentional process boundaries, even on a system tool.
FUSION_CASES = [
    ("prefix", "cat names | grep foo | /usr/bin/wc -l", False, 72),
    ("middle", "/bin/cat names | grep foo | cut -d: -f1 | /usr/bin/sort", False, 64),
    ("suffix", "/bin/cat names | grep foo | wc -l", False, 72),
    ("disjoint", "cat names | grep foo | /bin/cat | sort | uniq", False, 64),
    ("builtin", "printf 'foo\\nnonmatch\\n' | grep foo | wc -l", False, 80),
    ("whole", "cat names | grep foo | wc -l", False, 96),
    ("early", "cat large | head -n 5", False, 72),
    ("large", "cat large | grep foo | wc -l", False, 48),
    ("long-line", "cat one | grep foo | wc -c", False, 8),
    ("find+jq", FIND, False, 72),
    ("glob+jq", JQ, False, 72),
    ("find+jq/snapshot", FIND, True, 40),
    ("glob+jq/snapshot", JQ, True, 56),
    ("external", "cat names | /usr/bin/grep foo | wc -l", False, 80),
    ("short", "true", False, 144),
]


def fusion_inputs(work):
    def row(i):
        return f"file-{i % 97:03}:row {i} " + ("foo\n" if i % 3 == 0 else "bar\n")

    (work / "one").write_bytes(b"x" * (8 << 20) + b":foo\n")
    for name, size in (("names", 256), ("large", 30000)):
        (work / name).write_text("".join(map(row, range(size))))


def setup(home, claude):
    work = home / "work"
    for sub in ("work/data", "work/src/deep", "shell-snapshots", "bin", "tmp"):
        (home / sub).mkdir(parents=True)
    for i in range(12):
        row = {"name": ("alpha" if i % 3 == 0 else "beta") + str(i), "value": i}
        (work / "data" / f"word {i}.json").write_text(json.dumps(row) + "\n")
        src = work / ("src" if i % 2 == 0 else "src/deep")
        (src / f"{i}.rs").write_text("TODO\nok\n" if i % 3 == 0 else "ok\n")
    (work / "data/中文\nline.json").write_text('{"name":"amy"}\n')
    (home / "bin/claude").symlink_to(claude)

    def fixture(name):
        return (
            (FIXTURES / f"claude_{name}_function.txt").read_text()
            .replace("@HOME@", str(home))
            .replace("@BASE@", "/" + home.name)
            .replace("@PARENT@", str(home.parent))
            .replace("@CLAUDE1@", str(home / "bin/missing"))
            .replace("@CLAUDE2@", str(home / "bin/claude"))
        )

    snap = home / "shell-snapshots/snapshot-zsh-opts.sh"
    snap.write_text(
        "setopt extendedglob nocaseglob numericglobsort\n"
        + fixture("find") + "\n" + fixture("grep") + "\nexport PATH='/usr/bin:/bin'\n"
    )
    env = dict(HOME=str(home), PATH="/usr/bin:/bin", LC_ALL="C", SHELL="/bin/zsh",
               PWD=str(work), ZDOTDIR=str(home), TMPDIR=str(home / "tmp"),
               RUSH_DAEMON_DIR=str(home / "disabled"))
    return work, snap, env


def verify(home, env, binaries, invocation, show_groups=False):
    trace = home / "trace"
    cwd = home / "cwd"
    groups = home / "fused"

    def run(argv):
        trace.write_text("")
        cwd.unlink(missing_ok=True)
        check_env = dict(env, RUSH_AGENT_TRACE=str(trace))
        if show_groups:
            groups.write_text("")
            check_env["RUSH_FUSE_TRACE"] = str(groups)
        p = subprocess.run([*argv, invocation], env=check_env,
                           capture_output=True, timeout=10, check=True)
        return (p.stdout, p.stderr, cwd.read_bytes()), trace.read_text().strip()

    reference, _ = run(["/bin/zsh", "-c"])
    routes = []
    for path in binaries:
        result, route = run([path, "--agent-prefix"])
        if result != reference:
            raise RuntimeError(f"output, diagnostics or cwd differ for {path.name}")
        routes.append(route.split("\t", 1)[0])
        if show_groups:
            forms = sorted(line.split("\t", 1)[1] for line in groups.read_text().splitlines())
            routes[-1] += "[" + ", ".join(forms) + "]"
        if path == binaries[1] and route != "rush":
            raise RuntimeError(f"candidate did not stay in Rush: {route}")
    return routes


def measure(binaries, env, invocation, count, rng, actions):
    samples = [[], []]
    for iteration in range(-4, count):
        first = rng.randrange(2)
        for i in (first, 1 - first):
            start = time.monotonic_ns()
            pid = os.posix_spawn(binaries[i], ["rush-agent", invocation], env, file_actions=actions)
            _, status, usage = os.wait4(pid, 0)
            wall = (time.monotonic_ns() - start) / 1e6
            cpu = (usage.ru_utime + usage.ru_stime) * 1000
            if status != 0:
                raise RuntimeError(f"benchmark process failed with wait status {status}")
            if iteration >= 0:
                samples[i].append([cpu, wall])
    return samples


def measure_parallel(binaries, env, invocation, count, rng, actions, jobs):
    """Run matched batches. Each slot gets its own output path for pwd."""
    samples = [[], []]
    for warmup, total in [(True, 4), (False, count)]:
        for batch in range(0, total, jobs):
            width = min(jobs, total - batch)
            first = rng.randrange(2)
            for i in (first, 1 - first):
                pending = {}
                results = []
                begin = time.monotonic_ns()
                try:
                    for slot in range(width):
                        argv = ["rush-agent", f"{invocation}.{slot}"]
                        start = time.monotonic_ns()
                        pid = os.posix_spawn(binaries[i], argv, env, file_actions=actions)
                        pending[pid] = start
                    while pending:
                        pid, status, usage = os.wait4(-1, 0)
                        wall = (time.monotonic_ns() - pending.pop(pid)) / 1e6
                        if status != 0:
                            raise RuntimeError(f"benchmark process failed with wait status {status}")
                        results.append([(usage.ru_utime + usage.ru_stime) * 1000, wall])
                finally:
                    for pid in pending:
                        os.waitpid(pid, 0)
                # Throughput uses elapsed time per batch, not overlapping latencies.
                per_call = (time.monotonic_ns() - begin) / 1e6 / width
                if not warmup:
                    samples[i].extend(row + [per_call] for row in results)
    return samples


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--claude", type=Path, default=Path.home() / ".local/bin/claude")
    parser.add_argument("--verify", action="store_true", help="only check parity and routes")
    parser.add_argument("--fusion", action="store_true", help="measure whole and partial groups")
    parser.add_argument("--jobs", type=int, default=1, help="requests per concurrent batch")
    parser.add_argument("--samples", type=Path, help="write raw paired samples to a new file")
    args = parser.parse_args()
    if args.jobs < 1:
        parser.error("--jobs must be positive")
    if not args.claude.is_file():
        parser.error("pass --claude with a local Claude executable providing bfs and ugrep")
    original = Path.cwd()
    results = {}
    with tempfile.TemporaryDirectory(prefix="rush-bench-", dir="/private/tmp") as tmp:
        home = Path(tmp)
        work, snap, env = setup(home, args.claude.resolve())
        if args.fusion:
            fusion_inputs(work)
        cases = FUSION_CASES if args.fusion else CASES
        binaries = []
        for label, source in zip(("A", "B"), (args.baseline, args.candidate)):
            copy = home / label / "rush"
            copy.parent.mkdir()
            shutil.copyfile(source, copy)
            copy.chmod(0o700)
            binaries.append(copy)
            print(label, hashlib.sha256(copy.read_bytes()).hexdigest())
        dev = os.open(os.devnull, os.O_RDWR)
        actions = [(os.POSIX_SPAWN_DUP2, dev, i) for i in range(3)]
        try:
            os.chdir(work)
            for seed in (48623, 9786):
                rng = random.Random(seed)
                for label, cmd, snapshot, n in cases:
                    prefix = (f"source {snap} 2>/dev/null || true && "
                              "\\builtin setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL "
                              "2>/dev/null || true && ") if snapshot else ""
                    quoted = cmd.replace("'", "'\"'\"'")
                    inv = f"{prefix}eval '{quoted}' < /dev/null && pwd -P >| {home}/cwd"
                    routes = verify(home, env, binaries, inv, args.fusion)
                    if label not in results:
                        results[label] = [[], []]
                        print(label, *routes)
                    if not args.verify:
                        if args.jobs == 1:
                            samples = measure(binaries, env, inv, n, rng, actions)
                        else:
                            samples = measure_parallel(binaries, env, inv, n, rng, actions, args.jobs)
                        for rows, batch in zip(results[label], samples):
                            rows.extend(batch)
                if args.verify:
                    return
        finally:
            os.chdir(original)
            os.close(dev)
    print("workload build n cpu_ms wall_ms p95_wall_ms calls/s")
    for label, sides in results.items():
        for build, rows in zip(("A", "B"), sides):
            cpu, wall, *elapsed = zip(*rows)
            seconds = sum(elapsed[0] if elapsed else wall) / 1000
            p95 = sorted(wall)[math.ceil(len(wall) * 0.95) - 1]
            print(label, build, len(rows), f"{mean(cpu):.4f} {mean(wall):.4f} "
                  f"{p95:.4f} {len(rows)/seconds:.2f}")
    if args.samples:
        with args.samples.open("x") as handle:
            json.dump(results, handle)


if __name__ == "__main__":
    main()
