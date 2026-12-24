#!/usr/bin/env python3
"""The Lookout grader in CI, and the slice of the answer key it needs.

`lk_ci.py watch` runs on the CI machine beside the group: it proves the grader, writes `grader.json`, waits for the
one delivery, grades it in a container of its own and writes `result.json`.
`lk_ci.py grade` is what runs in that container, as root. `lk_ci.py export-store` cuts the private store to a level.
`lk_ci.py seed` writes the seed of a level as the agent gets it, and `lk_ci.py seed-digest` prints its digest.
"""
import argparse
import contextlib
import io
import json
import os
import posixpath
import re
import shutil
import signal
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
import traceback
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent)]
# The other modules are imported where they are used: lk_private and lk_stack read the environment when imported.

NAME = "harness-e2e-lookout-grade"  # the grading container, and its network
MOUNT = "/lookout"
PASSWD = "/etc/passwd"
PATH = "/usr/sbin:/usr/bin:/sbin:/bin"
CUT = ("TASK.md", "contract/functions.json", "tests/public/cases.json")
FILES = {"work.tar": 1 << 30, "trial.json": 1 << 20, "stack-t0.yaml": 1 << 20, "stack-cut.yaml": 1 << 20}
LIMITS = ("--pids-limit", "4096", "--memory", "10g", "--cpus", "3")  # the group's container still runs beside it
PREFLIGHT_S, BASE_WAIT_S, POLL_S = 15 * 60, 10 * 60, 5
RESERVE = 1 << 20  # bytes held for the result: what a delivery writes while it is graded is on the same disk


class Refused(Exception):
    """The out folder does not hold what the runner writes there."""


def _run(command, **options):
    return subprocess.run(command, stdin=subprocess.DEVNULL, **options)


def blank(level, of, stage="copy", error=None, seconds=0):
    """A result in which nothing was delivered."""
    return {"schema": 1, "level": level, "stage": stage, "functions": {"registered": 0, "of": of}, "areas": {},
            "built": 0, "split_score": 0, "language_score": 0, "pass": False, "fail": ["start"], "breaches": 0,
            "grader": {"seconds": seconds, "error": error}}


def _write(file, value):
    """Through a rename: who reads the file sees all of it or none."""
    part = file.with_name(f".{file.name}.part")
    part.write_text(json.dumps(value) + "\n")
    os.replace(part, file)


def pinned(repo, level):
    """The level ci.json knows by that name, its default for an empty one, the commit of its answer key, and the level
    whose rules grade it."""
    config = json.loads(Path(repo, "scripts/lookout/ci.json").read_text())
    known = {config["level"]: config["store"], **config["levels"]}
    level = level or config["level"]
    if level not in known:
        raise ValueError(f"the level {level!r} is none of {', '.join(known)}")
    return level, known[level]["cases"]["commit"], known[level].get("graded_as", level)


def cut_file(repo, level, name):
    """One file of CUT at the level: its committed cut, the one of the level that grades it, or the seed's own when
    neither cuts it."""
    for holder in (level, pinned(repo, level)[2]):
        cut = _fixtures(repo, holder) / name
        if cut.exists():
            return cut
    return Path(repo, "scripts/lookout/seed", name)


def _fixtures(repo, level):
    return Path(repo, f"tests/fixtures/lookout-{level.lower()}")


def write_seed(repo, level, folder):
    """The seed with the level's committed cut in it, and the product the level starts from, in a folder it makes."""
    ignore = shutil.ignore_patterns("__pycache__", ".DS_Store")
    shutil.copytree(Path(repo, "scripts/lookout/seed"), folder, ignore=ignore)
    for name in CUT:
        shutil.copyfile(cut_file(repo, level, name), Path(folder, name))
    shutil.copytree(_fixtures(repo, level), folder, ignore=ignore, dirs_exist_ok=True)


def seed_digest(repo, level):
    """The digest of the seed as the agent gets it."""
    import lk_seed
    with tempfile.TemporaryDirectory() as folder:
        seed = Path(folder, "seed")
        write_seed(repo, level, seed)
        return lk_seed._tree_sha256(seed)


# In the grading container

