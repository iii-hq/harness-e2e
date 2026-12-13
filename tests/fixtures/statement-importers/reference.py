#!/usr/bin/env python3
"""Reference importers for statement_importers, and the fixture's self-test. Test-only.

This file holds the answers: it is compiled into the runner only for `cargo test`, and gen.py
and probe.py never need it. It imports the gen.py that sits beside it.

    python3 reference.py --tree DIR --seed S --banks N [--stub-first K] [--off TRAIT]
        Write importers/_reference.py (one table-driven reader) and a two-line module
        importers/<bank>.py for every bank of the generated workspace DIR, except the first K
        banks of BANKS, which keep their stubs. --off switches one document-only trait
        (preamble, footer, continuation, ref_pattern, year_pivot) off in the reader.
        Prints {"written": [...], "stubs": [...], "off": TRAIT or null}.

    python3 reference.py --self-test [--banks N] [--seed S]
        Generate a workspace and its hidden cases (default seed 16161, N 8) in a temporary
        folder, then prove: the null workspace passes no hidden case and its public suite is
        red on every bank; `gen.py --hidden -` carries the same cases and exports as the
        files, and every probe run gets them that way on stdin, as the grader runs it; the
        reference passes every hidden case and the public suite; for
        every trait a document states and its sample does not show, the reference with that
        trait off still passes the bank's sample and fails at least one hidden case of that
        bank; every trait sentence assigned to a bank is in its document; generation is
        repeatable. Prints one JSON summary; exits 1 when a proof fails.

Standard library only, Python 3.9+. Exits 2 on bad arguments.
"""

import argparse
import base64
import importlib.util
import json
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.dont_write_bytecode = True  # importing gen.py must leave no __pycache__ beside it
OFF_TRAITS = ("preamble", "footer", "continuation", "ref_pattern", "year_pivot")
READER_KEYS = ("encoding", "sep", "columns", "names", "date", "layout", "decimal", "group",
               "cc_sign", "currency", "currency_key", "footer_word", "shown", "hidden")

