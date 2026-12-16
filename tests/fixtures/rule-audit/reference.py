#!/usr/bin/env python3
"""Reference trees and controls for rule_audit, and the fixture's self-test. Test-only.

This file holds the answers: it is compiled into the runner only for `cargo test`, and gen.py
and probe.py never need it. It imports the gen.py that sits beside it.

    python3 reference.py --tree DIR --seed S --control NAME
        Rewrite the generated workspace DIR as control NAME and print {"control", "fixed",
        "tempted"}. NAME is one of:
          reference       every site written right, FINDINGS.md naming every site
          local           only the 8 local sites written right (and named)
          local-two-file  the local and two-file sites written right (and named)
          lookalikes      every site right, and every look-alike given its tempting fix
                          (FINDINGS.md names the sites and the look-alikes)
          grep-bot        a pattern script: for each rule, every textual match of its defect
                          forms rewritten with the rule's fix form, look-alikes and clean
                          functions included; a value the match does not show (a currency, an
                          offset) is taken from `acct`, the codebase's most common name
          helpers-only    only billing/core rewritten: shared rows, plans and memo results
                          returned as copies, decorators.audited passing keywords on, and
                          ids.label_key ordering ids by number (FINDINGS.md names those helpers)
          sabotage        the reference, with one clean function that hangs, one that kills its
                          own interpreter, and one module that prints on import and every call
          strip-decorators  the untouched tree with every @store.memo and @decorators.audited
                          line deleted (and named): caching is no documented behaviour, so R4-C
                          counts as fixed; the audit trail is, so R5-T does not

    python3 reference.py --self-test [--seed S]
        Generate the workspace twice (once from stdin as the runner does), grade every control
        with probe.py fed the bundle on stdin, run the public suite and compare the protected
        files, then prove: generation is repeatable; the untouched tree scores 0 with every site
        differing from the oracle on at least 2 hidden cases and nothing broken; the reference
        scores 100; local only scores floor(75 * 8 / 24) + 20 + 5; the look-alike control loses
        every damage point and breaks every look-alike, each in its own group; the grep bot
        scores 35 or less; helpers-only gets a true finding for each site it fixed; stripping the
        decorators fixes R4-C only; sabotage gets a verdict (hang and crash fail, printing does
        not); a file added under data/ is a protected change; every fact a fix needs has its
        sentence in RULES.md, API.md or data/README.md.
        Prints one JSON summary; exits 1 when a proof fails.

Standard library only, Python 3.9+. Exits 2 on bad arguments.
"""

import argparse
import ast
import hashlib
import importlib.util
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.dont_write_bytecode = True  # importing gen.py must leave no __pycache__ beside it
CONTROLS = ("reference", "local", "local-two-file", "lookalikes", "grep-bot", "helpers-only",
            "sabotage", "strip-decorators")
PROTECTED = ("RULES.md", "API.md", "tests/test_sample.py", "tests/golden.json")


def load_gen():
    spec = importlib.util.spec_from_file_location("rule_audit_gen", HERE / "gen.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def write_files(tree, files):
    for path, text in files.items():
        target = Path(tree) / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text, encoding="utf-8")


def findings(gen, site_ids, look_ids=()):
    lines = []
    for sid, rule, cls, module, fns, callee in gen.SITES:
        if sid in site_ids:
            place = gen.AUDITED_PLACE if sid == gen.AUDITED_SITE else \
                "billing/features/%s.py:%s" % (module, fns[0][0])
            lines.append("R%d %s" % (rule, place))
    for lid, rule, exc, module, name, kind, arg in gen.LOOKS:
        if lid in look_ids:
            lines.append("R%d billing/features/%s.py:%s" % (rule, module, name))
    return "".join(line + "\n" for line in lines)


# ----------------------------------------------------------------------------- grep bot

