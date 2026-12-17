"""Amounts as integer cents."""

import re

AMOUNT = re.compile(r"^\d{1,3}(,\d{3})*(\.\d{1,2})?$|^\d+(\.\d{1,2})?$")


def parse_amount(text):
    """"12.50" -> 1250; ValueError for anything else."""
    text = str(text).strip()
    if not AMOUNT.match(text):
        raise ValueError(f"invalid amount: {text!r}")
    whole, _, cents = text.replace(",", "").partition(".")
    return int(whole) * 100 + int((cents + "00")[:2])


def format_cents(cents):
    """1250 -> "12.50"."""
    return f"{cents // 100}.{cents % 100:02d}"
