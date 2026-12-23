import importlib.util
import json
import os
import random
import re
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
SCREEN = ROOT / "scripts/lookout/screen"
NODE = shutil.which("node")  # the tests put a fake one first
# Records what it was given, then answers on the engine's port until `iii kill` leaves the stop file.
FAKE_SANDBOX = """import json, os, socket, sys
with open(sys.argv[-1]) as f:
    compose = json.load(f)
with open({tmp!r} + "/record.json", "w") as f:
    json.dump({{"argv": sys.argv[1:], "cwd": os.getcwd(), "env": dict(os.environ), "compose": compose}}, f)
s = socket.create_server(("127.0.0.1", int(compose["engine"]["url"].rsplit(":", 1)[1])))
s.settimeout(0.02)
while not os.path.exists({tmp!r} + "/stop"):
    try:
        s.accept()[0].close()
    except socket.timeout:
        pass
"""
# The console says the port it was given, unless the test names another.
FAKE_III = """import json, os, sys
with open({tmp!r} + "/calls", "a") as f:
    f.write(" ".join(sys.argv[1:]) + "\\n")
if sys.argv[1] == "kill":
    open({tmp!r} + "/stop", "w").close()
    sys.exit()
with open({tmp!r} + "/record.json") as f:
    port = json.load(f)["compose"]["containers"]["ade"]["config_override"]["http_port"]
print(json.dumps({{"http_port": int(os.environ.get("FAKE_PAGE", port))}}))
"""
# The interpreter of a venv is this fake again.
FAKE_PYTHON = """echo "$@" >> '{tmp}/built'
[ "$2" = venv ] && mkdir -p "$3/bin" && ln -s "$0" "$3/bin/python"
exit 0
"""


