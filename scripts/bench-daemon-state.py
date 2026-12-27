#!/usr/bin/env python3
"""Measure what `rush --daemon` costs to keep its state (macOS only).

    python3 scripts/bench-daemon-state.py OLD_RELEASE NEW_RELEASE

Each binary gets a temporary daemon with its own runtime and state folders, about
10,000 command forms and a full week of history. The script measures an idle
window and a window with telemetry, alternates the binaries, and then stops the
daemon it started with SIGTERM. It reads no other daemon and no user file.
"""

import argparse
import ctypes
import json
import os
from pathlib import Path
import random
import shutil
import signal
import socket
import subprocess
import tempfile
import time

libc = ctypes.CDLL(None, use_errno=True)


class Timebase(ctypes.Structure):
    _fields_ = [("numer", ctypes.c_uint32), ("denom", ctypes.c_uint32)]


timebase = Timebase()
libc.mach_timebase_info(ctypes.byref(timebase))


def usage(pid):
    """CPU seconds, logical bytes written, wakeups and context switches of `pid`."""
    info = (ctypes.c_uint64 * 128)()
    if libc.proc_pid_rusage(pid, 4, ctypes.byref(info)) != 0:  # RUSAGE_INFO_V4
        raise OSError(ctypes.get_errno(), "proc_pid_rusage")
    fields = info[2:]  # after the 16 bytes of the uuid
    task = (ctypes.c_int32 * 24)()
    if libc.proc_pidinfo(pid, 4, ctypes.c_uint64(0), ctypes.byref(task), ctypes.sizeof(task)) <= 0:
        raise OSError(ctypes.get_errno(), "proc_pidinfo")
    ticks = fields[0] + fields[1]
    return {
        "cpu": ticks * timebase.numer / timebase.denom / 1e9,
        "written": fields[27],
        "wakeups": fields[2] + fields[3],
        "switches": task[20],  # pti_csw, after 6 u64 and 8 i32 fields
    }


ROUTES = ["rush_ext", "rush_inproc", "fallback_zsh", "rush_daemon", "blocked"]
REASONS = ["unsupported syntax", "a function of the snapshot", "heredoc", "process substitution"]


def form_name(i):
    return f"tool{i % 97} --option-{i % 13} <path> | filter{i} -n <num>"


def seed(state, forms):
    """A schema 1 checkpoint with `forms` forms and one week of minutes."""
    rows = [
        {
            "form": form_name(i),
            "count": 1 + (forms - i) // 200,
            "route": ROUTES[i % len(ROUTES)],
            "total_cpu_us": 12_000 + i,
            "total_wall_us": 340_000 + i,
            "max_wall_us": 210_000 + i,
        }
        for i in range(forms)
    ]
    total = sum(r["count"] for r in rows)
    checkpoint = {k: 0 for k in (
        "total_cpu_us", "total_wall_us", "estimated_saved_cpu_us", "total_gate_wait_us",
        "rush_daemon_calls", "rush_inproc_calls", "blocked_calls", "fallback_zsh_calls",
        "fallback_sh_calls", "fallback_bash_calls")}
    checkpoint.update(
        schema=1, gate_limit=8, total_calls=total, rush_ext_calls=total,
        top_forms=rows, top_fallbacks=[{"reason": r, "count": 100} for r in REASONS])
    (state / "history").mkdir(mode=0o700, parents=True)
    (state / "state.json").write_text(json.dumps(checkpoint, separators=(",", ":")))
    os.chmod(state / "state.json", 0o600)
    lane = {
        "rush_inproc": 40, "rush_daemon": 3, "rush_ext": 120, "blocked": 1, "fallback_zsh": 9,
        "fallback_bash": 0, "fallback_sh": 0, "cpu_us": 1_234_567, "wall_us": 9_876_543,
        "gate_wait_us": 0, "calls": 173, "m1": 94.8, "m2": 24.9, "fallbacks": 9,
        "reasons": {r: 2 for r in REASONS},
    }
    now = int(time.time()) // 60
    days = {}
    for minute in range(now - 10079, now):
        line = {"minute": minute, "lanes": [["client-build", "daemon-build", lane]]}
        name = time.strftime("%Y-%m-%d.jsonl", time.gmtime(minute * 60))
        days.setdefault(name, []).append(json.dumps(line, separators=(",", ":")) + "\n")
    for name, lines in days.items():
        (state / "history" / name).write_text("".join(lines))
    return total


