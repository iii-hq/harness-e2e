"""python3 -m ledger add|total|export."""

import sys

from . import add_expense, export_csv, total
from .money import format_cents


def main(args):
    """Runs a command."""
    if args[0] == "add":
        add_expense(args[1], args[2], args[3] if len(args) > 3 else "")
    elif args[0] == "total":
        print(format_cents(total(args[1] if len(args) > 1 else None)))
    elif args[0] == "export":
        export_csv(args[1])


main(sys.argv[1:])
