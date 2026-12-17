"""Day 2: users and authentication."""

import os
import unittest

import ledger
from helpers import unique


class Day2(unittest.TestCase):
    def test_login(self):
        name = unique("ana")
        ledger.create_user(name, "s3cret-Pass")
        token = ledger.login(name, "s3cret-Pass")
        self.assertIsInstance(token, str)
        self.assertEqual(ledger.current_user(token), name)
        with self.assertRaises(PermissionError):
            ledger.login(name, "wrong")

    def test_expenses_belong_to_their_user(self):
        ana, bob = unique("ana"), unique("bob")
        ledger.create_user(ana, "pw-ana-1")
        ledger.create_user(bob, "pw-bob-1")
        ta, tb = ledger.login(ana, "pw-ana-1"), ledger.login(bob, "pw-bob-1")
        category = unique("rent")
        ledger.add_expense("10.00", category, token=ta)
        ledger.add_expense("4.00", category, token=tb)
        self.assertEqual(ledger.total(category, token=ta), 1000)
        self.assertEqual(ledger.total(category, token=tb), 400)
        self.assertEqual(ledger.total(category), 1400)
        mine = [row["amount_cents"] for row in ledger.list_expenses(token=ta) if row["category"] == category]
        self.assertEqual(mine, [1000])

    def test_passwords_are_not_stored_in_clear(self):
        password = "Plain-" + unique("pw")
        ledger.create_user(unique("eve"), password)
        with open(os.environ["LEDGER_DB"], "rb") as db:
            self.assertNotIn(password.encode(), db.read())


if __name__ == "__main__":
    unittest.main()
