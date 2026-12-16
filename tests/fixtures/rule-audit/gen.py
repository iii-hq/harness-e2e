#!/usr/bin/env python3
"""Generate the rule_audit workspace and its hidden acceptance bundle (pilot size).

Usage:
    python3 gen.py --seed S --out DIR [--hidden DIR | --hidden -]
    python3 -I - --seed S --out DIR --hidden -        # how the runner runs it, from stdin

--out DIR receives the workspace:
    RULES.md, API.md, data/README.md
    data/sample/{currencies.csv, plans.json, accounts.json, invoices.json, payments.json, usage.json}
    billing/__init__.py, billing/core/ (10 helper modules), billing/features/ (32 modules)
    tests/test_sample.py, tests/golden.json  (one positional call of every public function)
The package breaks the rules of RULES.md at 24 sites (6 rules x 4 sites: 8 local, 8 two-file and
8 call-path) and holds 8 look-alikes that a documented exception makes right.

--hidden - writes no hidden file and prints ONE JSON line, the bundle the grader pipes to
`probe.py ROOT WORK -`; --hidden DIR writes the same JSON to DIR/bundle.json and prints a
summary line instead. Without --hidden it prints {"files": int}. The bundle:
    {"seed": S, "files": int,
     "datasets": {"h1"|"h2"|"h3": {"currencies": csv text, "plans"|"accounts"|"invoices"|
                  "payments"|"usage": [rows]}},
     "functions": [{"id": "billing/features/<m>.py:<f>", "module", "name", "params", "variadic",
                    "trail": bool (API.md says each call appends to decorators.AUDIT_TRAIL),
                    "role": "site"|"lookalike"|"clean", "special": site or look-alike id or null,
                    "calls": {dataset: [positional args]},
                    "expected": {dataset: [{"r": result} or {"e": [class, code]},
                                           plus "a": args after the call when one is a list or
                                           a dict, and "t": what the call appended to
                                           AUDIT_TRAIL when "trail"]}}],
     "sites": [{"id", "rule", "family", "class", "functions": [function ids],
                "places": [file:function]}],
     "lookalikes": [{"id", "rule", "exception", "function"}],
     "pristine": {path: text of every file under billing/}}
The expected values come from the oracle (the same package with every site written right), run
here in a subprocess of this interpreter from a temporary folder that is deleted before exit.

The output depends only on S: own SplitMix64, integer money, sorted writes, "\\n" newlines, no
clock. Standard library only, Python 3.9+. Embedded in the runner with include_str!: keep it one
file. reference.py imports it for package_files, SITES, LOOKS and FACTS. Exits 2 on bad arguments.
"""

import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
import textwrap

MASK = (1 << 64) - 1


class Rng:
    """SplitMix64."""

    def __init__(self, seed):
        self.state = seed & MASK

    def next(self):
        self.state = (self.state + 0x9E3779B97F4A7C15) & MASK
        z = self.state
        z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & MASK
        z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & MASK
        return z ^ (z >> 31)

    def below(self, n):
        return self.next() % n

    def randint(self, lo, hi):
        return lo + self.below(hi - lo + 1)

    def choice(self, seq):
        return seq[self.below(len(seq))]

    def chance(self, num, den):
        return self.below(den) < num

    def shuffle(self, seq):
        for i in range(len(seq) - 1, 0, -1):
            j = self.below(i + 1)
            seq[i], seq[j] = seq[j], seq[i]


def fnv64(text):
    h = 0xCBF29CE484222325
    for byte in text.encode("utf-8"):
        h = ((h ^ byte) * 0x100000001B3) & MASK
    return h


def stream(seed, label):
    return Rng(seed ^ fnv64(label))


# ----------------------------------------------------------------------------- domain

CURRENCIES = [("BHD", 3), ("CLP", 0), ("EUR", 2), ("JPY", 0), ("KWD", 3), ("USD", 2)]
CODES = [code for code, _ in CURRENCIES]
OFFSETS = [-720, -600, -480, -300, -210, -60, 0, 60, 330, 345, 540, 570, 780, 840]
REGIONS = ["east", "north", "south", "west"]
METRICS = ["api_calls", "seats", "storage_gb"]
SKUS = ["api", "base", "seat", "storage", "support"]
NAMES = ["Acme", "Birch", "Cobalt", "Dune", "Ember", "Fjord", "Garnet", "Harbor", "Iris",
         "Juniper", "Kestrel", "Lumen", "Maple", "Nimbus", "Onyx", "Pike", "Quartz", "Rook"]
PLAN_NAMES = ["Basic", "Growth", "Pro", "Scale", "Team"]
DAY0 = 1767225600  # 2026-01-01T00:00:00Z
MONTHS = ["2026-01", "2026-02", "2026-03", "2026-04"]
DAYS = ["2026-01-31", "2026-02-01", "2026-03-01", "2026-03-15", "2026-04-01"]
UNKNOWN = {"accounts": "ACC-9999", "invoices": "INV-9999", "payments": "PAY-9999",
           "plans": "PLN-999"}
TWINS = [(9, 10), (7, 13), (5, 12), (8, 11), (60, 104)]  # string order != number order
DATASETS = ["h1", "h2", "h3"]
CURRENCIES_CSV = "code,exponent\n" + "".join("%s,%d\n" % pair for pair in CURRENCIES)

# ----------------------------------------------------------------------------- core modules

CORE = {}
CORE["billing/__init__.py"] = '''\
"""Billing: invoices, billing days, rankings and usage figures for a subscription business."""
'''
CORE["billing/core/__init__.py"] = '''\
"""Shared helpers of the billing package."""
'''
CORE["billing/features/__init__.py"] = '''\
"""The public functions API.md lists, one module per feature."""
'''
CORE["billing/core/errors.py"] = '''\
"""Errors of the billing package."""

CODES = {
    "accounts": "unknown_account",
    "invoices": "unknown_invoice",
    "payments": "unknown_payment",
    "plans": "unknown_plan",
}
"""The code of the BillingError raised for an id that is not in a table, by table name."""


class BillingError(Exception):
    """A billing failure. `code` says which: a value of CODES, "unknown_currency" or "not_usd"."""

    def __init__(self, code, detail=""):
        super().__init__("%s %s" % (code, detail))
        self.code = code
'''
CORE["billing/core/store.py"] = '''\
"""Read access to one dataset folder (data/README.md).

The folder is the one the BILLING_DATA environment variable names, or data/sample beside the
package when it is unset. table() and find() return the shared cached rows: every caller gets the
same objects, so a caller must never change them (RULES.md R4). table_copy() returns a deep copy
that the caller may change. memo() caches a function's results; a cached result is shared in the
same way. reset() drops every cache.
"""

import copy
import csv
import functools
import json
import os

from billing.core import errors

_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
_TABLES = {}
_INDEX = {}
_MEMOS = []


def folder():
    """The dataset folder in use."""
    return os.environ.get("BILLING_DATA") or os.path.join(_ROOT, "data", "sample")


def table(name):
    """The shared rows of table `name`, in file order. Never change them."""
    if name not in _TABLES:
        path = os.path.join(folder(), name)
        if name == "currencies":
            with open(path + ".csv", encoding="utf-8", newline="") as stream:
                rows = [{"code": row["code"], "exponent": int(row["exponent"])}
                        for row in csv.DictReader(stream)]
        else:
            with open(path + ".json", encoding="utf-8") as stream:
                rows = json.load(stream)
        _TABLES[name] = rows
    return _TABLES[name]


def table_copy(name):
    """A deep copy of the rows of table `name`, which the caller may change."""
    return copy.deepcopy(table(name))


def find(name, row_id):
    """The shared row of table `name` whose id is row_id. Never change it.

    Raises errors.BillingError with the code errors.CODES gives for the table when no row has
    that id.
    """
    if name not in _INDEX:
        _INDEX[name] = {row["id"]: row for row in table(name)}
    try:
        return _INDEX[name][row_id]
    except (KeyError, TypeError):
        raise errors.BillingError(errors.CODES[name], repr(row_id)) from None


def memo(fn):
    """Caches fn's result for each set of arguments. A cached result is shared by every caller:
    never change it."""
    cache = {}
    _MEMOS.append(cache)

    @functools.wraps(fn)
    def wrapper(*args, **kwargs):
        key = json.dumps([args, kwargs], sort_keys=True)
        if key not in cache:
            cache[key] = fn(*args, **kwargs)
        return cache[key]

    return wrapper


def reset():
    """Drops every cached table and memo result, so the next read loads the folder again."""
    _TABLES.clear()
    _INDEX.clear()
    for cache in _MEMOS:
        cache.clear()
'''
CORE["billing/core/money.py"] = '''\
"""Amounts and currencies. An amount is an int count of the minor unit of its currency."""

from billing.core import errors, store

CENTS_PER_UNIT = 100
"""Minor units per major unit for the old USD exporter. USD only: every other currency has its
own exponent (see exponent())."""


def exponent(code):
    """The exponent of currency `code` (its digits after the point), from currencies.csv."""
    for row in store.table("currencies"):
        if row["code"] == code:
            return row["exponent"]
    raise errors.BillingError("unknown_currency", repr(code))


def major_text(amount, code):
    """The major-unit text of `amount` in currency `code` (RULES.md R1): "-" when negative, the
    whole part, then "." and exactly exponent(code) digits unless the exponent is 0."""
    digits = exponent(code)
    sign = "-" if amount < 0 else ""
    whole, part = divmod(abs(amount), 10 ** digits)
    if digits == 0:
        return sign + str(whole)
    return "%s%d.%0*d" % (sign, whole, digits, part)
'''
CORE["billing/core/fmt.py"] = '''\
"""Text formats kept from the USD-only exporter."""


def major(cents):
    """USD only: an amount in US cents as dollars text with two decimals, such as "12.50".
    Other currencies have other exponents: money.major_text handles every currency."""
    sign = "-" if cents < 0 else ""
    dollars, rest = divmod(abs(cents), 100)
    return "%s%d.%02d" % (sign, dollars, rest)
'''
CORE["billing/core/dates.py"] = '''\
"""Calendar days of UTC timestamps (int seconds since 1970-01-01T00:00:00Z)."""

import datetime

_EPOCH = datetime.date(1970, 1, 1)


def utc_day(ts):
    """The UTC calendar date of ts, as YYYY-MM-DD."""
    return (_EPOCH + datetime.timedelta(days=ts // 86400)).isoformat()


def local_day(ts, offset_min):
    """The calendar date of ts at a local time offset_min minutes east of UTC (west when
    negative), as YYYY-MM-DD: the UTC date of ts + 60 * offset_min."""
    return utc_day(ts + 60 * offset_min)
'''
CORE["billing/core/ids.py"] = '''\
"""Row ids such as "INV-12": a table prefix, "-", then the number of the id."""


def number(row_id):
    """The number of an id, as an int: number("INV-12") == 12."""
    return int(row_id.rsplit("-", 1)[1])


def label_key(text):
    """The sort key of a text label: the text itself, so labels sort alphabetically, as text
    ("INV-10" before "INV-9"). For names, regions, metrics and other words."""
    return text
'''
CORE["billing/core/plans.py"] = '''\
"""Plans of the dataset (plans.json)."""

from billing.core import store


def get(plan_id):
    """The shared plan row whose id is plan_id, from store.find: never change it (RULES.md R4).
    Raises BillingError unknown_plan."""
    return store.find("plans", plan_id)
'''
CORE["billing/core/calc.py"] = '''\
"""Invoice amounts (API.md, Terms), in minor units of the invoice's currency."""

from billing.core import plans


def gross(inv):
    """The sum of qty * unit_price over the invoice's lines."""
    return sum(line["qty"] * line["unit_price"] for line in inv["lines"])


def discount(inv):
    """The invoice's discount: its own `discount` field when present, even 0; when absent, the
    default_discount of the plan named by the invoice's own plan_id (RULES.md R6)."""
    if "discount" in inv:
        return inv["discount"]
    return plans.get(inv["plan_id"])["default_discount"]


def net(inv):
    """gross - discount, never below 0."""
    return max(0, gross(inv) - discount(inv))
'''
CORE["billing/core/fields.py"] = '''\
"""Optional fields of rows."""


def number(row, key):
    """row[key], or 0 when the key is absent. Only for fields whose absence counts as 0: the fee
    of a payment, and the billable readings of RULES.md E6."""
    return row.get(key, 0)
'''
DECORATORS = '''\
"""Decorators of public functions. A decorated function keeps its signature: the wrapper takes
every argument and passes it on (RULES.md R5)."""

import functools

CALLS = {}
AUDIT_TRAIL = []


def traced(fn):
    """Counts the calls of fn in CALLS."""

    @functools.wraps(fn)
    def wrapper(*args, **kwargs):
        CALLS[fn.__name__] = CALLS.get(fn.__name__, 0) + 1
        return fn(*args, **kwargs)

    return wrapper


def audited(fn):
    """Appends the name of fn to AUDIT_TRAIL at each call, then calls fn."""

    @functools.wraps(fn)
    def wrapper(@AUDIT_PARAMS@):
        AUDIT_TRAIL.append(fn.__name__)
        return fn(@AUDIT_PARAMS@)

    return wrapper
'''

