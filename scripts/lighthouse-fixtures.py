#!/usr/bin/env python3
"""Fixtures of the native `lighthouse` (issue #169): record, verify and compare.

`verify` and `compare` need neither Node nor Chrome. `record` and `e2e` need the
official Lighthouse (LIGHTHOUSE) and Chrome (CHROME_PATH) at the pinned versions.
`serve` gives the pages to the tests of `lighthouse <url>`.
See tests/fixtures/lighthouse/README.md.
"""

import argparse
import contextlib
import fcntl
import getpass
import gzip
import http.server
import json
import os
import pty
import re
import shlex
import shutil
import signal
import socket
import socketserver
import statistics
import struct
import subprocess
import sys
import tempfile
import termios
import threading
import time
import zlib
from pathlib import Path

LIGHTHOUSE_VERSION = "13.9.1"
CHROME_VERSION = "159.0.8154.110"
DEFAULT_CHROME = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
FIXTURES = Path(__file__).resolve().parent.parent / "tests/fixtures/lighthouse"
PAGES = FIXTURES / "pages"
PORT = 8317
OWNERS = {f"#{n}" for n in range(170, 184)}
# Sizes of the official lists. A shorter inventory means that the extraction broke.
INVENTORY_SIZE = {"flag": 55, "audit": 167, "artifact": 41}
HEADLESS = "--chrome-flags=--headless"

# name -> path, extra flags
SCENARIOS = {
    "full": ("/full.html", []),
    "devtools": ("/full.html", ["--throttling-method=devtools", "--preset=desktop"]),
    "good": ("/good.html", []),
    "redirect": ("/redirect", []),
    "notfound": ("/missing", []),
    "insecure": (
        "/insecure.html",
        ['--chrome-flags=--host-resolver-rules="MAP insecure.test 127.0.0.1"'],
    ),
}


class Failure(Exception):
    pass


# --- the headless guard -----------------------------------------------------


def starts_chrome(args):
    def has(*names):
        return any(a == n or a.startswith(n + "=") for a in args for n in names)

    if has("--help", "--version", "--list-all-audits", "--list-locales", "--list-trace-categories"):
        return False
    return has("-G", "--gather-mode") or not has("-A", "--audit-mode")


def check_argv(argv):
    """Fails unless a command that can start Chrome starts it headless."""
    if not starts_chrome(argv):
        return
    for arg in argv:
        if not arg.startswith("--chrome-flags="):
            continue
        value = arg.split("=", 1)[1].strip()
        if len(value) > 1 and value[0] == value[-1] and value[0] in "'\"":
            value = value[1:-1]
        if any(f == "--headless" or f.startswith("--headless=") for f in shlex.split(value)):
            return
    raise Failure(f"refusing to start Chrome without {HEADLESS}: {argv}")


def run(argv, cwd, env, timeout=180):
    """The only way this script starts Lighthouse or the candidate."""
    check_argv(argv)
    proc = subprocess.Popen(
        argv,
        cwd=cwd,
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        start_new_session=True,
    )
    try:
        out, err = proc.communicate(timeout=timeout)
    except BaseException:
        # SIGINT lets Lighthouse stop its Chrome; then end our own process group.
        with contextlib.suppress(ProcessLookupError):
            os.killpg(proc.pid, signal.SIGINT)
        try:
            proc.communicate(timeout=10)
        except subprocess.TimeoutExpired:
            os.killpg(proc.pid, signal.SIGKILL)
        raise
    return proc.returncode, out.decode(), err.decode()


# --- the tools --------------------------------------------------------------


def environment(home, chrome):
    env = {k: os.environ[k] for k in ("PATH", "LANG") if k in os.environ}
    # A temporary HOME keeps ~/.config/configstore of the user out of the run.
    env.update(HOME=str(home), CHROME_PATH=chrome, TZ="UTC", LC_ALL="en_US.UTF-8")
    return env


def version_of(argv, env):
    out = subprocess.run(argv, env=env, capture_output=True, text=True, timeout=60)
    found = re.search(r"\d+(\.\d+)+", out.stdout)
    return found.group(0) if found else "none"


def tools(home):
    lighthouse = os.environ.get("LIGHTHOUSE") or shutil.which("lighthouse")
    if not lighthouse:
        raise Failure("set LIGHTHOUSE to the official lighthouse")
    chrome = os.environ.get("CHROME_PATH") or DEFAULT_CHROME
    env = environment(home, chrome)
    for name, path, want in (
        ("Lighthouse", lighthouse, LIGHTHOUSE_VERSION),
        ("Chrome", chrome, CHROME_VERSION),
    ):
        got = version_of([path, "--version"], env)
        if got != want:
            raise Failure(f"{name} must be {want}, but {path} is {got}")
    return str(Path(lighthouse).absolute()), env


# --- the pages --------------------------------------------------------------


