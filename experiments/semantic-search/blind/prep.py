import json, sys
src, out = sys.argv[1:3]
q = [json.loads(x) for x in open(src)]
p = [x for x in q if x["category"] == "P"]
about = {"rush": "rush: a POSIX-subset shell written in Rust for coding agents, with a background daemon and native versions of gh, glab, grep, git and Google CLIs", "helix": "helix: a modal terminal text editor written in Rust"}
for d in "ab": json.dump([{"id": x["id"], "repo": about[x["repo"]], "question": x["question"]} for x in p], open(f"{out}/{d}/questions.json", "w"), ensure_ascii=False, indent=1)
print(len(p), "purpose questions")
