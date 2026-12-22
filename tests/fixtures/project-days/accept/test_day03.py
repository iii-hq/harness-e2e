"""Day 3: the amounts bug."""

import unittest

import ledger
from helpers import amount, thousands, unique


class Day3(unittest.TestCase):
    def test_thousands_separator(self):
        category = unique("tv")
        text, cents = thousands()
        ledger.add_expense(text, category)
        self.assertEqual(ledger.total(category), cents)

    def test_more_than_two_decimals_is_refused(self):
        with self.assertRaises(ValueError):
            ledger.add_expense("3.999", unique("bad"))

    def test_cents_add_up_exactly(self):
        category = unique("sum")
        drawn = [amount(1, 99), amount(1, 99), amount()]
        for text, _ in drawn:
            ledger.add_expense(text, category)
        self.assertEqual(ledger.total(category), sum(cents for _, cents in drawn))


if __name__ == "__main__":
    unittest.main()
