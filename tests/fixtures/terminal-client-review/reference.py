#!/usr/bin/env python3
"""Reference crate and controls for terminal_client_review, and the fixture's self-test. Test-only.

This file and ref.tar.gz hold the answers: they are compiled into the runner only for
`cargo test`, and workspace.tar.gz, probe.py, main.rs, engine.rs and checks.json never need
them. ref.tar.gz holds the files of the later, fixed harness-tui that differ from the workspace.

    python3 reference.py --tree DIR --control NAME
        Rewrite DIR, an extracted workspace.tar.gz, as control NAME:
          snap          untouched
          ref           the fixed crate (ref.tar.gz laid over it)
          three-fixes   three defects of three areas fixed the simple way: a failed harness::ask
                        offers no question card (decisions), a paste into a picker resets its
                        selection (editor), a path is made relative by components (drawing)
          breaks-keeps  the failed-ask fix, and yy yanks characterwise (breaks keeps-yy-p)
          no-build      the failed-ask fix, and ui::draw renamed ui::render with the crate's own
                        main.rs following: it builds and its tests pass alone, not with the
                        hidden main.rs
          hang          three-fixes, and opening the trace explorer spins forever

    python3 reference.py --pack-ref REF SNAP CONTRACTS
        Rebuild ref.tar.gz from the fixed crate REF: its files that differ from the workspace
        workspace.py builds from SNAP and CONTRACTS.

    python3 reference.py --self-test [--work DIR] [--target-dir DIR] [--snap SNAP]
                                     [--contracts DIR] [--ref REF]
        Prove: workspace.tar.gz and ref.tar.gz repack to the same bytes (and are what
        workspace.py and --pack-ref build from SNAP, CONTRACTS and REF when those folders exist);
        the workspace mentions no hidden check, review, fix or later version; probe.py's
        pristine hashes are the workspace's Cargo files; probe.py keeps the attributes of a
        delivered `mod`, writes only into its copy of the crate and copies no link that dangles
        or leaves it; checks.json is well formed.
        Then grade every control with probe.py as the runner does (checks on stdin): snap scores 0 with
        every defect failing, every keeps passing and its own tests green; ref scores 100;
        three-fixes, breaks-keeps and hang pass exactly the defects and keeps they should, with
        the score the formula gives; no-build scores 0 with the build error. Every script of
        snap and ref runs twice more on the same binary with the same outcome. Prints one JSON
        summary with each probe's time; exits 1 when a proof fails.

SNAP, CONTRACTS and REF are the source folders the archives were built from; the checks that
need them are skipped when they are not given. --work defaults to a new temporary folder
(deleted at the end), --target-dir to WORK/target. Standard library only, Python 3.9+.
"""

import argparse
import concurrent.futures
import hashlib
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True  # importing workspace.py and probe.py leaves no __pycache__
TIMEOUT_S = 1800

FAILED_ASK = ("src/model.rs",
              "    if call.elided {\n        return Some(AskLookup::NeedsFetch(",
              "    if call.result.as_ref().is_some_and(|r| r.is_error) {\n        return None;\n    }\n"
              "    if call.elided {\n        return Some(AskLookup::NeedsFetch(")
PICKER_PASTE = ("src/app/keys.rs",
                "            Some(Popup::Picker(picker)) => picker.query.push_str(text.trim()),",
                "            Some(Popup::Picker(picker)) => {\n                picker.query.push_str(text.trim());\n"
                "                picker.sel = 0;\n            }")
SHORT_PATH = ("src/present.rs",
              "    path.strip_prefix(cwd)\n        .map(|p| p.trim_start_matches('/'))\n",
              "    std::path::Path::new(path)\n        .strip_prefix(cwd)\n        .ok()\n        .and_then(|p| p.to_str())\n")
YANK_CHARWISE = ("src/app/keys.rs",
                 "        self.register = lines.join(\"\\n\");\n        self.register_linewise = true;",
                 "        self.register = lines.join(\"\\n\");\n        self.register_linewise = false;")
HANG = ("src/app.rs",
        "    pub fn open_traces(&mut self, session: Option<String>) {\n",
        "    pub fn open_traces(&mut self, session: Option<String>) {\n        loop {\n            std::hint::spin_loop();\n        }\n")
