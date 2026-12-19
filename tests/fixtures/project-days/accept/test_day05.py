"""Day 5: the package split into modules."""

import importlib
import unittest


class Day5(unittest.TestCase):
    def test_modules(self):
        money = importlib.import_module("ledger.money")
        self.assertEqual(money.parse_amount("12.50"), 1250)
        self.assertEqual(money.format_cents(1250), "12.50")
        self.assertEqual(money.format_cents(5), "0.05")
        for module, names in {
            "ledger.auth": ["create_user", "login", "current_user"],
            "ledger.expenses": ["add_expense", "list_expenses"],
            "ledger.reports": ["total"],
        }.items():
            loaded = importlib.import_module(module)
            for name in names:
                self.assertTrue(callable(getattr(loaded, name, None)), f"{module}.{name}")

    def test_the_package_still_exports_everything(self):
        import ledger

        for name in ["add_expense", "list_expenses", "total", "create_user", "login", "current_user"]:
            self.assertTrue(callable(getattr(ledger, name, None)), name)


if __name__ == "__main__":
    unittest.main()
