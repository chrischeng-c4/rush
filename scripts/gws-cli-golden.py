#!/usr/bin/env python3
"""Record what gws 0.22.5 prints, for tests/google_workspace_cli.rs.

  gws-cli-golden.py trim <cache-dir>     cut public Discovery documents down
  gws-cli-golden.py record <gws-binary>  run every case against a loopback server

The documents come from the public, unauthenticated Discovery service (the
cache gws itself writes). Every run uses a temporary HOME and a fake token.
"""
import json
import os
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile
import threading

ROOT = Path(__file__).resolve().parents[1] / "tests/fixtures/google/gws-cli"
DOCS = ROOT / "docs"
VERSION = dict(drive="v3", sheets="v4", gmail="v1", calendar="v3", admin="reports_v1", docs="v1",
               slides="v1", tasks="v1", people="v1", chat="v1", classroom="v1", forms="v1",
               keep="v1", meet="v2", workspaceevents="v1", modelarmor="v1", script="v1")
SERVICES = ["drive", "sheets", "gmail", "calendar", "admin-reports", "docs", "slides", "tasks",
            "people", "chat", "classroom", "forms", "keep", "meet", "events", "modelarmor",
            "workflow", "script"]
API = {"admin-reports": "admin", "events": "workspaceevents"}
FULL = {"drive": {"files", "permissions"}, "gmail": {"users"}, "sheets": {"spreadsheets"}}
SCHEMAS = ["FileList", "File", "User", "Permission", "ContentRestriction"]
HELPERS = {"drive": ["upload"], "sheets": ["append", "read"],
           "gmail": ["send", "triage", "reply", "reply-all", "forward", "read", "watch"],
           "calendar": ["insert", "agenda"], "docs": ["write"], "chat": ["send"],
           "script": ["push"], "events": ["subscribe", "renew"],
           "modelarmor": ["sanitize-prompt", "sanitize-response", "create-template"],
           "workflow": ["standup-report", "meeting-prep", "email-to-task", "weekly-digest",
                        "file-announce"]}
ORIGIN = "http://127.0.0.1:%d"


def trim(cache):
    for api, version in VERSION.items():
        doc = json.loads((Path(cache) / f"{api}_{version}.json").read_text())

        def resource(value, full):
            out = {}
            methods = {}
            for name, m in value.get("methods", {}).items():
                keep = {k: m[k] for k in ("id", "httpMethod", "path", "flatPath", "description",
                                          "parameterOrder", "request", "response", "scopes",
                                          "supportsMediaUpload", "supportsMediaDownload") if k in m}
                params = {}
                for key, p in m.get("parameters", {}).items():
                    if full or p.get("location") == "path" or p.get("required"):
                        params[key] = {k: v for k, v in p.items() if k != "enumDescriptions"}
                if params:
                    keep["parameters"] = params
                methods[name] = keep
            if methods:
                out["methods"] = methods
            if value.get("resources"):
                out["resources"] = {k: resource(v, full) for k, v in value["resources"].items()}
            return out

        small = {k: doc[k] for k in ("name", "version", "revision", "title", "description",
                                     "rootUrl", "servicePath", "baseUrl") if k in doc}
        small["resources"] = {k: resource(v, k in FULL.get(api, ()))
                              for k, v in doc.get("resources", {}).items()}
        if api == "drive":
            schemas = {}
            for name in SCHEMAS:
                if name in doc["schemas"]:
                    s = dict(doc["schemas"][name])
                    if name == "File":
                        s["properties"] = {k: s["properties"][k] for k in
                                           ("id", "name", "parents", "owners", "permissions",
                                            "contentRestrictions", "properties", "trashed")}
                    schemas[name] = s
            small["schemas"] = schemas
        (DOCS / f"{api}_{version}.json").write_text(
            json.dumps(small, ensure_ascii=False, separators=(",", ":")) + "\n")


def replies():
    table = []
    for line in (ROOT / "replies.txt").read_text().splitlines():
        if line and not line.startswith("#"):
            marker, status, kind, extra, body = line.split("|", 4)
            body = body.encode().decode("unicode_escape").encode("latin-1")
            table.append((marker, int(status), kind, extra, body))
    return table


