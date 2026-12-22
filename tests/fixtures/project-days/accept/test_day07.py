"""Day 7: release 1.0.0."""

import os
import unittest

import ledger

ROOT = os.environ["LEDGER_PROJECT"]


class Day7(unittest.TestCase):
    def test_version(self):
        self.assertEqual(ledger.__version__, "1.0.0")

    def test_changelog(self):
        with open(os.path.join(ROOT, "CHANGELOG.md"), encoding="utf-8") as changelog:
            text = changelog.read().lower()
        self.assertIn("1.0.0", text)
        for feature in ["budget", "login"]:
            self.assertIn(feature, text)

    def test_readme(self):
        with open(os.path.join(ROOT, "README.md"), encoding="utf-8") as readme:
            self.assertIn("python3 -m ledger", readme.read())


if __name__ == "__main__":
    unittest.main()