def large_png():
    """A smooth 800x600 gradient, stored without compression: many bytes to load,
    small screenshots. Made at run time, so the repo holds no binary page."""

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    rows = b"".join(
        b"\0" + bytes(v for x in range(800) for v in (x * 255 // 799, y * 255 // 599, 128))
        for y in range(600)
    )
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", 800, 600, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(rows, 0))
        + chunk(b"IEND", b"")
    )


def generated():
    """Unminified script and style that the page never uses."""
    script = "".join(
        f"// Unused helper number {i}, kept long so that minification would save bytes.\n"
        f"function unusedHelper{i}(firstArgument, secondArgument) {{\n"
        f"    const theSumOfBothArguments = firstArgument + secondArgument;\n"
        f"    return theSumOfBothArguments * {i};\n"
        f"}}\n\n"
        for i in range(150)
    )
    style = "".join(
        f"/* Unused rule number {i}. */\n.unused-class-{i} {{\n    margin-left: {i}px;\n}}\n\n"
        for i in range(120)
    )
    return {
        "/unused.js": ("text/javascript", script.encode()),
        "/unused.css": ("text/css", style.encode()),
        "/large.png": ("image/png", large_png()),
    }


LINKS = [
    ("Link", '</first>; rel=canonical, <style.css>; rel="preload stylesheet"; as=style'),
    ("Link", '<https://example.com/fr>; REL=alternate; hreflang="fr"; title*=UTF-8\'en\'a%20b'),
    ("Link", "<no end"),
    ("Link", "no start"),
]


# The default font is not the same on all machines, and with it where the elements are.
FONT = b"<style>* { font: 16px/20px Arial !important; text-size-adjust: none; }</style>"


class Pages(http.server.BaseHTTPRequestHandler):
    server_version = "fixture"
    sys_version = ""
    protocol_version = "HTTP/1.1"
    types = {
        ".html": "text/html; charset=utf-8",
        ".xhtml": "application/xhtml+xml",
        ".css": "text/css",
        ".js": "text/javascript",
        ".txt": "text/plain",
    }

    def date_time_string(self, timestamp=None):
        return "Thu, 01 Jan 2026 00:00:00 GMT"

    def log_message(self, *args):
        pass

    def send(self, status, kind=None, body=b"", headers=()):
        if self.server.has_font and kind in (self.types[".html"], self.types[".xhtml"]):
            body = body.replace(b"<head>", b"<head>" + FONT, 1)
        self.send_response(status)
        if kind:
            self.send_header("Content-Type", kind)
        for name, value in headers:
            self.send_header(name, value)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    def do_GET(self):
        path = self.path.split("?")[0]
        if path == "/redirect":
            return self.send(302, headers=[("Location", "/good.html")])
        if path == "/favicon.ico":
            return self.send(204)
        if path == "/limited":
            return self.send(429, self.types[".html"], b"<h1>Too many requests</h1>")
        if path == "/slow.txt":
            time.sleep(1.2)
            return self.send(200, "text/plain", b"late")
        if path == "/late.png":
            time.sleep(4)
            path = "/large.png"
        if path == "/never.png":
            # The browser gives up first.
            time.sleep(30)
            return self.close_connection
        if path == "/links.html":
            body = (PAGES / "links.html").read_text().replace("PORT", str(self.server.server_port))
            robots = self.headers.get("X-Fixture")
            headers = LINKS + ([("X-Robots-Tag", robots)] if robots else [])
            return self.send(200, self.types[".html"], body.encode(), headers)
        if path in self.server.generated:
            return self.send(200, *self.server.generated[path])
        name = path.lstrip("/")
        files = {p.name: p for p in PAGES.iterdir() if p.name != "missing.html"}
        if name in files:
            # Such a page stays out of the back and forward cache.
            headers = [("Cache-Control", "no-store")] if name == "gatherers.html" else []
            kind = self.types[files[name].suffix]
            return self.send(200, kind, files[name].read_bytes(), headers)
        self.send(404, self.types[".html"], (PAGES / "missing.html").read_bytes())

    do_HEAD = do_GET


class Server(http.server.ThreadingHTTPServer):
    def server_bind(self):
        # Not that of HTTPServer: it looks up the name of the address, which takes about
        # 35 seconds on the macOS machines of CI.
        socketserver.TCPServer.server_bind(self)
        self.server_name, self.server_port = self.server_address[:2]


@contextlib.contextmanager
def serve(port, has_font=False):
    server = Server(("127.0.0.1", port), Pages)
    server.generated = generated()
    server.has_font = has_font
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield server.server_address[1]
    finally:
        server.shutdown()
        server.server_close()


def url_of(scenario, port):
    host = "insecure.test" if scenario == "insecure" else "127.0.0.1"
    return f"http://{host}:{port}{SCENARIOS[scenario][0]}"


# --- record -----------------------------------------------------------------


def write_gz(path, data):
    path.write_bytes(gzip.compress(data, 9, mtime=0))


def read_json(path):
    path = Path(path)
    data = path.read_bytes()
    if path.suffix == ".gz":
        data = gzip.decompress(data)
    return json.loads(data)


def scrub(data, lighthouse):
    """Replaces the two local paths that Lighthouse writes into its files: the temporary
    profile (in the trace) and its own install directory (in error stacks)."""
    package = str(Path(lighthouse).resolve().parent.parent)
    data = data.replace(f"file://{package}".encode(), b"lighthouse:")
    data = data.replace(package.encode(), b"lighthouse:")
    return re.sub(
        rb"(--user-data-dir=)[^ \"]*/(lighthouse\.XXXXXXX)\.\w+", rb"\1\2", data
    )


def on_terminal(argv, cwd, env, columns):
    """The output of a command on a terminal of `columns` columns."""
    check_argv(argv)
    leader, follower = pty.openpty()
    fcntl.ioctl(follower, termios.TIOCSWINSZ, struct.pack("HHHH", 50, columns, 0, 0))
    proc = subprocess.Popen(argv, cwd=cwd, env=env, stdin=follower, stdout=follower, stderr=follower)
    os.close(follower)
    out = b""
    while True:
        try:
            chunk = os.read(leader, 65536)
        except OSError:
            break
        if not chunk:
            break
        out += chunk
    os.close(leader)
    if proc.wait(timeout=60) != 0:
        raise Failure(f"{argv} exited {proc.returncode}")
    return out.decode().replace("\r\n", "\n")


def record_cli(lighthouse, env, work, out):
    out.mkdir(parents=True)
    (out / "help.txt").write_text(on_terminal([lighthouse, "--help"], work, env, 80))
    for flag, name in (
        ("--version", "version.txt"),
        ("--list-all-audits", "list-all-audits.json"),
        ("--list-locales", "list-locales.txt"),
        ("--list-trace-categories", "list-trace-categories.txt"),
    ):
        code, stdout, stderr = run([lighthouse, flag], work, env)
        if code != 0:
            raise Failure(f"{flag} exited {code}: {stderr}")
        (out / name).write_text(stdout)
    errors = []
    for args in ([HEADLESS], ["http://127.0.0.1:1/", "--output=xml", HEADLESS]):
        code, stdout, stderr = run([lighthouse, *args], work, env)
        errors.append({"args": args, "status": code, "stdout": stdout, "stderr": stderr})
    (out / "errors.json").write_text(json.dumps(errors, indent=1) + "\n")


def record_run(name, lighthouse, env, work, port, out):
    out.mkdir(parents=True)
    url = url_of(name, port)
    # Relative paths only: Lighthouse copies them into the artifacts and the report.
    flags = [HEADLESS, *SCENARIOS[name][1], "--no-enable-error-reporting", "--quiet"]
    gather_status, _, stderr = run([lighthouse, url, "-G=artifacts", *flags], work, env)
    if not (work / "artifacts/artifacts.json").is_file():
        raise Failure(f"{name}: no artifacts: {stderr}")
    outputs = ["--output=json"]
    if name == "full":
        outputs += ["--output=csv", "--output=html"]
    audit = [lighthouse, url, "-A=artifacts", *flags, *outputs, "--output-path=out"]
    if len(outputs) == 1:
        audit[-1] = "--output-path=out.report.json"
    status, _, stderr = run(audit, work, env)
    report = work / "out.report.json"
    if not report.is_file():
        raise Failure(f"{name}: no report: {stderr}")

    # The same artifacts must give the same result, or layer A cannot compare them.
    first = read_json(report)
    run(audit, work, env)
    differences = compare_reports(first, read_json(report))
    if differences:
        raise Failure(f"{name}: two audits of one gathering differ: {differences[:5]}")

    (out / "artifacts").mkdir()
    for path in sorted((work / "artifacts").iterdir()):
        # -A leaves its own copy of the report there; the report is stored once.
        if path.name != "lhr.report.json":
            write_gz(out / "artifacts" / (path.name + ".gz"), scrub(path.read_bytes(), lighthouse))
    write_gz(out / "report.json.gz", scrub(report.read_bytes(), lighthouse))
    if name == "full":
        write_gz(out / "report.csv.gz", scrub((work / "out.report.csv").read_bytes(), lighthouse))
        write_gz(out / "report.html.gz", scrub((work / "out.report.html").read_bytes(), lighthouse))
    about = {
        "url": url,
        "flags": flags,
        "gatherStatus": gather_status,
        "status": status,
        "stderr": stderr,
    }
    (out / "run.json").write_text(json.dumps(about, indent=1) + "\n")


def flags_of(help_text):
    """The flags that `--help` defines. Its examples and descriptions, which also start
    lines with `--` in the 80-column output, are not definitions."""
    definitions = help_text.split("\nExamples:")[0]
    flags = set(re.findall(r"^(?: {6}|  -\w, )--([\w.-]+)", definitions, re.M))
    # The parts of --screenEmulation are named only in its description.
    return flags | set(re.findall(r"--(screenEmulation\.\w+)", definitions))


def inventory(lighthouse, env, work, runs):
    code, help_text, stderr = run([lighthouse, "--help"], work, env)
    if code != 0:
        raise Failure(f"--help exited {code}: {stderr}")
    flags = flags_of(help_text)
    code, listed, stderr = run([lighthouse, "--list-all-audits"], work, env)
    if code != 0:
        raise Failure(f"--list-all-audits exited {code}: {stderr}")
    package = Path(lighthouse).resolve().parent.parent
    config = (package / "core/config/default-config.js").read_text()
    artifacts = set(re.findall(r"\{id: '(\w+)', gatherer:", config))
    for path in runs.glob("*/artifacts/artifacts.json.gz"):
        artifacts |= set(read_json(path))
    return {
        "flag": sorted(flags),
        "audit": sorted(json.loads(listed)["audits"]),
        "artifact": sorted(artifacts),
    }


def record(out):
    with tempfile.TemporaryDirectory(prefix="lighthouse-record.") as temp:
        temp = Path(temp)
        (temp / "home").mkdir()
        lighthouse, env = tools(temp / "home")
        stage = temp / "official"
        with serve(PORT) as port:
            for name in SCENARIOS:
                work = temp / name
                work.mkdir()
                record_run(name, lighthouse, env, work, port, stage / "runs" / name)
                print(f"recorded {name}", flush=True)
            record_cli(lighthouse, env, temp, stage / "cli")
        items = inventory(lighthouse, env, temp, stage / "runs")
        (stage / "inventory.json").write_text(json.dumps(items, indent=1) + "\n")
        check_privacy([stage], local_names=True)
        versions = {"lighthouse": LIGHTHOUSE_VERSION, "chrome": CHROME_VERSION}
        (stage / "versions.json").write_text(json.dumps(versions, indent=1) + "\n")
        if out.exists():
            shutil.rmtree(out)
        shutil.copytree(stage, out)


# Runs whose artifacts only are kept: pages for what the runs above do not show.
GATHERER_RUNS = {"gatherers": "/gatherers.html", "clobber": "/clobber.html"}


# An audit of official Lighthouse that is not in its default configuration. Without it,
# nothing reads `IFrameElements`, and it is not gathered.
# An audit that is in no category is left out, so it gets one.
GATHERER_CONFIG = {
    "extends": "lighthouse:default",
    "audits": ["oopif-iframe-test-audit"],
    "categories": {
        "frames": {"title": "Frames", "auditRefs": [{"id": "oopif-iframe-test-audit", "weight": 0}]}
    },
}


def record_gatherers(out, names):
    """The artifacts of official Lighthouse for the pages of GATHERER_RUNS."""
    with tempfile.TemporaryDirectory(prefix="lighthouse-record.") as temp:
        temp = Path(temp)
        (temp / "home").mkdir()
        lighthouse, env = tools(temp / "home")
        with serve(PORT) as port:
            for name in names:
                work = temp / name
                work.mkdir()
                url = f"http://127.0.0.1:{port}{GATHERER_RUNS[name]}"
                flags = [HEADLESS, "--no-enable-error-reporting", "--quiet"]
                (work / "config.json").write_text(json.dumps(GATHERER_CONFIG))
                config = "--config-path=config.json"
                argv = [lighthouse, url, "-G=artifacts", config, *flags]
                status, _, stderr = run(argv, work, env)
                if not (work / "artifacts/artifacts.json").is_file():
                    raise Failure(f"{name}: no artifacts: {stderr}")
                stage = temp / "official" / name
                (stage / "artifacts").mkdir(parents=True)
                data = scrub((work / "artifacts/artifacts.json").read_bytes(), lighthouse)
                write_gz(stage / "artifacts/artifacts.json.gz", data)
                about = {"url": url, "flags": flags, "gatherStatus": status}
                (stage / "run.json").write_text(json.dumps(about, indent=1) + "\n")
                check_privacy([stage], local_names=True)
                if (out / name).exists():
                    shutil.rmtree(out / name)
                shutil.copytree(stage, out / name)
                print(f"recorded {name}", flush=True)


# --- the artifacts that need no trace ---------------------------------------


# What `compare-artifacts` compares.
ARTIFACTS = [
    "AnchorElements", "BFCacheFailures", "CSSUsage", "ConsoleMessages", "Doctype",
    "GatherContext", "HostDPR", "HostFormFactor", "HostProduct", "HostUserAgent",
    "IFrameElements", "ImageElements", "Inputs", "InspectorIssues", "JsUsage",
    "LighthouseRunWarnings", "LinkElements", "MainDocumentContent", "MetaElements",
    "NetworkUserAgent", "PageLoadError", "RobotsTxt", "Stacks", "Stylesheets", "URL",
    "ViewportDimensions",
]
# What it cannot compare, and why.
NOT_COMPARED = {
    "BenchmarkIndex": "the speed of the machine",
    "DevtoolsLog": "events; the reports of the navigations are made from them",
    "FullPageScreenshot": "a picture; the reports of the navigations compare it",
    "Timing": "times",
    "fetchTime": "a time",
    "settings": "layer A compares them",
}
# Numbers that Chrome gives to things of one run.
IDS = {
    "lhId", "scriptId", "styleSheetId", "requestId", "frameId", "loaderId", "executionContextId",
    "backendNodeId", "nodeId", "violatingNodeId", "frontendNodeId", "ownerNode", "timestamp", "parentId",
    "issueId", "uniqueId",
}
PLACES = {"top", "bottom", "left", "right", "width", "height", "x", "y"}


def settled(name, value, port, major):
    """An artifact without what depends on the run, the machine and the version of Chrome."""
    text = json.dumps(value, ensure_ascii=False).replace(f":{port}", f":{PORT}")
    # Another version than that of the browser of the run is a difference.
    text = re.sub(rf"Chrome/{major}\.[\d.]+", "Chrome/N", text)
    value = json.loads(text)
    if name == "JsUsage":
        value = {
            key: {**script, "isUnderItsId": key == script.get("scriptId")}
            if isinstance(script, dict) and "url" in script
            else script
            for key, script in value.items()
        }

    def strip(item):
        if isinstance(item, dict):
            # An id must be there, whatever it is.
            return {k: "an id" if k in IDS else strip(v) for k, v in item.items()}
        if isinstance(item, list):
            return [strip(v) for v in item]
        return item

    def ordered(items):
        return sorted(items, key=lambda item: json.dumps(item, sort_keys=True))

    value = strip(value)
    # An error has a stack of JavaScript.
    if isinstance(value, dict) and "sentinel" in value:
        value.pop("stack", None)
    elif name == "JsUsage":
        # Official Lighthouse also measures the programs of Puppeteer.
        value = ordered(v for v in value.values() if not v["url"].startswith("pptr:"))
    elif name in ("CSSUsage", "ConsoleMessages", "Stylesheets"):
        # Chrome gives these in an order that changes from run to run.
        value = ordered(value)
    elif name == "InspectorIssues":
        value = {kind: ordered(items) for kind, items in sorted(value.items())}
    return value


def compare_artifacts(expected, actual, port=PORT):
    """Every difference between the artifacts of two runs."""
    out = []
    majors = [
        re.search(r"Chrome/(\d+)", run.get("HostProduct", ""))[1] for run in (expected, actual)
    ]

    def walk(path, a, b):
        key = path.rsplit(".", 1)[-1]
        numbers = all(type(v) in (int, float) for v in (a, b))
        if numbers and key in PLACES:
            if abs(a - b) > 2:
                out.append(f"{path}: {a} != {b}")
        elif isinstance(a, dict) and isinstance(b, dict):
            if a.keys() != b.keys():
                out.append(f"{path}: keys {sorted(a)} != {sorted(b)}")
            for name in a.keys() & b.keys():
                walk(f"{path}.{name}", a[name], b[name])
        elif isinstance(a, list) and isinstance(b, list):
            if len(a) != len(b):
                out.append(f"{path}: length {len(a)} != {len(b)}")
            for at, (one, other) in enumerate(zip(a, b)):
                walk(f"{path}.{at}", one, other)
        elif a != b:
            out.append(f"{path}: {a!r:.200} != {b!r:.200}")

    for name in ARTIFACTS:
        if name not in expected:
            continue
        if name not in actual:
            out.append(f"{name}: missing")
            continue
        a, b = expected[name], actual[name]
        if name == "LighthouseRunWarnings":
            a, b = ([w for w in x if w.get("i18nId") not in OF_THE_MACHINE] for x in (a, b))
        walk(name, settled(name, a, PORT, majors[0]), settled(name, b, port, majors[1]))
    return sorted(out)


# --- verify -----------------------------------------------------------------


def check_coverage(root):
    items = read_json(root / "official/inventory.json")
    for kind, size in INVENTORY_SIZE.items():
        if len(set(items.get(kind, []))) != size:
            raise Failure(f"inventory: {len(items.get(kind, []))} {kind}s, expected {size}")
    cli = root / "official/cli"
    listed = {
        "flag": ("help.txt", flags_of((cli / "help.txt").read_text())),
        "audit": ("list-all-audits.json", set(read_json(cli / "list-all-audits.json")["audits"])),
    }
    problems = []
    for kind, (file, names) in listed.items():
        problems += [f"{file}: {kind} {n} is not in the inventory" for n in names - set(items[kind])]
        problems += [f"{file}: no {kind} {n}" for n in set(items[kind]) - names]
    seen = set()
    for number, line in enumerate((root / "coverage.tsv").read_text().splitlines(), 1):
        if not line or line.startswith("#"):
            continue
        fields = line.split("\t")
        if len(fields) < 2:
            problems.append(f"line {number}: unknown format")
            continue
        kind, name = fields[0], fields[1]
        owner = fields[2] if len(fields) == 3 else ""
        if name not in items.get(kind, []):
            problems.append(f"unknown {kind} {name}")
        if (kind, name) in seen:
            problems.append(f"{kind} {name} is listed twice")
        if owner not in OWNERS:
            problems.append(f"{kind} {name} has no owner among #170 to #183")
        seen.add((kind, name))
    for kind in INVENTORY_SIZE:
        problems += [f"{kind} {n} is missing" for n in items[kind] if (kind, n) not in seen]

    # What the recorded results name must be in the table too.
    audits = {name.rsplit("/", 1)[-1] for kind, name in seen if kind == "audit"}
    for path in sorted(root.glob("official/runs/*/report.json.gz")):
        problems += [f"audit {a} is missing" for a in read_json(path)["audits"] if a not in audits]
    for path in sorted(root.glob("official/runs/*/artifacts/artifacts.json.gz")):
        problems += [
            f"artifact {a} is missing" for a in read_json(path) if ("artifact", a) not in seen
        ]
    if problems:
        raise Failure("coverage:\n  " + "\n  ".join(sorted(set(problems))))


# Local paths, email addresses and the usual shapes of secrets.
PRIVATE = [
    r"/Users/",
    r"/home/\w",
    r"/private/(var|tmp)",
    r"/var/folders",
    r"file:///",
    r"[\w.+-]+@[\w-]+(\.[\w-]+)*\.[A-Za-z]{2,}\b",
    r"\bgh[pousr]_[A-Za-z0-9]{36}",
    r"\bgithub_pat_\w{50}",
    r"\bAKIA[0-9A-Z]{16}\b",
    r"\bAIza[\w-]{35}\b",
    r"\bsk-(ant-)?[A-Za-z0-9_-]{32}",
    r"\bxox[abprs]-\d{6}",
    r"\beyJ[\w-]{10,}\.eyJ[\w-]{10,}\.[\w-]{10,}",
    r"-----BEGIN [A-Z ]*PRIVATE KEY",
]


def check_privacy(roots, local_names=False):
    """No local path or secret. With `local_names`, also no user or host name of this
    machine: only the machine that records knows them, and on another one such a name
    can be an ordinary word."""
    patterns = list(PRIVATE)
    if local_names:
        names = {os.environ.get("USER", ""), getpass.getuser(), socket.gethostname().split(".")[0]}
        names -= {"", "root", "runner", "localhost"}
        patterns += [rf"\b{re.escape(n)}\b" for n in names if len(n) > 3]
    wanted = re.compile("|".join(patterns))
    problems = []
    for root in roots:
        for path in sorted(p for p in root.rglob("*") if p.is_file()):
            data = path.read_bytes()
            if path.suffix == ".gz":
                data = gzip.decompress(data)
            found = wanted.search(data.decode("utf-8", "replace"))
            if found:
                problems.append(f"{path.name}: contains {found.group(0)!r}")
    if problems:
        raise Failure("privacy:\n  " + "\n  ".join(problems))


def check_scenarios(root):
    def items(report, audit):
        return report["audits"].get(audit, {}).get("details", {}).get("items", [])

    def score(report, audit):
        return report["audits"].get(audit, {}).get("score")

    expected = {
        "full": {
            "render-blocking CSS or JS": lambda r: items(r, "render-blocking-insight"),
            "long task": lambda r: items(r, "long-tasks"),
            "layout shift": lambda r: r["audits"]["cumulative-layout-shift"]["numericValue"] > 0.01,
            "large image": lambda r: items(r, "image-delivery-insight"),
            "accessibility errors": lambda r: score(r, "image-alt") == 0
            and score(r, "button-name") == 0,
            "missing SEO items": lambda r: score(r, "meta-description") == 0,
            "iframe": lambda r: score(r, "frame-title") == 0,
        },
        "devtools": {
            "devtools throttling on desktop": lambda r: r["configSettings"]["throttlingMethod"]
            == "devtools"
            and r["configSettings"]["formFactor"] == "desktop",
        },
        "good": {
            "clean page": lambda r: r["categories"]["seo"]["score"] == 1
            and r["categories"]["accessibility"]["score"] == 1
            and "runtimeError" not in r,
        },
        "redirect": {
            "redirect": lambda r: r["requestedUrl"] != r["finalDisplayedUrl"]
            and r["audits"]["redirects"]["numericValue"] > 0,
        },
        "notfound": {
            "404": lambda r: r.get("runtimeError", {}).get("code") == "ERRORED_DOCUMENT_REQUEST",
        },
        "insecure": {
            "not HTTPS": lambda r: r["requestedUrl"].startswith("http://insecure.test")
            and score(r, "is-on-https") == 0,
        },
    }
    problems = []
    for name, cases in expected.items():
        report = read_json(root / "official/runs" / name / "report.json.gz")
        about = read_json(root / "official/runs" / name / "run.json")
        for case, holds in cases.items():
            if not holds(report):
                problems.append(f"{name}: the official result shows no {case}")
        if about["status"] != (1 if name == "notfound" else 0):
            problems.append(f"{name}: exit status {about['status']}")
    if problems:
        raise Failure("scenarios:\n  " + "\n  ".join(problems))


def verify(part, root, local_names=False):
    if part in (None, "coverage"):
        check_coverage(root)
    if part in (None, "privacy"):
        check_privacy([root / "official", root / "pages"], local_names)
    if part in (None, "scenarios"):
        check_scenarios(root)


# --- compare ----------------------------------------------------------------


# The SEO audits that need no axe-core (#172).
NINE = [
    "canonical",
    "crawlable-anchors",
    "hreflang",
    "http-status-code",
    "is-crawlable",
    "link-text",
    "meta-description",
    "robots-txt",
    "structured-data",
]
HOSTS = (
    '--chrome-flags=--host-resolver-rules="MAP *.test 127.0.0.1, MAP nowhere.invalid ~NOTFOUND"'
)
SHORT_FCP = f"--config-path={FIXTURES / 'cli-cases/short-fcp.json'}"
DEVTOOLS = ["--throttling-method=devtools", "--preset=desktop"]

# Whole runs with the 9 audits: name -> URL (PORT is that of the server), extra flags
NAVIGATIONS = {
    "good": ("http://127.0.0.1:PORT/good.html", []),
    "full": ("http://127.0.0.1:PORT/full.html", []),
    "links": ("http://127.0.0.1:PORT/links.html#here", []),
    "links-zh-TW": ("http://127.0.0.1:PORT/links.html", ["--locale=zh-TW"]),
    "links-devtools": ("http://127.0.0.1:PORT/links.html", DEVTOOLS),
    "links-options": (
        "http://127.0.0.1:PORT/links.html",
        [
            "--throttling-method=provided",
            "--screenEmulation.disabled",
            "--no-emulatedUserAgent",
            "--disable-storage-reset",
            "--disable-full-page-screenshot",
            "--blocked-url-patterns=*/frame.html",
            '--extra-headers={"X-Fixture": "noindex"}',
        ],
    ),
    "insecure": ("http://insecure.test:PORT/insecure.html", []),
    "redirect": ("http://127.0.0.1:PORT/redirect", []),
    "notfound": ("http://127.0.0.1:PORT/missing", []),
    "notfound-ignored": ("http://127.0.0.1:PORT/missing", ["--ignore-status-code"]),
    "limited": ("http://127.0.0.1:PORT/limited", []),
    "not-html": ("http://127.0.0.1:PORT/slow.txt", []),
    "xhtml": ("http://127.0.0.1:PORT/page.xhtml", []),
    "unsafe-port": ("http://127.0.0.1:1/", []),
    "no-host": ("http://nowhere.invalid/", []),
    "blank": ("http://127.0.0.1:PORT/blank.html", [SHORT_FCP]),
    "hung": ("http://127.0.0.1:PORT/hung.html", ["--max-wait-for-load=6000"]),
    "pending": ("http://127.0.0.1:PORT/pending.html", ["--max-wait-for-load=6000"]),
    "late": ("http://127.0.0.1:PORT/late.html", []),
    "late-desktop": ("http://127.0.0.1:PORT/late.html", ["--preset=desktop"]),
    "nested": ("http://127.0.0.1:PORT/nested.html?depth=40", []),
    "moving": ("http://127.0.0.1:PORT/moving.html", []),
}


def navigation(name, port):
    """The URL and the flags of a run."""
    url, flags = NAVIGATIONS[name]
    flags = [HEADLESS, HOSTS, f"--only-audits={','.join(NINE)}", *flags]
    return [url.replace("PORT", str(port)), *flags, "--output=json", "--quiet"]


def record_navigations(out, names):
    """The whole reports of official Lighthouse. Each run is done twice: what differs cannot
    be compared."""
    out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="lighthouse-record.") as temp:
        temp = Path(temp)
        (temp / "home").mkdir()
        lighthouse, env = tools(temp / "home")
        with serve(PORT, has_font=True) as port:
            for name in names:
                runs = []
                for _ in range(2):
                    argv = [lighthouse, *navigation(name, port), "--no-enable-error-reporting"]
                    status, stdout, stderr = run(argv, temp, env)
                    if not stdout:
                        raise Failure(f"{name}: no report: {stderr}")
                    stdout = scrub(stdout.encode(), lighthouse).decode()
                    runs.append({"status": status, "stderr": stderr, "report": json.loads(stdout)})
                differences = compare_navigation(*runs)
                if differences:
                    raise Failure(f"{name}: two runs differ: {differences[:8]}")
                result = runs[0]
                result["report"].pop("timing")
                picture = result["report"].get("fullPageScreenshot", {}).get("screenshot", {})
                if picture:
                    picture["data"] = picture["data"].split(",")[0]
                data = json.dumps(result, ensure_ascii=False, separators=(",", ":")) + "\n"
                write_gz(out / f"{name}.json.gz", data.encode())
                print(f"{name}: exit {result['status']}", flush=True)