def rpc(run, request):
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(10)
        client.connect(str(run / "rpc.sock"))
        client.sendall((json.dumps(request) + "\n").encode())
        reply = b""
        while not reply.endswith(b"\n"):
            part = client.recv(65536)
            if not part:
                break
            reply += part
    return json.loads(reply)


def window(pid, seconds, each=None, interval=None):
    before, start = usage(pid), time.monotonic()
    sent = 0
    while (left := start + seconds - time.monotonic()) > 0:
        if each is None:
            time.sleep(left)
        else:
            each(sent)
            sent += 1
            time.sleep(max(0.0, min(start + sent * interval - time.monotonic(), left)))
    after, spent = usage(pid), time.monotonic() - start
    return {
        "seconds": round(spent, 1),
        "calls": sent,
        "cpu_percent": 100 * (after["cpu"] - before["cpu"]) / spent,
        "kb_per_s": (after["written"] - before["written"]) / 1000 / spent,
        "wakeups_per_s": (after["wakeups"] - before["wakeups"]) / spent,
        "switches_per_s": (after["switches"] - before["switches"]) / spent,
    }


def measure(binary, args):
    root = Path(tempfile.mkdtemp(prefix="rbs-", dir="/tmp"))
    run, state = root / "run", root / "state"
    run.mkdir(mode=0o700)
    state.mkdir(mode=0o700)
    seeded = seed(state, args.forms)
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(("RUSH_", "HANGAR_", "RUSTERM_"))}
    env["RUSH_DAEMON_DIR"] = str(run)
    daemon = subprocess.Popen(
        [binary, "--daemon", "--dir", str(run), "--state-dir", str(state)],
        env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL)
    try:
        for _ in range(500):
            if (run / "stats.json").exists():
                break
            time.sleep(0.02)
        rpc(run, {"op": "status"})
        time.sleep(args.settle)
        idle = window(daemon.pid, args.idle)
        random.seed(351)
        telemetry = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
        telemetry.connect(str(run / "telem.sock"))

        def command(n):
            # A pid that no process has: the daemon keeps it only until `end`.
            pid = 1_000_000 + n
            # Mostly known forms, sometimes a new one.
            form = form_name(args.forms + n) if n % 20 == 0 else form_name(random.randrange(args.forms))
            route = ROUTES[n % len(ROUTES)]
            start = {"ev": "start", "pid": pid, "sid": str(n % 40), "route": route, "form": form,
                     "reason": REASONS[n % len(REASONS)], "build": "bench"}
            telemetry.send(json.dumps(start).encode())
            telemetry.send(json.dumps({"ev": "end", "pid": pid, "cpu_us": 900}).encode())

        load = window(daemon.pid, args.load, command, 1 / args.rate)
        time.sleep(3)
        expected = seeded + load["calls"]
        live = rpc(run, {"op": "status"})["total_calls"]
        sizes = {name: (folder / name).stat().st_size for folder, name in
                 ((state, "state.json"), (run, "stats.json"))}
        daemon.send_signal(signal.SIGTERM)
        daemon.wait(timeout=30)
        saved = json.loads((state / "state.json").read_text())
        forms = sum(r["count"] for r in saved["top_forms"])
        return {
            "load_average": round(os.getloadavg()[0], 1),
            "idle": idle,
            "load": load,
            "bytes": sizes,
            "forms": len(saved["top_forms"]),
            "calls_expected_live_saved_in_forms": [expected, live, saved["total_calls"], forms],
        }
    finally:
        if daemon.poll() is None:
            daemon.kill()
            daemon.wait()
        shutil.rmtree(root)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("old")
    parser.add_argument("new", nargs="?")
    parser.add_argument("--forms", type=int, default=10_500)
    parser.add_argument("--rate", type=float, default=5, help="commands per second")
    parser.add_argument("--settle", type=float, default=5)
    parser.add_argument("--idle", type=float, default=60)
    parser.add_argument("--load", type=float, default=180)
    parser.add_argument("--rounds", type=int, default=2)
    args = parser.parse_args()
    binaries = [("old", args.old)] + ([("new", args.new)] if args.new else [])
    for n in range(args.rounds):
        for name, path in binaries if n % 2 == 0 else binaries[::-1]:
            result = measure(os.path.abspath(path), args)
            print(json.dumps({"binary": name, "round": n + 1, **result}), flush=True)


if __name__ == "__main__":
    main()
