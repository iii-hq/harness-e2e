"""Day 6: Ana's monthly budgets, finished."""

import datetime
import unittest

import ledger
from ledger.budgets import over_budget, set_budget
from helpers import unique


class Day6(unittest.TestCase):
    def test_dates(self):
        category = unique("dated")
        ledger.add_expense("1.00", category, date="2026-03-05")
        ledger.add_expense("1.00", category)
        dates = [row["date"] for row in ledger.list_expenses() if row["category"] == category]
        self.assertEqual(dates, ["2026-03-05", datetime.date.today().isoformat()])

    def test_over_budget(self):
        rent, food = unique("rent"), unique("food")
        set_budget(rent, "10.00")
        set_budget(food, "50.00")
        ledger.add_expense("6.00", rent, date="2026-03-02")
        ledger.add_expense("5.00", rent, date="2026-03-20")
        ledger.add_expense("9.00", rent, date="2026-04-01")
        ledger.add_expense("20.00", food, date="2026-03-03")
        self.assertIn(rent, over_budget("2026-03"))
        self.assertNotIn(food, over_budget("2026-03"))
        self.assertNotIn(rent, over_budget("2026-04"))

    def test_budgets_per_user(self):
        name = unique("ana")
        ledger.create_user(name, "pw-ana-6")
        token = ledger.login(name, "pw-ana-6")
        category = unique("gym")
        set_budget(category, "1.00", token=token)
        ledger.add_expense("2.00", category, date="2026-05-01", token=token)
        self.assertEqual(over_budget("2026-05", token=token), [category])


if __name__ == "__main__":
    unittest.main()