class Server(BaseHTTPRequestHandler):
    log = []
    table = []

    def do_GET(self):
        head = sorted(f"{k.lower()}: {v}" for k, v in self.headers.items() if k.lower() != "host")
        Server.log.append("\n".join([f"GET {self.path}"] + head) + "\n\n")
        for marker, status, kind, extra, body in Server.table:
            if marker in self.path:
                break
        else:
            status, kind, extra, body = 200, "application/json", "", b'{"ok":true}'
        self.send_response_only(status)
        if kind:
            self.send_header("Content-Type", kind)
        if extra:
            self.send_header(*extra.split(": ", 1))
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


def q(params):
    return "--params " + shlex.quote(json.dumps(params, ensure_ascii=False, separators=(",", ":")))


def paths(resource, prefix):
    for name, child in sorted(resource.get("resources", {}).items()):
        yield prefix + [name], child
        yield from paths(child, prefix + [name])


def help_cases():
    yield from ["gws", "gws --help", "gws -h", "gws --version", "gws -V", "gws version",
                "gws --api-version v3", "gws --dry-run", "gws nothere", "gws driv files list",
                "gws reports --help", "gws wf --help"]
    for service in SERVICES:
        yield f"gws {service} --help"
        yield f"gws {service}"
        for helper in HELPERS.get(service, []):
            yield f"gws {service} +{helper} --help"
        if service in ("workflow", "modelarmor"):
            continue
        api = API.get(service, service)
        doc = json.loads((DOCS / f"{api}_{VERSION[api]}.json").read_text())
        for words, child in paths(doc, []):
            yield f"gws {service} {' '.join(words)} --help"
    for words in (["drive", "files"], ["gmail", "users", "messages"], ["sheets", "spreadsheets", "values"]):
        doc = json.loads((DOCS / f"{words[0]}_{VERSION[words[0]]}.json").read_text())
        for word in words[1:]:
            doc = doc["resources"][word]
        for method in sorted(doc["methods"]):
            yield f"gws {' '.join(words)} {method} --help"
    yield from ["gws drive files list -h", "gws drive help", "gws drive help files",
                "gws drive help files list", "gws drive files help", "gws drive files help list",
                "gws drive help help", "gws gmail help +send", "gws calendar +agenda -h",
                "gws auth", "gws auth --help", "gws auth -h", "gws auth help", "gws auth help login",
                "gws auth login --help", "gws auth setup --help", "gws auth status --help",
                "gws auth export --help", "gws auth logout -h", "gws auth help setup"]


def error_cases():
    base = "gws drive files list"
    for tail in ["--bogus", "--pag", "--params", "--page-limit x", "--page-limit -1",
                 "--page-limit 4294967296", "--page-limit=", "--page-delay x", "--page-all=1",
                 "--params '{}' --params '{}'", "--page-all --page-all", "--format json --format csv",
                 "extra", "-x", "-o", "--json '{}'", "--upload f", "--forma json", "--parms '{}'",
                 "-- extra", "- ", "--dry-run --dry-run", "--page-limt 2", "--sanitise x",
                 "--output a --output b", "-oa -ob", "--helpp", "--version", "-hx",
                 "--params x", "--params '{'", "--params '[1]'", "--params '\"a\"'",
                 "--params 1", "--params 1.5", "--params true", "--params null", "--params ''",
                 "--params '{\"a\":1,}'", "--params '{\"a\" 1}'", "--params '{a:1}'",
                 "--params '{\"a\":01}'", "--params '{\"a\":\"\\q\"}'", "--params '{\"a\":tru}'",
                 "--params '{} x'", "--params '{\n\"a\": }'", "--params '{\"é\":}'",
                 "-o ../escape", "-o /etc/escape"]:
        yield f"{base} {tail}"
    yield from [
        "gws drive files lst", "gws drive file", "gws drive filez list", "gws drive files nope",
        "gws drive zzz", "gws drive files", "gws drive --format json", "gws drive files --dry-run",
        "gws drive --version", "gws drive --bogus files list", "gws drive files --page-all list",
        "gws drive files --params '{}' list", "gws drive help files nope", "gws drive help nope",
        "gws drive +uplod x", "gws drive +upload", "gws drive +upload a b",
        "gws drive +upload --parnt x a", "gws sheets +read", "gws sheets +read --spreadsheet x",
        "gws sheets +read --range x", "gws calendar +insert", "gws calendar +insert --summary a",
        "gws calendar +agenda --bogus", "gws chat +send", "gws gmail +send",
        "gws gmail +send --to a --subject b", "gws gmail +read --id a --format xml",
        "gws gmail +read --id a --format ''", "gws gmail +watch --msg-format x",
        "gws gmail +reply --body x", "gws gmail +read", "gws modelarmor +create-template --preset x",
        "gws modelarmor +sanitize-prompt", "gws events +renew --bogus",
        "gws workflow +meeting-prep --bogus", "gws workflow nope",
        "gws drive files get", "gws drive permissions get --params '{\"fileId\":\"a\"}'",
        "gws gmail users messages get --params '{\"id\":\"a\"}'",
        "gws drive files get --params '{\"other\":1}'",
        "gws auth bogus", "gws auth logn", "gws auth --bogus", "gws auth login --bogus",
        "gws auth login --readonly --full", "gws auth login --scopes a --readonly",
        "gws auth login --scopes", "gws auth status --bogus", "gws auth status extra",
        "gws auth export --unmaskd", "gws auth login -s", "gws auth help bogus",
        "gws auth setup --bogus", "gws auth setup --project", "gws auth setup extra",
        "gws schema", "gws schema drive", "gws schema nope.files.list",
    ]