def grade(args):
    os.umask(0o022)
    os.chown(args.out, 0, 0)
    os.chmod(args.out, 0o711)  # the delivery's user passes through it and cannot list it
    if args.preflight:
        _write(args.out / "preflight.json", _preflight(args))
        return 0
    started, of = time.monotonic(), 0
    try:
        _become_grader(args)
        import lk_grade
        import lk_private
        import lk_score
        of = len(lk_private.level(args.level)["functions"])
        graded = lk_grade.grade(args.snapshot, "work", str(args.out / "grade"), args.level, deadline_s=args.deadline,
                                wait_s=args.wait)
        score = lk_score.score(graded, lk_private.rubric())
        marks = lk_score.milestones(graded, score)
        # Not `breaches` or `error` of the grade: they hold text of the delivery.
        result = {**blank(args.level, of, graded["stage"]),
                  "functions": {"registered": len(graded["registered"]), "of": of}, "areas": graded["areas"],
                  "built": lk_score._mean(graded["areas"].values()), "split_score": score["split_score"] or 0,
                  "language_score": score["language_score"] or 0, "pass": marks["pass"], "fail": marks["fail"],
                  "breaches": graded["refused"]}
    except Exception as e:
        result = blank(args.level, of, error="failed")
        # Where, and not the message, which can hold text of the delivery.
        where = " < ".join(f"{Path(frame.filename).name}:{frame.lineno}"
                           for frame in reversed(traceback.extract_tb(e.__traceback__)))
        print(f"{type(e).__name__} at {where}")
        (args.out / "where.txt").write_text(f"{type(e).__name__} at {where}\n")
    result["grader"]["seconds"] = round(time.monotonic() - started)
    _write(args.out / "result.json", result)
    return 0


def _become_grader(args):
    """Root's surroundings, out of reach of the delivery's user, before any module of the grader reads them."""
    os.environ.update(LOOKOUT_DELIVERY_PATH=os.environ["PATH"], PATH=f"{args.iii}:{PATH}", HOME="/root",
                      LOOKOUT_ISOLATION=f"user:{args.uid}", LOOKOUT_PRIVATE=str(args.store))
    os.chmod(PASSWD, 0o644)
    here = os.stat(".")
    if here.st_mode & stat.S_IWOTH or here.st_uid == args.uid or (here.st_gid == args.uid
                                                                  and here.st_mode & stat.S_IWGRP):
        raise RuntimeError("the delivery's user can write the working folder")


def _preflight(args):
    """Whether this container can grade, with no delivery in it: the store's commit, and what is wrong."""
    commit, run = None, args.out / "run"
    try:
        _become_grader(args)
        import lk_grade
        import lk_private
        import lk_stack
        for area in lk_private.level(args.level)["areas"]:
            if not json.loads((args.store / f"cases/hidden/{area}.json").read_text()):
                raise ValueError("an area has no hidden case")
        commit = _run(["git", "-C", str(args.store), "rev-parse", "HEAD"], check=True, capture_output=True,
                      text=True).stdout.strip()

        def can(flag, path):
            return _run([*lk_stack.wall("/"), "/usr/bin/test", flag, str(path)]).returncode == 0
        if not can("-r", "/"):  # without this, a command that never ran would look like a closed door
            raise RuntimeError("no command runs as the delivery's user")
        for flag, paths in (("-r", (args.store, args.store / "rubric.json", args.out)),
                            ("-w", (os.getcwd(), HERE, PASSWD, *os.environ["PATH"].split(":")))):
            for path in paths:
                if can(flag, path):
                    raise RuntimeError(f"the delivery's user passes test {flag} {path}")
        lk_grade.WAIT_S = BASE_WAIT_S
        lk_stack.make_trial(str(run))
        (run / "cand").mkdir()
        collector = lk_grade.Collector(str(run / "cand"), str(run / "cand"))
        collector.finish(None)
        with lk_grade._started(collector, {}, str(run), collector.containers, ()) as (_, seen, status):
            states = {row["container"]: row["state"] for row in status or ()}
            if seen is None or not states or {state.upper() for state in states.values()} != {"READY"}:
                raise RuntimeError(f"the grading's own packages did not start: {states}")
        return {"commit": commit, "error": None}
    except Exception as e:
        log = run / "compose.log"
        tail = log.read_text(errors="replace")[-2000:] if log.is_file() else ""
        return {"commit": commit, "error": f"{type(e).__name__}: {e} {tail}".strip()}


# On the CI machine

def download_iii(args, folder):
    """The iii release of the campaign's contract, or the named one, into `<folder>/bin`, checked by its digest."""
    import prepare_execution
    if args.contract:
        cli = json.loads(Path(args.contract).read_text())["runtime"]["cli"]
    else:
        version = args.iii_version.removeprefix("iii/").removeprefix("v")
        cli = prepare_execution.cli_release(version, os.environ.get("GITHUB_TOKEN"))
        if not cli:
            raise RuntimeError(f"iii {version} publishes no archive")
    prepare_execution.install_cli(cli, folder)


