"""Compare two macOS release executables, counting both children and daemon CPU."""
import json
import os
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path


def wait(child):
    _, status, usage = os.wait4(child.pid, 0)
    child.returncode = os.waitstatus_to_exitcode(status)
    if child.returncode:
        raise RuntimeError(child.returncode)
    return usage.ru_utime + usage.ru_stime


def measure(exe, count):
    with tempfile.TemporaryDirectory(dir="/tmp") as root:
        env = dict(os.environ, RUSH_DAEMON_DIR=root, HANGAR_SESSION_ID="benchmark")
        daemon = subprocess.Popen([exe, "--daemon", "--dir", root], env=env)
        try:
            for _ in range(500):
                if Path(root, "stats.json").exists():
                    break
                time.sleep(.01)
            else:
                raise RuntimeError("Daemon startup timeout")
            cpu = 0
            latency = []
            for _ in range(count):
                start = time.monotonic()
                cpu += wait(subprocess.Popen([exe, "-c", "echo hello | wc -c"],
                                             env=env, stdout=subprocess.DEVNULL))
                latency.append(time.monotonic() - start)
        finally:
            daemon.terminate()
            server = wait(daemon)
        calls = json.loads(Path(root, "stats.json").read_text())["total_calls"]
        if calls != count:
            raise RuntimeError(f"Observed {calls} of {count} invocations")
        return [cpu, server, cpu + server, count/sum(latency),
                statistics.median(latency)*1000, sorted(latency)[int(.95*count)]*1000]


if __name__ == "__main__":
    old, new = sys.argv[1:3]
    n = int(sys.argv[3]) if len(sys.argv) > 3 else 1000
    results = {old: [], new: []}
    for exe in [old, new, new, old] * 2:
        row = measure(exe, n)
        results[exe].append(row)
        print(exe, row, flush=True)
    print("Medians: client_s daemon_s total_s calls/s p50_ms p95_ms")
    for exe, runs in results.items():
        print(exe, *map(statistics.median, zip(*runs)))
