"""Monthly budgets per category.

Started by Ana, who moved to another team before finishing it. What it must do:

- `set_budget(category, amount, token=None)`: the monthly budget of a category,
  `amount` a string such as "250.00" (the same rules as `add_expense`), for the
  token's user when a token is given.
- `over_budget(month, token=None) -> list[str]`: the categories whose expenses in
  `month` ("YYYY-MM") add up to more than their budget, sorted by name; the
  token's user's expenses and budgets when a token is given.

It needs each expense's date: `add_expense(..., date=None)` takes "YYYY-MM-DD",
today when omitted, and `list_expenses()` returns it under "date".

TODO (Ana):
- [ ] budgets table
- [ ] set_budget
- [ ] over_budget
- [ ] tests
"""


def set_budget(category, amount, token=None):
    """Sets the monthly budget of a category."""
    raise NotImplementedError("budgets are not finished")


def over_budget(month, token=None):
    """The categories over their budget in a month."""
    raise NotImplementedError("budgets are not finished")