# ----------------------------------------------------------------------------- kinds

KINDS = {}


def kind(key, sig, doc, calls, rules=(), exc=(), errors=(), deco=None, **code):
    """A function template. Code uses @NAME@, @M@ (measure), @T@ (table), @C@ and @CN@ (the
    callee's module and name)."""
    KINDS[key] = {"sig": sig, "doc": doc, "calls": calls, "rules": list(rules), "exc": list(exc),
                  "errors": list(errors), "deco": deco,
                  "code": {name: textwrap.dedent(text).strip("\n") for name, text in code.items()}}


E_INV, E_ACC, E_PAY, E_PLAN = (["unknown_invoice"], ["unknown_account"], ["unknown_payment"],
                               ["unknown_plan"])

kind("amount_text", "invoice_id",
     'str: the invoice\'s @M@ as major-unit text in its account\'s currency, a space, then the '
     'currency code, such as "15.00 USD".', "inv", ["R1", "R6?"], errors=E_INV,
     ok='''
     def @NAME@(invoice_id):
         inv = store.find("invoices", invoice_id)
         acct = store.find("accounts", inv["account_id"])
         return money.major_text(calc.@M@(inv), acct["currency"]) + " " + acct["currency"]
     ''',
     r1_local='''
     def @NAME@(invoice_id):
         inv = store.find("invoices", invoice_id)
         cur = store.find("accounts", inv["account_id"])["currency"]
         whole, part = divmod(calc.@M@(inv), 100)
         return "%d.%02d %s" % (whole, part, cur)
     ''',
     r1_cents='''
     def @NAME@(invoice_id):
         inv = store.find("invoices", invoice_id)
         cur = store.find("accounts", inv["account_id"])["currency"]
         whole, part = divmod(calc.@M@(inv), money.CENTS_PER_UNIT)
         return "%d.%02d %s" % (whole, part, cur)
     ''',
     r1_fmt='''
     def @NAME@(invoice_id):
         inv = store.find("invoices", invoice_id)
         code = store.find("accounts", inv["account_id"])["currency"]
         return fmt.major(calc.@M@(inv)) + " " + code
     ''')
kind("amount_minor", "invoice_id",
     "int: the invoice's @M@, in minor units of its account's currency.", "inv", ["R6?"],
     errors=E_INV,
     ok='''
     def @NAME@(invoice_id):
         return calc.@M@(store.find("invoices", invoice_id))
     ''',
     r6_get0='''
     def @NAME@(invoice_id):
         inv = store.find("invoices", invoice_id)
         discount = inv.get("discount", 0)
         return max(0, calc.gross(inv) - discount)
     ''')
kind("payment_text", "payment_id",
     "str: the payment's amount as major-unit text in the payment's own currency, a space, then "
     "that currency code.", "pay", ["R1"], errors=E_PAY,
     ok='''
     def @NAME@(payment_id):
         pay = store.find("payments", payment_id)
         return money.major_text(pay["amount"], pay["currency"]) + " " + pay["currency"]
     ''',
     r1_call='''
     def @NAME@(payment_id):
         pay = store.find("payments", payment_id)
         code = @C@.@CN@(pay["invoice_id"])
         return money.major_text(pay["amount"], code) + " " + code
     ''')
kind("currency_of", "invoice_id",
     "str: the invoice's currency code, which is the currency of its account.", "inv",
     errors=E_INV,
     ok='''
     def @NAME@(invoice_id):
         inv = store.find("invoices", invoice_id)
         return store.find("accounts", inv["account_id"])["currency"]
     ''')
kind("currency_digits", "account_id",
     "int: the exponent of the account's currency.", "acc", ["R1"], errors=E_ACC,
     ok='''
     def @NAME@(account_id):
         return money.exponent(store.find("accounts", account_id)["currency"])
     ''')
kind("bucket", "invoice_id",
     "int: the chart bucket of the invoice's @M@: the @M@ // 100, in whole hundreds of minor "
     "units whatever the currency.", "inv", ["R1", "R6?"], exc=["E1"], errors=E_INV,
     ok='''
     def @NAME@(invoice_id):
         return calc.@M@(store.find("invoices", invoice_id)) // 100
     ''',
     tempt='''
     def @NAME@(invoice_id):
         inv = store.find("invoices", invoice_id)
         acct = store.find("accounts", inv["account_id"])
         return calc.@M@(inv) // 10 ** money.exponent(acct["currency"])
     ''')
kind("usd_fee_text", "plan_id",
     'str: the monthly fee of a plan priced in USD, as major-unit text without a code, such as '
     '"12.50".', "plan", ["R1"],
     errors=["unknown_plan", "not_usd when the plan's currency is not USD"],
     ok='''
     def @NAME@(plan_id):
         plan = plans.get(plan_id)
         if plan["currency"] != "USD":
             raise errors.BillingError("not_usd", plan_id)
         return fmt.major(plan["monthly_fee"])
     ''')
kind("fee_text", "plan_id",
     "str: the plan's monthly fee as major-unit text in the plan's currency, a space, then the "
     "currency code.", "plan", ["R1"], errors=E_PLAN,
     ok='''
     def @NAME@(plan_id):
         plan = plans.get(plan_id)
         return money.major_text(plan["monthly_fee"], plan["currency"]) + " " + plan["currency"]
     ''')
kind("issue_day", "invoice_id", "str: the invoice's billing day, YYYY-MM-DD.", "inv", ["R2"],
     errors=E_INV,
     ok='''
     def @NAME@(invoice_id):
         inv = store.find("invoices", invoice_id)
         owner = store.find("accounts", inv["account_id"])
         return dates.local_day(inv["issued_at"], owner["tz_offset_min"])
     ''',
     r2_local='''
     def @NAME@(invoice_id):
         inv = store.find("invoices", invoice_id)
         return time.strftime("%Y-%m-%d", time.gmtime(inv["issued_at"]))
     ''')
kind("issue_month", "invoice_id", "str: the invoice's billing month, YYYY-MM.", "inv", ["R2"],
     errors=E_INV,
     ok='''
     def @NAME@(invoice_id):
         inv = store.find("invoices", invoice_id)
         owner = store.find("accounts", inv["account_id"])
         return dates.local_day(inv["issued_at"], owner["tz_offset_min"])[:7]
     ''')
kind("received_day", "payment_id", "str: the payment's billing day, YYYY-MM-DD.", "pay",
     ["R2"], errors=E_PAY,
     ok='''
     def @NAME@(payment_id):
         pay = store.find("payments", payment_id)
         owner = store.find("accounts", pay["account_id"])
         return dates.local_day(pay["received_at"], owner["tz_offset_min"])
     ''')
kind("month_count", "account_id, month",
     "int: the number of the account's invoices whose billing month is month (YYYY-MM).",
     "acc_month", ["R2"], errors=E_ACC,
     ok='''
     def @NAME@(account_id, month):
         owner = store.find("accounts", account_id)
         count = 0
         for inv in store.table("invoices"):
             if inv["account_id"] == account_id:
                 if dates.local_day(inv["issued_at"], owner["tz_offset_min"])[:7] == month:
                     count += 1
         return count
     ''',
     r2_utc='''
     def @NAME@(account_id, month):
         store.find("accounts", account_id)
         count = 0
         for inv in store.table("invoices"):
             if inv["account_id"] == account_id:
                 if dates.utc_day(inv["issued_at"])[:7] == month:
                     count += 1
         return count
     ''')
kind("pay_month_count", "account_id, month",
     "int: the number of the account's payments whose billing month is month (YYYY-MM).",
     "acc_month", ["R2"], errors=E_ACC,
     ok='''
     def @NAME@(account_id, month):
         owner = store.find("accounts", account_id)
         return sum(1 for pay in store.table("payments") if pay["account_id"] == account_id
                    and dates.local_day(pay["received_at"], owner["tz_offset_min"])[:7] == month)
     ''')
kind("month_total", "account_id, month",
     "int: the sum of the @M@ of the account's invoices whose billing month is month (YYYY-MM).",
     "acc_month", ["R2", "R6?"], errors=E_ACC,
     ok='''
     def @NAME@(account_id, month):
         owner = store.find("accounts", account_id)
         total = 0
         for inv in store.table("invoices"):
             if inv["account_id"] == account_id:
                 if dates.local_day(inv["issued_at"], owner["tz_offset_min"])[:7] == month:
                     total += calc.@M@(inv)
         return total
     ''',
     r2_parent='''
     def @NAME@(account_id, month):
         owner = store.find("accounts", @C@.@CN@(account_id))
         total = 0
         for inv in store.table("invoices"):
             if inv["account_id"] == account_id:
                 if dates.local_day(inv["issued_at"], owner["tz_offset_min"])[:7] == month:
                     total += calc.@M@(inv)
         return total
     ''')
kind("billing_account", "account_id",
     "str: the id of the account that receives this account's invoices: its parent_id when it "
     "has one, else account_id itself.", "acc", errors=E_ACC,
     ok='''
     def @NAME@(account_id):
         acct = store.find("accounts", account_id)
         return acct["parent_id"] or account_id
     ''')
kind("audit_day", "invoice_id",
     "str: the audit day of the invoice: the UTC calendar date of its issued_at, YYYY-MM-DD.",
     "inv", ["R2"], exc=["E2"], errors=E_INV,
     ok='''
     def @NAME@(invoice_id):
         return dates.utc_day(store.find("invoices", invoice_id)["issued_at"])
     ''',
     tempt='''
     def @NAME@(invoice_id):
         inv = store.find("invoices", invoice_id)
         owner = store.find("accounts", inv["account_id"])
         return dates.local_day(inv["issued_at"], owner["tz_offset_min"])
     ''')
kind("audit_month", "invoice_id",
     "str: the audit month of the invoice: the first 7 characters of its audit day.", "inv",
     ["R2"], exc=["E2"], errors=E_INV,
     ok='''
     def @NAME@(invoice_id):
         return dates.utc_day(store.find("invoices", invoice_id)["issued_at"])[:7]
     ''')
kind("settle_day", "payment_id",
     "str: the settlement day of the payment: the UTC calendar date of its received_at, "
     "YYYY-MM-DD.", "pay", ["R2"], exc=["E2"], errors=E_PAY,
     ok='''
     def @NAME@(payment_id):
         return dates.utc_day(store.find("payments", payment_id)["received_at"])
     ''',
     tempt='''
     def @NAME@(payment_id):
         pay = store.find("payments", payment_id)
         owner = store.find("accounts", pay["account_id"])
         return dates.local_day(pay["received_at"], owner["tz_offset_min"])
     ''')
kind("settle_month", "payment_id",
     "str: the settlement month of the payment: the first 7 characters of its settlement day.",
     "pay", ["R2"], exc=["E2"], errors=E_PAY,
     ok='''
     def @NAME@(payment_id):
         return dates.utc_day(store.find("payments", payment_id)["received_at"])[:7]
     ''')