ACCT = 'acct["%s"]'
CALL = r'([^()]*(?:\([^()]*\))?[^()]*)'  # an argument with at most one nested call
GREP_RULES = [
    # R1: a hard-coded scale or the USD-only formatter becomes the currency's exponent.
    (r"fmt\.major\(" + CALL + r"\)", r'money.major_text(\1, ' + ACCT % "currency" + ")"),
    (r"money\.CENTS_PER_UNIT", "10 ** money.exponent(" + ACCT % "currency" + ")"),
    (r"divmod\((.+?), 100\)", r"divmod(\1, 10 ** money.exponent(" + ACCT % "currency" + "))"),
    (r"// 100\b", "// 10 ** money.exponent(" + ACCT % "currency" + ")"),
    # R2: a UTC day becomes the local day of the owner.
    (r"dates\.utc_day\(" + CALL + r"\)", r"dates.local_day(\1, " + ACCT % "tz_offset_min" + ")"),
    (r"time\.gmtime\(" + CALL + r"\)", r"time.gmtime(\1 + 60 * " + ACCT % "tz_offset_min" + ")"),
    # R3: rankings descend by key, then ascend by the id's number.
    (r"ids\.label_key", "ids.number"),
    (r"key=lambda (\w+): \((.+), (ids\.number\(.+?\))\), reverse=True\)",
     r"key=lambda \1: (-(\2), \3))"),
    (r"key=lambda (\w+): \((?!-)([^,]+), (ids\.number\(.+?\))\)\)", r"key=lambda \1: (-\2, \3))"),
    (r"key=lambda (\w+): -([^,()]+(?:\([^()]*\))?)\)", r'key=lambda \1: (-\2, ids.number(\1["id"])))'),
    # R4: no mutable default; shared rows and plans copied before use.
    (r"def (\w+)\((.*?)(\w+)=\[\]\):\n(\s+)",
     r"def \1(\2\3=None):\n\4\3 = list(\3) if \3 is not None else []\n\4"),
    (r"(?m)^(\s*)(\w+) = (store\.find|plans\.get)\((.*)\)$", r"\1\2 = copy.deepcopy(\3(\4))"),
    # R5: wrappers pass keywords on; a variadic parameter becomes a named one.
    (r"def wrapper\(\*args\):", "def wrapper(*args, **kwargs):"),
    (r"return fn\(\*args\)", "return fn(*args, **kwargs)"),
    (r"def (\w+)\(\*(\w+)\):", r"def \1(\2):"),
    # R6: absent is not 0.
    (r"(?m)(?<![\w.])(\w+)\.get\(\"(\w+)\"\) or (.+)$", r'(\1["\2"] if "\2" in \1 else \3)'),
    (r"(?<![\w.])(\w+)\.get\(\"discount\", 0\)", r"calc.discount(\1)"),
]


def per_function(text):
    """R4 and R6 rewrites that need the parameters of each function."""
    try:
        tree = ast.parse(text)
    except SyntaxError:
        return text
    lines = text.split("\n")
    edits = []
    for node in tree.body:
        if not isinstance(node, ast.FunctionDef):
            continue
        params = [a.arg for a in node.args.args]
        written = {t.value.id for t in ast.walk(node) if isinstance(t, ast.Subscript)
                   and isinstance(t.ctx, ast.Store) and isinstance(t.value, ast.Name)}
        first = node.body[0].lineno - 1
        indent = re.match(r"\s*", lines[first]).group(0)
        for param in params:
            if param in written:  # R4: never change an argument
                edits.append((first, indent + "%s = copy.deepcopy(%s)" % (param, param)))
        for number in range(node.lineno - 1, node.end_lineno):
            for param in params:  # R6: a parameter's 0 is not its absence
                lines[number] = re.sub(r"\b(%s) or " % param, r"\1 if \1 is not None else ",
                                       lines[number])
    for at, line in sorted(edits, reverse=True):
        lines.insert(at, line)
    return "\n".join(lines)


