"""grep、BM25、合併的排序。"""
import collections
import math
import re


def terms(text):
    """完整識別字、拆開的 camelCase／snake_case 部分；中文用二字組。"""
    out = []
    for ident in re.findall(r"[A-Za-z_][A-Za-z0-9_]*|\d+|[\u4e00-\u9fff]+", text):
        if ord(ident[0]) > 127:
            out.extend(ident[i:i + 2] for i in range(max(1, len(ident) - 1)))
            continue
        parts = [p.lower() for p in re.findall(r"[A-Z]+(?![a-z])|[A-Z]?[a-z]+|\d+", ident)]
        out.extend(parts)
        if len(parts) > 1:
            out.append(ident.lower())
    return out


class Bm25:
    def __init__(self, docs, k1=1.2, b=0.75):
        self.k1, self.b = k1, b
        tf = [collections.Counter(terms(d)) for d in docs]
        self.len = [sum(t.values()) for t in tf]
        self.avg = sum(self.len) / len(docs)
        df = collections.Counter(w for t in tf for w in t)
        self.idf = {w: math.log(1 + (len(docs) - n + 0.5) / (n + 0.5)) for w, n in df.items()}
        self.post = collections.defaultdict(list)
        for i, t in enumerate(tf):
            for w, n in t.items():
                self.post[w].append((i, n))

    def rank(self, query):
        score = collections.defaultdict(float)
        for w in sorted(set(terms(query))):
            for i, n in self.post.get(w, ()):
                norm = self.k1 * (1 - self.b + self.b * self.len[i] / self.avg)
                score[i] += self.idf[w] * n * (self.k1 + 1) / (n + norm)
        return sorted(score, key=lambda i: (-score[i], i))


def keywords(grep_queries):
    """agent 由題目想到的英文詞（即 grep 查詢裡的字）。"""
    return " ".join(re.sub(r"\\[bswd]|[^A-Za-z0-9_]", " ", q.replace("fn ", "")) for q in grep_queries)


def rrf(*ranks, k=60, depth=100):
    score = collections.defaultdict(float)
    for r in ranks:
        for pos, i in enumerate(r[:depth]):
            score[i] += 1 / (k + pos + 1)
    return sorted(score, key=lambda i: (-score[i], i))


class Grep:
    """等同 `grep -rniE <查詢> --include=*.rs`，再把命中行歸到所在的函式。

    排序對 grep 從寬：同一次查詢中，定義行（`fn 名稱`）命中的函式排最前，其次按命中行數。
    """

    def __init__(self, files, chunks):
        self.files = files
        self.owner = collections.defaultdict(dict)
        # 由大到小指定，內層函式覆蓋外層。
        for i, c in sorted(enumerate(chunks), key=lambda x: x[1]["start"] - x[1]["end"]):
            for line in range(c["start"], c["end"] + 1):
                self.owner[c["path"]][line] = i
        self.chunks = chunks

    def run(self, query):
        pat = re.compile(query, re.I)
        hits, size, defs = collections.Counter(), 0, set()
        for path, lines in self.files.items():
            for n, line in enumerate(lines, 1):
                if not pat.search(line):
                    continue
                size += len(f"{path}:{n}:{line}\n".encode())
                i = self.owner[path].get(n)
                if i is None:
                    continue
                hits[i] += 1
                m = re.search(r"\bfn\s+(\w+)", line)
                if m and m.group(1) == self.chunks[i]["name"] and pat.search(m.group(0)):
                    defs.add(i)
        return sorted(hits, key=lambda i: (i not in defs, -hits[i], i)), size