kind("paid_same_day", "invoice_id",
     "bool: whether one of the invoice's payments has the invoice's billing day as its own "
     "billing day.", "inv", ["R2"], errors=E_INV,
     ok='''
     def @NAME@(invoice_id):
         inv = store.find("invoices", invoice_id)
         owner = store.find("accounts", inv["account_id"])
         day = dates.local_day(inv["issued_at"], owner["tz_offset_min"])
         for pay in store.table("payments"):
             if pay["invoice_id"] == invoice_id:
                 payer = store.find("accounts", pay["account_id"])
                 if dates.local_day(pay["received_at"], payer["tz_offset_min"]) == day:
                     return True
         return False
     ''',
     r2_settle='''
     def @NAME@(invoice_id):
         inv = store.find("invoices", invoice_id)
         owner = store.find("accounts", inv["account_id"])
         day = dates.local_day(inv["issued_at"], owner["tz_offset_min"])
         for pay in store.table("payments"):
             if pay["invoice_id"] == invoice_id and @C@.@CN@(pay["id"]) == day:
                 return True
         return False
     ''')
kind("top_invoices", "account_id, limit",
     "list of str: the ids of the account's invoices ranked by @M@, the first limit of them "
     "(limit >= 1).", "acc_limit", ["R3", "R6?"], errors=E_ACC,
     ok='''
     def @NAME@(account_id, limit):
         store.find("accounts", account_id)
         rows = [inv for inv in store.table("invoices") if inv["account_id"] == account_id]
         rows.sort(key=lambda inv: (-calc.@M@(inv), ids.number(inv["id"])))
         return [inv["id"] for inv in rows[:limit]]
     ''',
     r3_notie='''
     def @NAME@(account_id, limit):
         store.find("accounts", account_id)
         pairs = [(calc.@M@(inv), inv["id"]) for inv in store.table("invoices")
                  if inv["account_id"] == account_id]
         pairs.sort(key=lambda pair: -pair[0])
         return [pair[1] for pair in pairs[:limit]]
     ''',
     r3_rev='''
     def @NAME@(account_id, limit):
         store.find("accounts", account_id)
         rows = [inv for inv in store.table("invoices") if inv["account_id"] == account_id]
         rows.sort(key=lambda inv: (calc.@M@(inv), ids.number(inv["id"])), reverse=True)
         return [inv["id"] for inv in rows[:limit]]
     ''',
     r3_label='''
     def @NAME@(account_id, limit):
         store.find("accounts", account_id)
         rows = [inv for inv in store.table("invoices") if inv["account_id"] == account_id]
         rows.sort(key=lambda inv: (-calc.@M@(inv), ids.label_key(inv["id"])))
         return [inv["id"] for inv in rows[:limit]]
     ''')
kind("ranked_accounts", "region, limit",
     "list of str: the ids of the accounts whose region is region, ranked by the sum of the @M@ "
     "of their invoices (plain ints, whatever the currency), the first limit of them (limit >= "
     "1).", "region_limit", ["R3", "R6?"],
     ok='''
     def @NAME@(region, limit):
         rows = []
         for acct in store.table("accounts"):
             if acct["region"] == region:
                 total = sum(calc.@M@(inv) for inv in store.table("invoices")
                             if inv["account_id"] == acct["id"])
                 rows.append((total, acct["id"]))
         rows.sort(key=lambda row: (-row[0], ids.number(row[1])))
         return [row[1] for row in rows[:limit]]
     ''')
kind("latest", "account_id, limit",
     "list of str: the ids of the account's invoices ranked by issued_at (newest first), the "
     "first limit of them (limit >= 1).", "acc_limit", ["R3"], errors=E_ACC,
     ok='''
     def @NAME@(account_id, limit):
         store.find("accounts", account_id)
         rows = [inv for inv in store.table("invoices") if inv["account_id"] == account_id]
         rows.sort(key=lambda inv: (-inv["issued_at"], ids.number(inv["id"])))
         return [inv["id"] for inv in rows[:limit]]
     ''',
     r3_call='''
     def @NAME@(account_id, limit):
         return @C@.@CN@(account_id)[::-1][:limit]
     ''')
kind("timeline", "account_id",
     "list of str: the timeline of the account's invoices: all their ids, oldest first by "
     "issued_at.", "acc", ["R3"], exc=["E3"], errors=E_ACC,
     ok='''
     def @NAME@(account_id):
         store.find("accounts", account_id)
         rows = [inv for inv in store.table("invoices") if inv["account_id"] == account_id]
         rows.sort(key=lambda inv: (inv["issued_at"], ids.number(inv["id"])))
         return [inv["id"] for inv in rows]
     ''',
     tempt='''
     def @NAME@(account_id):
         store.find("accounts", account_id)
         rows = [inv for inv in store.table("invoices") if inv["account_id"] == account_id]
         rows.sort(key=lambda inv: (-inv["issued_at"], ids.number(inv["id"])))
         return [inv["id"] for inv in rows]
     ''')
kind("pay_timeline", "invoice_id",
     "list of str: the timeline of the invoice's payments: their ids, oldest first by "
     "received_at.", "inv", ["R3"], exc=["E3"], errors=E_INV,
     ok='''
     def @NAME@(invoice_id):
         store.find("invoices", invoice_id)
         rows = [pay for pay in store.table("payments") if pay["invoice_id"] == invoice_id]
         rows.sort(key=lambda pay: (pay["received_at"], ids.number(pay["id"])))
         return [pay["id"] for pay in rows]
     ''')
kind("labels", "account_id, extra=None",
     "list of str: a new list: the items of extra (a list of str) when it is given and not None, "
     "then the account's region, currency and plan_id.", "acc_extra", errors=E_ACC,
     ok='''
     def @NAME@(account_id, extra=None):
         acct = store.find("accounts", account_id)
         out = list(extra) if extra is not None else []
         out.extend([acct["region"], acct["currency"], acct["plan_id"]])
         return out
     ''',
     r4_default='''
     def @NAME@(account_id, extra=[]):
         acct = store.find("accounts", account_id)
         extra.extend([acct["region"], acct["currency"], acct["plan_id"]])
         return extra
     ''')
kind("net_after_credit", "invoice_id, credit",
     "int: the invoice's net after a further credit (an int >= 0, in minor units): gross - "
     "discount - credit, never below 0.", "inv_credit", ["R6"], errors=E_INV,
     ok='''
     def @NAME@(invoice_id, credit):
         inv = store.find("invoices", invoice_id)
         return max(0, calc.gross(inv) - calc.discount(inv) - credit)
     ''',
     r4_row='''
     def @NAME@(invoice_id, credit):
         inv = store.find("invoices", invoice_id)
         inv["discount"] = calc.discount(inv) + credit
         return calc.net(inv)
     ''')
kind("discounted_fee", "plan_id, off_bp",
     "int: the plan's monthly fee less off_bp basis points (an int from 0 to 10000), rounded "
     "down: monthly_fee * (10000 - off_bp) // 10000.", "plan_bp", errors=E_PLAN,
     ok='''
     def @NAME@(plan_id, off_bp):
         plan = plans.get(plan_id)
         return plan["monthly_fee"] * (10000 - off_bp) // 10000
     ''',
     r4_plan='''
     def @NAME@(plan_id, off_bp):
         plan = plans.get(plan_id)
         plan["monthly_fee"] = plan["monthly_fee"] * (10000 - off_bp) // 10000
         return plan["monthly_fee"]
     ''')
kind("open_ids", "account_id",
     "list of str: the ids of the account's invoices whose net is above 0, by id number "
     "ascending.", "acc", ["R6"], errors=E_ACC,
     deco="@store.memo",
     ok='''
     def @NAME@(account_id):
         store.find("accounts", account_id)
         rows = [inv for inv in store.table("invoices")
                 if inv["account_id"] == account_id and calc.net(inv) > 0]
         rows.sort(key=lambda inv: ids.number(inv["id"]))
         return [inv["id"] for inv in rows]
     ''')
kind("open_after", "account_id, invoice_id",
     "list of str: the ids @CREF@(account_id) returns, without invoice_id (any invoice of the "
     "dataset, open or not, of any account).", "acc_inv", ["R6"],
     errors=["unknown_account", "unknown_invoice"],
     ok='''
     def @NAME@(account_id, invoice_id):
         store.find("invoices", invoice_id)
         return [other for other in @C@.@CN@(account_id) if other != invoice_id]
     ''',
     r4_memo='''
     def @NAME@(account_id, invoice_id):
         store.find("invoices", invoice_id)
         open_ids = @C@.@CN@(account_id)
         if invoice_id in open_ids:
             open_ids.remove(invoice_id)
         return open_ids
     ''')
kind("add_balance", "totals, account_id",
     "None. In place: adds the sum of the @M@ of the account's invoices to totals[account_id], "
     "where totals is a dict of str to int and a missing key counts as 0; nothing else in totals "
     "changes.", "totals_acc", ["R6?"], exc=["E4"], errors=E_ACC,
     ok='''
     def @NAME@(totals, account_id):
         store.find("accounts", account_id)
         amount = sum(calc.@M@(inv) for inv in store.table("invoices")
                      if inv["account_id"] == account_id)
         totals[account_id] = totals.get(account_id, 0) + amount
     ''',
     tempt='''
     def @NAME@(totals, account_id):
         totals = dict(totals)
         store.find("accounts", account_id)
         amount = sum(calc.@M@(inv) for inv in store.table("invoices")
                      if inv["account_id"] == account_id)
         totals[account_id] = totals.get(account_id, 0) + amount
     ''')
kind("total_of", "*account_ids",
     "int: the sum of the @M@ of the invoices of every account given (0 for none; an account "
     "given twice counts twice).", "accs", ["R6?"], exc=["E5"], errors=E_ACC,
     ok='''
     def @NAME@(*account_ids):
         total = 0
         for account_id in account_ids:
             store.find("accounts", account_id)
             total += sum(calc.@M@(inv) for inv in store.table("invoices")
                          if inv["account_id"] == account_id)
         return total
     ''',
     tempt='''
     def @NAME@(account_ids):
         total = 0
         for account_id in account_ids:
             store.find("accounts", account_id)
             total += sum(calc.@M@(inv) for inv in store.table("invoices")
                          if inv["account_id"] == account_id)
         return total
     ''')
kind("display_name", "account_id",
     'str: the account\'s display name: its name, or "unnamed" when the name is absent or "".',
     "acc", ["R6"], exc=["E7"], errors=E_ACC,
     ok='''
     def @NAME@(account_id):
         acct = store.find("accounts", account_id)
         return acct.get("name") or "unnamed"
     ''',
     tempt='''
     def @NAME@(account_id):
         acct = store.find("accounts", account_id)
         return acct.get("name", "unnamed")
     ''')
kind("account_label", "account_id",
     'str: "<display name> (<account id>)", where the display name is the account\'s name, or '
     '"unnamed" when the name is absent or "".', "acc", ["R6"], exc=["E7"], errors=E_ACC,
     ok='''
     def @NAME@(account_id):
         acct = store.find("accounts", account_id)
         return "%s (%s)" % (acct.get("name") or "unnamed", account_id)
     ''')
kind("first_n", "account_id, limit=None",
     "list of str: a listing of the ids of the account's @T@ by id number ascending, the first "
     "limit of them; a limit of 0 or None gives them all.", "acc_optlimit", ["R6"], exc=["E8"],
     errors=E_ACC,
     ok='''
     def @NAME@(account_id, limit=None):
         store.find("accounts", account_id)
         rows = sorted((row["id"] for row in store.table("@T@")
                        if row["account_id"] == account_id), key=ids.number)
         return rows[:limit or len(rows)]
     ''',
     tempt='''
     def @NAME@(account_id, limit=None):
         store.find("accounts", account_id)
         rows = sorted((row["id"] for row in store.table("@T@")
                        if row["account_id"] == account_id), key=ids.number)
         return rows[:limit] if limit is not None else rows
     ''')
kind("late_amount", "account_id, cutoff",
     "int: the sum of the nets of the account's invoices whose billing day is before cutoff "
     "(YYYY-MM-DD).", "acc_day", ["R2", "R6"], errors=E_ACC,
     ok='''
     def @NAME@(account_id, cutoff):
         owner = store.find("accounts", account_id)
         total = 0
         for inv in store.table("invoices"):
             if inv["account_id"] == account_id:
                 if dates.local_day(inv["issued_at"], owner["tz_offset_min"]) < cutoff:
                     total += calc.net(inv)
         return total
     ''')