def container(args, out, seconds, *command, snapshot=None):
    """Runs `lk_ci.py grade` in a fresh container; TimeoutExpired after `seconds`. Nothing of it is left."""
    out.mkdir()
    labels = [part for key, value in (("execution", os.environ.get("EXECUTION_KEY", "")), ("phase", "lookout-grade"),
                                      ("group", os.environ.get("HARNESS_E2E_CAMPAIGN_GROUP_ID", "")))
              for part in ("--label", f"harness-e2e.{key}={value}")]
    folders = {"rig": args.repo / "scripts/lookout", "store": args.store, "iii": args.work / "iii/bin",
               **({"snapshot": snapshot} if snapshot else {})}
    mounts = [part for name, path in folders.items()
              for part in ("--mount", f"type=bind,src={path},dst={MOUNT}/{name},readonly")]
    try:
        _run(["docker", "network", "create", *labels, NAME], check=True, stdout=subprocess.DEVNULL)
        with open(f"{out}.log", "wb") as log:
            _run(["docker", "run", "--rm", "--init", "--name", NAME, *labels, "--user", "0:0",
                  "--security-opt", "no-new-privileges", "--network", NAME, *LIMITS, "--workdir", "/", *mounts,
                  "--mount", f"type=bind,src={out},dst={MOUNT}/out", args.image,
                  "/usr/bin/python3", "-I", f"{MOUNT}/rig/lk_ci.py", "grade", "--level", args.graded_as,
                  "--store", f"{MOUNT}/store", "--iii", f"{MOUNT}/iii", "--out", f"{MOUNT}/out",
                  "--uid", str(args.uid), *command], stdout=log, stderr=log, timeout=seconds)
    finally:
        for command in (["rm", "-f", NAME], ["network", "rm", NAME]):
            _run(["docker", *command], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def _open(name, parent, flags=0):
    try:
        return os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | flags, dir_fd=parent)
    except OSError as e:
        raise Refused(f"{name}: {e.strerror}") from e


@contextlib.contextmanager
def _out_folder(out):
    """The open out folder. What holds it is the host's own; the folder itself can be the agent's link."""
    parent = os.open(os.path.realpath(out.parent), os.O_RDONLY | os.O_DIRECTORY)
    try:
        folder = _open(out.name, parent, os.O_DIRECTORY)
    finally:
        os.close(parent)
    try:
        yield folder
    finally:
        os.close(folder)


def handed_in(out):
    with contextlib.suppress(Refused, OSError), _out_folder(out) as folder:
        os.stat("ready", dir_fd=folder, follow_symlinks=False)
        return True
    return False


def intake(out, copy):
    """Copies the four files, which the agent can write too, and returns the digest of the copies."""
    import lk_seed
    copy.mkdir()
    with _out_folder(out) as folder:
        for name, left in FILES.items():
            source = _open(name, folder)
            try:
                if not stat.S_ISREG(os.fstat(source).st_mode):
                    raise Refused(f"{name}: not a regular file")
                with open(copy / name, "wb") as target:
                    while chunk := os.read(source, 1 << 20):
                        left -= len(chunk)
                        if left < 0:
                            raise Refused(f"{name}: too large")
                        target.write(chunk)
            finally:
                os.close(source)
    return lk_seed._tree_sha256(copy)


def _graded(args, of, snapshot):
    """What the grading container answers for the copied snapshot, and where it failed."""
    out, started, error = args.work / "grade", time.monotonic(), "failed"
    try:
        container(args, out, args.limit_minutes * 60, "--snapshot", f"{MOUNT}/snapshot", "--deadline",
                  str(args.deadline), "--wait", str(args.wait), snapshot=snapshot)
        got = json.loads((out / "result.json").read_text())
        where = out / "where.txt"
        got["level"] = args.level  # the container knows the level whose rules it grades by
        return {key: got[key] for key in blank(args.level, of)}, where.read_text().strip() if where.exists() else None
    except subprocess.TimeoutExpired:
        error, where = "timeout", "the container's time was over"
    except Exception as e:  # docker, or no result
        where = f"no result: {type(e).__name__}"
    return blank(args.level, of, error=error, seconds=round(time.monotonic() - started)), where