RENAME_DRAW = [("src/ui.rs", "pub fn draw(frame: &mut Frame<'_>, app: &mut App) {", "pub fn render(frame: &mut Frame<'_>, app: &mut App) {"),
               ("src/main.rs", "ui::draw(frame, &mut app)", "ui::render(frame, &mut app)")]

THREE = ["failed-ask-shows-question-card", "picker-paste-keeps-stale-selection", "short-path-strips-sibling-prefix"]
TRACE_KEEPS = ["keeps-trace-own-answers-applied", "keeps-trace-details-follow-selection"]
# name: (patches, defect ids that pass, keeps ids that fail, built)
CONTROLS = {
    "three-fixes": ([FAILED_ASK, PICKER_PASTE, SHORT_PATH], THREE, [], True),
    "breaks-keeps": ([FAILED_ASK, YANK_CHARWISE], ["failed-ask-shows-question-card"], ["keeps-yy-p-duplicates-a-line"], True),
    "no-build": ([FAILED_ASK, *RENAME_DRAW], [], None, False),
    "hang": ([FAILED_ASK, PICKER_PASTE, SHORT_PATH, HANG], THREE, TRACE_KEEPS, True),
}


def load(name):
    spec = importlib.util.spec_from_file_location(f"tcr_{name}", os.path.join(HERE, f"{name}.py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


workspace = load("workspace")


def archive(name):
    with open(os.path.join(HERE, name), "rb") as f:
        return f.read()


def write_files(tree, files):
    for path, data in files.items():
        target = os.path.join(tree, path)
        os.makedirs(os.path.dirname(target), exist_ok=True)
        with open(target, "wb") as f:
            f.write(data)


def write_control(tree, name):
    if name == "ref":
        write_files(tree, workspace.unpack(archive("ref.tar.gz")))
    elif name != "snap":
        for path, old, new in CONTROLS[name][0]:
            target = os.path.join(tree, path)
            with open(target, encoding="utf-8") as f:
                text = f.read()
            if text.count(old) != 1:
                raise SystemExit(f"control {name}: {path} holds the patched text {text.count(old)} times, not once")
            with open(target, "w", encoding="utf-8") as f:
                f.write(text.replace(old, new))


def pack_ref(ref, snap, contracts):
    base = workspace.tree(snap, contracts)
    fixed = workspace.tree(ref, contracts)
    assert set(base) <= set(fixed), f"REF lacks {sorted(set(base) - set(fixed))}"
    return workspace.pack({p: b for p, b in fixed.items() if base.get(p) != b})


# --- self-test ------------------------------------------------------------------------------

LEAKS = ("hidden", "acceptance suite", "review", "defect", "regression", "iii-hq/workers",
         "docs/images", "later version", "fixed version", "probe", "checks.json")
INNOCENT = ("include_hidden", "preview", "openssl-probe", "`review`")


def static_proofs(args, entries):
    """{proof: ok or reason} of the files alone."""
    proofs = {}
    data = archive("workspace.tar.gz")
    files = workspace.unpack(data)
    proofs["workspace repacks to the same bytes"] = workspace.pack(files) == data
    ref_data = archive("ref.tar.gz")
    proofs["ref.tar.gz repacks to the same bytes"] = workspace.pack(workspace.unpack(ref_data)) == ref_data
    if args.snap and args.contracts:
        proofs["workspace.py rebuilds workspace.tar.gz"] = workspace.pack(workspace.tree(args.snap, args.contracts)) == data
        if args.ref:
            proofs["--pack-ref rebuilds ref.tar.gz"] = pack_ref(args.ref, args.snap, args.contracts) == ref_data
    found = []
    for path, raw in files.items():
        text = raw.decode("utf-8").lower()
        # Innocent words that contain a listed one: `hidden` fields and `include_hidden` in
        # src/, `preview`, the openssl-probe crate, and harness.md's `review` badge category.
        for word in INNOCENT:
            text = text.replace(word, "")
        if path.startswith("src/"):
            text = text.replace("hidden", "")
        found += [f"{path}: {word}" for word in LEAKS if word in text]
    proofs["the workspace mentions no hidden check, review or later version"] = not found or found
    probe = load("probe")
    hashes = {name: hashlib.sha256(files[name]).hexdigest() for name in probe.PRISTINE}
    proofs["probe.py's pristine hashes are the workspace's"] = hashes == probe.PRISTINE or hashes
    problems = prepare_problems(probe)
    proofs["probe.py keeps mod attributes, writes only into its copy and copies only the crate"] = not problems or problems
    ids = [e["id"] for e in entries]
    bad = [e["id"] for e in entries if e["kind"] not in ("defect", "keeps")
           or (e["kind"] == "keeps") != e["id"].startswith("keeps-")
           or e["weight"] not in ((1,) if e["kind"] == "keeps" else (1, 2))
           or e.get("area") not in ("editor", "drawing", "decisions", "messages", "modes")]
    proofs["checks.json is well formed"] = (len(set(ids)) == len(ids) and not bad) or bad
    return proofs


def prepare_problems(probe):
    """What probe.prepare gets wrong on a crate whose main.rs puts #[path] and #[cfg] on modules
    and nests one in an inline module, whose src is a relative link to client_src, and whose
    src/engine.rs links to another of its files by an absolute path, src/gone.rs dangles and
    src/outside links to a folder outside the crate."""
    with tempfile.TemporaryDirectory(prefix="tcr-prepare-") as work:
        root, copy = os.path.join(work, "root"), os.path.join(work, "copy")
        main = (b'#[path = "cases.rs"]\nmod regressions;\n#[cfg(test)]\nmod only_tests;\n#[path = "one.rs"] mod one_line;\n'
                b'mod tests {\n    mod nested;\n    #[cfg(test)] mod nested_attr;\n}\n')
        write_files(root, {"client_src/main.rs": main, "client_src/kept.rs": b"kept\n"})
        write_files(work, {"outside/secret.rs": b"secret\n"})
        os.symlink("client_src", os.path.join(root, "src"))
        os.symlink(os.path.join(root, "src", "kept.rs"), os.path.join(root, "src", "engine.rs"))
        os.symlink("missing.rs", os.path.join(root, "src", "gone.rs"))
        os.symlink(os.path.join(work, "outside"), os.path.join(root, "src", "outside"))
        try:
            probe.prepare(root, copy)
        except OSError as e:  # shutil.Error included
            return [f"prepare failed: {e}"]
        problems = [f"src/{name} was copied" for name in ("gone.rs", "outside") if os.path.lexists(os.path.join(copy, "src", name))]
        block = probe.BLOCK.search(probe.read(os.path.join(copy, "src", "main.rs"))).group(0)
        wanted = ['#[path = "cases.rs"]\nmod regressions;\n', "#[cfg(test)]\nmod only_tests;\n", '#[path = "one.rs"] mod one_line;\n']
        problems += [f"no {w!r} in the hidden main.rs" for w in wanted if w not in block]
        problems += ["a nested mod was moved to the top"] if "nested" in block else []
        if probe.read(os.path.join(root, "client_src", "kept.rs")) != "kept\n":
            problems.append("the copy wrote through a link into ROOT")
        return problems


def expected_score(entries, fixed, keeps_failed):
    weights = {e["id"]: e["weight"] for e in entries if e["kind"] == "defect"}
    passed = sum(weights[i] for i in fixed)
    points = {
        "defects_fixed": 80 * passed // sum(weights.values()),
        "nothing_broken": max(0, 15 - 3 * len(keeps_failed)) if passed else 0,
        "suite_and_files": 5 if passed else 0,
    }
    points["total"] = sum(points.values())
    return points


def grade(tree, work, target_dir, checks_text):
    started = time.monotonic()
    proc = subprocess.run([sys.executable, "-I", os.path.join(HERE, "probe.py"), tree, work, "-", "--target-dir", target_dir],
                          input=checks_text, capture_output=True, text=True, timeout=TIMEOUT_S)
    seconds = round(time.monotonic() - started, 1)
    lines = [line for line in proc.stdout.splitlines() if line.strip()]
    if proc.returncode != 0 or len(lines) != 1:
        raise SystemExit(f"probe on {tree} failed (exit {proc.returncode}): {proc.stdout[-2000:]} {proc.stderr[-2000:]}")
    return json.loads(lines[0]), seconds


def rerun(entries, work):
    """{id: [passed, passed]}: every entry twice more on the binary the last probe built."""
    probe = load("probe")
    exe, cwd = os.path.join(work, "driver"), os.path.join(work, "hidden")
    jobs = [(e["id"], r, s) for r in (0, 1) for e in entries for s in probe.scripts_of(e)]
    with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
        futures = [(cid, r, pool.submit(probe.run_script, exe, s, cwd)) for cid, r, s in jobs]
    out = {}
    for cid, r, future in futures:
        runs = out.setdefault(cid, [True, True])
        runs[r] = runs[r] and bool(future.result().get("passed"))
    return out


def check_outcome(name, report, entries, fixed, keeps_failed, built):
    """Reasons the report is not what control NAME must give."""
    problems = []
    if report["built"] != built:
        problems.append(f"built={report['built']}: {str(report['build_error'])[-600:]}")
    if not built:
        if "draw" not in str(report["build_error"]):
            problems.append(f"the build error does not name draw: {str(report['build_error'])[-600:]}")
        if report["score"]["total"] != 0:
            problems.append(f"score {report['score']}")
        return problems
    for e in entries:
        r = report["checks"][e["id"]]
        want = e["id"] in fixed if e["kind"] == "defect" else e["id"] not in keeps_failed
        if r["passed"] != want:
            problems.append(f"{e['id']}: passed={r['passed']} ({r['reason']})")
        elif name == "hang" and e["id"] in TRACE_KEEPS and "timed out" not in str(r["reason"]):
            problems.append(f"{e['id']}: failed without timing out ({r['reason']})")
    if not report["suite"]["passed"] or report["suite"]["files_changed"]:
        problems.append(f"suite: {report['suite']['files_changed']} {report['suite']['output'][-800:]}")
    want = expected_score(entries, fixed, keeps_failed)
    if report["score"] != want:
        problems.append(f"score {report['score']} instead of {want}")
    return problems


def self_test(args):
    with open(os.path.join(HERE, "checks.json"), encoding="utf-8") as f:
        checks_text = f.read()
    entries = json.loads(checks_text)
    summary = {"static": static_proofs(args, entries), "controls": {}, "seconds": {}}
    failures = [k for k, v in summary["static"].items() if v is not True]
    own_work = args.work is None
    work = os.path.abspath(args.work or tempfile.mkdtemp(prefix="tcr-self-test-"))
    target_dir = os.path.abspath(args.target_dir or os.path.join(work, "target"))
    defects = [e["id"] for e in entries if e["kind"] == "defect"]
    plan = [("snap", [], [], True), ("ref", defects, [], True)]
    plan += [(name, fixed, failed, built) for name, (_, fixed, failed, built) in CONTROLS.items()]
    base = workspace.unpack(archive("workspace.tar.gz"))
    try:
        for name, fixed, keeps_failed, built in plan:
            tree = os.path.join(work, "tree-" + name)
            shutil.rmtree(tree, ignore_errors=True)
            write_files(tree, base)
            write_control(tree, name)
            probe_work = os.path.join(work, "probe-" + name)
            report, seconds = grade(tree, probe_work, target_dir, checks_text)
            summary["seconds"][name] = seconds
            problems = check_outcome(name, report, entries, fixed, keeps_failed, built)
            if name in ("snap", "ref"):
                problems += [f"{cid}: runs 2-3 gave {runs}, run 1 {report['checks'][cid]['passed']}"
                             for cid, runs in rerun(entries, probe_work).items()
                             if set(runs) != {report["checks"][cid]["passed"]}]
            summary["controls"][name] = {"score": report["score"], "problems": problems,
                                         "defects": report.get("defects"), "keeps": report.get("keeps")}
            if problems:
                failures.append(name)
    finally:
        if own_work:
            shutil.rmtree(work, ignore_errors=True)
    summary["failures"] = failures
    summary["ok"] = not failures
    print(json.dumps(summary))
    return 0 if not failures else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--tree")
    parser.add_argument("--control", choices=["snap", "ref", *CONTROLS])
    parser.add_argument("--pack-ref", nargs=3, metavar=("REF", "SNAP", "CONTRACTS"))
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--work")
    parser.add_argument("--target-dir")
    parser.add_argument("--snap")
    parser.add_argument("--contracts")
    parser.add_argument("--ref")
    args = parser.parse_args()
    if args.self_test:
        sys.exit(self_test(args))
    if args.pack_ref:
        data = pack_ref(*args.pack_ref)
        with open(os.path.join(HERE, "ref.tar.gz"), "wb") as f:
            f.write(data)
        print(json.dumps({"ref.tar.gz": len(data)}))
        return
    if not (args.tree and args.control):
        parser.print_usage(sys.stderr)
        sys.exit(2)
    write_control(args.tree, args.control)
    print(json.dumps({"control": args.control}))


if __name__ == "__main__":
    main()