def load(name):
    spec = importlib.util.spec_from_file_location(name, ROOT / f"scripts/lookout/{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


VIEW = load("lk_view")
GRADE, STACK, SEED = VIEW.lk_grade, VIEW.lk_stack, VIEW.lk_seed.SEED


class LookoutView(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = os.path.realpath(tmp.name)
        self.tool = Path(self.tmp, "toolchain")
        for folder in ("bin", "cargo", "rustup"):
            (self.tool / folder).mkdir(parents=True)
        self.fake("sandbox-exec", FAKE_SANDBOX.format(tmp=self.tmp), sys.executable)
        self.fake("iii", FAKE_III.format(tmp=self.tmp), sys.executable)
        self.processes()
        self.fake("cp", 'shift 2; exec /bin/cp -R "$@"\n')  # `cp -c` clones on macOS only
        self.fake("npm", f"echo \"npm $@\" >> '{self.tmp}/built'\n")
        self.fake("node", f"echo page > \"$3\"; /bin/cp \"$2\" '{self.tmp}/data.json'\n")
        self.fake("python3", FAKE_PYTHON.format(tmp=self.tmp))
        for patch in (mock.patch.multiple(STACK, T=str(self.tool), ROOT=f"{self.tmp}/root",
                                          # Two runs of this file at once would both take the first free port.
                                          PORTS=random.sample(STACK.PORTS, len(STACK.PORTS))),
                      mock.patch.object(GRADE.lk_private, "PRIVATE", f"{self.tmp}/no-such-folder"),
                      mock.patch.object(GRADE, "CACHE", f"{self.tmp}/warm"),
                      mock.patch.object(VIEW, "POLL_S", 0.01),
                      mock.patch.dict(os.environ, PATH=f"{self.tool}/bin:/usr/bin:/bin",
                                      LOOKOUT_RUBRIC=f"{self.tmp}/no-such-file", III_URL="ws://127.0.0.1:1")):
            patch.start()
            self.addCleanup(patch.stop)
        self.addCleanup(self.end)
        work = Path(self.tmp, "work")
        (work / "api").mkdir(parents=True)
        (work / "api/iii.worker.yaml").write_text("scripts: {start: ./api}\n")
        (work / "worker-compose.yaml").write_text(json.dumps({"containers": {"api": {
            "worker": "path://./api", "working_dir": "api", "env_file": ["api/.env"],
            "scripts": {"build": "make", "run": "./api"}}, "late": {
                "worker": "path://./api", "start_after": ["api"]},
            "other": {"worker": "package://http", "version": "1.0.0"}}}))
        self.snapshot = f"{self.tmp}/mine.tar"
        subprocess.run(["tar", "-C", str(work), "-cf", self.snapshot, "."], check=True)

    def end(self):
        Path(self.tmp, "stop").touch()
        for proc in STACK._started.values():
            proc.wait(10)
        STACK._started.clear()

    def fake(self, name, body, interpreter="/bin/sh"):
        path = self.tool / "bin" / name
        path.write_text(f"#!{interpreter}\n{body}")
        path.chmod(0o755)

    def processes(self, pid=None, cwd="/", listening="exit 1", exe="/bin/sh"):
        """What `ps` and `lsof` list: nothing, or this user's `exe` running in `cwd`. Nothing listens by default."""
        now = time.strftime("%a %b %d %H:%M:%S %Y", time.localtime(time.time() + 5))
        self.fake("ps", f"echo '{pid} {os.getuid()} {now}'\n" if pid else "")
        self.fake("lsof", f"[ \"$1\" = -nP ] && {{ {listening}; exit; }}\n"
                          f"printf 'p{pid or 1}\\nfcwd\\nn{cwd}\\nftxt\\nn{exe}\\n'\n")

    def start(self):
        record = VIEW.start(self.snapshot)
        return record, json.loads(Path(self.tmp, "record.json").read_text())

    def test_view_runs_the_candidate_under_the_wall(self):
        record, started = self.start()
        view = record["view"]
        self.assertRegex(view, f"^{re.escape(self.tmp)}/root/view/mine-\\d{{8}}T\\d{{6}}Z$")
        self.assertEqual(started["argv"], ["-f", f"{view}/wall.sb", "iii", "compose", "--up", "-f",
                                           f"{view}/cand/grade-compose.yaml"])
        self.assertEqual((started["cwd"], started["env"]["HOME"]), (view, f"{view}/home"))
        self.assertNotIn("III_URL", started["env"])
        self.assertEqual(json.loads(Path(view, VIEW.RECORD).read_text()), record)
        # `--stop` trusts the record, and the owner the page and its tests: no delivered worker may write them.
        profile = Path(view, "wall.sb").read_text()
        self.assertIn(f'(deny file-write* (subpath "{view}/evidence")', profile)
        self.assertEqual(profile.splitlines()[-1], f'(deny file-write* (subpath "{view}/screen"))')
        self.assertEqual(sorted(os.listdir(f"{view}/screen")),
                         [".venv", "iii.worker.yaml", "page.js", "run-public-tests", "tests", "worker.py"])
        for name in ("run-public-tests", "tests/public/cases.json"):
            self.assertEqual(Path(view, "screen", name).read_bytes(), (SEED / name).read_bytes())
        self.assertEqual(json.loads(Path(self.tmp, "data.json").read_text()), VIEW.screen_data(SEED))
        self.assertRegex(Path(self.tmp, "built").read_text(), r"^npm ci .*\n-m venv .*\n-m pip install .*\n$")

    def test_view_adds_only_the_console_and_the_screen(self):
        record, started = self.start()
        collector, compose = GRADE.collect(self.snapshot, "work", f"{self.tmp}/graded", None)
        file = GRADE._write_compose(collector, compose, record["port"], collector.containers)  # as `_started` does
        text = Path(file).read_text().replace(f"{self.tmp}/graded", record["view"])
        ours = {key: started["compose"]["containers"].pop(key) for key in ("ade", "lookout-view")}
        self.assertEqual(started["compose"], json.loads(text))
        self.assertEqual(started["compose"]["containers"]["late"]["start_after"], ["api"])
        self.assertEqual((record["breaches"], record["containers"]),
                         (collector.breaches, GRADE.describe(collector, None)))
        self.assertEqual(record["breaches"], ["other: package http is not in the contract, dropped"])
        self.assertEqual(ours["lookout-view"], {"worker": f"path://{record['view']}/screen",
                                                "environment": {"PATH": f"{self.tool}/bin:/usr/bin:/bin"}})
        self.assertEqual((ours["ade"]["worker"], ours["ade"]["version"]), ("package://ade", VIEW.ADE_VERSION))
        self.assertEqual(ours["ade"]["environment"], {"III_CONSOLE_ONBOARDING_AUTO_OPEN": "false"})
        config = ours["ade"]["config_override"]
        self.assertEqual((config["http_host"], config["http_port_up_to"]), ("127.0.0.1", config["http_port"]))
        self.assertEqual(record["url"].split("#")[0], f"http://127.0.0.1:{config['http_port']}/")
        self.assertEqual(len({record["port"], config["http_port"]} & set(range(47100, 47200))), 2)

    def test_a_delivered_container_with_a_name_of_the_view_is_named_as_dropped(self):
        _, record = GRADE.candidate_compose(self.snapshot, "work", f"{self.tmp}/run", 47100, {"api": {"worker": "x"}})
        self.assertIn("api: dropped, the name is taken", record["breaches"])

    def test_every_path_the_view_starts_lies_in_the_view_folder_or_T(self):
        record, started = self.start()
        roots = (f"{record['view']}/", f"{self.tool}/")
        for entry in started["compose"]["containers"].values():
            paths = [entry["worker"][len("path://"):]] if entry["worker"].startswith("path://") else []
            paths += [entry[key] for key in ("working_dir",) if key in entry] + entry.get("env_file", [])
            for script in entry.get("scripts", {}).values():
                paths += GRADE.ABSOLUTE.findall(script)
            for path in paths:
                self.assertTrue((os.path.normpath(path) + "/").startswith(roots), path)
        start = GRADE._read_yaml(SCREEN / "iii.worker.yaml")["scripts"]["start"]
        self.assertEqual(GRADE.ABSOLUTE.findall(start), [])
        self.assertTrue(os.path.lexists(f"{record['view']}/screen/{start.split()[0]}"))

    def test_view_wall_denies_the_default_engine_port(self):
        self.processes(listening="printf 'COMMAND\\nx TCP 127.0.0.1:12345 (LISTEN)\\n'")
        record, _ = self.start()
        self.assertEqual(STACK.fence(record["view"]), [12345, 49134])
        self.assertIn('(deny network-outbound (remote tcp6 "*:49134"))', Path(record["view"], "wall.sb").read_text())
        # A grading's wall names only what listens.
        GRADE.candidate_compose(self.snapshot, "work", f"{self.tmp}/graded", 47100)
        self.assertEqual(STACK.fence(f"{self.tmp}/graded"), [12345])

    def test_view_reads_no_private_file(self):
        self.assertFalse(os.path.exists(GRADE.lk_private.PRIVATE))
        self.start()  # with neither the store nor its rubric there

    def test_view_stops_by_port_only(self):
        record, _ = self.start()
        with self.assertRaisesRegex(ValueError, "not a Lookout engine"):
            VIEW.stop(49134)
        with self.assertRaisesRegex(RuntimeError, "no view on port"):
            VIEW.stop(next(port for port in STACK.PORTS if port != record["port"]))
        # Its process is gone and the port answers: another stack has it now.
        with self.assertRaisesRegex(RuntimeError, "no longer the view's"):
            VIEW.stop(record["port"])
        self.assertNotIn("kill", Path(self.tmp, "calls").read_text())
        engine = record["pid"] + 1  # the engine that listens is a child of the recorded process
        self.processes(engine, record["view"], listening=f"echo {engine}")
        down = STACK.down

        def stopped(port, pid):
            down(port, pid)
            self.processes()

        with mock.patch.object(STACK, "down", stopped), \
                mock.patch.object(GRADE, "_stop", wraps=GRADE._stop) as leftovers:
            VIEW.stop(record["port"])
        leftovers.assert_called_once_with(record["view"], record["t0"], shared=True)
        self.assertEqual(Path(self.tmp, "calls").read_text().splitlines()[-1], f"kill --port {record['port']}")
        self.assertFalse(STACK._alive(record["pid"]))
        with self.assertRaisesRegex(RuntimeError, "no view on port"):
            VIEW.stop(record["port"])

    def test_a_reused_pid_is_not_the_views(self):
        record, _ = self.start()
        pid, other = record["pid"], record["pid"] + 1
        for case, seen in (("from the toolchain", {"exe": f"{self.tool}/bin/node"}),
                           ("in the old folder, another engine on the port",
                            {"cwd": record["view"], "listening": f"echo {other}"}),
                           ("another listener beside its own",
                            {"cwd": record["view"], "listening": f"echo {pid}; echo {other}"})):
            with self.subTest(case):
                self.processes(pid, **seen)
                with self.assertRaisesRegex(RuntimeError, "no longer the view's"):
                    VIEW.stop(record["port"])
        self.assertNotIn("kill", Path(self.tmp, "calls").read_text())

    def test_a_dead_view_does_not_sweep_the_toolchain(self):
        record, _ = self.start()
        self.end()
        self.processes(record["pid"] + 1, exe=f"{self.tool}/bin/node")
        with mock.patch.object(GRADE.os, "kill") as kill, \
                mock.patch.object(GRADE, "_stop", wraps=GRADE._stop) as leftovers:
            VIEW.stop(record["port"])
        kill.assert_not_called()
        leftovers.assert_called_once_with(record["view"], record["t0"], shared=False)
        self.assertFalse(Path(record["view"], VIEW.RECORD).exists())

    def test_a_view_whose_console_took_another_port_is_stopped(self):
        with mock.patch.dict(os.environ, FAKE_PAGE="3113"), self.assertRaisesRegex(RuntimeError, "took port 3113"):
            self.start()
        self.assertRegex(Path(self.tmp, "calls").read_text(), r"\nkill --port 471\d\d\n$")
        self.assertEqual(list(Path(self.tmp).glob("root/view/*/evidence/view.json")), [])

    def test_view_folder_must_not_exist(self):
        with mock.patch.object(VIEW.time, "strftime", return_value="now"):
            os.makedirs(f"{self.tmp}/root/view/mine-now")
            with self.assertRaises(FileExistsError):
                self.start()
        self.assertFalse(Path(self.tmp, "record.json").exists())

    def test_screen_data_lists_all_28_and_only_contract_ids(self):
        data = VIEW.screen_data(SEED)
        contract = json.loads((SEED / "contract/functions.json").read_text())
        self.assertEqual(len(data["functions"]), 28)
        self.assertEqual(data["functions"], {name: entry["request"] for name, entry in contract.items()})
        steps = [(case["id"], step) for case in data["sample"] for step in case["steps"]]
        self.assertLessEqual({step["function"] for _, step in steps}, set(contract))
        self.assertEqual({key for _, step in steps for key in step}, {"function", "payload"})  # no expected answer
        first = {}
        for id, step in steps:
            first.setdefault(step["function"], {**step["payload"], "space": id})
        self.assertEqual(data["examples"], first)
        cases = json.loads((SEED / "tests/public/cases.json").read_text())
        self.assertEqual([case["id"] for case in data["sample"]], [case["id"] for case in cases])

    def test_the_sample_leaves_out_the_steps_of_the_grader(self):
        seed = Path(self.tmp, "seed")
        for name, value in (("contract/functions.json", {"x::a": {"request": {}}}), ("tests/public/cases.json", [
                {"id": "p1", "steps": [{"grader": "restart"}, {"function": "x::a", "payload": {"n": 1}}]}])):
            (seed / name).parent.mkdir(parents=True)
            (seed / name).write_text(json.dumps(value))
        self.assertEqual(VIEW.screen_data(seed)["sample"],
                         [{"id": "p1", "steps": [{"function": "x::a", "payload": {"n": 1}}]}])

    def test_a_chart_is_shown_as_an_image_and_writes_nothing_into_the_page(self):
        chart = re.search(r"^function Chart\(.*?^}$", (SCREEN / "page.jsx").read_text(), re.M | re.S)[0]
        self.assertIn("{ renderer: 'none', loader: LOADER }).globalCursor(false)", chart)
        self.assertIn("<img ", chart)
        self.assertNotIn("container", chart)

    def test_views_come_from_the_engine_listing_only(self):
        if not NODE:
            self.skipTest("no node on this machine")
        source = re.search(r"^function views\(.*?^}$", (SCREEN / "page.jsx").read_text(), re.M | re.S)[0]
        rows = [("x::b", "default", "two"), ("x::a", "default", "one"), ("x::c", "side", "one"),
                ("else::d", "default", "three")]
        functions = [dict(zip(("function_id", "namespace", "worker_name"), row)) for row in rows]
        workers = [{"name": "one", "namespace": "default", "runtime": "go"},
                   {"name": "idle", "namespace": "default", "runtime": "node"}]
        args = ", ".join(map(json.dumps, (functions, workers, ["x::a", "x::b", "x::c"])))
        out = subprocess.run([NODE, "-e", f"{source}\nconsole.log(JSON.stringify(views({args})))"], check=True,
                             stdout=subprocess.PIPE, text=True).stdout
        self.assertEqual(json.loads(out), {
            "delivered": [{"name": "one", "runtime": "go", "ids": ["x::a"]},
                          {"name": "two", "runtime": "unknown", "ids": ["x::b"]}], "missing": ["x::c"]})

    def test_the_screen_names_no_contract_function(self):
        contract = json.loads((SEED / "contract/functions.json").read_text())
        text = "".join((SCREEN / name).read_text() for name in ("page.jsx", "worker.py"))
        self.assertNotIn("lookout::", text)
        for name in contract:
            self.assertNotIn(name.split("::")[1], text)
        self.assertEqual(set(re.findall(r"[\w-]+(?:::[\w-]+)+", text)), {
            "engine::functions::list", "engine::workers::list", "ade::ui::asset", "lookout-view::ui-content",
            "lookout-view::run-public-tests"})

    def test_the_worker_serves_the_page_and_counts_the_public_tests(self):
        folder = Path(self.tmp, "screen")
        folder.mkdir()
        shutil.copy(SCREEN / "worker.py", folder)
        (folder / "page.js").write_text("export default 1")
        sdk, there = mock.Mock(), {}
        sdk.register_worker.return_value.register_function = there.__setitem__
        with mock.patch.dict(sys.modules, iii=sdk):
            source = (folder / "worker.py").read_text()
            exec(compile(source, "worker.py", "exec"), {"__name__": "worker", "__file__": str(folder / "worker.py")})
        self.assertEqual(there["lookout-view::ui-content"]({"path": "lookout-view/page.js"})["content"],
                         "export default 1")
        sdk.register_worker.return_value.observe.assert_called_once_with(
            {"function_id": "ade::ui::asset", "args": {"kind": "script", "path": "lookout-view/page.js"}},
            "lookout-view::ui-content")
        tests = folder / "run-public-tests"
        tests.write_text("import sys\nprint('p1 pass')\nprint('p2 fail')\nprint('1/2')\nsys.exit(1)\n")
        self.assertEqual(there["lookout-view::run-public-tests"]({}), {"passed": 1, "total": 2, "failed": ["p2"]})
        tests.write_text("import sys\nsys.exit('no engine')\n")
        with self.assertRaisesRegex(RuntimeError, "no engine"):
            there["lookout-view::run-public-tests"]({})
