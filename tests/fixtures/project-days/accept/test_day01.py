"""Day 1: the expense ledger."""

import os
import unittest

import ledger
from helpers import cli, unique


class Day1(unittest.TestCase):
    def test_add_list_total(self):
        category = unique("lunch")
        first = ledger.add_expense("12.50", category, "pasta")
        second = ledger.add_expense("7", category)
        self.assertIsInstance(first, int)
        self.assertNotEqual(first, second)
        rows = [row for row in ledger.list_expenses() if row["category"] == category]
        self.assertEqual([row["id"] for row in rows], [first, second])
        self.assertEqual([row["amount_cents"] for row in rows], [1250, 700])
        self.assertEqual(rows[0]["note"], "pasta")
        self.assertEqual(rows[1]["note"], "")
        self.assertEqual(ledger.total(category), 1950)

    def test_total_of_everything(self):
        before = ledger.total()
        ledger.add_expense("0.05", unique("misc"))
        self.assertEqual(ledger.total(), before + 5)

    def test_invalid_amounts_are_refused(self):
        for amount in ["-1", "abc", ""]:
            with self.assertRaises(ValueError, msg=amount):
                ledger.add_expense(amount, unique("bad"))

    def test_the_data_is_in_the_file_ledger_db_names(self):
        ledger.add_expense("1.00", unique("disk"))
        self.assertTrue(os.path.getsize(os.environ["LEDGER_DB"]) > 0)

    def test_command_line(self):
        category = unique("cli")
        cli("add", "3.20", category, "coffee")
        cli("add", "1.80", category)
        self.assertEqual(cli("total", category), "5.00")


if __name__ == "__main__":
    unittest.main()
