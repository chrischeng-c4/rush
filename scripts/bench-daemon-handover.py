#!/usr/bin/env python3
"""Measures the handover between two `rush --daemon` versions (issue 352). macOS only.

    bench-daemon-handover.py handover SERVING NEW    time until NEW serves, and what is lost
    bench-daemon-handover.py stop SERVING NEW        the same when SIGTERM stops SERVING
    bench-daemon-handover.py order BINARY...         what is on disk when SIGTERM ends a daemon
    bench-daemon-handover.py compat OLD NEW          state.json of one version read by the other

Every daemon has its own temporary folder. The commands are `sleep` processes of this
script, `cargo` and `gh` are stand-ins, and the HTTP server is local.
"""

import fcntl
import http.server
import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time

ENV = {
    k: v
    for k, v in os.environ.items()
    if not k.startswith(("RUSH_", "HANGAR_", "RUSTERM_"))
}
ENV["SHELL"] = "/bin/zsh"
STARTED = []


class Api(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = b'{"from":"daemon"}'
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


def spawn(args, **kw):
    child = subprocess.Popen(args, stdin=subprocess.DEVNULL, **kw)
    STARTED.append(child)
    return child


def sleeper():
    return spawn(["/bin/sleep", "600"], stdout=subprocess.DEVNULL)


class Runtime:
    def __init__(self, api=None):
        # The path of a socket must be short.
        self.dir = tempfile.mkdtemp(prefix="rdb-", dir="/tmp")
        self.daemon = None
        self.env = dict(ENV)
        if api:
            self.env.update(RUSH_GH_API_BASE=api, NO_PROXY="127.0.0.1", no_proxy="127.0.0.1")

    def path(self, *names):
        return os.path.join(self.dir, *names)

    def rpc(self, **request):
        with socket.socket(socket.AF_UNIX) as s:
            s.settimeout(5)
            s.connect(self.path("rpc.sock"))
            s.sendall((json.dumps(request) + "\n").encode())
            data = b""
            while not data.endswith(b"\n"):
                part = s.recv(65536)
                if not part:
                    break
                data += part
        return json.loads(data)

    def status(self):
        return self.rpc(op="status")

    def start(self, binary, *args):
        self.daemon = spawn(
            [binary, "--daemon", "--dir", self.dir, "--state-dir", self.path("store"), *args],
            env=self.env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
        )
        end = time.monotonic() + 20
        while time.monotonic() < end:
            try:
                if self.status()["daemon_pid"] == self.daemon.pid:
                    return
            except (OSError, ValueError):
                pass
            if self.daemon.poll() is not None:
                break
            time.sleep(0.002)
        raise SystemExit(f"no daemon from {binary}: {self.daemon.stderr.read() if self.daemon.poll() is not None else 'no reply'}")

    def stop(self):
        if self.daemon and self.daemon.poll() is None:
            self.daemon.terminate()
            self.daemon.wait(10)

    def send(self, **event):
        """`False` when no daemon takes it."""
        with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as s:
            try:
                s.sendto(json.dumps(event).encode(), self.path("telem.sock"))
                return True
            except OSError:
                return False

    def begin(self, pid, exec_=False, sid="s1"):
        return self.send(ev="start", pid=pid, sid=sid, route="rush_ext", form="tool", exec=exec_)

    def end(self, pid):
        return self.send(ev="end", pid=pid, cpu_us=10)

    def wait(self, what, check):
        end = time.monotonic() + 10
        while True:
            status = self.status()
            if check(status):
                return status
            if time.monotonic() > end:
                raise SystemExit(f"no {what}: {status}")
            time.sleep(0.01)

    def remove(self):
        self.stop()
        shutil.rmtree(self.dir, ignore_errors=True)


def load_of():
    return "load %.1f %.1f %.1f" % os.getloadavg()


class Traffic:
    """Ten commands a second, each of 0.5 s."""

    def __init__(self, rt):
        self.rt, self.done = rt, threading.Event()
        self.sent = self.lost_starts = self.lost_ends = 0
        self.thread = threading.Thread(target=self.run)

    def run(self):
        open_ = []
        while not self.done.is_set() or open_:
            now = time.monotonic()
            while open_ and (open_[0][0] <= now or self.done.is_set()):
                _, child = open_.pop(0)
                if not self.rt.end(child.pid):
                    self.lost_ends += 1
                child.kill()
                child.wait()
            if not self.done.is_set():
                child = sleeper()
                self.sent += 1
                if not self.rt.begin(child.pid):
                    self.lost_starts += 1
                open_.append((now + 0.5, child))
            time.sleep(0.1)


class Requests:
    """One heavy command and one `gh` request after another, with their wall times."""

    def __init__(self, rt, client):
        self.rt, self.client, self.done = rt, client, threading.Event()
        self.bin = rt.path("stand-ins")
        os.mkdir(self.bin)
        # No `gh` here: rush leaves a request to one that it finds, and then no daemon is asked.
        with open(os.path.join(self.bin, "cargo"), "w") as f:
            f.write('#!/bin/sh\necho "held=$RUSH_GATE_HELD"\n')
        os.chmod(os.path.join(self.bin, "cargo"), 0o700)
        self.gate, self.http = [], []
        self.threads = [
            threading.Thread(target=self.run, args=("cargo build", self.gate)),
            threading.Thread(target=self.run, args=("gh api rate_limit", self.http)),
        ]

    def run(self, command, rows):
        env = dict(self.rt.env, RUSH_DAEMON_DIR=self.rt.dir, PATH=self.bin, GH_TOKEN="test", HOME=self.rt.dir)
        while not self.done.is_set():
            start = time.monotonic()
            out = subprocess.run(
                [self.client, "-c", command], env=env, stdin=subprocess.DEVNULL,
                capture_output=True, text=True, timeout=30,
            ).stdout.strip()
            rows.append((start, time.monotonic() - start, out))
            time.sleep(0.01)


def summary(rows, served, window):
    """The wall times of the requests that overlap `window`, and those before it."""
    before = sorted(took for start, took, _ in rows if start + took < window[0])
    if not any(served in out for start, took, out in rows if start + took < window[0]):
        raise SystemExit(f"no request before the switch was served: {served!r} is not measured")
    during = [(took, out) for start, took, out in rows if start <= window[1] and start + took >= window[0]]
    median = before[len(before) // 2] if before else 0
    return "median before %.0f ms; during the gap n=%d, longest %.0f ms, not served by a daemon %d" % (
        median * 1000,
        len(during),
        max((t for t, _ in during), default=0) * 1000,
        sum(1 for _, out in during if served not in out),
    )


def switch(serving, new, sigterm, runs=5):
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Api)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    api = "http://127.0.0.1:%d" % server.server_address[1]
    for run in range(1, runs + 1):
        rt = Runtime(api)
        try:
            rt.start(serving)
            programs = [sleeper() for _ in range(5)]
            for child in programs:
                rt.begin(child.pid, exec_=True, sid="long")
            traffic, requests = Traffic(rt), Requests(rt, new)
            traffic.thread.start()
            for thread in requests.threads:
                thread.start()
            time.sleep(2)
            old, ready = rt.daemon, time.monotonic()
            switched = True
            if sigterm:
                stop = time.monotonic()
                old.terminate()
                old.wait(10)
                rt.start(new)
            else:
                # A supervisor that asks every 0.2 s. Rusterm asks every 30 s.
                while not rt.rpc(op="prepare_upgrade", pid=old.pid).get("ok"):
                    if time.monotonic() - ready > 30:
                        switched = False
                        break
                    time.sleep(0.2)
                if switched:
                    stop = time.monotonic()
                    if not rt.rpc(op="shutdown_for_upgrade", pid=old.pid).get("ok"):
                        raise SystemExit("shutdown_for_upgrade was refused")
                    while os.path.exists(rt.path("daemon.pid")):
                        time.sleep(0.002)
                    rt.start(new, "--candidate")
                    rt.rpc(op="activate", pid=rt.daemon.pid)
            usable = time.monotonic()
            time.sleep(2)
            traffic.done.set()
            requests.done.set()
            traffic.thread.join()
            for thread in requests.threads:
                thread.join()
            if not switched:
                print(f"run {run}: not handed over within 30 s ({load_of()})")
                continue
            for child in programs:
                child.kill()
                child.wait()
            time.sleep(3)
            status = rt.status()
            counted = status["total_calls"]
            # Heavy commands and `gh` requests are commands too, with their own records.
            others = len(requests.gate) + len(requests.http)
            print(
                f"run {run}: new version serves {usable - ready:.3f} s after it was ready, "
                f"gap {(usable - stop) * 1000:.0f} ms ({load_of()})"
            )
            print(
                f"  telemetry of the script: {traffic.sent + len(programs)} commands, starts lost {traffic.lost_starts}, "
                f"ends lost {traffic.lost_ends}; with {others} client commands, not recorded "
                f"{traffic.sent + len(programs) + others - counted}; "
                f"active after all ended {status['active_commands']}"
            )
            print(f"  gate: {summary(requests.gate, 'held=1', (stop, usable))}")
            print(f"  http: {summary(requests.http, 'daemon', (stop, usable))}")
        finally:
            rt.remove()
    server.shutdown()


def lock_free(path):
    with open(path, "a") as f:
        try:
            fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
            return True
        except OSError:
            return False


def read(path):
    with open(path, "rb") as f:
        return f.read()


def order(binaries, runs=40):
    for binary in binaries:
        for running in (0, 20):
            bad = {"pid before state": 0, "daemon.lock before state": 0, "daemon.lock before state.lock": 0}
            for _ in range(runs):
                rt = Runtime()
                try:
                    rt.start(binary)
                    for child in [sleeper() for _ in range(running)]:
                        rt.begin(child.pid, exec_=True)
                    if running:
                        rt.wait("running", lambda s: s["active_commands"] == running)
                    # Delivered before the signal, so the last checkpoint has all of them.
                    for pid in range(900000, 900050):
                        rt.begin(pid)
                        rt.end(pid)
                    pid_file, lock = rt.path("daemon.pid"), rt.path("daemon.lock")
                    rt.daemon.send_signal(signal.SIGTERM)
                    end = time.monotonic() + 10
                    at_pid = None
                    while time.monotonic() < end:
                        if at_pid is None and not os.path.exists(pid_file):
                            at_pid = read(rt.path("store", "state.json"))
                        if lock_free(lock):
                            break
                    state_lock = lock_free(rt.path("store", "state.lock"))
                    at_lock = read(rt.path("store", "state.json"))
                    rt.daemon.wait(10)
                    final = read(rt.path("store", "state.json"))
                    complete = json.loads(final)["total_calls"] == 50
                    bad["pid before state"] += not (complete and (at_pid or at_lock) == final)
                    bad["daemon.lock before state"] += not (complete and at_lock == final)
                    bad["daemon.lock before state.lock"] += not state_lock
                finally:
                    rt.remove()
                    for child in STARTED:
                        if child.poll() is None:
                            child.kill()
                            child.wait()
                    STARTED.clear()
            print(f"{os.path.basename(binary)}, {running} running commands, {runs} runs, violations: {bad}")


def compat(old, new):
    for first, second in ((old, new), (new, old)):
        for how in ("SIGTERM", "shutdown_for_upgrade"):
            rt = Runtime()
            try:
                rt.start(first)
                rt.rpc(op="set_gate", limit=17)
                done, live = sleeper(), sleeper()
                rt.begin(done.pid)
                rt.end(done.pid)
                rt.wait("one call", lambda s: s["total_calls"] == 1)
                # An old daemon hands over only when no command runs.
                running = how == "SIGTERM" or first == new
                if running:
                    rt.begin(live.pid, exec_=True)
                    rt.wait("running", lambda s: s["active_commands"] == 1)
                state = rt.path("store", "state.json")
                if how == "SIGTERM":
                    rt.stop()
                    has_list = b'"running":' in read(state)
                    rt.start(second)
                else:
                    pid = rt.daemon.pid
                    end = time.monotonic() + 30
                    while not rt.rpc(op="prepare_upgrade", pid=pid).get("ok"):
                        assert time.monotonic() < end
                        time.sleep(0.2)
                    assert rt.rpc(op="shutdown_for_upgrade", pid=pid).get("ok")
                    rt.daemon.wait(10)
                    has_list = b'"running":' in read(state)
                    rt.start(second, "--candidate")
                    rt.rpc(op="activate", pid=rt.daemon.pid)
                status = rt.status()
                live.kill()
                live.wait()
                time.sleep(0.5)
                after = rt.status()
                print(
                    f"{os.path.basename(first)} -> {os.path.basename(second)} by {how}, "
                    f"{'one' if running else 'no'} running command, list in the file read {has_list}: started, "
                    f"calls {status['total_calls']}, gate_limit {status['gate_limit']}, state_ok {status['state_ok']}, "
                    f"active {status['active_commands']}, after the command ended: calls {after['total_calls']}, "
                    f"active {after['active_commands']}"
                )
            finally:
                rt.remove()


def main():
    command, args = (sys.argv[1], [os.path.abspath(a) for a in sys.argv[2:]]) if len(sys.argv) > 2 else (None, [])
    try:
        if command in ("handover", "stop") and len(args) == 2:
            switch(*args, sigterm=command == "stop")
        elif command == "order":
            order(args)
        elif command == "compat" and len(args) == 2:
            compat(*args)
        else:
            raise SystemExit(__doc__)
    finally:
        for child in STARTED:
            if child.poll() is None:
                child.kill()
                child.wait()


if __name__ == "__main__":
    main()