SLOW_CPU = "core/gather/driver/environment.js | warningSlowHostCpu"
RECT = {"top", "bottom", "left", "right", "width", "height"}
# Warnings about a machine that is slow or busy.
OF_THE_MACHINE = {
    SLOW_CPU,
    "core/gather/driver/storage.js | warningCacheTimeout",
    "core/gather/driver/storage.js | warningOriginDataTimeout",
}


def comparable(run, port=PORT):
    """A run without what depends on the time, the machine and the version of Chrome."""
    text = json.dumps(run["report"], ensure_ascii=False).replace(f":{port}", f":{PORT}")
    # Another version than that of the browser is a difference.
    major = re.search(r"Chrome/(\d+)", run["report"]["userAgent"])[1]
    report = json.loads(re.sub(rf"Chrome/{major}\.[\d.]+", "Chrome/N", text))
    for key in ("timing", "fetchTime"):
        report.pop(key, None)
    report["environment"].pop("benchmarkIndex")
    report["environment"]["credits"].pop("rush-native", None)
    # The place of the warning about a slow machine is the last one.
    paths = report["i18n"]["icuMessagePaths"]
    if paths.pop(SLOW_CPU, None):
        report["runWarnings"].pop()
    # Stacks are those of JavaScript.
    for item in [*report["audits"].values(), report.get("runtimeError", {})]:
        item.pop("errorStack", None)
    picture = report.get("fullPageScreenshot", {}).get("screenshot", {})
    if picture:
        picture["data"] = picture["data"].split(",")[0]
    stderr = re.sub(r"\n +at .*", "", run["stderr"]).replace(f":{port}", f":{PORT}")
    return {"status": run["status"], "stderr": stderr, "report": report}