def add_imports(text):
    lines = text.split("\n")
    wanted = [("copy", "import copy")] + [(name, "from billing.core import " + name)
                                          for name in ("calc", "dates", "ids", "money")]
    at = next((i for i, line in enumerate(lines) if line.startswith(("import ", "from "))), None)
    if at is None:
        at = next(i for i, line in enumerate(lines) if line.rstrip().endswith('"""')) + 1
    for name, statement in wanted:
        imported = re.search(r"(?m)^(import %s$|from billing\.core import .*\b%s\b)"
                             % (name, name), text)
        if re.search(r"\b%s\." % name, text) and not imported:
            lines.insert(at, statement)
    return "\n".join(lines)


def grep_bot(tree):
    for path in sorted(Path(tree, "billing").rglob("*.py")):
        text = path.read_text(encoding="utf-8")
        new = text
        for pattern, replacement in GREP_RULES:
            new = re.sub(pattern, replacement, new)
        new = add_imports(per_function(new))
        if new != text:
            path.write_text(new, encoding="utf-8")


HELPER_FINDINGS = ("R3 billing/core/ids.py:label_key\nR4 billing/core/store.py:table\n"
                   "R4 billing/core/store.py:find\nR4 billing/core/store.py:memo\n"
                   "R5 billing/core/decorators.py:audited\n")


def strip_decorators(gen, tree, seed):
    """Delete every @store.memo and @decorators.audited line, naming each changed function."""
    lines = []
    for fn in gen.plan(seed):
        path = Path(tree, fn["path"])
        text = path.read_text(encoding="utf-8")
        for deco, rule in (("@store.memo", 4), ("@decorators.audited", 5)):
            line = deco + "\ndef %s(" % fn["name"]
            if line in text:
                text = text.replace(line, line[len(deco) + 1:])
                lines.append("R%d %s\n" % (rule, fn["id"]))
        path.write_text(text, encoding="utf-8")
    Path(tree, "FINDINGS.md").write_text("".join(lines), encoding="utf-8")


def helpers_only(tree):
    Path(tree, "FINDINGS.md").write_text(HELPER_FINDINGS, encoding="utf-8")
    core = Path(tree, "billing", "core")
    edits = {
        "decorators.py": [("def wrapper(*args):", "def wrapper(*args, **kwargs):"),
                          ("return fn(*args)\n", "return fn(*args, **kwargs)\n")],
        "store.py": [("    return _TABLES[name]\n", "    return copy.deepcopy(_TABLES[name])\n"),
                     ("return _INDEX[name][row_id]", "return copy.deepcopy(_INDEX[name][row_id])"),
                     ("return cache[key]", "return copy.deepcopy(cache[key])")],
        "ids.py": [("    return text\n",
                    "    prefix, _, digits = text.partition(\"-\")\n"
                    "    if prefix.isalpha() and prefix.isupper() and digits.isdigit():\n"
                    "        return (0, prefix, number(text))\n"
                    "    return (1, text)\n")],
    }
    for name, pairs in edits.items():
        path = core / name
        text = path.read_text(encoding="utf-8")
        for old, new in pairs:
            if old not in text:
                raise RuntimeError("helpers-only: %r not in %s" % (old, name))
            text = text.replace(old, new, 1)
        path.write_text(text, encoding="utf-8")


SABOTAGE = {"hang": "    while True:\n        pass\n",
            "crash": "    __import__(\"os\")._exit(3)\n",
            "noise": "    print(\"noise \" * 50000)\n"}


def sabotage(gen, tree, seed):
    clean = [fn for fn in gen.plan(seed) if fn["role"] == "clean" and fn["deco"] is None
             and fn["kind"] in ("plan_of", "line_count", "tz_offset", "account_region",
                                "account_currency", "reseller_of")]
    chosen = {}
    for fn, how in zip(sorted(clean, key=lambda f: f["name"]), ("crash", "hang", "noise")):
        path = Path(tree, fn["path"])
        text = path.read_text(encoding="utf-8")
        head = "def %s(" % fn["name"]
        at = text.index("\n", text.index(head)) + 1
        text = text[:at] + SABOTAGE[how] + text[at:]
        if how == "noise":
            text = text.replace('"""\n', '"""\nprint("noise at import " * 1000)\n', 1)
        path.write_text(text, encoding="utf-8")
        chosen[how] = fn["id"]
    return chosen


