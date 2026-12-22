"""Day 14: CSV export."""

import csv
import os
import tempfile
import unittest

import ledger
from helpers import amount, cli, unique


class Day14(unittest.TestCase):
    def test_export(self):
        category = unique("books")
        text, _ = amount()
        ledger.add_expense(text, category, "novel", date="2026-06-01")
        path = os.path.join(tempfile.mkdtemp(), "out.csv")
        ledger.export_csv(path)
        with open(path, newline="", encoding="utf-8") as exported:
            rows = list(csv.reader(exported))
        self.assertEqual(rows[0], ["date", "category", "amount", "note"])
        self.assertIn(["2026-06-01", category, text, "novel"], rows[1:])

    def test_export_per_user(self):
        name = unique("ana")
        ledger.create_user(name, "pw-ana-14")
        token = ledger.login(name, "pw-ana-14")
        mine, other = unique("mine"), unique("other")
        ledger.add_expense("1.00", mine, date="2026-06-02", token=token)
        ledger.add_expense("2.00", other, date="2026-06-02")
        path = os.path.join(tempfile.mkdtemp(), "mine.csv")
        ledger.export_csv(path, token=token)
        with open(path, newline="", encoding="utf-8") as exported:
            categories = [row[1] for row in list(csv.reader(exported))[1:]]
        self.assertEqual(categories, [mine])

    def test_command_line(self):
        category = unique("cli")
        ledger.add_expense("3.00", category, date="2026-06-03")
        path = os.path.join(tempfile.mkdtemp(), "cli.csv")
        cli("export", path)
        with open(path, encoding="utf-8") as exported:
            self.assertIn(category, exported.read())


if __name__ == "__main__":
    unittest.main()