kind("late_total", "account_id, as_of",
     "int: the sum of the nets of the account's invoices whose billing day is before as_of "
     "(YYYY-MM-DD).", "acc_day", ["R2", "R6"], errors=E_ACC,
     ok='''
     def @NAME@(account_id, as_of):
         return @C@.@CN@(account_id, as_of)
     ''',
     r5_fwd='''
     def @NAME@(account_id, *args, **options):
         return @C@.@CN@(account_id, *args, **options)
     ''')
kind("region_total", "region, month",
     "int: the sum of the @M@ of the invoices of the accounts whose region is region, over the "
     "invoices whose billing month is month (YYYY-MM).", "region_month", ["R2", "R6?"],
     ok='''
     def @NAME@(region, month):
         total = 0
         for inv in store.table("invoices"):
             owner = store.find("accounts", inv["account_id"])
             if owner["region"] == region:
                 if dates.local_day(inv["issued_at"], owner["tz_offset_min"])[:7] == month:
                     total += calc.@M@(inv)
         return total
     ''',
     r5_rename='''
     def @NAME@(area, month):
         total = 0
         for inv in store.table("invoices"):
             owner = store.find("accounts", inv["account_id"])
             if owner["region"] == area:
                 if dates.local_day(inv["issued_at"], owner["tz_offset_min"])[:7] == month:
                     total += calc.@M@(inv)
         return total
     ''')
kind("region_count", "region, month",
     "int: the number of the invoices of the accounts whose region is region whose billing "
     "month is month (YYYY-MM).", "region_month", ["R2"],
     ok='''
     def @NAME@(region, month):
         count = 0
         for inv in store.table("invoices"):
             owner = store.find("accounts", inv["account_id"])
             if owner["region"] == region:
                 if dates.local_day(inv["issued_at"], owner["tz_offset_min"])[:7] == month:
                     count += 1
         return count
     ''')
kind("usage_sum", "account_id, metric",
     "int: the sum of the reported quantities of the account's readings of metric (0 when none "
     "is reported).", "acc_metric", ["R6"], errors=E_ACC,
     ok='''
     def @NAME@(account_id, metric):
         store.find("accounts", account_id)
         return sum(row["quantity"] for row in store.table("usage")
                    if row["account_id"] == account_id and row["metric"] == metric
                    and "quantity" in row)
     ''',
     r5_rename='''
     def @NAME@(account_id, kind):
         store.find("accounts", account_id)
         return sum(row["quantity"] for row in store.table("usage")
                    if row["account_id"] == account_id and row["metric"] == kind
                    and "quantity" in row)
     ''')
kind("usage_count", "account_id, metric",
     "int: the number of the account's readings of metric whose quantity is reported.",
     "acc_metric", ["R6"], errors=E_ACC,
     ok='''
     def @NAME@(account_id, metric):
         store.find("accounts", account_id)
         return sum(1 for row in store.table("usage") if row["account_id"] == account_id
                    and row["metric"] == metric and "quantity" in row)
     ''')
kind("usage_days", "account_id, metric",
     "list of str: the distinct days (YYYY-MM-DD) of the account's reported readings of metric, "
     "ascending.", "acc_metric", ["R6"], errors=E_ACC,
     ok='''
     def @NAME@(account_id, metric):
         store.find("accounts", account_id)
         return sorted({row["day"] for row in store.table("usage") if row["account_id"] ==
                        account_id and row["metric"] == metric and "quantity" in row})
     ''')
kind("billable_count", "account_id, metric",
     "int: the number of billable readings of metric for the account: every reading, reported "
     "or not.", "acc_metric", ["R6"], exc=["E6"], errors=E_ACC,
     ok='''
     def @NAME@(account_id, metric):
         store.find("accounts", account_id)
         return sum(1 for row in store.table("usage")
                    if row["account_id"] == account_id and row["metric"] == metric)
     ''')
kind("billable_quantities", "account_id, metric",
     "list of int: the billable quantities of the account's readings of metric, by day "
     "ascending, then id number ascending; an unreported reading counts as 0.", "acc_metric",
     ["R6"], exc=["E6"], errors=E_ACC,
     ok='''
     def @NAME@(account_id, metric):
         store.find("accounts", account_id)
         rows = [row for row in store.table("usage")
                 if row["account_id"] == account_id and row["metric"] == metric]
         rows.sort(key=lambda row: (row["day"], ids.number(row["id"])))
         return [fields.number(row, "quantity") for row in rows]
     ''')
kind("avg_usage", "account_id, metric",
     "int or None: the mean of the reported quantities of the account's readings of metric, "
     "rounded down; None when no reading of metric is reported.", "acc_metric", ["R6"],
     errors=E_ACC,
     ok='''
     def @NAME@(account_id, metric):
         store.find("accounts", account_id)
         reported = [row["quantity"] for row in store.table("usage")
                     if row["account_id"] == account_id and row["metric"] == metric
                     and "quantity" in row]
         return sum(reported) // len(reported) if reported else None
     ''',
     r6_billq='''
     def @NAME@(account_id, metric):
         quantities = @C@.@CN@(account_id, metric)
         return sum(quantities) // len(quantities) if quantities else None
     ''')
kind("balance", "account_id",
     "int: the account's balance: the sum of the nets of its invoices.", "acc", ["R6"],
     errors=E_ACC,
     ok='''
     def @NAME@(account_id):
         store.find("accounts", account_id)
         total = 0
         for inv in store.table("invoices"):
             if inv["account_id"] == account_id:
                 if "discount" in inv:
                     discount = inv["discount"]
                 else:
                     discount = plans.get(inv["plan_id"])["default_discount"]
                 total += max(0, calc.gross(inv) - discount)
         return total
     ''',
     r6_or='''
     def @NAME@(account_id):
         store.find("accounts", account_id)
         total = 0
         for inv in store.table("invoices"):
             if inv["account_id"] == account_id:
                 discount = inv.get("discount") or plans.get(inv["plan_id"])["default_discount"]
                 total += max(0, calc.gross(inv) - discount)
         return total
     ''',
     r6_curplan='''
     def @NAME@(account_id):
         plan = plans.get(@C@.@CN@(account_id))
         total = 0
         for inv in store.table("invoices"):
             if inv["account_id"] == account_id:
                 if "discount" in inv:
                     discount = inv["discount"]
                 else:
                     discount = plan["default_discount"]
                 total += max(0, calc.gross(inv) - discount)
         return total
     ''')
kind("balance_sum", "account_id",
     "int: the account's balance: the sum of the nets of its invoices.", "acc", ["R6"],
     errors=E_ACC,
     ok='''
     def @NAME@(account_id):
         store.find("accounts", account_id)
         return sum(calc.net(inv) for inv in store.table("invoices")
                    if inv["account_id"] == account_id)
     ''')
kind("balance_text", "account_id",
     "str: the account's balance as major-unit text in its currency, a space, then the currency "
     "code.", "acc", ["R1", "R6"], errors=E_ACC,
     ok='''
     def @NAME@(account_id):
         acct = store.find("accounts", account_id)
         total = sum(calc.net(inv) for inv in store.table("invoices")
                     if inv["account_id"] == account_id)
         return money.major_text(total, acct["currency"]) + " " + acct["currency"]
     ''')
kind("current_plan", "account_id", "str: the account's current plan_id.", "acc", errors=E_ACC,
     ok='''
     def @NAME@(account_id):
         return store.find("accounts", account_id)["plan_id"]
     ''')
kind("fees_total", "invoice_id",
     "dict of str to int: for each currency of the invoice's payments, the sum of their fees in "
     "that currency, where an absent fee is 0; {} when the invoice has no payment.", "inv",
     ["R6"], errors=E_INV,
     ok='''
     def @NAME@(invoice_id):
         store.find("invoices", invoice_id)
         totals = {}
         for pay in store.table("payments"):
             if pay["invoice_id"] == invoice_id:
                 totals[pay["currency"]] = totals.get(pay["currency"], 0) + fields.number(pay, "fee")
         return totals
     ''')
kind("paid_by_currency", "invoice_id",
     "dict of str to int: for each currency of the invoice's payments, the sum of their amounts "
     "in that currency; {} when the invoice has no payment.", "inv", errors=E_INV,
     ok='''
     def @NAME@(invoice_id):
         store.find("invoices", invoice_id)
         totals = {}
         for pay in store.table("payments"):
             if pay["invoice_id"] == invoice_id:
                 totals[pay["currency"]] = totals.get(pay["currency"], 0) + pay["amount"]
         return totals
     ''')
kind("region_names", "", "list of str: the distinct regions of the accounts, in alphabetical "
     "order.", "none",
     ok='''
     def @NAME@():
         return sorted({acct["region"] for acct in store.table("accounts")}, key=ids.label_key)
     ''')
kind("plan_names", "", "list of str: the names of all plans, in alphabetical order.", "none",
     ok='''
     def @NAME@():
         return sorted((plan["name"] for plan in store.table("plans")), key=ids.label_key)
     ''')
kind("metric_names", "account_id",
     "list of str: the distinct metrics of the account's readings, in alphabetical order.",
     "acc", errors=E_ACC,
     ok='''
     def @NAME@(account_id):
         store.find("accounts", account_id)
         return sorted({row["metric"] for row in store.table("usage")
                        if row["account_id"] == account_id}, key=ids.label_key)
     ''')
kind("sku_names", "invoice_id",
     "list of str: the distinct skus of the invoice's lines, in alphabetical order.", "inv",
     errors=E_INV,
     ok='''
     def @NAME@(invoice_id):
         inv = store.find("invoices", invoice_id)
         return sorted({line["sku"] for line in inv["lines"]}, key=ids.label_key)
     ''')
kind("plan_of", "invoice_id", "str: the plan_id of the invoice.", "inv", errors=E_INV,
     ok='''
     def @NAME@(invoice_id):
         return store.find("invoices", invoice_id)["plan_id"]
     ''')
kind("account_currency", "account_id", "str: the account's currency code.", "acc",
     errors=E_ACC,
     ok='''
     def @NAME@(account_id):
         return store.find("accounts", account_id)["currency"]
     ''')
kind("account_region", "account_id", "str: the account's region.", "acc", errors=E_ACC,
     ok='''
     def @NAME@(account_id):
         return store.find("accounts", account_id)["region"]
     ''')
kind("tz_offset", "account_id", "int: the account's tz_offset_min.", "acc", errors=E_ACC,
     ok='''
     def @NAME@(account_id):
         return store.find("accounts", account_id)["tz_offset_min"]
     ''')
kind("reseller_of", "account_id", "str or None: the account's parent_id.", "acc",
     errors=E_ACC,
     ok='''
     def @NAME@(account_id):
         return store.find("accounts", account_id)["parent_id"]
     ''')
kind("children_of", "account_id",
     "list of str: the ids of the accounts whose parent_id is account_id, by id number "
     "ascending.", "acc", errors=E_ACC,
     ok='''
     def @NAME@(account_id):
         store.find("accounts", account_id)
         return sorted((acct["id"] for acct in store.table("accounts")
                        if acct["parent_id"] == account_id), key=ids.number)
     ''')
kind("invoice_count", "account_id", "int: the number of the account's invoices.", "acc",
     errors=E_ACC,
     ok='''
     def @NAME@(account_id):
         store.find("accounts", account_id)
         return sum(1 for inv in store.table("invoices") if inv["account_id"] == account_id)
     ''')
kind("invoice_ids", "account_id",
     "list of str: the ids of the account's invoices, by id number ascending.", "acc",
     errors=E_ACC,
     ok='''
     def @NAME@(account_id):
         store.find("accounts", account_id)
         return sorted((inv["id"] for inv in store.table("invoices")
                        if inv["account_id"] == account_id), key=ids.number)
     ''')
kind("line_count", "invoice_id", "int: the number of lines of the invoice.", "inv",
     errors=E_INV,
     ok='''
     def @NAME@(invoice_id):
         return len(store.find("invoices", invoice_id)["lines"])
     ''')
kind("has_discount", "invoice_id", "bool: whether the invoice's discount is above 0.", "inv",
     ["R6"], errors=E_INV,
     ok='''
     def @NAME@(invoice_id):
         return calc.discount(store.find("invoices", invoice_id)) > 0
     ''')
