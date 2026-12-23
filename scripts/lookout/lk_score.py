#!/usr/bin/env python3
"""The split and the language of a graded delivery, by code, from the facts in its `grade.json`.

`lk_score.py <folder>/grade.json` writes `<folder>/score.json` and prints `behaviour` (the mean of the areas),
`split_score`, `language_score` and `flags`. It starts nothing and opens no file of the delivery: the text of its
manifests and lock files is in `grade.json`.
"""
import argparse
import fnmatch
import json
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import lk_private  # noqa: E402

LIVE, LIBRARY, PASS = 0.3, 0.8, 0.7
CONTAINERS = 12
LINE_MAX = 1000  # `tomllib` takes a time quadratic in the parts of a dotted key, which is on one line


def _mean(values):
    values = list(values)
    return round(sum(values) / len(values), 9) if values else None  # a mean of exactly 0.3 is not 0.29999


def _go_mod(text):
    """The module paths a `go.mod` requires, on a line of its own or in a block."""
    block = None
    for line in text.splitlines():
        words = line.split("//")[0].replace("(", " ( ").split()
        if words[1:] == ["("]:
            block = words[0]
        elif words == [")"]:
            block = None
        else:
            words = [block, *words] if block else words
            if len(words) > 1 and words[0] == "require":
                yield words[1].strip('"`')


def _go_sum(text):
    return [line.split()[0] for line in text.splitlines() if line.strip()]


def _python_name(text):
    """The name a requirement starts with, in the normal form of Python packages; None for an option or a comment."""
    found = re.match(r"\s*([A-Za-z0-9][A-Za-z0-9._-]*)", text) if isinstance(text, str) else None
    return found and re.sub(r"[-_.]+", "-", found[1]).lower()


def _requirements(text):
    return map(_python_name, text.splitlines())


def _toml(text):
    import tomllib  # Python 3.11
    if any(len(line) > LINE_MAX for line in text.split("\n")):  # a library it hides costs a flag, not the score
        return {}
    try:
        return tomllib.loads(text)
    except (ValueError, RecursionError):  # the delivery's own mistake: a broken file names nothing
        return {}


def _items(value, kind):
    return value if isinstance(value, kind) else kind()


def _pyproject(text):
    data = _toml(text)
    project = _items(data.get("project"), dict)
    groups = (_items(project.get("optional-dependencies"), dict), _items(data.get("dependency-groups"), dict))
    lists = [project.get("dependencies"), *(rows for group in groups for rows in group.values())]
    return [_python_name(row) for rows in lists for row in _items(rows, list)]


def _uv_lock(text):
    return [_python_name(row.get("name")) for row in _items(_toml(text).get("package"), list) if isinstance(row, dict)]


def _json(text):
    try:
        # An integer stays text: Python 3.9 converts a long one in a time quadratic in its digits.
        return _items(json.loads(text, parse_int=str), dict)
    except (ValueError, RecursionError):
        return {}


def _package_json(text):
    data = _json(text)
    for key in ("dependencies", "optionalDependencies", "peerDependencies", "devDependencies"):
        for name, spec in _items(data.get(key), dict).items():
            alias = re.match(r"npm:(@?[^@]+)", spec) if isinstance(spec, str) else None
            yield alias[1] if alias else name


def _package_lock(text):
    """The installed packages of a lock of npm 7 or later; an entry has a `name` when its folder has another one."""
    for path, row in _items(_json(text).get("packages"), dict).items():
        if "node_modules/" in path:  # not the project itself or a workspace
            yield _items(row, dict).get("name") or path.rpartition("node_modules/")[2]


def _cargo_toml(text):
    data = _toml(text)
    for table in (data, *_items(data.get("target"), dict).values()):
        for name, spec in _items(_items(table, dict).get("dependencies"), dict).items():
            yield _items(spec, dict).get("package", name)


def _cargo_lock(text):
    """The crates of a lock that come from elsewhere: the project's own have no `source`."""
    rows = _items(_toml(text).get("package"), list)
    return [row.get("name") for row in rows if isinstance(row, dict) and "source" in row]


READERS = {"go": {"go.mod": _go_mod, "go.sum": _go_sum},
           "python": {"requirements*.txt": _requirements, "pyproject.toml": _pyproject, "uv.lock": _uv_lock},
           "node": {"package.json": _package_json, "package-lock.json": _package_lock},
           "rust": {"Cargo.toml": _cargo_toml, "Cargo.lock": _cargo_lock}}


def _names(worker, row):
    """Whether a manifest or a lock file of the worker names the library of an accepted row."""
    wanted = _python_name(row["dependency"]) if row["runtime"] == "python" else row["dependency"]
    return any(wanted in read(text) for files in (worker["manifests"], worker["locks"]) for name, text in files.items()
               for pattern, read in READERS.get(row["runtime"], {}).items() if fnmatch.fnmatchcase(name, pattern))


