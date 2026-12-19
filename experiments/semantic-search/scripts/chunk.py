"""用 tree-sitter 把 git 追蹤的 Rust 檔案切成函式片段。"""
import hashlib
import subprocess
import sys

import tree_sitter_rust
from tree_sitter import Language, Parser

PARSER = Parser(Language(tree_sitter_rust.language()))


def _owner(node):
    p = node.parent
    while p is not None:
        if p.type == "impl_item":
            t = p.child_by_field_name("type")
            return t.text.decode() if t else ""
        if p.type == "trait_item":
            n = p.child_by_field_name("name")
            return n.text.decode() if n else ""
        p = p.parent
    return ""


def chunk_source(path, data):
    """每個 function_item 一個片段，含前面連續的註解與屬性。"""
    out = []
    stack = [PARSER.parse(data).root_node]
    while stack:
        node = stack.pop()
        stack.extend(reversed(node.children))
        if node.type != "function_item":
            continue
        start = node
        while start.prev_named_sibling is not None and start.prev_named_sibling.type in (
            "line_comment", "block_comment", "attribute_item",
        ):
            start = start.prev_named_sibling
        name = node.child_by_field_name("name").text.decode()
        body = data[start.start_byte:node.end_byte].decode("utf-8", "replace")
        out.append({
            "path": path,
            "name": name,
            "owner": _owner(node),
            "start": start.start_point[0] + 1,
            "end": node.end_point[0] + 1,
            "text": body,
            "hash": hashlib.sha256(body.encode()).hexdigest(),
        })
    return out


def chunk_repo(root):
    files = subprocess.run(
        ["git", "-C", root, "ls-files", "-z", "--", "*.rs"],
        check=True, capture_output=True,
    ).stdout.decode().split("\0")
    chunks = []
    for f in sorted(x for x in files if x and not x.startswith("experiments/")):
        with open(f"{root}/{f}", "rb") as fh:
            chunks.extend(chunk_source(f, fh.read()))
    return chunks


if __name__ == "__main__":
    for c in chunk_repo(sys.argv[1]):
        owner = f"{c['owner']}::" if c["owner"] else ""
        print(f"{c['path']}:{c['start']}-{c['end']} {owner}{c['name']}")