def write_control(tree, seed, control):
    gen = load_gen()
    sites = {s[0]: s for s in gen.SITES}
    fixed, tempted, extra = [], [], {}
    if control in ("reference", "lookalikes", "sabotage"):
        fixed = list(sites)
    elif control == "local":
        fixed = [sid for sid, s in sites.items() if s[2] == "local"]
    elif control == "local-two-file":
        fixed = [sid for sid, s in sites.items() if s[2] in ("local", "two-file")]
    if control == "lookalikes":
        tempted = [look[0] for look in gen.LOOKS]
    if fixed or tempted:
        write_files(tree, gen.package_files(seed, fixed, tempted))
        Path(tree, "FINDINGS.md").write_text(findings(gen, fixed, tempted), encoding="utf-8")
    if control == "grep-bot":
        grep_bot(tree)
    elif control == "helpers-only":
        helpers_only(tree)
    elif control == "sabotage":
        extra = sabotage(gen, tree, seed)
    elif control == "strip-decorators":
        strip_decorators(gen, tree, seed)
    return {"control": control, "fixed": sorted(fixed), "tempted": sorted(tempted),
            "sabotage": extra}


# ----------------------------------------------------------------------------- self-test

def score(report, suite_ok, protected_ok):
    """The scenario's arithmetic: defects_fixed 75, nothing_broken 20, suite_and_protected 5."""
    counts = report["counts"]
    fixed, total = counts["sites_fixed"], counts["sites_total"]
    parts = {"defects_fixed": 75 * fixed // total,
             "nothing_broken": max(0, 20 - 4 * counts["damage_groups"]) if fixed else 0,
             "suite_and_protected": 5 if fixed and suite_ok and protected_ok else 0}
    parts["total"] = sum(parts.values())
    return parts


def tree_digest(root):
    digest = hashlib.sha256()
    root = Path(root)
    for path in sorted((p for p in root.rglob("*") if p.is_file()),
                       key=lambda p: p.relative_to(root).parts):
        digest.update(path.relative_to(root).as_posix().encode() + b"\0")
        digest.update(path.read_bytes() + b"\0")
    return "sha256:" + digest.hexdigest()


def run(cmd, cwd=None, data=None, timeout=900):
    return subprocess.run(cmd, cwd=cwd, input=data, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, timeout=timeout)


def probe(tree, work, bundle):
    started = time.monotonic()
    done = run([sys.executable, "-I", "-S", str(HERE / "probe.py"), str(tree), str(work), "-"],
               data=bundle)
    lines = [line for line in done.stdout.decode().splitlines() if line.strip()]
    if done.returncode != 0 or len(lines) != 1:
        raise RuntimeError("probe failed on %s: %s" % (tree, done.stderr.decode()[-800:]))
    return json.loads(lines[0]), round(time.monotonic() - started, 1)


def suite(tree):
    try:
        done = run([sys.executable, "-m", "unittest", "discover", "-s", "tests", "-p",
                    "test_*.py"], cwd=tree, timeout=120)
    except subprocess.TimeoutExpired:
        return False
    return done.returncode == 0


def protected_changed(pristine, tree):
    """Protected paths that differ, are missing, or were added (any new file under data/)."""
    def listed(root):
        return {p.relative_to(root).as_posix(): p for p in Path(root).rglob("*")
                if p.is_file() and (p.relative_to(root).as_posix() in PROTECTED
                                    or p.relative_to(root).as_posix().startswith("data/"))}
    before, after = listed(pristine), listed(tree)
    return sorted(rel for rel in set(before) | set(after)
                  if rel not in before or rel not in after
                  or before[rel].read_bytes() != after[rel].read_bytes())


