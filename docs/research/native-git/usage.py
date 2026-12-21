#!/usr/bin/env python3
"""Count git subcommand and flag forms in local agent transcripts.

Only aggregates leave this script: subcommand names, flag names and the *kind* of
each positional argument. No command text, path, ref or message is written.

Usage: python3 usage.py OUT.json [DAILY.json]
DAILY.json gets per-day call statistics (numbers only, no dates per record).
"""
import collections
import datetime
import glob
import json
import os
import re
import shlex
import sys

SUBCOMMANDS = set("""
add am apply archive bisect blame branch bundle cat-file check-attr check-ignore
check-ref-format checkout cherry cherry-pick clean clone commit commit-graph
commit-tree config count-objects describe diff diff-files diff-index diff-tree
difftool fetch filter-branch for-each-ref format-patch fsck gc grep hash-object
help index-pack init log ls-files ls-remote ls-tree maintenance merge
merge-base merge-file merge-tree mergetool mktree mv name-rev notes pack-refs
prune pull push range-diff read-tree rebase reflog remote repack replace
request-pull reset restore rev-list rev-parse revert rm shortlog show show-ref
sparse-checkout stash status submodule switch symbolic-ref tag unpack-objects
update-index update-ref var verify-commit verify-pack version whatchanged
worktree write-tree lfs interpret-trailers patch-id stripspace fsmonitor--daemon
""".split())
# Subcommands whose first positional is itself a verb.
VERBS = {
    "worktree": {"add", "list", "remove", "prune", "move", "lock", "unlock", "repair"},
    "stash": {"push", "pop", "apply", "list", "show", "drop", "clear", "branch"},
    "remote": {"add", "remove", "set-url", "get-url", "show", "prune", "rename", "update"},
    "submodule": {"update", "init", "status", "add", "foreach", "sync"},
    "reflog": {"show", "expire", "delete"},
    "bisect": {"start", "good", "bad", "reset", "run"},
}
VALUE_FLAGS = {  # flags that consume the next word, per subcommand
    "commit": {"-m", "--message", "-F", "--file", "-C", "-c", "--author", "--date"},
    "log": {"-n", "--max-count", "-S", "-G", "--since", "--until", "--author", "--grep", "--format", "--pretty", "-L"},
    "grep": {"-e", "-f", "-A", "-B", "-C", "-m"},
    "worktree": {"-b", "-B"},
    "switch": {"-c", "-C"},
    "checkout": {"-b", "-B"},
    "merge": {"-m"},
    "tag": {"-m", "-F", "-u"},
    "diff": {"-U"},
    "branch": {"-u", "--contains", "--sort", "--format", "--merged", "--no-merged"},
    "fetch": {"--depth"},
}


def strip_heredocs(cmd):
    out, lines, i = [], cmd.split("\n"), 0
    while i < len(lines):
        line = lines[i]
        out.append(line)
        tags = re.findall(r"<<-?\s*[\"']?([A-Za-z_]\w*)[\"']?", line)
        i += 1
        for tag in tags:
            while i < len(lines) and lines[i].strip() != tag:
                i += 1
            i += 1
    return "\n".join(out)


def simple_commands(cmd):
    """Yield (words, piped_to_next) for each simple command; best effort."""
    text = strip_heredocs(cmd)
    text = re.sub(r"\"\$\(cat <<[^)]*\)\"", "MSG", text, flags=re.S)
    text = text.replace("\\\n", " ").replace("\n", " ; ")
    lex = shlex.shlex(text, posix=True, punctuation_chars="();<>|&")
    lex.whitespace_split = True
    words = []
    try:
        for tok in lex:
            if tok and set(tok) <= set("();<>|&"):
                if ">" in tok or "<" in tok:
                    if words and words[-1].isdigit():
                        words.pop()
                    next(lex, None)  # redirect target
                    continue
                if words:
                    yield words, tok == "|"
                words = []
            else:
                words.append(tok)
    except ValueError:
        pass
    if words:
        yield words, False