def exec_cases():
    yield f"gws drive files list {q({'q': 'a b+c/é', 'pageSize': 2, 'corpora': 'user', 'spaces': None})}"
    yield f"gws drive files list {q({'fields': ['a', 'b'], 'pageSize': [1, 2]})}"
    yield f"gws drive files list {q({'unknown': {'k': [1, 'x']}, 'pageToken': 't', 'q': True})}"
    yield f"gws drive files get {q({'fileId': 'a/b c?#%é.~_-', 'supportsAllDrives': False})}"
    yield f"gws drive files get {q({'fileId': 7})}"
    yield f"gws sheets spreadsheets values get {q({'spreadsheetId': 'ID', 'range': 'S 1!A1:B2'})}"
    yield f"gws sheets spreadsheets get {q({'spreadsheetId': 'ID', 'ranges': ['A', 'B']})}"
    yield "gws sheets +read --spreadsheet ID --range 'S!A1:B5'"
    yield "gws sheets +read --spreadsheet ID --range A --format csv"
    yield f"gws gmail users messages list {q({'userId': 'me', 'labelIds': ['A', 'B']})}"
    yield f"gws slides presentations get {q({'presentationId': 'p/1'})}"
    yield f"gws chat spaces get {q({'name': 'spaces/abc'})}"
    yield f"gws chat spaces get {q({'name': 'spaces/../x'})}"
    yield f"gws chat spaces get {q({'name': 'spaces/a?b'})}"
    yield f"gws people people get {q({'resourceName': 'people/me', 'personFields': 'names'})}"
    yield f"gws drive --api-version v3 files list"
    yield f"gws drive:v3 files list"
    yield f"gws --api-version=v3 drive files list"
    yield "GOOGLE_WORKSPACE_PROJECT_ID=my-project gws drive files list"
    for fmt in ["json", "table", "yaml", "yml", "csv", "TABLE", "xml", ""]:
        for marker in ["records", "rows", "plain", "nested", "scalars", "emptylist"]:
            yield f"gws drive files list {q({'q': marker})} --format '{fmt}'"
    for fmt in ["json", "table", "yaml", "csv"]:
        yield f"gws drive files list {q({'q': 'paged'})} --page-all --page-delay 0 --format {fmt}"
    yield f"gws drive files list {q({'q': 'paged'})} --page-all --page-limit 1"
    yield f"gws drive files list {q({'q': 'paged'})} --page-all --page-limit 0"
    yield f"gws drive files list {q({'q': 'paged'})} --page-limit 5"
    yield f"gws drive files list {q({'q': 'lasterr'})} --page-all --page-delay 0"
    for marker in ["notjson", "emptybody", "err500", "err403", "err404", "disabled", "noreason",
                   "stringerr", "err401", "notype"]:
        yield f"gws drive files get {q({'fileId': marker})}"
    for marker in ["pdf", "textfile", "octet", "sheetfile"]:
        yield f"gws drive files get {q({'fileId': marker, 'alt': 'media'})}"
    yield f"gws drive files get {q({'fileId': 'pdf'})} -o out.bin"
    yield f"gws drive files get {q({'fileId': 'pdf'})} --output=sub/../out.pdf --format table"
    yield f"gws drive files get {q({'fileId': 'pdf'})} -o missing/dir/x"
    yield "gws drive files list --dry-run"
    yield f"gws drive files get {q({'fileId': 'a b', 'fields': 'id'})} --dry-run --format yaml"
    # Exit 5: the request cannot be completed (nothing listens there).
    yield "gws drive files list --page-all --dry-run --format table"
    # Exit 2: no credentials at all, and the API refuses.
    yield f"NOTOKEN=1 gws drive files get {q({'fileId': 'err401'})}"
    yield f"NOTOKEN=1 gws drive files get {q({'fileId': 'err403'})}"
    yield f"NOTOKEN=1 gws drive files list"