def watch(args):
    os.umask(0o022)  # the delivery's user must enter the iii release
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))  # its default action would leave the container
    for name in ("out", "result", "store", "work", "repo"):
        setattr(args, name, Path(os.path.abspath(getattr(args, name))))
    args.work.mkdir(exist_ok=True)
    summary = args.work / "summary.txt"
    try:
        config = json.loads((args.repo / "scripts/lookout/ci.json").read_text())
        args.level, pin, args.graded_as = pinned(args.repo, args.level)
        of = len(json.loads(cut_file(args.repo, args.level, "contract/functions.json").read_text()))
        seed = seed_digest(args.repo, args.level)
        args.image = args.image or _run(["bash", str(args.repo / "scripts/run_in_image.sh"), "image"], check=True,
                                        capture_output=True, text=True).stdout.strip()
        download_iii(args, args.work / "iii")
        container(args, args.work / "preflight", PREFLIGHT_S, "--preflight")
        found = json.loads((args.work / "preflight/preflight.json").read_text())
        if found["error"]:
            raise RuntimeError(found["error"])
        if found["commit"] != pin:
            raise RuntimeError(f"the store is at {found['commit']} and ci.json names {pin}")
        (args.result / ".reserve").write_bytes(os.urandom(RESERVE))  # zeros take no room on a disk that packs them
    except Exception as e:
        message = json.dumps({"preflight": f"{type(e).__name__}: {e}"})  # on one line
        summary.write_text(message + "\n")
        print(message, file=sys.stderr)
        return 1
    _write(args.result / "grader.json", {"schema": 1, "level": args.level, "store": pin, "grader": config["grader"],
                                         "seed": seed})
    while not handed_in(args.out):
        time.sleep(POLL_S)
    digest, where = "", None
    try:
        digest = intake(args.out, args.work / "snapshot")
        result, where = _graded(args, of, args.work / "snapshot")
    except Refused as e:
        result, where = blank(args.level, of, "snapshot"), None
        print(f"the hand-in is refused: {e}", file=sys.stderr)
    except OSError as e:  # the host's fault, such as a full disk
        result, where = blank(args.level, of, error="failed"), f"the copy of the hand-in: {type(e).__name__}"
    result["snapshot_sha256"] = digest
    # A delivery that filled the disk still gets its result, not a silence. Emptied first: the group reads this
    # folder, and removing a file that a process holds open frees nothing.
    os.truncate(args.result / ".reserve", 0)
    (args.result / ".reserve").unlink()
    _write(args.result / "result.json", result)
    summary.write_text(json.dumps({**result, **({"where": where} if where else {})}) + "\n")
    return 0


# On the owner's machine

def export_store(args):
    """The part of the store that one level's grading reads, in the fresh folder `args.folder`."""
    import lk_private
    level, rubric, store = lk_private.level(args.level), lk_private.rubric(), Path(lk_private.PRIVATE)
    if args.folder.exists() and any(args.folder.iterdir()):
        raise FileExistsError(f"{args.folder} is not empty")
    (args.folder / "cases/hidden").mkdir(parents=True)
    domains = {name: rubric["domains"][name] for name in level["domains"]}
    (args.folder / "rubric.json").write_text(json.dumps(
        {"levels": {args.level: rubric["levels"][args.level]}, "domains": domains}, indent=2) + "\n")
    for area in level["areas"]:
        shutil.copyfile(store / f"cases/hidden/{area}.json", args.folder / f"cases/hidden/{area}.json")
    # The public cases are graded on the owner's machine alone. The grader reads their index at L4: here it is empty.
    (args.folder / "cases/public-index.json").write_text("{}\n")
    if args.control:
        _cut_reference(store / "reference.tar", args.folder / "reference.tar", domains)
    others = set(json.loads(lk_private.CONTRACT.read_text())) - set(level["functions"])
    for file in filter(Path.is_file, args.folder.rglob("*")):
        if file.name == "reference.tar":  # a worker of the level may call another domain, as the contract says
            continue
        data = file.read_bytes()
        if any(re.search(re.escape(name.encode()) + rb"(?!\w)", data) for name in others):
            raise ValueError(f"{file} names a function of another domain: do not push this folder")
    print(f"{args.folder}: {', '.join(sorted(p.name for p in args.folder.rglob('*') if p.is_file()))}")
    return 0


