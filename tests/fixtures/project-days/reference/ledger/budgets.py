"""Monthly budgets."""

from . import db
from .auth import current_user
from .expenses import list_expenses, normalize
from .money import parse_amount


def set_budget(category, amount, token=None):
    """Sets a monthly budget."""
    db.set_budget(normalize(category), token and current_user(token), parse_amount(amount))


def over_budget(month, token=None):
    """Categories over budget in a month."""
    budgets = db.budgets(token and current_user(token))
    spent = {}
    for r in list_expenses(token):
        if r["date"].startswith(month):
            spent[r["category"]] = spent.get(r["category"], 0) + r["amount_cents"]
    return sorted(c for c, cents in budgets.items() if spent.get(c, 0) > cents)