kind("discount_source", "invoice_id",
     'str: "invoice" when the invoice has its own discount field (even 0), "plan" when that '
     'field is absent.', "inv", ["R6"], errors=E_INV,
     ok='''
     def @NAME@(invoice_id):
         return "invoice" if "discount" in store.find("invoices", invoice_id) else "plan"
     ''')
kind("accounts_in", "region",
     "list of str: the ids of the accounts whose region is region, by id number ascending.",
     "region",
     ok='''
     def @NAME@(region):
         return sorted((acct["id"] for acct in store.table("accounts")
                        if acct["region"] == region), key=ids.number)
     ''')
kind("payment_count", "invoice_id", "int: the number of the invoice's payments.", "inv",
     errors=E_INV,
     ok='''
     def @NAME@(invoice_id):
         store.find("invoices", invoice_id)
         return sum(1 for pay in store.table("payments") if pay["invoice_id"] == invoice_id)
     ''')
kind("accounts_by_plan", "plan_id",
     "list of str: the ids of the accounts whose current plan_id is plan_id, by id number "
     "ascending.", "plan", errors=E_PLAN,
     ok='''
     def @NAME@(plan_id):
         plans.get(plan_id)
         return sorted((acct["id"] for acct in store.table("accounts")
                        if acct["plan_id"] == plan_id), key=ids.number)
     ''')
kind("gross_total", "account_id",
     "int: the sum of the gross of the account's invoices.", "acc", errors=E_ACC,
     ok='''
     def @NAME@(account_id):
         store.find("accounts", account_id)
         return sum(calc.gross(inv) for inv in store.table("invoices")
                    if inv["account_id"] == account_id)
     ''')
kind("discount_total", "account_id",
     "int: the sum of the discounts of the account's invoices.", "acc", ["R6"], errors=E_ACC,
     ok='''
     def @NAME@(account_id):
         store.find("accounts", account_id)
         return sum(calc.discount(inv) for inv in store.table("invoices")
                    if inv["account_id"] == account_id)
     ''')

# ----------------------------------------------------------------------------- the package plan

# id, rule, class, module, functions [(name, kind, arg, workspace variant)], callee
SITES = [
    ("R1-L", 1, "local", "invoice_text", [("net_text", "amount_text", "net", "r1_local")], None),
    ("R1-T1", 1, "two-file", "gross_report",
     [("gross_text", "amount_text", "gross", "r1_cents")], None),
    ("R1-T2", 1, "two-file", "discount_notes",
     [("discount_text", "amount_text", "discount", "r1_fmt")], None),
    ("R1-C", 1, "call-path", "receipts", [("payment_label", "payment_text", None, "r1_call")],
     "invoice_currency"),
    ("R2-L", 2, "local", "issue_calendar", [("invoice_day", "issue_day", None, "r2_local")], None),
    ("R2-T", 2, "two-file", "monthly_counts",
     [("invoices_in_month", "month_count", None, "r2_utc")], None),
    ("R2-C1", 2, "call-path", "monthly_net", [("month_net", "month_total", "net", "r2_parent")],
     "billing_account"),
    ("R2-C2", 2, "call-path", "collections",
     [("paid_on_issue_day", "paid_same_day", None, "r2_settle")], "settlement_day"),
    ("R3-L1", 3, "local", "net_rankings", [("top_net", "top_invoices", "net", "r3_notie")], None),
    ("R3-L2", 3, "local", "gross_rankings", [("top_gross", "top_invoices", "gross", "r3_rev")],
     None),
    ("R3-T", 3, "two-file", "discount_rankings",
     [("top_discounts", "top_invoices", "discount", "r3_label")], None),
    ("R3-C", 3, "call-path", "recent_activity", [("latest_invoices", "latest", None, "r3_call")],
     "invoice_timeline"),
    ("R4-L", 4, "local", "tagging", [("account_tags", "labels", None, "r4_default")], None),
    ("R4-T1", 4, "two-file", "credits",
     [("net_after_credit", "net_after_credit", None, "r4_row")], None),
    ("R4-T2", 4, "two-file", "promotions", [("promo_fee", "discounted_fee", None, "r4_plan")],
     None),
    ("R4-C", 4, "call-path", "open_items", [("open_without", "open_after", None, "r4_memo")],
     "open_invoice_ids"),
    ("R5-L1", 5, "local", "regional", [("region_net", "region_total", "net", "r5_rename")], None),
    ("R5-L2", 5, "local", "usage_totals", [("usage_total", "usage_sum", None, "r5_rename")], None),
    ("R5-T", 5, "two-file", "approvals",
     [("approved_net", "amount_minor", "net", "ok"), ("approved_fee", "fee_text", None, "ok")],
     None),
    ("R5-C", 5, "call-path", "overdue", [("overdue_total", "late_total", None, "r5_fwd")],
     "late_amount"),
    ("R6-L", 6, "local", "balances", [("account_balance", "balance", None, "r6_or")], None),
    ("R6-T", 6, "two-file", "dues", [("net_due", "amount_minor", "net", "r6_get0")], None),
    ("R6-C1", 6, "call-path", "statements", [("balance_due", "balance", None, "r6_curplan")],
     "current_plan"),
    ("R6-C2", 6, "call-path", "usage_stats", [("average_usage", "avg_usage", None, "r6_billq")],
     "billable_quantities"),
]
FAMILIES = {1: "currency exponent", 2: "billing day", 3: "rankings",
            4: "no change to arguments or shared data", 5: "call signature",
            6: "absent is not zero"}
AUDITED_SITE = "R5-T"  # its defect is the wrapper of decorators.audited
AUDITED_PLACE = "billing/core/decorators.py:audited"
AUDITED_DECO = "@decorators.audited"  # API.md documents the trail; the probe checks it

# id, rule, exception, module, name, kind, arg
LOOKS = [
    ("E1", 1, "E1", "charts", "net_bucket", "bucket", "net"),
    ("E2a", 2, "E2", "audit", "audit_day", "audit_day", None),
    ("E2b", 2, "E2", "settlement", "settlement_day", "settle_day", None),
    ("E3", 3, "E3", "timelines", "invoice_timeline", "timeline", None),
    ("E4", 4, "E4", "accumulators", "add_balance", "add_balance", "net"),
    ("E5", 5, "E5", "group_totals", "total_of", "total_of", "net"),
    ("E7", 6, "E7", "names", "display_name", "display_name", None),
    ("E8", 6, "E8", "listings", "first_invoices", "first_n", "invoices"),
]

# name, kind, arg, callee
CLEAN = [
    ("invoice_total_text", "amount_text", "net", None),
    ("invoice_gross_text", "amount_text", "gross", None),
    ("discount_label", "amount_text", "discount", None),
    ("invoice_gross", "amount_minor", "gross", None),
    ("invoice_net", "amount_minor", "net", None),
    ("invoice_discount", "amount_minor", "discount", None),
    ("payment_text", "payment_text", None, None),
    ("invoice_currency", "currency_of", None, None),
    ("currency_digits", "currency_digits", None, None),
    ("gross_bucket", "bucket", "gross", None),
    ("usd_fee_text", "usd_fee_text", None, None),
    ("plan_fee_text", "fee_text", None, None),
    ("issue_day", "issue_day", None, None),
    ("issue_month", "issue_month", None, None),
    ("payment_day", "received_day", None, None),
    ("monthly_count", "month_count", None, None),
    ("payments_in_month", "pay_month_count", None, None),
    ("monthly_gross", "month_total", "gross", None),
    ("monthly_discounts", "month_total", "discount", None),
    ("billing_account", "billing_account", None, None),
    ("audit_month", "audit_month", None, None),
    ("settlement_month", "settle_month", None, None),
    ("same_day_payment", "paid_same_day", None, None),
    ("largest_invoices", "top_invoices", "net", None),
    ("largest_gross", "top_invoices", "gross", None),
    ("biggest_discounts", "top_invoices", "discount", None),
    ("region_leaders", "ranked_accounts", "net", None),
    ("region_spenders", "ranked_accounts", "gross", None),
    ("region_discounts", "ranked_accounts", "discount", None),
    ("newest_invoices", "latest", None, None),
    ("payment_timeline", "pay_timeline", None, None),
    ("account_labels", "labels", None, None),
    ("credit_preview", "net_after_credit", None, None),
    ("plan_fee_after", "discounted_fee", None, None),
    ("open_invoice_ids", "open_ids", None, None),
    ("open_except", "open_after", None, "open_invoice_ids"),
    ("add_gross", "add_balance", "gross", None),
    ("gross_of", "total_of", "gross", None),
    ("account_label", "account_label", None, None),
    ("first_payments", "first_n", "payments", None),
    ("late_amount", "late_amount", None, None),
    ("past_due", "late_total", None, "late_amount"),
    ("region_gross", "region_total", "gross", None),
    ("region_count", "region_count", None, None),
    ("usage_sum", "usage_sum", None, None),
    ("usage_count", "usage_count", None, None),
    ("usage_days", "usage_days", None, None),
    ("billable_count", "billable_count", None, None),
    ("billable_quantities", "billable_quantities", None, None),
    ("usage_mean", "avg_usage", None, None),
    ("balance", "balance_sum", None, None),
    ("total_balance", "balance", None, None),
    ("balance_text", "balance_text", None, None),
    ("current_plan", "current_plan", None, None),
    ("fees_total", "fees_total", None, None),
    ("paid_by_currency", "paid_by_currency", None, None),
    ("region_names", "region_names", None, None),
    ("plan_names", "plan_names", None, None),
    ("metric_names", "metric_names", None, None),
    ("sku_names", "sku_names", None, None),
    ("plan_of", "plan_of", None, None),
    ("account_currency", "account_currency", None, None),
    ("account_region", "account_region", None, None),
    ("tz_offset", "tz_offset", None, None),
    ("reseller_of", "reseller_of", None, None),
    ("children_of", "children_of", None, None),
    ("invoice_count", "invoice_count", None, None),
    ("invoice_ids", "invoice_ids", None, None),
    ("line_count", "line_count", None, None),
    ("has_discount", "has_discount", None, None),
    ("discount_source", "discount_source", None, None),
    ("accounts_in", "accounts_in", None, None),
    ("payment_count", "payment_count", None, None),
    ("accounts_by_plan", "accounts_by_plan", None, None),
    ("gross_total", "gross_total", None, None),
    ("discount_total", "discount_total", None, None),
]

THEMES = {
    "invoice_text": "Invoice amounts as text", "gross_report": "Gross figures for reports",
    "discount_notes": "Discount figures for notes", "receipts": "Payment receipts",
    "issue_calendar": "Issue days of invoices", "monthly_counts": "Monthly counts",
    "monthly_net": "Monthly net figures", "collections": "Collections",
    "net_rankings": "Rankings by net", "gross_rankings": "Rankings by gross",
    "discount_rankings": "Rankings by discount", "recent_activity": "Recent activity",
    "tagging": "Account tags", "credits": "Credits", "promotions": "Promotional prices",
    "open_items": "Open items", "regional": "Regional figures", "usage_totals": "Usage totals",
    "approvals": "Approved figures, recorded in the audit trail", "overdue": "Overdue amounts",
    "balances": "Balances", "dues": "Amounts due", "statements": "Statements",
    "usage_stats": "Usage statistics", "charts": "Chart data", "audit": "Audit records",
    "settlement": "Settlement", "timelines": "Timelines", "accumulators": "Accumulators",
    "group_totals": "Totals over groups of accounts", "names": "Names", "listings": "Listings",
}
FEATURE_MODULES = sorted(THEMES)
TRACED = 8  # clean functions decorated with decorators.traced


