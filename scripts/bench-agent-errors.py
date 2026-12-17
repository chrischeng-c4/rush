#!/usr/bin/env python3
"""Compare Rush's original stderr and optional diagnostics, without starting an agent."""
import argparse
import json
import os
import random
import statistics
import tempfile
import time
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("rush", type=Path)
    parser.add_argument("--samples", type=Path, help="save samples in a new JSON file")
    parser.add_argument("--verify", action="store_true", help="run each case once")
    args = parser.parse_args()
    exe = args.rush.resolve()
    base = Path.cwd()
    results = {}
    with tempfile.TemporaryDirectory(dir="/private/tmp", prefix="rush-errors-") as work:
        path = Path(work)
        (path / 'bad.json').write_text('{bad\n')
        (path / 'cannot-execute').write_text('not executable\n')
        dev = os.open(os.devnull, os.O_RDWR)
        err, writer = os.pipe()
        try:
            os.chdir(work)
            os.set_blocking(err, False)
            actions = [(os.POSIX_SPAWN_DUP2, dev, 0), (os.POSIX_SPAWN_DUP2, dev, 1),
                       (os.POSIX_SPAWN_DUP2, writer, 2)]
            env = dict(PATH=f'{work}:/usr/bin:/bin', HOME=work, ZDOTDIR=work, PWD=work, TMPDIR=work,
                       LC_ALL='C', SHELL='/bin/zsh', RUSH_DAEMON_DIR=work + '/disabled')
            rng = random.Random(22216)
            print(exe)
            for name, command, status in [
                ('success', "true", 0),
                ('glob_no_match', "jq -r .name data/*.json", 1),
                ('command_not_found', "missing-tool-022", 127),
                ('permission_denied', "cannot-execute", 126),
                ('tool', "jq -r .name bad.json", 5),
            ]:
                invocation = "eval '" + command + "' < /dev/null && pwd -P >| " + work + '/cwd'
                cases = [env, dict(env, RUSH_AGENT_ERRORS='json')]
                samples = [[], []]
                actual = [None, None]
                for i in (range(1) if args.verify else range(-4, 96)):
                    order = rng.randrange(2)
                    for side in (order, 1 - order):
                        start = time.monotonic_ns()
                        pid = os.posix_spawn(exe, ['rush-agent', invocation], cases[side], file_actions=actions)
                        _, code, usage = os.wait4(pid, 0)
                        wall = (time.monotonic_ns() - start) / 1e6
                        cpu = (usage.ru_stime + usage.ru_utime) * 1000
                        if os.waitstatus_to_exitcode(code) != status:
                            raise RuntimeError(f"{name}: unexpected wait status {code}")
                        try:
                            msg = os.read(err, 4096)
                        except BlockingIOError:
                            msg = b""
                        if bool(status) != bool(msg):
                            raise RuntimeError(f"{name}: unexpected stderr length {len(msg)}")
                        if actual[side] is not None and msg != actual[side]:
                            raise RuntimeError(f"{name}: stderr changed between identical cases")
                        actual[side] = msg
                        if i >= 0:
                            samples[side].append([cpu, wall])
                if name in ('success', 'tool'):
                    if actual[0] != actual[1]:
                        raise RuntimeError(f"{name}: unowned diagnostic was changed")
                elif json.loads(actual[1])['error'] != name:
                    raise RuntimeError(f"{name}: unexpected diagnostic code")
                results[name] = dict(samples=samples, bytes=list(map(len, actual)))
                for which, rows in enumerate(samples):
                    c, w = map(statistics.mean, zip(*rows))
                    print(name, ['default', 'json'][which], len(rows), len(actual[which]), 'bytes',
                          round(c, 4), 'ms CPU', round(w, 4), 'ms wall', round(1000 / w, 2), 'calls/s', flush=True)
        finally:
            os.chdir(base)
            for fd in [dev, err, writer]:
                os.close(fd)
    if args.samples:
        with args.samples.open("x") as handle:
            json.dump(results, handle)


if __name__ == "__main__":
    main()