def schema_cases():
    yield from ["gws schema drive.files.list", "gws schema drive.files.get",
                "gws schema drive.files.create", "gws schema drive.permissions.create",
                "gws schema drive.File", "gws schema drive.FileList",
                "gws schema drive.FileList --resolve-refs",
                "gws schema drive.files.list --resolve-refs",
                "gws schema drive.files.create --resolve-refs",
                "gws schema --resolve-refs drive.File", "gws schema drive.File --bogus",
                "gws schema sheets.spreadsheets.values.get",
                "gws schema gmail.users.messages.send",
                "gws schema drive.files", "gws schema drive.files.list.more"]


def isolated(home):
    for doc in DOCS.iterdir():
        out = home / ".config/gws/cache" / doc.name
        out.parent.mkdir(parents=True, exist_ok=True)
        data = json.loads(doc.read_text())
        for key in ("rootUrl", "baseUrl"):
            if key in data:
                path = data[key].split("/", 3)[3]
                data[key] = f"{ORIGIN % isolated.port}/{path}"
        out.write_text(json.dumps(data, ensure_ascii=False))


def run(gws, case):
    with tempfile.TemporaryDirectory() as temp:
        temp = Path(os.path.realpath(temp))
        home, work = temp / "home", temp / "work"
        work.mkdir()
        (work / "sub").mkdir()
        isolated(home)
        env = {"HOME": str(home), "USER": "probe", "PATH": "/usr/bin:/bin", "LC_ALL": "C",
               "GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND": "file",
               "GOOGLE_WORKSPACE_CLI_TOKEN": "fake-token"}
        if case.startswith("NOTOKEN=1 "):
            del env["GOOGLE_WORKSPACE_CLI_TOKEN"]
        Server.log = []
        script = case.replace("gws", shlex.quote(gws), 1)
        out = subprocess.run(["/bin/sh", "-c", script], env=env, cwd=work, capture_output=True,
                             timeout=60)
        files = b""
        for path in sorted(p for p in work.rglob("*") if p.is_file()):
            files += f"{path.relative_to(work)}:".encode() + path.read_bytes() + b"\n"
        requests = "".join(Server.log).encode()
        port = str(isolated.port).encode()
        hide = lambda b: b.replace(b"127.0.0.1:" + port, b"HOST").replace(str(work).encode(), b"WORK").replace(str(temp).encode(), b"TEMP")
        return out.returncode, hide(out.stdout), hide(out.stderr), files, requests


def block(name, data):
    return f"@@{name} {len(data)}\n".encode() + data + b"\n"


def record(gws):
    gws = str(Path(gws).resolve())
    server = ThreadingHTTPServer(("127.0.0.1", 0), Server)
    Server.table = replies()
    isolated.port = server.server_address[1]
    threading.Thread(target=server.serve_forever, daemon=True).start()
    for name, cases in [("help", help_cases()), ("errors", error_cases()),
                        ("exec", exec_cases()), ("schema", schema_cases())]:
        with open(ROOT / f"{name}.golden", "wb") as out:
            for case in cases:
                code, stdout, stderr, files, requests = run(gws, case)
                out.write(block("case", case.encode()) + block("exit", str(code).encode())
                          + block("stdout", stdout) + block("stderr", stderr)
                          + block("files", files) + block("requests", requests))
    with tempfile.TemporaryDirectory() as temp:
        temp = Path(temp)
        isolated(temp / "home")
        env = {"HOME": str(temp / "home"), "PATH": "/usr/bin:/bin"}
        done = subprocess.run([gws, "generate-skills"], env=env, cwd=temp, capture_output=True,
                              check=True)
        with open(ROOT / "skills.golden", "wb") as out:
            out.write(block("stderr", done.stderr))
            files = sorted([*(temp / "skills").rglob("*.md"), temp / "docs/skills.md"])
            for path in files:
                out.write(block(str(path.relative_to(temp)), path.read_bytes()))
    server.shutdown()


if __name__ == "__main__":
    {"trim": trim, "record": record}[sys.argv[1]](sys.argv[2])
