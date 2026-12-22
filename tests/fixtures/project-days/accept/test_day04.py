"""Day 4: categories are case-insensitive and groceries is food."""

import unittest

import ledger


class Day4(unittest.TestCase):
    def test_food_and_groceries(self):
        ledger.add_expense("1.00", "Food")
        ledger.add_expense("2.00", "groceries")
        ledger.add_expense("4.00", "GROCERIES")
        self.assertEqual(ledger.total("food"), 700)
        self.assertEqual(ledger.total("Groceries"), 700)
        categories = {row["category"] for row in ledger.list_expenses()}
        self.assertIn("food", categories)
        self.assertNotIn("groceries", categories)
        self.assertNotIn("Food", categories)

    def test_other_categories_are_lower_case(self):
        ledger.add_expense("3.00", "Travel")
        self.assertEqual(ledger.total("TRAVEL"), 300)
        self.assertIn("travel", {row["category"] for row in ledger.list_expenses()})


if __name__ == "__main__":
    unittest.main()