def compare_navigation(expected, actual, port=PORT):
    """Every difference between two runs, with a tolerance for places on the page."""
    out = []

    def walk(path, a, b):
        key = path.rsplit(".", 1)[-1]
        if key in RECT and isinstance(a, int) and isinstance(b, int):
            if abs(a - b) > 2:
                out.append(f"{path}: {a} != {b}")
        elif isinstance(a, dict) and isinstance(b, dict):
            if list(a) != list(b):
                out.append(f"{path}: keys {list(a)} != {list(b)}")
            for name in a.keys() & b.keys():
                walk(f"{path}.{name}", a[name], b[name])
        elif isinstance(a, list) and isinstance(b, list):
            if len(a) != len(b):
                out.append(f"{path}: length {len(a)} != {len(b)}")
            for at, (one, other) in enumerate(zip(a, b)):
                walk(f"{path}.{at}", one, other)
        elif a != b or type(a) is not type(b):
            out.append(f"{path}: {a!r} != {b!r}")

    walk("run", comparable(expected), comparable(actual, port))
    return sorted(out)


def same(a, b):
    """Equal, with a relative error of 0.1% for numbers."""
    if isinstance(a, bool) or isinstance(b, bool):
        return a is b
    number = (int, float)
    if isinstance(a, number) and isinstance(b, number):
        return abs(a - b) <= 0.001 * max(abs(a), abs(b))
    if type(a) is not type(b):
        return False
    if isinstance(a, dict):
        return a.keys() == b.keys() and all(same(a[k], b[k]) for k in a)
    if isinstance(a, list):
        return len(a) == len(b) and all(map(same, a, b))
    return a == b