def score(grade, rubric):
    """The two scores over the domains of the grade's level, each `None` where it does not apply."""
    domains = {name: rubric["domains"][name] for name in rubric["levels"][grade["level"]]["domains"]}
    registered, flags = grade["registered"], []

    def owning(functions):
        return list(dict.fromkeys(registered[name] for name in functions if name in registered))

    live = {name: _mean(grade["areas"][area] for area in d["areas"]) >= LIVE for name, d in domains.items()}
    owners = {name: owning(d["functions"]) for name, d in domains.items()}
    partition = [{"worker": worker, "domains": [name for name in domains if worker in owners[name]]}
                 for worker in dict.fromkeys(worker for names in owners.values() for worker in names)]
    merged = [row for row in partition if len(row["domains"]) > 1]
    flags += ["MERGE:" + "+".join(row["domains"]) for row in merged]
    if len(grade["containers"]) > CONTAINERS:
        flags.append("OVERSPLIT")
    split, language = {}, {}
    for name in domains if len(domains) > 1 else ():
        answers = [grade["stops"].get(key, {}).get(name) for key in grade["containers"] if key not in owners[name]]
        if live[name] and None in answers:
            flags.append(f"STOPS_MISSING:{name}")
        # No other container to stop: the probe with everything up is the test. An older grade scores as it did.
        answers = answers or [grade.get("probed", {}).get(name, True)]
        split[name] = int(live[name] and all(answers) and not any(name in row["domains"] for row in merged))
    for name, d in domains.items():
        if not d["scored"]:
            continue
        workers = {worker: grade["workers"].get(worker, {"runtime": None, "manifests": {}, "locks": {}})
                   for worker in owning(d["lib_functions"])}
        rows = {worker: [row for row in d["accepted"] if row["runtime"] == facts["runtime"]]
                for worker, facts in workers.items()}
        passes = live[name] and bool(workers) and round(grade["lib_pass"].get(name, 0), 9) >= LIBRARY
        language[name] = int(passes and all(rows.values()))
        if passes and not language[name]:
            flags.append(f"TABLE_GAP:{name}")
        elif passes:
            flags += [f"MANIFEST_MISSING:{worker}" for worker, facts in workers.items()
                      if not any(_names(facts, row) for row in rows[worker])]
    return {"live": live, "owners": owners, "partition": partition, "split": split, "language": language,
            "flags": list(dict.fromkeys(flags)), "split_score": _mean(split.values()),
            "language_score": _mean(language.values())}


def milestones(grade, score):
    """How far a grade came, rung by rung, and whether its level passes. A rung that does not apply is `None`.

    `counts` has [reached, of how many] over the domains a rung applies to. `why` is, for a domain that lacks a
    function, the outcome of each container that could have held it: one that owns another function of the domain,
    or none of the level's, or else every container. `fail` names the marks the level missed.
    """
    table, registered, areas = lk_private.rubric()["domains"], grade["registered"], grade["areas"]
    domains = {}
    for name, live in score["live"].items():
        reg = all(function in registered for function in table[name]["functions"])
        elsewhere = set(registered.values()) - set(score["owners"][name])
        rows = {key: row for key, row in grade["containers"].items() if key not in elsewhere} or grade["containers"]
        why = None if reg else {key: {"code": row["ready_code"], "lang_files": row["lang_files"]}
                                for key, row in rows.items()}
        domains[name] = {"reg": reg, "live": live, "why": why,
                         **{rung: bool(score[key][name]) if name in score[key] else None
                            for rung, key in (("lang", "language"), ("own", "split"))}}
    rungs = {rung: [row[rung] for row in domains.values() if row[rung] is not None]
             for rung in ("reg", "live", "lang", "own")}
    if grade["level"] == "L4":  # it passes on the mean alone, and its domains are read one by one
        fail = [] if _mean(areas.values()) >= PASS else ["built"]
    else:
        fail = [] if grade["stage"] == "graded" else ["start"]
        fail += [f"reg:{name}" for name, row in domains.items() if not row["reg"]]
        fail += [f"area:{area}" for area, value in areas.items() if round(value, 9) < PASS]
        fail += [f"{rung}:{name}" for rung in ("lang", "own") for name, row in domains.items() if row[rung] is False]
    return {"start": grade["stage"], "domains": domains,
            "flows": round(areas["flows"], 9) >= LIVE if "flows" in areas else None,
            "counts": {rung: [sum(values), len(values)] for rung, values in rungs.items()},
            "pass": not fail, "fail": fail}


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("grade", type=Path, help="the `grade.json` of a grading")
    path = parser.parse_args().grade
    grade = json.loads(path.read_text())
    result = score(grade, lk_private.rubric())
    (path.parent / "score.json").write_text(json.dumps(result, indent=2) + "\n")
    print("behaviour", _mean(grade["areas"].values()))
    for name in ("split_score", "language_score"):
        print(name, "n/a" if result[name] is None else result[name])
    print("flags", *result["flags"] or ["none"])


if __name__ == "__main__":
    main()