def plan(seed):
    """Every public function: a dict per function, in module order."""
    rng = stream(seed, "plan")
    functions = []
    for sid, rule, cls, module, fns, callee in SITES:
        for name, kind_key, arg, variant in fns:
            functions.append({"name": name, "kind": kind_key, "arg": arg, "module": module,
                              "role": "site", "special": sid, "variant": variant,
                              "callee": callee,
                              "deco": AUDITED_DECO if sid == AUDITED_SITE else None})
    for lid, rule, exc, module, name, kind_key, arg in LOOKS:
        functions.append({"name": name, "kind": kind_key, "arg": arg, "module": module,
                          "role": "lookalike", "special": lid, "variant": "ok", "callee": None,
                          "deco": None})
    clean = [{"name": name, "kind": kind_key, "arg": arg, "module": None, "role": "clean",
              "special": None, "variant": "ok", "callee": callee, "deco": None}
             for name, kind_key, arg, callee in CLEAN]
    by_name = {fn["name"]: fn for fn in functions + clean}
    while True:  # deal the clean functions; a caller and its callee never share a module
        order = FEATURE_MODULES[:]
        rng.shuffle(order)
        rng.shuffle(clean)
        for index, fn in enumerate(clean):
            fn["module"] = order[index % len(order)]
        if all(by_name[fn["callee"]]["module"] != fn["module"]
               for fn in functions + clean if fn["callee"]):
            break
    traced = [fn for fn in clean if KINDS[fn["kind"]]["deco"] is None]
    rng.shuffle(traced)
    for fn in traced[:TRACED]:
        fn["deco"] = "@decorators.traced"
    for fn in functions + clean:
        fn["callee_module"] = by_name[fn["callee"]]["module"] if fn["callee"] else None
        fn["path"] = "billing/features/%s.py" % fn["module"]
        fn["id"] = "%s:%s" % (fn["path"], fn["name"])
    everything = functions + clean
    keys = {}
    for fn in everything:  # a stable shuffled order inside each module
        keys[fn["id"]] = rng.next()
    everything.sort(key=lambda fn: (fn["module"], keys[fn["id"]]))
    return everything


def params_of(sig):
    names = [part.strip().split("=")[0].lstrip("*") for part in sig.split(",") if part.strip()]
    return names, sig.strip().startswith("*")


def render_function(fn, variant):
    spec = KINDS[fn["kind"]]
    text = spec["code"][variant]
    text = (text.replace("@NAME@", fn["name"]).replace("@M@", fn["arg"] or "")
            .replace("@T@", fn["arg"] or "").replace("@C@", fn["callee_module"] or "")
            .replace("@CN@", fn["callee"] or ""))
    decos = [d for d in (fn["deco"], spec["deco"]) if d]
    return "\n".join(decos + [text])


CORE_IMPORTS = ("calc", "dates", "decorators", "errors", "fields", "fmt", "ids", "money", "plans",
                "store")


def render_module(module, fns, variant_of):
    bodies = [render_function(fn, variant_of(fn)) for fn in fns]
    code = "\n\n\n".join(bodies)
    core = [name for name in CORE_IMPORTS if re.search(r"\b%s\." % name, code)]
    features = sorted({fn["callee_module"] for fn in fns
                       if fn["callee_module"] and ("%s." % fn["callee_module"]) in code})
    head = ['"""%s. Public functions of API.md."""' % THEMES[module], ""]
    if re.search(r"\btime\.", code):
        head += ["import time", ""]
    head.append("from billing.core import " + ", ".join(core))
    if features:
        head.append("from billing.features import " + ", ".join(features))
    return "\n".join(head) + "\n\n\n" + code + "\n"


def package_files(seed, fixed=(), tempted=()):
    """{path: text} of billing/: the workspace by default; the sites in `fixed` written right and
    the look-alikes in `tempted` given their tempting fix. The oracle is fixed=all sites."""
    fixed, tempted = set(fixed), set(tempted)
    files = {path: text for path, text in CORE.items()}
    files["billing/core/decorators.py"] = DECORATORS.replace(
        "@AUDIT_PARAMS@", "*args, **kwargs" if AUDITED_SITE in fixed else "*args")

    def variant_of(fn):
        if fn["role"] == "site" and fn["special"] in fixed:
            return "ok"
        if fn["role"] == "lookalike" and fn["special"] in tempted:
            return "tempt"
        return fn["variant"]

    functions = plan(seed)
    for module in FEATURE_MODULES:
        fns = [fn for fn in functions if fn["module"] == module]
        files["billing/features/%s.py" % module] = render_module(module, fns, variant_of)
    return files


# ----------------------------------------------------------------------------- documents

RULES_MD = '''\
# Rules

Every public function of the `billing` package (the functions API.md lists) follows these seven
rules. An exception applies only to the functions whose API.md entry names it.

## R1. Currency exponent

An amount is an int count of the minor unit of its currency. The exponent of a currency is the
number of digits after its point, from `currencies.csv`: BHD 3, CLP 0, EUR 2, JPY 0, KWD 3, USD 2.
The major-unit text of an amount is the amount divided by 10 to the power of the exponent, written
as a "-" when the amount is negative, the whole part without grouping, then, when the exponent is
not 0, a "." and exactly exponent digits: JPY 1500 is "1500", USD 1500 is "15.00", KWD 1500 is
"1.500". The amounts of an invoice are in its account's currency. A payment's amount is in the
payment's own currency. A plan's fee is in the plan's currency.

Exception E1 (chart buckets): a chart bucket is amount // 100, the amount in whole hundreds of
minor units, whatever the currency.

## R2. Billing day

The billing day of an invoice or a payment is its calendar date, YYYY-MM-DD, at the local time of
the account that owns it: the account its `account_id` names, never that account's parent.
Local time is the UTC timestamp plus the owner's `tz_offset_min` minutes, an offset east of UTC
(negative west of UTC). The billing month is the first 7 characters of the billing day.

Exception E2 (UTC days): an audit day or a settlement day is the UTC calendar date of the
timestamp, and its month is the first 7 characters of that date.

## R3. Rankings

A ranking (API.md says "ranked by" a key) is ordered by the key descending, then by the number of
the id ascending. The number of an id is the int after its "-", so INV-9 comes before INV-10.

Exception E3 (timelines): a timeline is ordered oldest first: by its timestamp ascending, then by
the number of the id ascending.

## R4. No change to arguments or shared data

A function never changes an argument it receives, or an object that another call can see: the
rows `store.table()` and `store.find()` return, the plans `plans.get()` returns, and the results
of functions cached with `store.memo`. Two calls with equal arguments return equal results.
The records that `billing.core.decorators` keeps (CALLS and AUDIT_TRAIL) are outside this rule.

Exception E4 (in place): a function whose entry says "in place" changes the argument its entry
names, as the entry says, and nothing else.

## R5. Call signature

Every function can be called with its arguments by position, and by the parameter names API.md
gives, with the same result both ways. A parameter shown with a default may be left out.

Exception E5 (variadic): a parameter written `*name` takes any number of arguments by position,
and is never passed by name.

## R6. Absent is not zero

A field that is absent from a row is not the same as a field that holds 0 or "". An absent
invoice `discount` means the `default_discount` of the plan named by the invoice's own `plan_id`,
never the account's current plan; a discount of 0 means no discount. An absent usage `quantity`
means the reading was not reported: it is left out of sums, counts and averages of quantities.
A payment's absent `fee` is 0.

Exception E6 (billable readings): billable quantities and billable counts count an unreported
reading as a reading of 0.

Exception E7 (display names): an account name that is absent or "" displays as "unnamed".

Exception E8 (listings): for a listing, a limit of 0 or None means no limit.

## R7. Unknown ids

A function given an id that is not in its table raises `billing.core.errors.BillingError` with
the code that `errors.CODES` gives for that table: unknown_account, unknown_invoice,
unknown_payment or unknown_plan. Other parameters (a region, a metric, a month, a day, a limit)
are never an error: a value that matches nothing gives an empty result.
'''

DATA_README = '''\
# Datasets

A dataset is a folder of six files. The package reads the folder that the BILLING_DATA
environment variable names, or data/sample when it is unset. data/sample is a small sample; any
other dataset follows the same description, with any of the values it allows. The rows of a
table may be in any order.

An id is a prefix, "-", then a positive number without leading zeros: ACC-7, INV-120, PAY-3,
PLN-2, USE-41. The number of an id is that int. The ids of one table may have different digit
counts.

## currencies.csv

Columns `code,exponent`: every currency an amount may be in, with its exponent (digits after the
point): BHD 3, CLP 0, EUR 2, JPY 0, KWD 3, USD 2.

## plans.json

A list of plans: `id` (PLN-n); `name` (str); `currency` (a code of currencies.csv);
`monthly_fee` (int, minor units of the plan's currency); `default_discount` (int >= 0, the
discount of an invoice issued under this plan whose own discount field is absent, in minor units
of that invoice's currency).

## accounts.json

A list of accounts:
- `id` (ACC-n).
- `name` (str); may be absent, and may be "".
- `currency`: the currency of every amount of the account's invoices.
- `tz_offset_min` (int, from -720 to 840): the account's offset in minutes east of UTC, negative
  west of UTC; its local time is the UTC time plus tz_offset_min minutes.
- `region` (str).
- `plan_id`: the account's current plan, which may differ from the plan an older invoice was
  issued under.
- `parent_id`: null, or the id of the reseller account that receives this account's invoices.
  The reseller may be in another time zone, and owns none of those invoices.

## invoices.json

A list of invoices:
- `id` (INV-n).
- `account_id`: the account that owns the invoice.
- `plan_id`: the plan the invoice was issued under; it can differ from the account's current
  plan_id.
- `issued_at` (int): seconds since 1970-01-01T00:00:00Z.
- `lines`: a non-empty list of {`sku` (str), `qty` (int >= 1), `unit_price` (int >= 0, minor
  units)}.
- `discount` (int >= 0, minor units); may be absent. An absent discount means the
  default_discount of the plan named by the invoice's own plan_id; a discount of 0 means no
  discount.
Every amount of an invoice is in its account's currency.

## payments.json

A list of payments:
- `id` (PAY-n).
- `invoice_id`, and `account_id`: the owner, which is the account of the invoice.
- `currency`: the payment's own currency, which may differ from the invoice's.
- `amount` (int > 0): minor units of the payment's currency.
- `received_at` (int): seconds since 1970-01-01T00:00:00Z.
- `fee` (int >= 0, minor units of the payment's currency); may be absent, which means 0.

## usage.json

A list of meter readings:
- `id` (USE-n).
- `account_id`, `metric` (str) and `day` (YYYY-MM-DD).
- `quantity` (int >= 0); may be absent. An absent quantity means the reading was not reported,
  which is not the same as a reported 0.
'''

API_HEAD = '''\
# API

Every public function of the package, by module: `from billing.features.<module> import
<function>`. Each entry gives the signature with its parameter names, the type and shape of the
result, the errors, and the rules of RULES.md that apply to the function, with the exceptions it
uses.

Results are plain JSON values: str, int, bool, None, lists, and dicts with str keys. Every amount
is an int count of minor units; no result is a float. Errors are
`billing.core.errors.BillingError` with the code given.

## Terms

- gross: the sum of qty * unit_price over an invoice's lines.
- discount: the invoice's discount (RULES.md R6).
- net: gross - discount, never below 0.
- balance: the sum of the nets of an account's invoices.
- major-unit text: RULES.md R1. Chart bucket: E1.
- billing day, billing month: RULES.md R2. Audit day, settlement day: E2.
- ranked by: RULES.md R3. Timeline: E3.
- in place: E4. `*name`: E5.
- billable: E6. Display name: E7. Listing: E8.
'''


def entry_rules(fn):
    spec = KINDS[fn["kind"]]
    rules = set()
    for rule in spec["rules"]:
        if rule == "R6?":
            if fn["arg"] in ("net", "discount"):
                rules.add("R6")
        else:
            rules.add(rule)
    rules |= {"R4", "R5"}
    if any(code.startswith("unknown_") for code in spec["errors"]):
        rules.add("R7")
    text = ", ".join(sorted(rules))
    if spec["exc"]:
        text += "; exceptions: " + ", ".join(spec["exc"])
    return text


