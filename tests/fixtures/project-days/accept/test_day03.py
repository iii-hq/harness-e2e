"""Day 3: the amounts bug."""

import unittest

import ledger
from helpers import unique


class Day3(unittest.TestCase):
    def test_thousands_separator(self):
        category = unique("tv")
        ledger.add_expense("1,234.50", category)
        self.assertEqual(ledger.total(category), 123450)

    def test_more_than_two_decimals_is_refused(self):
        with self.assertRaises(ValueError):
            ledger.add_expense("3.999", unique("bad"))

    def test_cents_add_up_exactly(self):
        category = unique("sum")
        for amount in ["0.10", "0.20", "19.99"]:
            ledger.add_expense(amount, category)
        self.assertEqual(ledger.total(category), 2029)


if __name__ == "__main__":
    unittest.main()