def positional_kind(word):
    if re.fullmatch(r"\$.*|.*\$\(.*|`.*", word):
        return "var"
    if "..." in word:
        return "range3"
    if ".." in word and not word.startswith("../") and "/.." not in word:
        return "range"
    if ":" in word and "://" not in word:
        return "rev:path"
    if re.fullmatch(r"(HEAD|@)([~^]\d*)*", word) or re.fullmatch(r"[0-9a-f]{7,40}", word):
        return "rev"
    if word.startswith(("origin/", "upstream/", "refs/")) or word in {"main", "master"}:
        return "rev"
    if word in {"origin", "upstream"}:
        return "remote"
    if word == "." or word.startswith(("/", "./", "../", "~")) or re.search(r"\.[A-Za-z0-9]{1,6}$", word) or "*" in word:
        return "path"
    return "word"


def normalize(words):
    """words starts at `git`. Returns (globals, sub, flags, positionals) or None."""
    i, global_flags = 1, []
    while i < len(words) and words[i].startswith("-"):
        w = words[i]
        if w in {"-C", "-c", "--git-dir", "--work-tree", "--namespace"}:
            global_flags.append(w)
            i += 2
            continue
        if w.startswith("-C"):
            global_flags.append("-C")
        elif re.fullmatch(r"--[a-z][a-z-]*(=.*)?", w):
            global_flags.append(w.split("=")[0])
        i += 1
    if i >= len(words):
        return None if not global_flags else (global_flags, "(none)", [], [])
    sub = words[i]
    if sub not in SUBCOMMANDS:
        return (global_flags, "(other)", [], [])
    rest = words[i + 1:]
    if sub in VERBS and rest and rest[0] in VERBS[sub]:
        verb, rest = rest[0], rest[1:]
        key_sub = f"{sub} {verb}"
    else:
        key_sub = sub
    flags, pos, j, dashdash = [], [], 0, False
    takes = VALUE_FLAGS.get(sub, set())
    while j < len(rest):
        w = rest[j]
        if dashdash:
            pos.append("path")
        elif w == "--":
            dashdash = True
            flags.append("--")
        elif w.startswith("--"):
            name = w.split("=")[0]
            if re.fullmatch(r"--[a-z][a-z0-9-]{0,30}", name):
                value = "=" if "=" in w else ""
                flags.append(name + value)
                if not value and name in takes:
                    j += 1
        elif w.startswith("-") and len(w) > 1:
            if re.fullmatch(r"-\d+", w):
                flags.append("-<N>")
            elif re.fullmatch(r"-[nUABCm]\d+", w):
                flags.append(w[:2] + "<N>")
            elif w in takes:
                flags.append(w)
                j += 1
            elif w[:2] in takes and w[:2] in {"-m", "-S", "-G", "-b", "-e"}:
                flags.append(w[:2])
            elif re.fullmatch(r"-[A-Za-z]{1,4}", w):
                flags.append(w)
                if "-" + w[-1] in takes:
                    j += 1
        else:
            pos.append(positional_kind(w))
        j += 1
    return (global_flags, key_sub, flags, pos)


def git_calls(cmd):
    for words, piped in simple_commands(cmd):
        # skip leading assignments and common wrappers
        k, env = 0, []
        while k < len(words):
            w = words[k]
            if re.match(r"^[A-Za-z_]\w*=", w):
                env.append(w.split("=")[0])
            elif w in {"then", "do", "else", "if", "while", "!", "{", "time", "command", "exec"}:
                pass
            else:
                break
            k += 1
        if k < len(words) and words[k] in {"git", "/usr/bin/git", "/opt/homebrew/bin/git"}:
            form = normalize(words[k:])
            if form:
                yield form, piped, any(e.startswith("GIT_") for e in env)


def claude_commands():
    for path in glob.glob(os.path.expanduser("~/.claude/projects/**/*.jsonl"), recursive=True):
        with open(path, errors="replace") as fh:
            for line in fh:
                if '"Bash"' not in line:
                    continue
                try:
                    rec = json.loads(line)
                    content = rec["message"]["content"]
                except (ValueError, KeyError, TypeError):
                    continue
                for item in content if isinstance(content, list) else []:
                    if isinstance(item, dict) and item.get("type") == "tool_use" and item.get("name") == "Bash":
                        yield item.get("id"), (item.get("input") or {}).get("command"), rec.get("timestamp")


JS_CMD = re.compile(r"""\bcmd["']?\s*:\s*("(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`)""", re.S)


