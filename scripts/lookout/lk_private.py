"""The private store: the rubric that groups the contract's functions, and the canary token."""
import json
import os
from pathlib import Path

PRIVATE = os.environ.get("LOOKOUT_PRIVATE", "/Volumes/USB/claude/lookout-private")
CONTRACT = Path(__file__).resolve().parent / "seed/contract/functions.json"


def rubric():
    return json.loads(Path(os.environ.get("LOOKOUT_RUBRIC") or f"{PRIVATE}/rubric.json").read_text())


def canary():
    return Path(PRIVATE, "CANARY").read_text().strip()


def level(id):
    """One slice of the contract: its functions in the contract's order, its areas in its domains' order."""
    table = rubric()
    entry = table["levels"][id]
    domains = [table["domains"][name] for name in entry["domains"]]
    owned = {name for d in domains for name in d["functions"]}
    flows = entry.get("flows", False)
    return {"id": id, "name": entry["name"], "domains": entry["domains"],
            "functions": [name for name in json.loads(CONTRACT.read_text()) if name in owned],
            "areas": [area for d in domains for area in d["areas"]] + (["flows"] if flows else []),
            "flows": flows, "limit_min": entry["limit_min"]}