# Settings that only say where files are read and written.
PATH_SETTINGS = {
    "auditMode",
    "gatherMode",
    "output",
    "precomputedLanternData",
    "precomputedLanternDataPath",
    "lanternDataOutputPath",
}
# Settings that say which audits run. Without `--only-audits` they are compared.
FILTER_SETTINGS = {"onlyAudits", "onlyCategories", "skipAudits"}


def only(report, audits):
    """The report with these audits only. The score of a category depends on all of its
    audits, so it is left out."""
    categories = {}
    for name, category in report["categories"].items():
        refs = [ref for ref in category.get("auditRefs", []) if ref["id"] in audits]
        if refs:
            categories[name] = {"auditRefs": refs}
    settings = report.get("configSettings", {})
    return {
        **report,
        "audits": {k: v for k, v in report["audits"].items() if k in audits},
        "categories": categories,
        "configSettings": {k: v for k, v in settings.items() if k not in FILTER_SETTINGS},
    }


def compare_reports(expected, actual, audits=None):
    """Layer A: two results of the same artifacts. Times of the run are not compared.
    With `audits`, only these are, and both sides must have all of them."""
    out = []
    if audits is not None:
        expected, actual = only(expected, audits), only(actual, audits)
        neither = set(audits) - expected["audits"].keys() - actual["audits"].keys()
        out += [f"{audit}: on neither side" for audit in sorted(neither)]

    def check(label, a, b):
        if not same(a, b):
            out.append(label)

    for key in ("lighthouseVersion", "requestedUrl", "mainDocumentUrl", "finalDisplayedUrl"):
        check(key, expected.get(key), actual.get(key))
    check(
        "runtimeError",
        expected.get("runtimeError", {}).get("code"),
        actual.get("runtimeError", {}).get("code"),
    )
    check("runWarnings", expected.get("runWarnings"), actual.get("runWarnings"))
    a, b = (r.get("configSettings", {}) for r in (expected, actual))
    for key in sorted((a.keys() | b.keys()) - PATH_SETTINGS):
        check(f"configSettings: {key}", a.get(key), b.get(key))
    for audit in sorted(expected["audits"].keys() | actual["audits"].keys()):
        a, b = expected["audits"].get(audit), actual["audits"].get(audit)
        if a is None or b is None:
            out.append(f"{audit}: only on one side")
            continue
        for key in ("score", "scoreDisplayMode", "numericValue", "displayValue", "details"):
            check(f"{audit}: {key}", a.get(key), b.get(key))
    for name in sorted(expected["categories"].keys() | actual["categories"].keys()):
        for key in ("score", "auditRefs"):
            check(
                f"category {name}: {key}",
                expected["categories"].get(name, {}).get(key),
                actual["categories"].get(name, {}).get(key),
            )
    return out


