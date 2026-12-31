"""The private store: the rubric that groups the contract's functions, and the canary token."""
import json
import os
import re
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
    flows, edge = entry.get("flows", False), entry.get("edge", False)
    return {"id": id, "name": entry["name"], "domains": entry["domains"],
            "functions": [name for name in json.loads(CONTRACT.read_text()) if name in owned],
            "areas": [area for d in domains for area in d["areas"]] + (["flows"] if flows else [])
            + (["edge"] if edge else []),
            "flows": flows, "edge": edge, "limit_min": entry["limit_min"]}


def hidden(level, public):
    """Area -> its hidden cases; `public` is the stored public cases graded beside them, by area.

    ValueError for a file no grade can be read from. The preflight prints it to a public log: it quotes no file.
    """
    areas = {area: json.loads(Path(PRIVATE, f"cases/hidden/{area}.json").read_text()) for area in level["areas"]}
    if level["edge"]:
        file, controls = "cases/hidden/edge.json", set()
        for case in areas["edge"]:
            if "class" not in case:
                controls.add(case["id"])
            elif not (isinstance(case["class"], str) and re.fullmatch(r"[a-z]\d+", case["class"])):
                # The public result names the classes that failed: an id must not describe its class.
                raise ValueError(f"{file}: the class of a case is not a lowercase letter followed by digits")
            elif case.get("control") not in controls:
                raise ValueError(f"{file}: the control of a case is no case without a class that comes before it")
        if len(controls) == len(areas["edge"]):
            raise ValueError(f"{file}: no case has a class")
        ids = [case["id"] for case in areas["edge"]]
        others = {case["id"] for group in (areas, public) for area, cases in group.items() if area != "edge"
                  for case in cases}
        if len(set(ids)) < len(ids) or others & set(ids):  # an id is a case's space and its key in the grade
            raise ValueError(f"{file}: two cases of the grade have one id")
    if not all(areas.values()):
        raise ValueError("an area has no hidden case")
    return areas