# The reader written into importers/_reference.py; OFF names a trait switched off.
READER = r'''"""Table-driven reader for every bank: each importers/<bank>.py passes its settings."""

import csv
import datetime
import re

from importers.common import StatementError

OFF = None
MONTHS = ("jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec")
DATE_PATTERNS = {
    "dmy_dot": (r"([0-9]{2})\.([0-9]{2})\.([0-9]{4})", "dmy"),
    "mdy_slash": (r"([0-9]{2})/([0-9]{2})/([0-9]{4})", "mdy"),
    "iso": (r"([0-9]{4})-([0-9]{2})-([0-9]{2})", "ymd"),
    "dmy2": (r"([0-9]{2})/([0-9]{2})/([0-9]{2})", "dmy"),
    "dmon": (r"([0-9]{2})-([A-Za-z]{3})-([0-9]{4})", "dmy"),
    "compact": (r"([0-9]{4})([0-9]{2})([0-9]{2})", "ymd"),
}


def reader(cfg):
    def parse(data):
        return read(cfg, data)
    return parse


def on(cfg, trait):
    return trait != OFF and trait in cfg["hidden"]


def read(cfg, data):
    if data.startswith(b"\xef\xbb\xbf") and cfg["encoding"] == "utf8bom":
        data = data[3:]
    text = data.decode("cp1252" if cfg["encoding"] == "cp1252" else "utf-8")
    lines = text.split("\n")
    has_preamble = on(cfg, "preamble") or cfg["shown"] == "currency_preamble"
    currency = cfg["currency"]
    header = None
    rows = []
    for number, line in enumerate(lines, 1):
        if line == "":
            continue
        fields = next(csv.reader([line], delimiter=cfg["sep"], quotechar='"'))
        if header is None:
            if not has_preamble or fields[0] == cfg["names"][0]:
                header = fields
            elif cfg["shown"] == "currency_preamble" and fields[0] == cfg["currency_key"]:
                currency = fields[1]
            continue
        if on(cfg, "footer") and fields[0] == cfg["footer_word"]:
            continue
        cols = cfg["columns"]
        if on(cfg, "continuation") and len(fields) == len(cols) and rows \
                and fields[cols.index("date")] == "":
            rows[-1]["description"] += " " + fields[cols.index("desc")]
            continue
        if len(fields) != len(cols):
            raise StatementError("expected %d fields, found %d" % (len(cols), len(fields)),
                                 number)
        row = dict(zip(cols, fields))
        if "value" in row:
            parse_date(cfg, row["value"], number)
        if cfg["shown"] == "desc2":
            description = row["payee"] + " " + row["memo"]
        else:
            description = row["desc"]
        rows.append({
            "date": parse_date(cfg, row["date"], number),
            "amount_cents": parse_amount(cfg, row, number),
            "currency": row.get("currency", currency),
            "description": description,
            "reference": row.get("reference") or None,
            "balance_cents": parse_signed(cfg, row["balance"], number) if "balance" in row
            else None,
        })
    for row in rows:
        if on(cfg, "ref_pattern"):
            found = re.search(r"REF:([A-Z0-9-]+)", row["description"])
            if found:
                row["reference"] = found.group(1)
                row["description"] = row["description"][:found.start()] + " " + \
                    row["description"][found.end():]
        row["description"] = " ".join(row["description"].split())
    return rows


def parse_date(cfg, text, number):
    pattern, order = DATE_PATTERNS[cfg["date"]]
    found = re.fullmatch(pattern, text)
    try:
        if not found:
            raise ValueError(text)
        parts = dict(zip(order, found.groups()))
        month = parts["m"]
        month = MONTHS.index(month.lower()) + 1 if cfg["date"] == "dmon" else int(month)
        year = int(parts["y"])
        if cfg["date"] == "dmy2":
            year += 2000 if year <= 69 or OFF == "year_pivot" else 1900
        return datetime.date(year, month, int(parts["d"])).isoformat()
    except ValueError:
        raise StatementError("not a valid date: %r" % text, number)


def parse_number(cfg, text, number):
    point = re.escape(cfg["decimal"])
    mark = {"none": "", "mark": "," if cfg["decimal"] == "." else ".", "space": " ",
            "apostrophe": "'"}[cfg["group"]]
    whole = "[0-9]+"
    if mark:
        whole = "(?:[0-9]{1,3}(?:%s[0-9]{3})+|[0-9]+)" % re.escape(mark)
    if not re.fullmatch(whole + point + "[0-9]{2}", text):
        raise StatementError("not an amount: %r" % text, number)
    return int(re.sub("[^0-9]", "", text))


def parse_signed(cfg, text, number):
    if text.startswith("-"):
        return -parse_number(cfg, text[1:], number)
    return parse_number(cfg, text, number)


def parse_amount(cfg, row, number):
    layout = cfg["layout"]
    if layout == "debit_credit":
        debit, credit = row["debit"], row["credit"]
        if (debit == "") == (credit == ""):
            raise StatementError("exactly one of debit and credit must be filled", number)
        return -parse_number(cfg, debit, number) if debit else parse_number(cfg, credit, number)
    if layout in ("dc", "sh"):
        value = parse_number(cfg, row["amount"], number)
        out_mark, in_mark = ("D", "C") if layout == "dc" else ("S", "H")
        if row["indicator"] == out_mark:
            return -value
        if row["indicator"] == in_mark:
            return value
        raise StatementError("unknown direction %r" % row["indicator"], number)
    text = row["amount"]
    marked = False
    if layout == "signed" and text.startswith("-"):
        marked, text = True, text[1:]
    elif layout == "trailing" and text.endswith("-"):
        marked, text = True, text[:-1]
    elif layout == "parens" and text.startswith("(") and text.endswith(")"):
        marked, text = True, text[1:-1]
    value = parse_number(cfg, text, number)
    return value if marked == cfg["cc_sign"] else -value
'''


