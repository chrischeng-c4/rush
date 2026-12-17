"""Cross-check Rush shell entry points without an installed CLI on its PATH."""
import base64
from pathlib import Path
import shlex
import subprocess


class Routes:
    def __init__(self, home, rush):
        self.home = home
        self.rush = rush
        self.calls = self.failures = 0
        self.shim = home / "shim/zsh"
        self.shim.parent.mkdir()
        self.shim.symlink_to(rush)
        self.wrappers = home / "wrappers"
        self.sdk = home / "google-cloud-sdk/bin"
        self.wrappers.mkdir()
        self.sdk.mkdir(parents=True, exist_ok=True)
        self.snap = home / "shell-snapshots/snapshot-zsh-1-google.sh"
        self.aliases = self.snap.with_name("snapshot-zsh-2-google.sh")
        self.snap.parent.mkdir()
        header = "# Snapshot file\nunalias -a 2>/dev/null || true\nexport PATH='/usr/bin:/bin'\n"
        self.snap.write_text(header)
        for name in ("gcloud", "gsutil", "gws", "kubectl", "kustomize"):
            for root in (self.wrappers, self.sdk):
                marker = root / name
                marker.write_text("#!/bin/sh\necho intercepted\nexit 83\n")
                marker.chmod(0o700)
            header += f"alias -- {name}='{self.wrappers / name}'\n"
        self.aliases.write_text(header)

    def invocation(self, label, snapshot):
        quoted = "'" + label.replace("'", "'\\''") + "'"
        return (
            f"source {snapshot} 2>/dev/null || true && "
            "\\builtin setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL NO_BRACE_CCL "
            "NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES NO_EQUALS 2>/dev/null || true && "
            "{ \\builtin unalias -- 'which'; \\builtin unset -f -- 'which'; } >/dev/null 2>&1 || true && "
            "{ \\builtin unalias -- 'unsetenv'; \\builtin unset -f -- 'unsetenv'; } >/dev/null 2>&1 || true && "
            f"eval {quoted} < /dev/null && pwd -P >| {self.home / 'agent-cwd'}"
        )

    def check(self, args, env, expected):
        label = shlex.join(args)
        code, stdout, stderr = expected
        base = dict(env, PATH="/usr/bin:/bin", RUSH_SHIM_DIR=str(self.shim.parent), SHELL="/bin/zsh")
        sentinel = (83, b"intercepted\n", b"")

        def compare(route, command, want=expected, environ=base, redirect=False):
            result = subprocess.run(command, env=environ, cwd=self.home, capture_output=True, timeout=45)
            self.calls += 1
            actual = (result.returncode, result.stdout, result.stderr)
            if redirect and not result.stdout and not result.stderr:
                actual = (result.returncode, (self.home / "out").read_bytes(), (self.home / "err").read_bytes())
            if actual != want:
                self.failures += 1
                def summary(out):
                    return out[0], len(out[1]), len(out[2])
                print("ROUTE_FAIL", label, env["LC_ALL"], route, "exit/out/err", summary(want), summary(actual),
                      flush=True)

        compare("agent", [self.rush, "--agent-prefix", self.invocation(label, self.snap)])
        compare("shim", [self.shim, "-c", label])
        compare("pipefail", [self.rush, "-c", "set -o pipefail; " + label + " | cat"])
        for filename in ("out", "err"):
            (self.home / filename).write_bytes(b"not truncated\n")
        compare("redirect", [self.rush, "-c", label + " >out 2>err"], redirect=True)
        # Shell variables cannot represent NUL. Use a binary-safe pipeline
        # for cat, including in the expected result of the substitution.
        binary = args[:2] == ["gsutil", "cat"]
        content = base64.b64encode(stdout) if binary else stdout.rstrip(b"\n")
        inner = label + (" | base64" if binary else "")
        expression = 'set -o pipefail; value=$(' + inner + '); rc=$?; printf "%s" "$value"; exit "$rc"'
        compare("substitution", [self.rush, "-c", expression], (code, content, stderr))

        names = ("CLOUDSDK_CONFIG", "GOOGLE_WORKSPACE_CLI_CONFIG_DIR", "KUBECONFIG", "RUSH_DAEMON_DIR")
        restore = " ".join(f"{n}={shlex.quote(env[n])}" for n in names)
        temporary = dict(base, **{n: str(self.home / "absent") for n in names})
        compare("temporary", [self.rush, "-c", restore + " " + label], environ=temporary)
        compare("path", [self.rush, "-c", label], sentinel, dict(base, PATH=str(self.wrappers)))
        compare("external", [self.rush, "-c", label], sentinel, dict(base, PATH=str(self.sdk), RUSH_EXTERNAL="1"))
        compare("function", [self.rush, "-c", args[0] + "() { echo intercepted; return 83; }; " + label], sentinel)
        compare("alias", [self.rush, "--agent-prefix", self.invocation(label, self.aliases)], sentinel)

    def report(self):
        print(f"{self.calls} shell checks, {self.failures} route mismatches")
        return self.failures