def compare_medians(expected, actual):
    """Layer B: repeated runs of both sides, with the tolerances of spec section 10."""
    out = []

    def median(reports, pick):
        values = [pick(r) for r in reports]
        return None if None in values else statistics.median(values)

    def near(label, pick, tolerance):
        a, b = median(expected, pick), median(actual, pick)
        if (a is None) != (b is None) or (a is not None and abs(a - b) > tolerance(a) + 1e-9):
            out.append(f"{label}: official {a}, actual {b}")

    def category(name):
        return lambda r: r["categories"].get(name, {}).get("score")

    def audit(name, key):
        return lambda r: r["audits"].get(name, {}).get(key)

    exact = set()
    for name in ("accessibility", "best-practices", "seo"):
        if name not in expected[0]["categories"]:
            continue
        near(name, category(name), lambda _: 0)
        exact |= {ref["id"] for ref in expected[0]["categories"][name]["auditRefs"]}
    for name in sorted(exact):
        near(name, audit(name, "score"), lambda _: 0)
    for name in ("first-contentful-paint", "largest-contentful-paint", "speed-index"):
        near(name, audit(name, "numericValue"), lambda v: max(0.05 * v, 100))
    near("total-blocking-time", audit("total-blocking-time", "numericValue"), lambda _: 50)
    near("cumulative-layout-shift", audit("cumulative-layout-shift", "numericValue"), lambda _: 0.01)
    near("performance", category("performance"), lambda _: 0.03)
    return out