def _cut_reference(whole, cut, domains):
    """Copies the compose file and the one worker of each domain: the one whose files name all of its functions."""
    import lk_grade
    import yaml
    with tarfile.open(whole) as source, tarfile.open(cut, "w") as target:
        members = {posixpath.normpath(member.name): member for member in source.getmembers()}
        compose = yaml.load(source.extractfile(members["worker-compose.yaml"]).read(), lk_grade._Yaml)
        folders = {key: posixpath.normpath(entry["worker"][len("path://"):])
                   for key, entry in compose["containers"].items() if entry["worker"].startswith("path://")}
        held = {key: [name for name in members if name == folder or name.startswith(f"{folder}/")]
                for key, folder in folders.items()}
        words = {key: {word for name in names if members[name].isreg()
                       for word in re.findall(rb"\w+", source.extractfile(members[name]).read())}
                 for key, names in held.items()}
        keep = []
        for domain, row in domains.items():
            wanted = {name.split("::")[1].encode() for name in row["functions"]}
            owners = [key for key in folders if wanted <= words[key]]
            if len(owners) != 1:
                raise ValueError(f"{domain}: {len(owners)} workers of the reference name all of its functions, not 1")
            keep += owners
        containers = {key: entry for key, entry in compose["containers"].items() if key not in folders or key in keep}
        for entry in containers.values():
            if "start_after" in entry:
                entry["start_after"] = [key for key in entry["start_after"] if key in containers]
        data = json.dumps({**compose, "containers": containers}, indent=2).encode()
        member = tarfile.TarInfo("worker-compose.yaml")
        member.size = len(data)
        target.addfile(member, io.BytesIO(data))
        for name in dict.fromkeys(name for key in keep for name in held[key]):
            member = members[name]
            if not (member.isreg() or member.isdir() or member.issym()):
                raise ValueError(f"{name} is not a file, a folder or a symbolic link, which the grader refuses")
            file = source.extractfile(member) if member.isreg() else None
            member.name = name
            target.addfile(member, file)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)

    def command(name, run):
        sub = commands.add_parser(name)
        sub.set_defaults(run=run)
        return sub

    def times(sub):
        sub.add_argument("--uid", type=int, default=1000, help="the user the delivery runs as")
        sub.add_argument("--deadline", type=int, default=3600, help="seconds for the whole grading")
        sub.add_argument("--wait", type=int, default=1800, help="seconds for the functions to register")

    sub = command("grade", grade)
    sub.add_argument("--level", required=True)
    sub.add_argument("--store", type=Path, required=True)
    sub.add_argument("--iii", required=True, help="the folder of the iii release")
    sub.add_argument("--out", type=Path, required=True)
    what = sub.add_mutually_exclusive_group(required=True)
    what.add_argument("--snapshot", help="the folder of the four files")
    what.add_argument("--preflight", action="store_true")
    times(sub)

    sub = command("watch", watch)
    sub.add_argument("--level", help="by default, or when empty, the `level` of ci.json")
    sub.add_argument("--out", required=True, help="where the runner hands the delivery in")
    sub.add_argument("--result", required=True, help="where the runner reads the result")
    sub.add_argument("--store", required=True)
    sub.add_argument("--work", required=True, help="a folder of the watcher's own, fresh")
    sub.add_argument("--repo", required=True)
    sub.add_argument("--image", help="by default the one run_in_image.sh names")
    release = sub.add_mutually_exclusive_group(required=True)
    release.add_argument("--contract", help="the campaign's stack-lock.json, which names the iii release")
    release.add_argument("--iii-version", help="the iii release, when there is no contract")
    sub.add_argument("--limit-minutes", type=int, default=65, help="how long the grading container may run")
    times(sub)

    sub = command("export-store", export_store)
    sub.add_argument("--level", required=True)
    sub.add_argument("--control", action="store_true", help="with the reference workers of the level")
    sub.add_argument("folder", type=Path)

    sub = command("seed", lambda args: write_seed(args.repo, pinned(args.repo, args.level)[0], args.folder) or 0)
    sub.add_argument("--level", help="by default the `level` of ci.json")
    sub.add_argument("--repo", default=HERE.parents[1])
    sub.add_argument("folder", type=Path, help="a folder that does not exist")

    sub = command("seed-digest", lambda args: print(seed_digest(args.repo, pinned(args.repo, args.level)[0])) or 0)
    sub.add_argument("--level", help="by default the `level` of ci.json")
    sub.add_argument("--repo", default=HERE.parents[1])
    args = parser.parse_args(argv)
    return args.run(args)


if __name__ == "__main__":
    sys.exit(main())