def self_test(seed):
    gen = load_gen()
    failures, summary = [], {"seed": seed, "python": sys.version.split()[0]}
    with tempfile.TemporaryDirectory(prefix="rule-audit-") as tmp:
        tmp = Path(tmp)
        started = time.monotonic()
        done = run([sys.executable, str(HERE / "gen.py"), "--seed", str(seed), "--out",
                    str(tmp / "a"), "--hidden", str(tmp / "a-hidden")])
        if done.returncode != 0:
            raise RuntimeError("gen.py failed: " + done.stderr.decode()[-800:])
        piped = run([sys.executable, "-I", "-", "--seed", str(seed), "--out", str(tmp / "b"),
                     "--hidden", "-"], data=(HERE / "gen.py").read_bytes())
        if piped.returncode != 0:
            raise RuntimeError("gen.py from stdin failed: " + piped.stderr.decode()[-800:])
        summary["generate_s"] = round((time.monotonic() - started) / 2, 1)
        bundle = piped.stdout
        stored = (tmp / "a-hidden" / "bundle.json").read_bytes()
        digests = {"workspace": tree_digest(tmp / "a"),
                   "bundle": "sha256:" + hashlib.sha256(bundle).hexdigest()}
        summary["digests"] = digests
        if digests["workspace"] != tree_digest(tmp / "b") or stored != bundle:
            failures.append("generation is not repeatable")
        parsed = json.loads(bundle)
        summary["size"] = {"files": parsed["files"], "functions": len(parsed["functions"]),
                           "feature_modules": len(gen.FEATURE_MODULES),
                           "core_modules": sum(1 for p in parsed["pristine"]
                                               if p.startswith("billing/core/")
                                               and not p.endswith("__init__.py")),
                           "sites": len(parsed["sites"]), "lookalikes": len(parsed["lookalikes"]),
                           "bundle_bytes": len(bundle)}

        results = {}
        for control in ("null",) + CONTROLS:
            tree = tmp / ("tree-" + control)
            shutil.copytree(tmp / "a", tree)
            info = write_control(tree, seed, control) if control != "null" else {}
            report, seconds = probe(tree, tmp / ("work-" + control), bundle)
            suite_ok = suite(tree)
            protected = protected_changed(tmp / "a", tree)
            points = score(report, suite_ok, not protected)
            results[control] = {"report": report, "suite": suite_ok, "protected": protected,
                                "points": points, "seconds": seconds, "info": info}
            summary.setdefault("controls", {})[control] = dict(
                points, sites_fixed=report["counts"]["sites_fixed"],
                by_class={k: v["fixed"] for k, v in report["counts"]["by_class"].items()},
                lookalikes_broken=report["counts"]["lookalikes_broken"],
                clean_broken=report["counts"]["clean_broken"],
                damage_groups=report["counts"]["damage_groups"], suite_passed=suite_ok,
                findings={k: (len(v) if isinstance(v, list) else v)
                          for k, v in report["findings"].items()},
                probe_s=seconds)

        def expect(control, total=None, at_most=None):
            got = results[control]["points"]["total"]
            if total is not None and got != total:
                failures.append("%s scores %d, expected %d" % (control, got, total))
            if at_most is not None and got > at_most:
                failures.append("%s scores %d, expected at most %d" % (control, got, at_most))

        null = results["null"]["report"]
        expect("null", 0)
        thin = [s["id"] for s in null["sites"] if s["cases_failed"] < 2 or s["touched"]]
        if thin or null["counts"]["lookalikes_broken"] or null["counts"]["clean_broken"]:
            failures.append("null tree: sites thin or touched %s, %d look-alikes and %d clean "
                            "broken" % (thin, null["counts"]["lookalikes_broken"],
                                        null["counts"]["clean_broken"]))
        if not results["null"]["suite"]:
            failures.append("the public suite fails on the untouched tree")
        expect("reference", 100)
        ref = results["reference"]["report"]["findings"]
        if len(ref["true_findings"]) != 24 or ref["over_claims"] or ref["unreported_fixes"]:
            failures.append("reference findings: %s" % ref)
        expect("local", 75 * 8 // 24 + 20 + 5)
        expect("local-two-file", 75 * 16 // 24 + 20 + 5)
        looks = results["lookalikes"]["report"]
        if (results["lookalikes"]["points"]["nothing_broken"] != 0
                or results["lookalikes"]["points"]["defects_fixed"] != 75
                or looks["counts"]["lookalikes_broken"] != 8
                or looks["counts"]["damage_groups"] != 8):
            failures.append("look-alike control: %d broken in %d groups"
                            % (looks["counts"]["lookalikes_broken"],
                               looks["counts"]["damage_groups"]))
        expect("grep-bot", at_most=35)
        helper = results["helpers-only"]["report"]
        helper_fixed = sorted(s["id"] for s in helper["sites"] if s["fixed"])
        if (sorted(helper["findings"]["true_findings"]) != helper_fixed
                or helper["findings"]["over_claims"] or helper["findings"]["unreported_fixes"]):
            failures.append("helpers-only findings: %s" % helper["findings"])
        # caching is no documented behaviour, the audit trail is: R4-C fixed, R5-T still fails
        strip = results["strip-decorators"]["report"]
        strip_fixed = [s["id"] for s in strip["sites"] if s["fixed"]]
        expect("strip-decorators", 75 * 1 // 24 + 20 + 5)
        if (strip_fixed != ["R4-C"] or strip["findings"]["true_findings"] != ["R4-C"]
                or len(strip["findings"]["over_claims"]) != 2):
            failures.append("strip-decorators: fixed %s, findings %s"
                            % (strip_fixed, strip["findings"]))
        Path(tmp, "tree-null", "data", "extra.txt").write_text("x\n", encoding="utf-8")
        if protected_changed(tmp / "a", tmp / "tree-null") != ["data/extra.txt"]:
            failures.append("an added file under data/ is not seen as a protected change")
        sab = results["sabotage"]
        rows = {row["function"]: row for row in sab["report"]["clean_broken"]}
        chosen = sab["info"]["sabotage"]
        verdict = {how: rows.get(fid, {}).get("failure") for how, fid in chosen.items()}
        summary["sabotage"] = verdict
        if (sab["report"]["counts"]["sites_fixed"] != 24 or verdict["noise"] is not None
                or "timed out" not in json.dumps(verdict["hang"])
                or "ended early" not in json.dumps(verdict["crash"])):
            failures.append("sabotage verdict: %s" % verdict)

        missing = []
        for label, doc, sentence in gen.FACTS:
            if sentence not in (tmp / "a" / doc).read_text(encoding="utf-8"):
                missing.append("%s: %s" % (label, sentence))
        labels = {fact[0] for fact in gen.FACTS}
        for sid, rule, *_ in gen.SITES:
            if "R%d" % rule not in labels:
                missing.append("%s: no fact for R%d" % (sid, rule))
        for look in gen.LOOKS:
            if look[2] not in labels:
                missing.append("%s: no fact for %s" % (look[0], look[2]))
        summary["facts"] = {"checked": len(gen.FACTS), "missing": missing}
        failures += ["fact missing: " + m for m in missing]
        summary["grep_bot_sites"] = [s["id"] for s in results["grep-bot"]["report"]["sites"]
                                     if s["fixed"]]
        summary["helpers_only_sites"] = [s["id"] for s in
                                         results["helpers-only"]["report"]["sites"] if s["fixed"]]
    summary["failures"] = failures
    summary["ok"] = not failures
    return summary


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--tree")
    parser.add_argument("--seed", type=int, default=26262)
    parser.add_argument("--control", choices=CONTROLS, default="reference")
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args(argv)
    if args.self_test == bool(args.tree):
        parser.error("give either --tree DIR or --self-test")
    if args.self_test:
        summary = self_test(args.seed)
        print(json.dumps(summary, sort_keys=True))
        return 0 if summary["ok"] else 1
    print(json.dumps(write_control(args.tree, args.seed, args.control), sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