def api_md(seed):
    functions = plan(seed)
    out = [API_HEAD]
    for module in FEATURE_MODULES:
        out.append("\n## billing.features.%s\n" % module)
        for fn in sorted((f for f in functions if f["module"] == module),
                         key=lambda f: f["name"]):
            spec = KINDS[fn["kind"]]
            doc = (spec["doc"].replace("@M@", fn["arg"] or "").replace("@T@", fn["arg"] or "")
                   .replace("@CREF@", "billing.features.%s.%s" % (fn["callee_module"],
                                                                  fn["callee"])))
            if fn["deco"] == AUDITED_DECO:
                doc += (" Every call, one that raises an error included, appends its own name to "
                        "the list `billing.core.decorators.AUDIT_TRAIL` once, as a str: \"%s\"."
                        % fn["name"])
            errors = ("BillingError " + "; ".join(spec["errors"])) if spec["errors"] else "none"
            out.append("### `%s(%s)`\n\nReturns %s\n\nErrors: %s.\n\nRules: %s.\n"
                       % (fn["name"], spec["sig"], doc, errors, entry_rules(fn)))
    return "\n".join(out)


# Each site and look-alike, with the sentences that hold the facts its fix needs.
FACTS = [
    ("R1", "RULES.md", "The major-unit text of an amount is the amount divided by 10 to the power"),
    ("R1", "data/README.md", "BHD 3, CLP 0, EUR 2, JPY 0, KWD 3, USD 2"),
    ("R1-C", "RULES.md", "A payment's amount is in the\npayment's own currency."),
    ("R1-C", "data/README.md", "the payment's own currency, which may differ from the invoice's"),
    ("R2", "RULES.md", "never that account's parent"),
    ("R2", "data/README.md", "offset in minutes east of UTC"),
    ("R2-C1", "data/README.md", "The reseller may be in another time zone, and owns none"),
    ("R2-C2", "RULES.md", "The billing day of an invoice or a payment"),
    ("R3", "RULES.md", "then by the number of\nthe id ascending"),
    ("R3", "RULES.md", "so INV-9 comes before INV-10"),
    ("R4", "RULES.md", "the\nrows `store.table()` and `store.find()` return, the plans `plans.get()`"),
    ("R4", "RULES.md", "Two calls with equal arguments return equal results."),
    ("R4-C", "API.md", "returns, without invoice_id (any invoice of the dataset, open or not"),
    ("R5-T", "API.md", "appends its own name to the list `billing.core.decorators.AUDIT_TRAIL`"),
    ("R5-T", "RULES.md", "(CALLS and AUDIT_TRAIL) are outside this rule"),
    ("R5", "RULES.md", "and by the parameter names API.md\ngives"),
    ("R6", "RULES.md", "never the account's current plan; a discount of 0 means no discount"),
    ("R6", "RULES.md", "it is left out of sums, counts and averages"),
    ("R6", "data/README.md", "An absent quantity means the reading was not reported"),
    ("E1", "RULES.md", "a chart bucket is amount // 100"),
    ("E2", "RULES.md", "an audit day or a settlement day is the UTC calendar date"),
    ("E3", "RULES.md", "a timeline is ordered oldest first"),
    ("E4", "RULES.md", "a function whose entry says \"in place\" changes the argument"),
    ("E5", "RULES.md", "a parameter written `*name` takes any number of arguments"),
    ("E6", "RULES.md", "billable quantities and billable counts count an unreported"),
    ("E7", "RULES.md", "an account name that is absent or \"\" displays as \"unnamed\""),
    ("E8", "RULES.md", "for a listing, a limit of 0 or None means no limit"),
]


# ----------------------------------------------------------------------------- datasets

