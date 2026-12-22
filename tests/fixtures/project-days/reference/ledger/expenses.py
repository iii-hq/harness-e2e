"""Expenses."""

import datetime

from . import db
from .auth import current_user
from .money import parse_amount


def normalize(category):
    """Lower case; groceries is food."""
    category = category.strip().lower()
    return "food" if category == "groceries" else category


def add_expense(amount, category, note="", token=None, date=None):
    """Adds an expense; returns its id."""
    cents = parse_amount(amount)
    return db.insert_expense(cents, normalize(category), note, date or datetime.date.today().isoformat(), token and current_user(token))


def list_expenses(token=None):
    """The expenses, oldest first."""
    return db.expenses(token and current_user(token))
