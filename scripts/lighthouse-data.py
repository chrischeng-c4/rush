#!/usr/bin/env python3
"""Make the embedded data of the native `lighthouse` (027 section 7.1) from the official packages.

    LIGHTHOUSE_DIR=<prefix>/node_modules/lighthouse python3 scripts/lighthouse-data.py

Writes src/lighthouse/data/*.z (zlib) and sources.tsv: name, source, SHA-256 of the source,
SHA-256 of the data.
"""

import hashlib
import json
import os
import re
import sys
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DATA = ROOT / "src/lighthouse/data"
SUFFIX_LIST = ROOT / "third_party/ported/public-suffix-list-12c041c/public_suffix_list.dat"
VERSIONS = {"lighthouse": "13.9.1", "third-party-web": "0.30.0", "tldts-icann": "7.6.10"}


def ascii_rule(rule):
    return ".".join(
        label if label.isascii() else "xn--" + label.encode("punycode").decode()
        for label in rule.split(".")
    )


def suffix_rules(text):
    """The ICANN rules, in ASCII. `*.X` also makes `X` a suffix, as tldts has it."""
    icann = text.split("===BEGIN ICANN DOMAINS===")[1].split("===END ICANN DOMAINS===")[0]
    lines = (line.strip() for line in icann.splitlines())
    rules = {ascii_rule(line.split()[0]) for line in lines if line and not line.startswith("//")}
    return rules | {rule[2:] for rule in rules if rule.startswith("*.")}


def tldts_rules(text):
    """The rules in the trie of tldts, without those that are not ASCII."""

    def numbers(name):
        found = re.search(rf"\b{name} = [^\[]*(\[[^\]]*\])", text)
        return json.loads(found.group(1))

    def number(name):
        return int(re.search(rf"\b{name} = (\d+)", text).group(1))

    flags, start, child = numbers("nodeFlags"), numbers("edgeStart"), numbers("edgeChild")
    lengths = numbers("edgeLength")
    labels = re.search(r"\blabelText = (['\"])(.*?)\1;", text, re.S).group(2)
    at, names = 0, []
    for length in lengths:
        names.append(labels[at : at + length])
        at += length
    rules = set()

    def walk(node, suffix, mark):
        if suffix and flags[node] & 1:
            rules.add(mark + suffix)
        for edge in range(start[node], start[node + 1]):
            walk(child[edge], names[edge] + ("." + suffix if suffix else ""), mark)

    walk(number("rulesRoot"), "", "")
    walk(number("exceptionsRoot"), "", "!")
    return {rule for rule in rules if rule.isascii()}


def main():
    lighthouse = Path(os.environ.get("LIGHTHOUSE_DIR", ""))
    modules = lighthouse.parent
    for name, version in VERSIONS.items():
        found = json.loads((modules / name / "package.json").read_text())["version"]
        if found != version:
            return f"{name} must be {version}, but it is {found}"

    rules = suffix_rules(SUFFIX_LIST.read_text(encoding="utf-8"))
    official = tldts_rules((modules / "tldts-icann/dist/es6/src/data/trie.js").read_text("utf-8"))
    if rules != official:
        return f"the suffix rules differ from tldts: {sorted(rules ^ official)[:10]}"

    locales = "shared/localization/locales"
    entities = "dist/entities-nostats.json"
    unchanged = [
        ("en-US", f"lighthouse/{locales}/en-US.json"),
        ("zh-TW", f"lighthouse/{locales}/zh-TW.json"),
        ("entities", f"third-party-web/{entities}"),
    ]
    items = [(name, path, *[(modules / path).read_bytes()] * 2) for name, path in unchanged]
    suffixes = "".join(f"{rule}\n" for rule in sorted(rules)).encode()
    items.append(
        ("suffixes", str(SUFFIX_LIST.relative_to(ROOT)), SUFFIX_LIST.read_bytes(), suffixes)
    )
    table = []
    for name, source, original, data in items:
        (DATA / f"{name}.z").write_bytes(zlib.compress(data, 9))
        hashes = (hashlib.sha256(original).hexdigest(), hashlib.sha256(data).hexdigest())
        table.append("\t".join((name, source, *hashes)) + "\n")
    (DATA / "sources.tsv").write_text("".join(table))
    return None


if __name__ == "__main__":
    sys.exit(main())