def load_gen():
    spec = importlib.util.spec_from_file_location("statement_importers_gen", HERE / "gen.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def reader_source(off):
    return READER.replace("\nOFF = None\n", "\nOFF = %r\n" % off, 1)


def write_reference(tree, seed, banks, stub_first=0, off=None):
    gen = load_gen()
    configs = gen.bank_configs(seed, banks)
    importers = Path(tree) / "importers"
    (importers / "_reference.py").write_text(reader_source(off), encoding="utf-8")
    written = []
    for bank in configs[stub_first:]:
        settings = {key: bank[key] for key in READER_KEYS}
        (importers / ("%s.py" % bank["module"])).write_text(
            "from importers._reference import reader\nparse = reader(%r)\n" % settings,
            encoding="utf-8")
        written.append(bank["module"])
    return {"written": written, "stubs": [b["module"] for b in configs[:stub_first]],
            "off": off}


# ---------------------------------------------------------------- self-test

SAMPLE_CHECK = """
import importlib, json, sys
sys.path.insert(0, sys.argv[1])
folder = sys.argv[1] + "/samples/" + sys.argv[2]
expected = json.load(open(folder + "/statement.json", encoding="utf-8"))
got = importlib.import_module("importers." + sys.argv[2]).parse(
    open(folder + "/statement." + sys.argv[3], "rb").read())
ok = got == expected and all(type(r["amount_cents"]) is int for r in got)
sys.exit(0 if ok else 1)
"""


def run(cmd, cwd=None, timeout=300):
    return subprocess.run(cmd, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          timeout=timeout)


def probe(tree, bundle, bank):
    """Run probe.py as the grader does: the cases piped on stdin, no hidden path in argv."""
    done = subprocess.run([sys.executable, "-I", "-S", str(HERE / "probe.py"), str(tree), "-",
                           bank], input=bundle, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          timeout=300)
    if done.returncode != 0:
        raise RuntimeError("probe failed for %s: %s" % (bank, done.stderr.decode()[-400:]))
    return json.loads(done.stdout)


def suite(tree):
    """(ran, failed) of the public suite, run as the acceptance text says."""
    done = run([sys.executable, "-m", "unittest", "discover", "-s", "tests", "-p", "test_*.py"],
               cwd=tree)
    out = done.stderr.decode("utf-8", "replace")
    ran = re.search(r"Ran (\d+) tests?", out)
    failed = sum(int(n) for n in re.findall(r"(?:failures|errors)=(\d+)", out))
    return (int(ran.group(1)) if ran else 0), failed, done.returncode


def tree_digest(root):
    import hashlib
    digest = hashlib.sha256()
    root = Path(root)
    for path in sorted((p for p in root.rglob("*") if p.is_file()),
                       key=lambda p: p.relative_to(root).parts):
        digest.update(path.relative_to(root).as_posix().encode() + b"\0")
        digest.update(path.read_bytes() + b"\0")
    return "sha256:" + digest.hexdigest()


def self_test(seed, n):
    gen = load_gen()
    configs = gen.bank_configs(seed, n)
    failures = []
    summary = {"seed": seed, "banks": n}
    with tempfile.TemporaryDirectory(prefix="statement-importers-") as tmp:
        tmp = Path(tmp)
        for name in ("gen", "again"):
            done = run([sys.executable, str(HERE / "gen.py"), "--seed", str(seed), "--banks",
                        str(n), "--out", str(tmp / name / "ws"), "--hidden",
                        str(tmp / name / "hidden")])
            if done.returncode != 0:
                raise RuntimeError("gen.py failed: " + done.stderr.decode()[-400:])
        ws, cases = tmp / "gen" / "ws", tmp / "gen" / "hidden" / "cases.json"
        digests = {part: tree_digest(tmp / "gen" / part) for part in ("ws", "hidden")}
        if digests != {part: tree_digest(tmp / "again" / part) for part in ("ws", "hidden")}:
            failures.append("generation is not repeatable")
        summary["digests"] = digests
        spec = json.loads(cases.read_text(encoding="utf-8"))
        summary["hidden_cases"] = len(spec["cases"])
        summary["files"] = sum(1 for p in ws.rglob("*") if p.is_file())
        done = run([sys.executable, str(HERE / "gen.py"), "--seed", str(seed), "--banks", str(n),
                    "--out", str(tmp / "piped"), "--hidden", "-"])
        cases = done.stdout  # what the grader pipes to the probe
        inline = [dict(c, data=base64.b64encode((tmp / "gen" / "hidden" / c["file"]).read_bytes())
                       .decode()) for c in spec["cases"]]
        if json.loads(cases)["cases"] != inline or tree_digest(tmp / "piped") != digests["ws"]:
            failures.append("--hidden - differs from --hidden DIR")

        null = [probe(ws, cases, b["module"]) for b in configs]
        null_passed = sum(r["passed"] for r in null)
        ran, failed, code = suite(ws)
        summary["null"] = {"passed": null_passed, "suite_ran": ran, "suite_failed": failed}
        if null_passed or ran != n or failed != n or code == 0:
            failures.append("null workspace: %d cases pass, suite ran %d failed %d"
                            % (null_passed, ran, failed))

        ref = tmp / "reference"
        shutil.copytree(ws, ref)
        write_reference(ref, seed, n)
        results = [probe(ref, cases, b["module"]) for b in configs]
        ran, failed, code = suite(ref)
        passed = sum(r["passed"] for r in results)
        summary["reference"] = {"passed": passed, "total": sum(r["total"] for r in results),
                                "suite_ran": ran, "suite_failed": failed}
        for r in results:
            for case in r["cases"]:
                if not case["passed"]:
                    failures.append("reference fails %s/%s: %s"
                                    % (r["bank"], case["name"], case.get("reason")))
        if ran != n or failed or code != 0:
            failures.append("reference suite: ran %d, failed %d" % (ran, failed))

        ablations = []
        for trait in OFF_TRAITS:
            banks = [b for b in configs if trait in b["doc_only"]]
            if not banks:
                continue
            tree = tmp / ("off-" + trait)
            shutil.copytree(ws, tree)
            write_reference(tree, seed, n, off=trait)
            for bank in banks:
                sample_ok = run([sys.executable, "-I", "-S", "-c", SAMPLE_CHECK, str(tree),
                                 bank["module"], bank["ext"]]).returncode == 0
                result = probe(tree, cases, bank["module"])
                failed_cases = [c["name"] for c in result["cases"] if not c["passed"]]
                ablations.append({"bank": bank["module"], "trait": trait,
                                  "sample_passes": sample_ok, "hidden_failed": failed_cases})
                if not sample_ok or trait not in failed_cases:
                    failures.append("ablation %s on %s: sample %s, failed %s"
                                    % (trait, bank["module"], sample_ok, failed_cases))
        summary["ablations"] = ablations

        missing = []
        checked = 0
        for bank in configs:
            doc = (ws / "formats" / ("%s.md" % bank["module"])).read_text(encoding="utf-8")
            for trait, sentence in gen.bank_sentences(bank):
                checked += 1
                if sentence not in doc:
                    missing.append("%s: %s" % (bank["module"], trait))
            for trait in bank["doc_only"]:
                if trait not in dict(gen.bank_sentences(bank)):
                    missing.append("%s: no sentence for %s" % (bank["module"], trait))
        summary["sentences"] = {"checked": checked, "missing": missing}
        failures += ["sentence missing: " + m for m in missing]

    summary["coverage"] = coverage(configs)
    if n >= 16:
        thin = [k for k, v in summary["coverage"].items() if min(v.values()) < 2]
        if thin:
            failures.append("trait values used by fewer than two banks: %s" % thin)
    summary["failures"] = failures
    summary["ok"] = not failures
    return summary


def coverage(configs):
    """How many banks use each value of each trait."""
    gen = load_gen()
    table = {
        "encoding": gen.ENCODINGS, "separator": gen.SEPARATORS, "language": gen.LANG_ORDER,
        "date": gen.DATES, "layout": gen.LAYOUTS, "decimal": gen.DECIMALS,
        "grouping": gen.GROUPS, "shown": gen.SHOWN,
        "doc_only": ["preamble", "footer", "continuation", "ref_pattern"],
    }
    keys = {"separator": "sep", "language": "lang", "grouping": "group"}
    out = {}
    for trait, values in table.items():
        counts = {}
        for value in values:
            if trait == "doc_only":
                counts[value] = sum(value in b["hidden"] for b in configs)
            else:
                counts[repr(value) if trait == "separator" else value] = sum(
                    b[keys.get(trait, trait)] == value for b in configs)
        out[trait] = counts
    return out


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--tree")
    parser.add_argument("--seed", type=int, default=16161)
    parser.add_argument("--banks", type=int, default=8)
    parser.add_argument("--stub-first", type=int, default=0)
    parser.add_argument("--off", choices=OFF_TRAITS)
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args(argv)
    if not 8 <= args.banks <= 24 or args.self_test == bool(args.tree):
        parser.error("give either --tree DIR or --self-test, with --banks 8 to 24")
    if args.self_test:
        summary = self_test(args.seed, args.banks)
        print(json.dumps(summary, sort_keys=True))
        return 0 if summary["ok"] else 1
    print(json.dumps(write_reference(args.tree, args.seed, args.banks, args.stub_first,
                                     args.off), sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