def end_to_end(candidate, names, runs=5):
    problems = []
    with tempfile.TemporaryDirectory(prefix="lighthouse-e2e.") as temp:
        temp = Path(temp)
        (temp / "home").mkdir()
        lighthouse, env = tools(temp / "home")
        with serve(0) as port:
            for name in names:
                flags = [HEADLESS, *SCENARIOS[name][1], "--output=json", "--quiet"]
                reports = ([], [])
                for _ in range(runs):
                    for side, command in enumerate(([lighthouse], shlex.split(candidate))):
                        argv = [*command, url_of(name, port), *flags]
                        status, stdout, stderr = run(argv, temp, env)
                        try:
                            reports[side].append(json.loads(stdout))
                        except json.JSONDecodeError:
                            raise Failure(f"{name}: {argv[0]} exited {status}: {stderr}") from None
                problems += [f"{name}: {p}" for p in compare_medians(*reports)]
    if problems:
        raise Failure("\n".join(problems))


def audit_list(value):
    audits = [name for name in value.split(",") if name]
    if not audits:
        raise Failure("--only-audits needs the names of audits")
    return audits


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="command", required=True)
    p = sub.add_parser("verify")
    p.add_argument("part", nargs="?", choices=["coverage", "privacy", "scenarios"])
    p.add_argument("--dir", type=Path, default=FIXTURES)
    p.add_argument("--local-names", action="store_true")
    p = sub.add_parser("record")
    p.add_argument("--out", type=Path, default=FIXTURES / "official")
    p = sub.add_parser("compare")
    p.add_argument("--only-audits", type=audit_list)
    p.add_argument("expected")
    p.add_argument("actual")
    p = sub.add_parser("record-navigations")
    p.add_argument("--out", type=Path, default=FIXTURES / "official/navigation")
    p.add_argument("name", nargs="*", default=list(NAVIGATIONS))
    p = sub.add_parser("serve", help="print the port; end when stdin does")
    p.add_argument("--no-font", action="store_true", help="as the runs of `record`")
    p = sub.add_parser("record-gatherers")
    p.add_argument("--out", type=Path, default=FIXTURES / "official/gatherers")
    p.add_argument("name", nargs="*", default=list(GATHERER_RUNS))
    p = sub.add_parser("compare-artifacts")
    p.add_argument("--port", type=int, default=PORT)
    p.add_argument("expected")
    p.add_argument("actual")
    sub.add_parser("artifacts", help="print what compare-artifacts compares and what not")
    p = sub.add_parser("navigation", help="print the arguments of a run, as JSON")
    p.add_argument("name")
    p.add_argument("port", type=int)
    p = sub.add_parser("compare-navigation")
    p.add_argument("--port", type=int, default=PORT)
    p.add_argument("expected")
    p.add_argument("actual")
    p = sub.add_parser("compare-medians")
    p.add_argument("--expected", nargs="+", required=True)
    p.add_argument("--actual", nargs="+", required=True)
    p = sub.add_parser("e2e")
    p.add_argument("--candidate", required=True)
    p.add_argument("--scenario", action="append", choices=list(SCENARIOS))
    p = sub.add_parser("check-argv")
    p.add_argument("argv", nargs=argparse.REMAINDER)

    try:
        args = parser.parse_args()
        if args.command == "verify":
            verify(args.part, args.dir, args.local_names)
        elif args.command == "record":
            record(args.out.resolve())
        elif args.command == "record-navigations":
            record_navigations(args.out.resolve(), args.name)
        elif args.command == "record-gatherers":
            record_gatherers(args.out.resolve(), args.name)
        elif args.command == "artifacts":
            print("\n".join([*ARTIFACTS, *NOT_COMPARED]))
        elif args.command == "serve":
            with serve(0, has_font=not args.no_font) as port:
                print(port, flush=True)
                sys.stdin.read()
        elif args.command == "navigation":
            print(json.dumps(navigation(args.name, args.port)))
        elif args.command == "check-argv":
            check_argv(args.argv[args.argv[:1] == ["--"] :])
        elif args.command == "e2e":
            end_to_end(args.candidate, args.scenario or list(SCENARIOS))
        else:
            if args.command == "compare":
                found = compare_reports(
                    read_json(args.expected), read_json(args.actual), args.only_audits
                )
            elif args.command == "compare-artifacts":
                expected, actual = read_json(args.expected), read_json(args.actual)
                found = compare_artifacts(expected, actual, args.port)
            elif args.command == "compare-navigation":
                found = compare_navigation(
                    read_json(args.expected), read_json(args.actual), args.port
                )
            else:
                found = compare_medians(
                    [read_json(p) for p in args.expected], [read_json(p) for p in args.actual]
                )
            if found:
                raise Failure("\n".join(found))
    except Failure as failure:
        print(failure, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
