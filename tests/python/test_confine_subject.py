"""scripts/confine_subject.py: what it opens, and that the kernel refuses the rest."""
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SCRIPT = Path(__file__).resolve().parents[2] / "scripts/confine_subject.py"
spec = importlib.util.spec_from_file_location("confine_subject", SCRIPT)
confine_subject = importlib.util.module_from_spec(spec)
spec.loader.exec_module(confine_subject)

# One line per probe, `name=exit status`, run by the confined shell.
PROBES = r"""
probe() { name=$1; shift; "$@" >/dev/null 2>&1; echo "$name=$?"; }
probe read_denied cat closed/inside
probe list_denied ls closed
probe run_denied closed/tool
probe list_above ls .
probe read_allowed cat closed/kept/file
probe read_elsewhere cat open/file
probe write_in_denied sh -c 'echo late >closed/written'
probe read_made_later sh -c 'echo late >open/late && cat open/late'
probe read_unconfined_process cat "/proc/$1/environ"
# A build moves and hard-links its files between directories; neither brings a
# denied file to where it is read.
rename() { "$2" -c 'import os, sys; os.rename(sys.argv[1], sys.argv[2])' "$3" "$4"; }
probe move_elsewhere rename "$@" open/file open/moved/file
probe link_elsewhere ln open/moved/file open/linked
probe read_denied_once_moved sh -c '"$0" -c "import os; os.rename(\"closed/inside\", \"closed/kept/inside\")"; cat closed/kept/inside' "$2"
probe read_denied_folder_once_moved sh -c '"$0" -c "import os; os.rename(\"closed/folder\", \"open/folder\")"; cat open/folder/file' "$2"
probe read_denied_through_a_link sh -c 'ln closed/inside open/stolen; cat open/stolen'
"""


class ConfineSubjectTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        for folder in ("open/moved", "closed/kept", "closed/folder"):
            (self.root / folder).mkdir(parents=True)
        for file in ("open/file", "closed/inside", "closed/kept/file", "closed/folder/file"):
            (self.root / file).write_text("content\n")
        # A binary, as the runner is: a script is also read by its interpreter.
        shutil.copy(shutil.which("true"), self.root / "closed/tool")
        (self.root / "link").symlink_to("closed")
        self.deny, self.allow = str(self.root / "closed"), str(self.root / "closed/kept")

    def test_everything_but_the_denied_directory_is_opened(self):
        opened = confine_subject.open_paths([self.deny], [self.allow])
        below_denied = [path for path in opened if path == self.deny or path.startswith(self.deny + "/")]
        self.assertEqual(below_denied, [self.allow])
        self.assertIn(str(self.root / "open"), opened)
        self.assertIn("/usr", opened)
        # A rule on a directory above the denied one, or on a link to it, would open it.
        for above in (str(self.root), str(self.root.parent), str(self.root / "link")):
            self.assertNotIn(above, opened)
        self.assertEqual(confine_subject.open_paths(["/"], [self.allow]), [self.allow])

    @unittest.skipUnless(confine_subject.abi() >= confine_subject.ABI, "this kernel's Landlock is too old or off")
    def test_the_kernel_refuses_a_confined_program_what_is_denied(self):
        report = self.root / "open/report.json"
        result = subprocess.run(
            [sys.executable, str(SCRIPT), "--deny", self.deny, "--allow", self.allow, "--report", str(report),
             "--", "sh", "-c", PROBES, "probes", str(os.getpid()), sys.executable],
            cwd=self.root, capture_output=True, text=True, timeout=60)
        self.assertEqual(result.returncode, 0, result.stderr)
        status = dict(line.split("=") for line in result.stdout.split())
        refused = {name for name, code in status.items() if code != "0"}
        # Writing is left as it was; a directory above the denied one is not listed either.
        self.assertEqual(refused, {"read_denied", "list_denied", "run_denied", "list_above",
                                   "read_unconfined_process", "read_denied_once_moved",
                                   "read_denied_folder_once_moved", "read_denied_through_a_link"}, status)
        self.assertEqual(len(status), 14, result.stdout)
        self.assertEqual(json.loads(report.read_text()),
                         {"mode": "landlock", "abi": confine_subject.abi(),
                          "denied": [self.deny], "allowed": [self.allow]})

    def started(self, **patches):
        """What main() exits with and whether it started the program, under `patches`."""
        argv = ["confine_subject.py", "--deny", self.deny, "--", "true"]
        with mock.patch.object(sys, "argv", argv), mock.patch.object(os, "execvp") as execvp, \
                mock.patch.multiple(confine_subject, **patches):
            with self.assertRaises(SystemExit) as stopped:
                confine_subject.main()
        return str(stopped.exception), execvp.called

    def test_a_kernel_without_landlock_starts_nothing(self):
        # Landlock 1 refuses every move between directories: a build would fail.
        for version in (0, 1):
            message, started = self.started(abi=lambda: version)
            self.assertIn(f"Landlock {version}, short of the 2", message)
            self.assertFalse(started)

    def test_a_denied_directory_left_readable_starts_nothing(self):
        message, started = self.started(abi=lambda: 2, confine=lambda paths: None)
        self.assertIn(f"{self.deny} is still readable", message)
        self.assertFalse(started)


if __name__ == "__main__":
    unittest.main()
