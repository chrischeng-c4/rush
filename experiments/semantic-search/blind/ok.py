import json, sys
for f in sys.argv[1:]:
    d = json.load(open(f)); assert len({x["id"] for x in d}) == 40 and all(x["keywords"].strip() and len(x["grep"]) == 3 for x in d)