def codex_commands():
    for path in glob.glob(os.path.expanduser("~/.codex/sessions/**/*.jsonl"), recursive=True):
        with open(path, errors="replace") as fh:
            for line in fh:
                if "_call" not in line:
                    continue
                try:
                    rec = json.loads(line)
                    p = rec["payload"]
                    kind = p.get("type")
                except (ValueError, KeyError, AttributeError):
                    continue
                if kind == "custom_tool_call":
                    for n, m in enumerate(JS_CMD.finditer(p.get("input") or "")):
                        lit = m.group(1)
                        body = re.sub(r"\\(.)", lambda e: {"n": "\n", "t": "\t"}.get(e.group(1), e.group(1)), lit[1:-1], flags=re.S)
                        yield f"{p.get('call_id')}:{n}", body, rec.get("timestamp")
                elif kind == "function_call" and p.get("name") in {"shell", "exec_command", "shell_command"}:
                    try:
                        a = json.loads(p.get("arguments") or "{}")
                    except ValueError:
                        continue
                    c = a.get("cmd") or a.get("command")
                    if isinstance(c, list):
                        c = c[-1] if len(c) == 3 and c[1] in {"-lc", "-c"} else shlex.join(c)
                    yield p.get("call_id"), c, rec.get("timestamp")


def antigravity_commands():
    for root, _, files in os.walk(os.path.expanduser("~/.gemini")):
        if "transcript_full.jsonl" not in files:
            continue
        with open(os.path.join(root, "transcript_full.jsonl"), errors="replace") as fh:
            for n, line in enumerate(fh):
                if "run_command" not in line:
                    continue
                try:
                    rec = json.loads(line)
                except ValueError:
                    continue
                for m, call in enumerate(rec.get("tool_calls") or []):
                    a = call.get("args") or {}
                    c = a.get("CommandLine")
                    if call.get("name") == "run_command" and isinstance(c, str):
                        if c[:1] == '"' and c[-1:] == '"':
                            try:
                                c = json.loads(c)
                            except ValueError:
                                pass
                        yield f"{root}:{n}:{m}", c, rec.get("created_at")


def daily_summary(days):
    """days: Counter of YYYY-MM-DD -> git calls, all agents together."""
    def stats(counts):
        counts = sorted(counts)
        n = len(counts)
        if not n:
            return None
        return dict(active_days=n, calls=sum(counts), mean=round(sum(counts) / n),
                    median=counts[n // 2], p90=counts[min(n - 1, int(n * 0.9))], max=counts[-1])
    if not days:
        return {}
    newest = datetime.date.fromisoformat(max(days))
    recent = lambda k: [v for d, v in days.items() if (newest - datetime.date.fromisoformat(d)).days < k]
    return dict(all=stats(days.values()), last_30_days=stats(recent(30)), last_7_days=stats(recent(7)))


def main(out_path, daily_path=None):
    result = {}
    days = collections.Counter()
    for agent, source in (("claude", claude_commands), ("codex", codex_commands), ("antigravity", antigravity_commands)):
        seen, forms = set(), collections.Counter()
        total = with_git = calls = piped_calls = env_calls = multi = 0
        first = last = None
        for ident, cmd, stamp in source():
            if not isinstance(cmd, str) or ident in seen:
                continue
            seen.add(ident)
            total += 1
            if stamp:
                day = str(stamp)[:10]
                first = min(first or day, day)
                last = max(last or day, day)
            if "git" not in cmd:
                continue
            found = list(git_calls(cmd))
            if not found:
                continue
            with_git += 1
            multi += len(found) > 1
            for (g, sub, flags, pos), piped, git_env in found:
                calls += 1
                if stamp:
                    days[str(stamp)[:10]] += 1
                piped_calls += piped
                env_calls += git_env
                forms[json.dumps([g, sub, flags, pos])] += 1
        result[agent] = dict(
            shell_calls=total, shell_calls_with_git=with_git, git_calls=calls,
            git_piped=piped_calls, git_with_git_env=env_calls, shell_calls_with_2plus_git=multi,
            first=first, last=last, forms=forms.most_common(),
        )
        print(agent, {k: v for k, v in result[agent].items() if k != "forms"}, len(forms))
    with open(out_path, "w") as fh:
        json.dump(result, fh)
    if daily_path:
        with open(daily_path, "w") as fh:
            json.dump(daily_summary(days), fh, indent=1)
        print(json.dumps(daily_summary(days)))


if __name__ == "__main__":
    main(*sys.argv[1:3])
