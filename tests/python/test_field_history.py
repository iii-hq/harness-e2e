import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[2] / "scripts" / "field_history.py"


class FieldHistoryTest(unittest.TestCase):
    def test_a_bug_belongs_to_the_release_before_the_one_that_shipped_its_fix(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "workers"
            git = lambda *a: subprocess.run(["git", "-C", repo, *a], check=True, capture_output=True, text=True).stdout
            repo.mkdir()
            git("init", "-q")
            git("-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "a")
            git("tag", "harness/v1.9.0")
            git("-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "b")
            git("tag", "harness/v1.10.0")
            git("-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "fix")
            fix = git("rev-parse", "HEAD").strip()
            git("tag", "harness/v1.11.0")
            catalog = Path(tmp) / "bugs.json"
            catalog.write_text(json.dumps({"entries": [
                {"id": "lost-wake", "fix": fix, "bug_title": "t", "critical": True, "category": "c",
                 "scenarios": ["timer_wake"], "criteria": [], "date": "2026-12-01"}]}))
            out = Path(tmp) / "field.json"
            subprocess.run([sys.executable, SCRIPT, repo, out, "--catalog", catalog], check=True, capture_output=True)
            releases = {r["version"]: r for r in json.loads(out.read_text())["releases"]}
            # 1.10.0 sorts after 1.9.0 and had the bug 1.11.0 fixed.
            self.assertEqual(list(releases), ["1.9.0", "1.10.0", "1.11.0"])
            self.assertEqual([b["id"] for b in releases["1.10.0"]["bugs"]], ["lost-wake"])
            self.assertEqual(releases["1.10.0"]["next"], "1.11.0")
            self.assertFalse(releases["1.9.0"]["bugs"] or releases["1.11.0"]["bugs"])


if __name__ == "__main__":
    unittest.main()
