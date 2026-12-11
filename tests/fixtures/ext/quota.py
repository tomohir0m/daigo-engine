import json
import sys

QUOTA = {"t1": 100, "t2": 100}

req = json.load(sys.stdin)
team = req["args"][0]
rows = [[t, q] for t, q in sorted(QUOTA.items()) if team is None or t == team]
print(json.dumps(rows))
