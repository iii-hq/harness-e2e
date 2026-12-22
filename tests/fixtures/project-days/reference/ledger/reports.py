"""Totals and exports."""

import csv

from .expenses import list_expenses, normalize
from .money import format_cents


def total(category=None, token=None):
    """The total in cents."""
    return sum(r["amount_cents"] for r in list_expenses(token) if category is None or r["category"] == normalize(category))


def export_csv(path, token=None):
    """Writes the expenses as CSV."""
    with open(path, "w", newline="", encoding="utf-8") as out:
        writer = csv.writer(out)
        writer.writerow(["date", "category", "amount", "note"])
        for r in list_expenses(token):
            writer.writerow([r["date"], r["category"], format_cents(r["amount_cents"]), r["note"]])
