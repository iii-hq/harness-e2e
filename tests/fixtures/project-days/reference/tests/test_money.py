import unittest
from ledger.money import parse_amount


class T(unittest.TestCase):
    def test(self):
        self.assertEqual(parse_amount("1.5"), 150)