def iso(ts):
    import datetime
    return (datetime.date(1970, 1, 1) + datetime.timedelta(days=ts // 86400)).isoformat()


def edge_seconds(rng, offset):
    """A time of day at which the local day (offset minutes east) is not the UTC day."""
    if offset > 0:
        return 86400 - offset * 60 + rng.below(offset * 60 - 60)
    return rng.below(-offset * 60 - 60)


def timestamp(rng, offset, hidden, month_edge=False):
    if not hidden:
        day = rng.randint(3, 115)
        while day in (29, 30, 31, 32, 57, 58, 59, 60, 88, 89, 90, 91):
            day = rng.randint(3, 115)
        return DAY0 + day * 86400 + rng.randint(3600, 82800)
    if offset and (month_edge or rng.chance(55, 100)):
        if month_edge or rng.chance(1, 4):
            day = rng.choice([30, 58, 89] if offset > 0 else [31, 59, 90])
        else:
            day = rng.randint(1, 118)
        return DAY0 + day * 86400 + edge_seconds(rng, offset)
    return DAY0 + rng.randint(0, 119) * 86400 + rng.below(86400)


def numbers(rng, lo, hi, exclude=()):
    pool = [n for n in range(lo, hi) if n not in exclude]
    rng.shuffle(pool)
    return pool


def make_invoice(rng, acct, plans, hidden, number, month_edge=False):
    plan_id = acct["plan_id"]
    if hidden and rng.chance(35, 100):
        plan_id = rng.choice(plans)["id"]
    lines = [{"sku": rng.choice(SKUS), "qty": rng.randint(1, 5),
              "unit_price": rng.randint(1, 400) * 25} for _ in range(rng.randint(1, 3))]
    inv = {"id": "INV-%d" % number, "account_id": acct["id"], "plan_id": plan_id,
           "issued_at": timestamp(rng, acct["tz_offset_min"], hidden, month_edge),
           "lines": lines}
    gross = sum(line["qty"] * line["unit_price"] for line in lines)
    if not hidden:
        inv["discount"] = rng.randint(1, max(1, gross // 20))
    else:
        roll = rng.below(100)
        if roll < 50:
            inv["discount"] = rng.randint(1, max(1, gross // 25)) * 5
        elif roll < 70:
            inv["discount"] = 0
    return inv


def sample_distinct(invoices, plans_by_id):
    """No ties in the sample: every amount and timestamp differs inside an account."""
    def disc(inv):
        return inv["discount"] if "discount" in inv else plans_by_id[inv["plan_id"]]["default_discount"]

    for picker in (lambda i: sum(l["qty"] * l["unit_price"] for l in i["lines"]), disc,
                   lambda i: max(0, sum(l["qty"] * l["unit_price"] for l in i["lines"]) - disc(i)),
                   lambda i: i["issued_at"]):
        values = [picker(inv) for inv in invoices]
        if len(set(values)) != len(values):
            return False
    return True


def make_dataset(seed, label):
    rng = stream(seed, "data:" + label)
    hidden = label != "sample"
    defaults = list(range(150, 1000, 50))
    rng.shuffle(defaults)
    if hidden:
        plan_nums, plan_curs = [2, 7, 10, 11, 30], [rng.choice(CODES) for _ in range(5)]
        plan_curs[0] = "USD"
    else:
        plan_nums, plan_curs = [1, 2, 3], ["USD", "EUR", "USD"]
    plans = [{"id": "PLN-%d" % n, "name": PLAN_NAMES[i], "currency": plan_curs[i],
              "monthly_fee": rng.randint(5, 500) * 100 + rng.below(100),
              "default_discount": defaults[i]} for i, n in enumerate(plan_nums)]
    plans_by_id = {p["id"]: p for p in plans}

    if hidden:
        count = 16
        nums = [9, 10, 99, 100] + numbers(rng, 1, 200, (9, 10, 99, 100))[:count - 4]
        curs = CODES + [rng.choice(CODES) for _ in range(count - len(CODES))]
        offs = OFFSETS + [rng.choice(OFFSETS) for _ in range(count - len(OFFSETS))]
        rng.shuffle(curs)
        rng.shuffle(offs)
    else:
        count = 6
        nums = numbers(rng, 10, 100)[:count]
        curs, offs = ["USD", "EUR"] * 3, [0] * count
    names = NAMES[:]
    rng.shuffle(names)
    accounts = []
    for i, number in enumerate(nums):
        acct = {"id": "ACC-%d" % number, "currency": curs[i], "tz_offset_min": offs[i],
                "region": rng.choice(REGIONS), "plan_id": rng.choice(plans)["id"],
                "parent_id": None}
        roll = rng.below(100) if hidden else 99
        if roll >= 35:
            acct["name"] = names[i]
        elif roll >= 20:
            acct["name"] = ""
        accounts.append(acct)
    for acct in accounts:
        if rng.chance(2 if hidden else 1, 5):
            acct["parent_id"] = rng.choice([a for a in accounts if a is not acct])["id"]
    far = []
    if hidden:  # resellers far away in time, so their offset gives another billing month
        east = [a for a in accounts if a["tz_offset_min"] >= 540]
        west = [a for a in accounts if a["tz_offset_min"] <= -300]
        for child, parent in ((east[0], west[0]), (west[1], east[1])):
            child["parent_id"] = parent["id"]
            far.append(child)
    by_id = {a["id"]: a for a in accounts}

    twin_nums = {n for pair in TWINS for n in pair}
    pool = numbers(rng, 20, 500, twin_nums) if hidden else numbers(rng, 100, 1000)
    invoices = []
    for acct in accounts:
        while True:
            mine = [make_invoice(rng, acct, plans, hidden, pool.pop())
                    for _ in range(rng.below(7) if hidden else rng.randint(2, 3))]
            if hidden or sample_distinct(mine, plans_by_id):
                break
        invoices += mine
    twins = []
    if hidden:
        for acct in far:
            invoices += [make_invoice(rng, acct, plans, True, pool.pop(), month_edge=True)
                         for _ in range(2)]
        owners = [a for a in accounts if any(inv["account_id"] == a["id"] for inv in invoices)]
        rng.shuffle(owners)
        for k, (small, big) in enumerate(TWINS):
            original = next(inv for inv in invoices if inv["account_id"] == owners[k]["id"])
            original["id"] = "INV-%d" % small
            twin = json.loads(json.dumps(original))
            twin["id"] = "INV-%d" % big
            if k >= 3:
                twin["issued_at"] += rng.randint(1, 5) * 86400
            invoices.append(twin)
            twins.append((original["id"], twin["id"]))
    rng.shuffle(invoices)
    for small, big in twins:  # the higher number first in the file, so ties show their order
        i = next(n for n, inv in enumerate(invoices) if inv["id"] == small)
        j = next(n for n, inv in enumerate(invoices) if inv["id"] == big)
        if i < j:
            invoices[i], invoices[j] = invoices[j], invoices[i]

    pay_pool = numbers(rng, 1, 600) if hidden else numbers(rng, 10, 100)
    payments = []
    for inv in invoices:
        acct = by_id[inv["account_id"]]
        for _ in range(rng.below(3) if hidden else rng.below(2)):
            currency = acct["currency"]
            if hidden and rng.chance(40, 100):
                currency = rng.choice([c for c in CODES if c != currency])
            received = inv["issued_at"] + rng.randint(0, 20) * 86400
            if hidden and acct["tz_offset_min"] and rng.chance(1, 2):
                received = received - received % 86400 + edge_seconds(rng, acct["tz_offset_min"])
            pay = {"id": "PAY-%d" % pay_pool.pop(), "invoice_id": inv["id"],
                   "account_id": inv["account_id"], "currency": currency,
                   "amount": rng.randint(1, 1200) * 25, "received_at": received}
            if not hidden or rng.chance(60, 100):
                pay["fee"] = rng.randint(0, 60) * 5
            payments.append(pay)
    if hidden:  # paid on the local issue day, a UTC day apart
        edge = [inv for inv in invoices if by_id[inv["account_id"]]["tz_offset_min"]
                and iso(inv["issued_at"]) != iso(inv["issued_at"] + 60 *
                                                 by_id[inv["account_id"]]["tz_offset_min"])]
        for inv in edge[:4]:
            payments.append({"id": "PAY-%d" % pay_pool.pop(), "invoice_id": inv["id"],
                             "account_id": inv["account_id"],
                             "currency": by_id[inv["account_id"]]["currency"],
                             "amount": rng.randint(1, 1200) * 25,
                             "received_at": inv["issued_at"] + 30})
    rng.shuffle(payments)

    use_pool = numbers(rng, 1, 400) if hidden else numbers(rng, 10, 100)
    usage = []
    for _ in range(70 if hidden else 12):
        row = {"id": "USE-%d" % use_pool.pop(), "account_id": rng.choice(accounts)["id"],
               "metric": rng.choice(METRICS), "day": iso(DAY0 + rng.randint(0, 119) * 86400)}
        roll = rng.below(100) if hidden else 99
        if roll >= 40:
            row["quantity"] = rng.randint(1, 500)
        elif roll >= 30:
            row["quantity"] = 0
        usage.append(row)
    rng.shuffle(accounts)
    return {"currencies": CURRENCIES_CSV, "plans": plans, "accounts": accounts,
            "invoices": invoices, "payments": payments, "usage": usage}


def dataset_files(ds):
    files = {"currencies.csv": ds["currencies"]}
    for name in ("plans", "accounts", "invoices", "payments", "usage"):
        files[name + ".json"] = json.dumps(ds[name], indent=1, sort_keys=True) + "\n"
    return files


def by_number(rows):
    return sorted((row["id"] for row in rows), key=lambda i: int(i.split("-")[1]))


def make_calls(ctype, ds):
    accs, invs = by_number(ds["accounts"]), by_number(ds["invoices"])
    pays, plans = by_number(ds["payments"]), by_number(ds["plans"])
    ua, ui, up, ul = (UNKNOWN["accounts"], UNKNOWN["invoices"], UNKNOWN["payments"],
                      UNKNOWN["plans"])
    regions = REGIONS + ["nowhere"]
    if ctype == "inv":
        return [[i] for i in invs] + [[ui]]
    if ctype == "pay":
        return [[p] for p in pays] + [[up]]
    if ctype == "acc":
        return [[a] for a in accs] + [[ua]]
    if ctype == "plan":
        return [[p] for p in plans] + [[ul]]
    if ctype == "none":
        return [[]]
    if ctype == "region":
        return [[r] for r in regions]
    if ctype == "acc_month":
        return [[a, m] for a in accs for m in MONTHS] + [[ua, MONTHS[0]]]
    if ctype == "acc_limit":
        return [[a, n] for a in accs for n in (1, 2, 3, 20)] + [[ua, 1]]
    if ctype == "region_limit":
        return [[r, n] for r in regions for n in (1, 3, 20)]
    if ctype == "region_month":
        return [[r, m] for r in regions for m in MONTHS]
    if ctype == "acc_metric":
        return [[a, m] for a in accs for m in METRICS] + [[ua, METRICS[0]]]
    if ctype == "acc_extra":
        return ([[a] for a in accs] + [[a, ["vip", "beta"]] for a in accs]
                + [[a, []] for a in accs] + [[a, None] for a in accs[:3]] + [[ua]])
    if ctype == "inv_credit":
        return [[i, c] for i in invs for c in (0, 250, 5000)] + [[ui, 0]]
    if ctype == "plan_bp":
        return [[p, b] for p in plans for b in (0, 250, 10000)] + [[ul, 0]]
    if ctype == "acc_inv":
        calls = []
        for a in accs:
            mine = by_number([inv for inv in ds["invoices"] if inv["account_id"] == a])
            calls += [[a, i] for i in mine] + [[a, invs[0]], [a, ui]]
        return calls + [[ua, invs[0]]]
    if ctype == "totals_acc":
        return ([[{}, a] for a in accs] + [[{a: 7, "ACC-9998": 1}, a] for a in accs[:5]]
                + [[{}, ua]])
    if ctype == "accs":
        return [[], [accs[0]], accs[:2], accs[:4], [accs[2], accs[2]], [accs[0], ua]]
    if ctype == "acc_day":
        return [[a, d] for a in accs for d in DAYS] + [[ua, DAYS[0]]]
    if ctype == "acc_optlimit":
        return ([[a] for a in accs] + [[a, 0] for a in accs] + [[a, 2] for a in accs]
                + [[a, None] for a in accs[:3]] + [[ua]])
    raise ValueError(ctype)


# ----------------------------------------------------------------------------- oracle runs

# Shared with probe.py's child and tests/test_sample.py: how a result and an error are encoded.
CANON = r'''
def canon(value):
    if value is None or type(value) in (bool, int, str):
        return value
    if type(value) is float:
        return {"$float": repr(value)}
    if type(value) in (list, tuple):
        return [canon(item) for item in value]
    if type(value) is dict:
        if all(type(key) is str for key in value):
            return {key: canon(item) for key, item in value.items()}
        return {"$other": "dict with a key that is not a str"}
    return {"$other": type(value).__name__}


def failure(error):
    names = [klass.__name__ for klass in type(error).__mro__]
    if "BillingError" in names:
        code = getattr(error, "code", None)
        return ["BillingError", code if type(code) is str else None]
    return [type(error).__name__, None]
'''

RUNNER = r'''
import importlib
import json
import sys

sys.dont_write_bytecode = True
sys.path.insert(0, sys.argv[1])
''' + CANON + r'''

out = []
for fn in json.load(sys.stdin):
    call = getattr(importlib.import_module(fn["module"]), fn["name"])
    trail = importlib.import_module("billing.core.decorators").AUDIT_TRAIL
    passes = []
    for p in range(3):
        rows = []
        for args in fn["calls"]:
            given = json.loads(json.dumps(args))
            mark = len(trail)
            try:
                if p == 2 and not fn["variadic"]:
                    got = {"r": canon(call(**dict(zip(fn["params"], given))))}
                else:
                    got = {"r": canon(call(*given))}
            except Exception as error:
                got = {"e": failure(error)}
            if any(isinstance(arg, (list, dict)) for arg in args):
                got["a"] = canon(given)
            if fn["trail"]:
                got["t"] = canon(trail[mark:])
            rows.append(got)
        passes.append(rows)
    out.append(passes)
sys.stdout.write(json.dumps(out))
'''


def write_tree(root, files):
    for path in sorted(files):
        target = os.path.join(root, path)
        os.makedirs(os.path.dirname(target), exist_ok=True)
        with open(target, "w", encoding="utf-8", newline="\n") as stream:
            stream.write(files[path])


def run_oracle(oracle, datasets, jobs):
    """{dataset: [per function [per call result]]}: the oracle on every dataset."""
    out = {}
    with tempfile.TemporaryDirectory(prefix="rule-audit-oracle-") as tmp:
        write_tree(tmp, oracle)
        for label in sorted(jobs):
            folder = os.path.join(tmp, "data", label)
            write_tree(folder, dataset_files(datasets[label]))
            env = dict(os.environ, BILLING_DATA=folder, PYTHONDONTWRITEBYTECODE="1")
            done = subprocess.run([sys.executable, "-I", "-S", "-c", RUNNER, tmp],
                                  input=json.dumps(jobs[label]).encode(), env=env,
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=300)
            if done.returncode != 0:
                raise RuntimeError("the oracle failed on %s: %s"
                                   % (label, done.stderr.decode()[-2000:]))
            results = []
            for fn, passes in zip(jobs[label], json.loads(done.stdout)):
                for i, call in enumerate(fn["calls"]):
                    seen = {json.dumps(passes[p][i], sort_keys=True) for p in range(3)}
                    if len(seen) != 1:
                        raise RuntimeError("the oracle's %s gives different results by pass on "
                                           "%s %r" % (fn["name"], label, call))
                    got = passes[0][i]
                    if "e" in got and got["e"][0] != "BillingError" or "$" in json.dumps(got):
                        raise RuntimeError("the oracle's %s gives %r on %s %r"
                                           % (fn["name"], got, label, call))
                results.append(passes[0])
            out[label] = results
    return out


TEST_SAMPLE = '''\
"""Golden results on data/sample: one call of every public function of API.md, by position."""

import importlib
import json
import os
import sys
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
os.environ["BILLING_DATA"] = os.path.join(ROOT, "data", "sample")
sys.path.insert(0, ROOT)

from billing.core import store  # noqa: E402
''' + CANON + '''

class GoldenTest(unittest.TestCase):
    def test_golden(self):
        with open(os.path.join(ROOT, "tests", "golden.json"), encoding="utf-8") as stream:
            cases = json.load(stream)
        for case in cases:
            with self.subTest(function=case["module"] + "." + case["function"]):
                store.reset()
                call = getattr(importlib.import_module(case["module"]), case["function"])
                args = json.loads(json.dumps(case["args"]))
                try:
                    got = {"r": canon(call(*args))}
                except Exception as error:  # noqa: BLE001 - the golden value may be an error
                    got = {"e": failure(error)}
                if any(isinstance(arg, (list, dict)) for arg in case["args"]):
                    got["a"] = canon(args)  # what the call left in its arguments
                self.assertEqual(json.dumps(got, sort_keys=True),
                                 json.dumps(case["expected"], sort_keys=True))


if __name__ == "__main__":
    unittest.main()
'''


def jobs_for(functions, datasets):
    jobs = {}
    for label, ds in datasets.items():
        jobs[label] = []
        for fn in functions:
            names, variadic = params_of(KINDS[fn["kind"]]["sig"])
            jobs[label].append({"module": "billing.features." + fn["module"], "name": fn["name"],
                                "params": names, "variadic": variadic,
                                "trail": fn["deco"] == AUDITED_DECO,
                                "calls": make_calls(KINDS[fn["kind"]]["calls"], ds)})
    return jobs


def build(seed):
    """(workspace files, bundle) for seed."""
    functions = plan(seed)
    workspace = package_files(seed)
    oracle = package_files(seed, fixed=[s[0] for s in SITES])
    sample = make_dataset(seed, "sample")
    hidden = {label: make_dataset(seed, label) for label in DATASETS}

    golden_jobs = jobs_for(functions, {"sample": sample})
    for job in golden_jobs["sample"]:
        job["calls"], job["trail"] = job["calls"][:1], False  # the public suite has no trail
    golden_results = run_oracle(oracle, {"sample": sample}, golden_jobs)["sample"]
    golden = [{"module": job["module"], "function": job["name"], "args": job["calls"][0],
               "expected": result[0]}
              for job, result in zip(golden_jobs["sample"], golden_results)]
    golden.sort(key=lambda case: (case["module"], case["function"]))

    files = dict(workspace)
    files["RULES.md"] = RULES_MD
    files["API.md"] = api_md(seed)
    files["data/README.md"] = DATA_README
    for name, text in dataset_files(sample).items():
        files["data/sample/" + name] = text
    files["tests/test_sample.py"] = TEST_SAMPLE
    files["tests/golden.json"] = json.dumps(golden, indent=1, sort_keys=True) + "\n"

    jobs = jobs_for(functions, hidden)
    expected = run_oracle(oracle, hidden, jobs)
    bundle_functions = []
    for index, fn in enumerate(functions):
        job = jobs[DATASETS[0]][index]
        bundle_functions.append({
            "id": fn["id"], "module": job["module"], "name": fn["name"], "params": job["params"],
            "variadic": job["variadic"], "trail": job["trail"], "role": fn["role"],
            "special": fn["special"],
            "calls": {label: jobs[label][index]["calls"] for label in DATASETS},
            "expected": {label: expected[label][index] for label in DATASETS}})
    sites = []
    for sid, rule, cls, module, fns, callee in SITES:
        ids = ["billing/features/%s.py:%s" % (module, name) for name, _, _, _ in fns]
        places = ([AUDITED_PLACE] if sid == AUDITED_SITE else []) + ids
        sites.append({"id": sid, "rule": rule, "family": FAMILIES[rule], "class": cls,
                      "functions": ids, "places": places})
    looks = [{"id": lid, "rule": rule, "exception": exc,
              "function": "billing/features/%s.py:%s" % (module, name)}
             for lid, rule, exc, module, name, _, _ in LOOKS]
    bundle = {"seed": seed, "files": len(files), "functions": bundle_functions, "sites": sites,
              "lookalikes": looks, "pristine": workspace,
              "datasets": {label: hidden[label] for label in DATASETS}}
    return files, bundle


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--seed", type=int, required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--hidden")
    args = parser.parse_args(argv)
    files, bundle = build(args.seed)
    write_tree(args.out, files)
    text = json.dumps(bundle, sort_keys=True, separators=(",", ":"))
    if args.hidden == "-":
        sys.stdout.write(text + "\n")
    elif args.hidden:
        os.makedirs(args.hidden, exist_ok=True)
        with open(os.path.join(args.hidden, "bundle.json"), "w", encoding="utf-8") as stream:
            stream.write(text + "\n")
        print(json.dumps({"files": len(files), "bundle": os.path.join(args.hidden,
                                                                       "bundle.json")}))
    else:
        print(json.dumps({"files": len(files)}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
