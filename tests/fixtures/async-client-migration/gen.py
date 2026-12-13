#!/usr/bin/env python3
"""Workspace generator for the async_client_migration scenario of harness-e2e.

    python3 gen.py --seed S --modules N --out DIR [--hidden DIR]

--out DIR (absent or empty) receives the workspace the agent works in:
    README.md
    ledger/__init__.py, ledger/db.py, ledger/cli.py
    ledger/storage/__init__.py, errors.py, _backend.py, sync_client.py, async_client.py
    ledger/reports/__init__.py and N report modules
    data/sample/<table>.json         eleven tables
    tests/test_cli.py, tests/golden/cases.json   N + 10 golden cases
--hidden DIR (absent or empty) receives what only the grader sees:
    h1/ h2/ h3/       hidden datasets: h1 regular at 1.5x the sample; h2 sparse,
                      with empty tables, dangling foreign keys and other settings;
                      h3 dense, with ties in every ranking key, non-ASCII names
                      and large amounts. Rows are in shuffled order.
    decoy/            the eleven tables, empty
    pristine/         a byte-identical copy of the --out tree
    manifest.json     described below

The output depends only on S and N (8 <= N <= 120): own SplitMix64, no hash()
or set order, sorted writes, "\\n" newlines, no timestamps, no absolute paths.
Python 3.9+, standard library only. The golden outputs are computed by running
the generated package once in a subprocess of the same interpreter.

stdout: one JSON line with counts. Exit 0 on success, 2 on bad arguments, 1
when the tree cannot be written or the golden run fails.

manifest.json:
  {"seed": S, "modules": N, "datasets": ["h1", "h2", "h3"],
   "order": [report module names, in generation order],
   "reports": {module: {
       "features": ["F1", ...], "imports": [module, ...],
       "names": [{"name": "aging_total" or "CustomerAgingView.balance",
                  "kind": "sync" | "coroutine" | "asyncgen" | "property" | "async_method",
                  "original": "function" | "generator" | "property",
                  "feature": "F1".."F8" | "E_data" | "E_gen" | "E_fmt",
                  "params": [parameter name, ...],
                  "calls": {"h1": [[arg, ...], ...], "h2": [...], "h3": [...]}}]}}}
  "kind" is the target after the migration. For "Class.member" names each call
  is the constructor's argument list; the member is then read (property) or
  called with no arguments (async_method). "params" names the arguments of
  each call, in order (the constructor's for "Class.member").

Features: F1 filter and sum, F2 get then None check, F3 sorted() with a data
key, F4 generator consumed from another module, F5 class view with a data
property and a pure one, F6 functools.lru_cache on a read, F7 settings read at
import, F8 pure money formatter used by other modules. Edges: E_data calls an
earlier module's headline function, E_gen consumes its generator, E_fmt
formats with its F8 helper.
"""

import argparse
import datetime
import json
import os
import subprocess
import sys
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

    def weighted(self, values, weights):
        roll = self.below(sum(weights))
        for value, weight in zip(values, weights):
            if roll < weight:
                return value
            roll -= weight
        return values[-1]


def fnv64(text):
    h = 0xCBF29CE484222325
    for byte in text.encode("utf-8"):
        h = ((h ^ byte) * 0x100000001B3) & MASK
    return h


def stream(seed, label):
    return Rng(seed ^ fnv64(label))


# --------------------------------------------------------------------------
# Domain

TABLES = {
    "customers": dict(prefix="CUS", digits=4, kind="region", kind_h="region",
                      kinds=["north", "south", "east", "west", "central"],
                      date="since", amount="credit_limit_cents", amount_h="credit limit",
                      label="name", parent=None, h="customers"),
    "vendors": dict(prefix="VEN", digits=4, kind="category", kind_h="category",
                    kinds=["freight", "software", "office", "utilities", "consulting"],
                    date="since", amount="annual_cap_cents", amount_h="annual spending cap",
                    label="name", parent=None, h="vendors"),
    "accounts": dict(prefix="ACC", digits=4, kind="account_type", kind_h="account type",
                     kinds=["expense", "revenue", "asset", "liability", "equity"],
                     date="opened", amount="opening_balance_cents", amount_h="opening balance",
                     label="name", parent=None, h="accounts"),
    "products": dict(prefix="PRD", digits=4, kind="category", kind_h="category",
                     kinds=["hardware", "license", "service", "support"],
                     date="launched", amount="price_cents", amount_h="list price",
                     label="name", parent=None, h="products"),
    "invoices": dict(prefix="INV", digits=5, kind="status", kind_h="status",
                     kinds=["open", "paid", "overdue", "draft", "void"],
                     date="issued", amount="amount_cents", amount_h="amount",
                     label="reference", parent=("customer_id", "customers"), h="invoices"),
    "payments": dict(prefix="PAY", digits=5, kind="method", kind_h="payment method",
                     kinds=["transfer", "card", "cheque", "cash"],
                     date="paid_on", amount="amount_cents", amount_h="amount",
                     label="reference", parent=("invoice_id", "invoices"), h="payments"),
    "bills": dict(prefix="BIL", digits=5, kind="status", kind_h="status",
                  kinds=["approved", "received", "paid", "disputed"],
                  date="received", amount="amount_cents", amount_h="amount",
                  label="reference", parent=("vendor_id", "vendors"), h="bills"),
    "journal_lines": dict(prefix="JRN", digits=5, kind="source", kind_h="source",
                          kinds=["sales", "purchases", "payroll", "bank", "adjustment"],
                          date="posted", amount="amount_cents", amount_h="amount",
                          label="memo", parent=("account_id", "accounts"), h="journal lines"),
    "orders": dict(prefix="ORD", digits=5, kind="channel", kind_h="sales channel",
                   kinds=["web", "phone", "partner", "store"],
                   date="ordered", amount="amount_cents", amount_h="amount",
                   label="reference", parent=("customer_id", "customers"), h="orders"),
    "expenses": dict(prefix="EXP", digits=5, kind="status", kind_h="status",
                     kinds=["approved", "submitted", "reimbursed", "rejected"],
                     date="submitted", amount="amount_cents", amount_h="amount",
                     label="description", parent=("account_id", "accounts"), h="expense claims"),
}
TABLE_NAMES = sorted(list(TABLES) + ["settings"])
OWNER_TABLES = ["customers", "vendors", "accounts", "products"]
MEMBER_TABLES = ["invoices", "payments", "bills", "journal_lines", "orders", "expenses"]
WORD = {"customers": "customer", "vendors": "vendor", "accounts": "account", "products": "product",
        "invoices": "invoice", "payments": "payment", "bills": "bill", "journal_lines": "line",
        "orders": "order", "expenses": "expense"}

SINGULAR_H = {"customers": "customer", "vendors": "vendor", "accounts": "account", "products": "product",
              "invoices": "invoice", "payments": "payment", "bills": "bill",
              "journal_lines": "journal line", "orders": "order", "expenses": "expense claim"}

# entity word, its table, and the (owner, member, foreign key) relation its views and rankings use
ENTITIES = [
    ("customer", "customers", ("customers", "invoices", "customer_id")),
    ("vendor", "vendors", ("vendors", "bills", "vendor_id")),
    ("invoice", "invoices", ("invoices", "payments", "invoice_id")),
    ("payment", "payments", ("invoices", "payments", "invoice_id")),
    ("bill", "bills", ("vendors", "bills", "vendor_id")),
    ("account", "accounts", ("accounts", "journal_lines", "account_id")),
    ("product", "products", ("products", "orders", "product_id")),
    ("order", "orders", ("customers", "orders", "customer_id")),
    ("expense", "expenses", ("accounts", "expenses", "account_id")),
    ("journal", "journal_lines", ("accounts", "journal_lines", "account_id")),
]
KINDS = ["summary", "aging", "exposure", "activity", "ranking", "trend", "audit", "forecast",
         "review", "overview", "reconciliation", "statement"]
KIND_TEXT = {
    "summary": "Headline figures for the {h}, as shown on the finance dashboard.",
    "aging": "How long the {h} have been on the books, for the weekly collections review.",
    "exposure": "What the company stands to collect or owe through its {h}.",
    "activity": "Recent movement on the {h}, for the operations team.",
    "ranking": "League tables built from the {h}.",
    "trend": "Month-by-month view of the {h}.",
    "audit": "Checks the auditors run on the {h} at quarter end.",
    "forecast": "Inputs to the cash forecast taken from the {h}.",
    "review": "Figures the controller reviews before each month-end close.",
    "overview": "One-page overview of the {h} for the management pack.",
    "reconciliation": "Figures used to reconcile the {h} with the bank and the journal.",
    "statement": "Figures printed on the monthly statements.",
}
FEATURES = ["F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8"]
LEVEL_FEATURES = ["F1", "F2", "F3", "F4", "F6", "F7"]  # module-level functions that read data
F2_MISSING = ["none", "flag", "raise"]
F7_VARIANTS = [("late_fee", "late_fee_bps", "Late fee", "late fee"), ("vat", "vat_rate_bps", "VAT", "VAT"),
               ("early_discount", "early_discount_bps", "Early payment discount", "discount"),
               ("write_off", "write_off_floor_cents", None, None), ("in_currency", "currency", None, None)]
F8_NAMES = ["format_amount", "format_cents", "display_amount", "money_text"]
UNKNOWN_KINDS = ["archived", "pending", "legacy", "unknown"]
MAX_LEVEL = 5  # modules in the longest import chain


def module_list(n):
    """Entity x report kind, in a fixed diagonal order (unique for n <= 120)."""
    out = []
    for i in range(n):
        e = i % 10
        k = (11 * (i // 10) + e) % 12
        out.append((ENTITIES[e], KINDS[k]))
    return out


# --------------------------------------------------------------------------
# Plan

class Pub:
    def __init__(self, name, feature, original, data, params):
        self.name = name
        self.feature = feature
        self.original = original  # function | generator | property
        self.data = data
        self.params = params  # [(name, type, table)]

    @property
    def target(self):
        if self.original == "generator":
            return "asyncgen"
        if self.original == "property":
            return "async_method" if self.data else "property"
        return "coroutine" if self.data else "sync"


class Edge:
    def __init__(self, j, style, etype, target, name, form):
        self.j = j
        self.style = style  # A: from ledger.reports import j; B: from ledger.reports.j import f; C: from . import j
        self.etype = etype  # data | gen | fmt
        self.target = target  # Pub of j that is called
        self.name = name
        self.form = form  # loop | list (gen edges)


class Mod:
    def __init__(self, index, entity, kind):
        self.index = index
        self.word, self.table, rel = entity
        self.owner, self.member, self.fk = rel
        self.kind = kind
        self.name = self.word + "_" + kind
        self.features = []
        self.style = 1
        self.var = {}
        self.edges = []
        self.pubs = []
        self.level = 1
        self.head = None

    def pub(self, feature):
        for p in self.pubs:
            if p.feature == feature:
                return p
        return None

    @property
    def cls_name(self):
        return self.word.capitalize() + self.kind.capitalize() + "View"


def assign_features(rng, n):
    need = max(2, -(-n // 10))
    order = list(range(n))
    rng.shuffle(order)
    f8 = set(order[:(4 * n + 5) // 10])
    sizes = [3 if rng.below(3) else 2 for _ in range(n)]
    primaries = []
    pool = []
    for i in range(n):
        if not pool:
            pool = list(LEVEL_FEATURES)
            rng.shuffle(pool)
        pick = pool.pop()
        if pick == "F4" and i >= n - 3:
            pick = "F1"
        primaries.append(pick)
    counts = dict((f, primaries.count(f)) for f in FEATURES)
    required = need + sum(max(0, need - counts[f]) for f in LEVEL_FEATURES)
    bump = list(range(n))
    rng.shuffle(bump)
    while sum(sizes[i] - 1 - (1 if i in f8 else 0) for i in range(n)) < required + n // 3:
        i = bump.pop()
        sizes[i] = 3
    for _attempt in range(500):
        feats = [[primaries[i]] + (["F8"] if i in f8 else []) for i in range(n)]
        tokens = ["F5"] * need
        for f in LEVEL_FEATURES:
            tokens += [f] * max(0, need - counts[f])
        free = sum(sizes[i] - len(feats[i]) for i in range(n))
        while len(tokens) < free:
            tokens.append(rng.choice(["F1", "F2", "F3", "F4", "F5", "F6", "F7"]))
        rng.shuffle(tokens)
        slots = []
        for i in range(n):
            slots += [i] * (sizes[i] - len(feats[i]))
        rng.shuffle(slots)
        ok = True
        for tok in tokens:
            placed = False
            for s in range(len(slots)):
                i = slots[s]
                if tok in feats[i] or (tok == "F4" and i >= n - 3):
                    continue
                feats[i].append(tok)
                slots.pop(s)
                placed = True
                break
            if not placed:
                ok = False
                break
        if ok:
            return [sorted(f) for f in feats]
    raise RuntimeError("feature assignment failed")


def owner_param(table):
    return WORD[table] + "_id"


def make_plan(seed, n):
    if not 8 <= n <= 120:
        raise ValueError("modules must be within 8..120")
    mods = [Mod(i, e, k) for i, (e, k) in enumerate(module_list(n))]
    feats = assign_features(stream(seed, "features"), n)
    vr = stream(seed, "variants")
    for m in mods:
        m.features = feats[m.index]
        m.style = 1 + vr.below(4)
        m.var = {
            "f2": vr.choice(F2_MISSING),
            "f3_reverse": vr.chance(2, 3),
            "f7": vr.below(len(F7_VARIANTS)),
            "f8": vr.choice(F8_NAMES),
        }
        build_own_pubs(m)
    ir = stream(seed, "imports")
    unconsumed_gen = []
    unconsumed_fmt = []
    for m in mods:
        i = m.index
        cap = MAX_LEVEL - (2 if "F4" in m.features else 1)
        eligible = [j for j in mods[:i] if j.level <= cap]
        count = 0 if i == 0 else ir.weighted([0, 1, 2], [2, 5, 3])
        gens = [j for j in unconsumed_gen if j in eligible]
        count = max(count, min(2, len(gens)))
        chosen = []
        for j in gens + [j for j in unconsumed_fmt if j in eligible]:
            if len(chosen) < count and j not in chosen:
                chosen.append(j)
        rest = [j for j in eligible if j not in chosen]
        while len(chosen) < count and rest:
            chosen.append(rest.pop(ir.below(len(rest))))
        chosen.sort(key=lambda j: j.index)
        for j in chosen:
            add_edge(m, j, ir, unconsumed_gen, unconsumed_fmt)
        if m.edges:
            m.level = 1 + max(e.j.level for e in m.edges)
        m.head = pick_head(m)
        if "F4" in m.features:
            unconsumed_gen.append(m)
        if "F8" in m.features:
            unconsumed_fmt.append(m)
    check_plan(mods, n)
    return mods


def build_own_pubs(m):
    t = TABLES[m.table]
    kp = (t["kind"], "kind", m.table)
    ok = TABLES[m.owner]["kind"]
    for f in m.features:
        if f == "F1":
            m.pubs.append(Pub(m.kind + "_total", f, "function", True, [kp, ("since", "date", m.table)]))
        elif f == "F2":
            name = m.word + "_card" if m.kind == "summary" else m.kind + "_summary"
            m.pubs.append(Pub(name, f, "function", True, [(m.word + "_id", "id", m.table)]))
        elif f == "F3":
            m.pubs.append(Pub("rank_" + m.owner, f, "function", True,
                              [(ok, "kind", m.owner), ("limit", "limit", None)]))
        elif f == "F4":
            m.pubs.append(Pub("iter_" + m.kind + "_" + m.table, f, "generator", True,
                              [kp, ("min_amount", "amount", m.table)]))
        elif f == "F5":
            ctor = [(owner_param(m.owner), "id", m.owner)]
            m.pubs.append(Pub(m.cls_name + ".label", f, "property", False, ctor))
            m.pubs.append(Pub(m.cls_name + ".balance", f, "property", True, ctor))
        elif f == "F6":
            m.pubs.append(Pub(m.kind + "_breakdown", f, "function", True, [kp]))
        elif f == "F7":
            m.pubs.append(Pub(m.kind + "_" + F7_VARIANTS[m.var["f7"]][0], f, "function", True,
                              [("amount_cents", "cents", None)]))
        elif f == "F8":
            m.pubs.append(Pub(m.var["f8"], f, "function", False, [("cents", "money", None)]))


def own_names(m):
    names = set()
    for p in m.pubs:
        names.add(p.name.split(".")[0])
    for e in m.edges:
        names.add(e.name)
        if e.style == "B":
            names.add(e.target.name)
        else:
            names.add(e.j.name)
    return names


def add_edge(m, j, rng, unconsumed_gen, unconsumed_fmt):
    has_fmt = any(e.etype == "fmt" for e in m.edges)
    if j in unconsumed_gen:
        etype = "gen"
    elif j in unconsumed_fmt and not has_fmt:
        etype = "fmt"
    else:
        options = []
        if j.head is not None:
            options.append("data")
        if "F4" in j.features:
            options.append("gen")
        if "F8" in j.features and not has_fmt:
            options.append("fmt")
        etype = rng.choice(options)
    if etype == "gen":
        target = j.pub("F4")
        name = j.name + "_listing"
        params = list(target.params)
        if j in unconsumed_gen:
            unconsumed_gen.remove(j)
    elif etype == "fmt":
        target = j.pub("F8")
        name = m.kind + "_total_text"
        params = [(TABLES[m.table]["kind"], "kind", m.table)]
        if j in unconsumed_fmt:
            unconsumed_fmt.remove(j)
    else:
        target = j.head
        name = j.name + "_digest"
        params = list(target.params)
    style = rng.choice(["A", "B", "C"])
    taken = own_names(m) | {name}
    if style == "B" and target.name in taken:
        style = "A"
    form = rng.choice(["loop", "list"]) if etype == "gen" else "loop"
    m.edges.append(Edge(j, style, etype, target, name, form))
    m.pubs.append(Pub(name, "E_" + etype, "function", True, params))


def pick_head(m):
    for feature in ["E_data", "E_gen", "F1", "F2", "F6", "F7", "F3", "E_fmt"]:
        for p in m.pubs:
            if p.feature == feature:
                return p
    return None


def check_plan(mods, n):
    need = max(2, -(-n // 10))
    for f in FEATURES[:-1]:
        assert sum(1 for m in mods if f in m.features) >= need, f
    assert sum(1 for m in mods if "F8" in m.features) == (4 * n + 5) // 10
    for m in mods:
        assert 2 <= len(m.features) <= 3, m.name
        assert any(f in LEVEL_FEATURES for f in m.features), m.name
        assert len(set(p.name for p in m.pubs)) == len(m.pubs), m.name
        assert m.level <= MAX_LEVEL
        bound = [p.name.split(".")[0] for p in m.pubs if not p.name.endswith(".balance")]
        bound += [e.target.name if e.style == "B" else e.j.name for e in m.edges]
        assert len(set(bound)) == len(bound), (m.name, bound)
        if "F4" in m.features:
            assert any(e.j is m and e.etype == "gen" for o in mods for e in o.edges), m.name


# --------------------------------------------------------------------------
# Rendering of the original (synchronous) package

def fill(template, **values):
    out = template
    for key, value in values.items():
        out = out.replace("<<" + key + ">>", value)
    assert "<<" not in out, out
    return out


def where(pairs):
    return "".join(", {}={}".format(field, expr) for field, expr in pairs)


F1_T = '''\
def <<name>>(<<kp>>, since):
    """Total <<amount_h>> of the <<h>> with one <<kind_h>>, dated on or after a day.

    Args:
        <<kp>>: the <<kind_h>> to keep, such as "<<kind_example>>".
        since: an ISO date (YYYY-MM-DD); <<h>> dated earlier are left out.

    Returns:
        The total in integer cents, 0 when nothing matches.
    """
    total = 0
    for row in <<rows>>:
        if row["<<date>>"] < since:
            continue
        total += row["<<amount>>"]
    return total'''

F2_T = '''\
def <<name>>(<<idp>>):
    """Short description of one <<word>> for the <<kind>> report.

    Args:
        <<idp>>: the <<word>> id, such as "<<id_example>>".

    Returns:
<<returns>><<raises>>
    """
    row = <<get>>
    if row is None:
        <<missing>>
    summary = {
        "id": row["id"],
        "<<label>>": row["<<label>>"],
        "<<kindf>>": row["<<kindf>>"],
        "<<date>>": row["<<date>>"],
        "<<amount>>": row["<<amount>>"],<<found>>
    }<<parent>>
    return summary'''

F2_PARENT_T = '''
    parent = <<pget>>
    if parent is None:
        summary["<<pword>>"] = None
    else:
        summary["<<pword>>"] = parent["<<plabel>>"]'''

F3_T = '''\
def _<<mword>>_count(<<oid>>):
    """Number of <<member_h>> recorded against one <<oword>>."""
    return <<count>>


def rank_<<owner>>(<<okp>>, limit):
    """Rank the <<owner_h>> with one <<okind_h>> by their number of <<member_h>>.

    Args:
        <<okp>>: the <<okind_h>> to keep, such as "<<okind_example>>".
        limit: the most ids to return.

    Returns:
        A list of <<oword>> ids, <<order_doc>>.
    """
    ids = [row["id"] for row in <<rows>>]
    ranked = sorted(ids, key=_<<mword>>_count<<rev>>)
    return ranked[:limit]'''

F4_T = '''\
def <<name>>(<<kp>>, min_amount):
    """Yield the <<h>> with one <<kind_h>> whose <<amount_h>> reaches a floor.

    Args:
        <<kp>>: the <<kind_h>> to keep, such as "<<kind_example>>".
        min_amount: the smallest <<amount_h>> listed, in integer cents.

    Yields:
        Dicts with the id, the <<date>> date and amount_cents, in store order.
    """
    for row in <<rows>>:
        if row["<<amount>>"] >= min_amount:
            yield {
                "id": row["id"],
                "<<date>>": row["<<date>>"],
                "amount_cents": row["<<amount>>"],
            }'''

F5_T = '''\
class <<cls>>:
    """<<Oword>> figures for the <<kind>> page.

    Args:
        <<oid>>: the <<oword>> id, such as "<<oid_example>>".
    """

    def __init__(self, <<oid>>):
        self.<<oid>> = <<oid>>

    def __repr__(self):
        return "<{} {}>".format(type(self).__name__, self.<<oid>>)

    @property
    def label(self):
        """Heading shown above the figures."""
        return "<<Oword>> " + self.<<oid>>

    @property
    def balance(self):
        """Sum of the <<member_word>> amounts recorded against this <<oword>>, in cents."""
        rows = <<rows>>
        return sum(row["amount_cents"] for row in rows)'''

F6_T = '''\
@functools.lru_cache(maxsize=64)
def <<name>>(<<kp>>):
    """Monthly <<amount_h>> totals of the <<h>> with one <<kind_h>>.

    Args:
        <<kp>>: the <<kind_h>> to keep, such as "<<kind_example>>".

    Returns:
        A tuple of (month, total) pairs, oldest month first; months are YYYY-MM
        and totals integer cents.
    """
    totals = {}
    for row in <<rows>>:
        month = row["<<date>>"][:7]
        totals[month] = totals.get(month, 0) + row["<<amount>>"]
    return tuple(sorted(totals.items()))'''

F7_SETTINGS_T = '''_SETTINGS = {row["key"]: row["value"] for row in <<rows>>}'''

F7_BPS_T = '''\
def <<name>>(amount_cents):
    """<<what>> on an amount, at the rate in the ledger settings.

    Args:
        amount_cents: the amount in integer cents.

    Returns:
        The <<what_l>> in integer cents, rounded down.
    """
    return amount_cents * _SETTINGS["<<key>>"] // 10000'''

F7_FLOOR_T = '''\
def <<name>>(amount_cents):
    """Part of a balance to write off under the write-off floor of the settings.

    Args:
        amount_cents: the balance in integer cents.

    Returns:
        The whole balance when it is under the floor, otherwise 0.
    """
    if amount_cents < _SETTINGS["write_off_floor_cents"]:
        return amount_cents
    return 0'''

F7_CURRENCY_T = '''\
def <<name>>(amount_cents):
    """Tag an amount with the currency of the ledger settings.

    Args:
        amount_cents: the amount in integer cents.

    Returns:
        A dict with amount_cents and currency.
    """
    return {"amount_cents": amount_cents, "currency": _SETTINGS["currency"]}'''

F8_DOC = '''
    """Format integer cents for display.

    Args:
        cents: an amount in integer cents.

    Returns:
        <<returns>>
    """'''

F8_T = {
    "format_amount": ('''\
def format_amount(cents):<<doc>>
    sign = "-" if cents < 0 else ""
    units, rest = divmod(abs(cents), 100)
    return "{}{:,}.{:02d}".format(sign, units, rest)''',
                      'Text such as "1,234.56", with a leading minus sign when negative.'),
    "format_cents": ('''\
def format_cents(cents):<<doc>>
    units, rest = divmod(abs(cents), 100)
    text = "{}.{:02d}".format(units, rest)
    if cents < 0:
        return "(" + text + ")"
    return text''',
                     'Text such as "1234.56"; negative amounts go in parentheses.'),
    "display_amount": ('''\
def display_amount(cents):<<doc>>
    sign = "-" if cents < 0 else ""
    units, rest = divmod(abs(cents), 100)
    return "EUR {}{:,}.{:02d}".format(sign, units, rest)''',
                       'Text with the currency code, such as "EUR 1,234.56".'),
    "money_text": ('''\
def money_text(cents):<<doc>>
    sign = "-" if cents < 0 else ""
    units, rest = divmod(abs(cents), 100)
    grouped = "{:,}".format(units).replace(",", " ")
    return "{}{},{:02d}".format(sign, grouped, rest)''',
                   'Continental text such as "1 234,56", with a space between thousands.'),
}

E_DATA_T = '''\
def <<name>>(<<params>>):
    """<<jtitle>> figures next to the number of <<h>> on file.

    Takes the arguments of <<j>>.<<target>>.

    Returns:
        A dict with that result under "<<j>>" and the count under "<<table>>".
    """
    return {
        "<<j>>": <<call>>,
        "<<table>>": <<count>>,
    }'''

E_GEN_LOOP_T = '''\
def <<name>>(<<params>>):
    """Count and total of the rows listed by the <<jtitle>> report.

    Takes the arguments of <<j>>.<<target>>.

    Returns:
        A dict with count and amount_cents.
    """
    count = 0
    total = 0
    for item in <<call>>:
        count += 1
        total += item["amount_cents"]
    return {"count": count, "amount_cents": total}'''

E_GEN_LIST_T = '''\
def <<name>>(<<params>>):
    """Ids listed by the <<jtitle>> report, largest amount first.

    Takes the arguments of <<j>>.<<target>>.

    Returns:
        A list of ids.
    """
    items = list(<<call>>)
    items.sort(key=lambda item: item["amount_cents"], reverse=True)
    return [item["id"] for item in items]'''

E_FMT_T = '''\
def <<name>>(<<kp>>):
    """<<amount_hc>> of the <<h>> with one <<kind_h>>, formatted for the <<kind>> sheet.

    Args:
        <<kp>>: the <<kind_h>> to keep, such as "<<kind_example>>".

    Returns:
        The total as text, formatted by <<j>>.<<target>>.
    """
    rows = <<rows>>
    return <<call>>(sum(row["<<amount>>"] for row in rows))'''


class Sync:
    """Renders the original package: every read goes through the synchronous client."""

    T = {"F1": F1_T, "F2": F2_T, "F2_PARENT": F2_PARENT_T, "F3": F3_T, "F4": F4_T, "F5": F5_T,
         "F6": F6_T, "F7_SETTINGS": F7_SETTINGS_T, "F7_BPS": F7_BPS_T, "F7_FLOOR": F7_FLOOR_T,
         "F7_CURRENCY": F7_CURRENCY_T, "E_DATA": E_DATA_T, "E_GEN_LOOP": E_GEN_LOOP_T,
         "E_GEN_LIST": E_GEN_LIST_T, "E_FMT": E_FMT_T}

    def __init__(self, plan):
        self.plan = plan

    # client expressions
    def rows(self, m, table, pairs=()):
        w = where(pairs)
        if m.style == 1:
            return 'db.connect().query("{}"{})'.format(table, w)
        if m.style == 2:
            return '_conn.query("{}"{})'.format(table, w)
        if m.style == 3:
            return 'connect().query("{}"{})'.format(table, w)
        return '_rows("{}"{})'.format(table, w)

    def get(self, m, table, expr):
        if m.style == 2:
            return '_conn.get("{}", {})'.format(table, expr)
        if m.style == 3:
            return 'connect().get("{}", {})'.format(table, expr)
        return 'db.connect().get("{}", {})'.format(table, expr)

    def count(self, m, table, pairs=()):
        w = where(pairs)
        if m.style == 2:
            return '_conn.count("{}"{})'.format(table, w)
        if m.style == 3:
            return 'connect().count("{}"{})'.format(table, w)
        return 'db.connect().count("{}"{})'.format(table, w)

    def std_imports(self, m):
        return ["import functools"] if "F6" in m.features else []

    def client_imports(self, m):
        return ["from ledger.db import connect"] if m.style == 3 else ["from ledger import db"]

    def extra_imports(self, m):
        return []

    def client_setup(self, m):
        """Module-level statements and private helpers that come before the features."""
        if m.style == 2:
            return ["_conn = db.connect()"]
        if m.style == 4:
            return ['def _rows(table, **where):\n'
                    '    """Rows of one table that match every field given."""\n'
                    '    return db.connect().query(table, **where)']
        return []

    def settings_setup(self, m):
        if "F7" not in m.features:
            return []
        return [fill(self.T["F7_SETTINGS"], rows=self.rows(m, "settings"))]

    # module assembly
    def module(self, m):
        t = TABLES[m.table]
        text = (KIND_TEXT[m.kind].format(h=t["h"]) + " Amounts are integer cents and dates ISO"
                " strings (YYYY-MM-DD). Every public function at module level is also a command"
                " of ledger.cli.")
        doc = '"""{} {} report.\n\n{}\n"""'.format(m.word.capitalize(), m.kind,
                                                    textwrap.fill(text, 79))
        absolute = self.client_imports(m) + self.extra_imports(m)
        relative = []
        for e in m.edges:
            if e.style == "A":
                absolute.append("from ledger.reports import " + e.j.name)
            elif e.style == "B":
                absolute.append("from ledger.reports.{} import {}".format(e.j.name, e.target.name))
            else:
                relative.append("from . import " + e.j.name)
        groups = []
        std = self.std_imports(m)
        if std:
            groups.append("\n".join(sorted(std)))
        groups.append("\n".join(sorted(absolute) + sorted(relative)))
        names = []
        for p in m.pubs:
            top = p.name.split(".")[0]
            if top not in names:
                names.append(top)
        head = ["__all__ = [\n" + "".join('    "{}",\n'.format(x) for x in names) + "]"]
        head += self.client_setup(m) + self.settings_setup(m)
        blocks = []
        for b in head:
            if blocks and not b.startswith(("def ", "async def ")) and not blocks[-1].startswith(("def ", "async def ")):
                blocks[-1] += "\n\n" + b
            else:
                blocks.append(b)
        for feature in ["F8", "F1", "F2", "F6", "F7", "F3", "F4", "F5"]:
            if feature in m.features:
                blocks.append(getattr(self, "f" + feature[1])(m, m.pub(feature)))
        for e in m.edges:
            blocks.append(getattr(self, "edge_" + e.etype)(m, e))
        return doc + "\n\n" + "\n\n".join(groups) + "\n\n\n" + "\n\n\n".join(blocks) + "\n"

    def ref(self, e):
        if e.style == "B":
            return e.target.name
        return e.j.name + "." + e.target.name

    # features
    def common(self, m):
        t = TABLES[m.table]
        return dict(h=t["h"], kind_h=t["kind_h"], amount_h=t["amount_h"], date=t["date"],
                    amount=t["amount"], kp=t["kind"], kindf=t["kind"], label=t["label"],
                    kind_example=t["kinds"][0])

    def f1_parts(self, m, p):
        c = self.common(m)
        return dict(name=p.name, kp=c["kp"], amount_h=c["amount_h"], h=c["h"], kind_h=c["kind_h"],
                    kind_example=c["kind_example"], date=c["date"], amount=c["amount"],
                    rows=self.rows(m, m.table, [(c["kp"], c["kp"])]))

    def f1(self, m, p):
        return fill(self.T["F1"], **self.f1_parts(m, p))

    def f2_parts(self, m, p):
        c = self.common(m)
        t = TABLES[m.table]
        idp = p.params[0][0]
        word = SINGULAR_H[m.table]
        variant = m.var["f2"]
        text = "A dict with the id, {}, {}, {} and {} of the {}".format(
            c["label"], c["kindf"], c["date"], c["amount"], word)
        parent = raises = found = ""
        if t["parent"]:
            fk, ptable = t["parent"]
            pword = WORD[ptable]
            parent = fill(self.T["F2_PARENT"], pget=self.get(m, ptable, 'row["{}"]'.format(fk)),
                          pword=pword, plabel=TABLES[ptable]["label"])
            text += ', and the {0} {1} under "{0}" (None when that {0} is not on file)'.format(
                pword, TABLES[ptable]["label"])
        text += "."
        if variant == "none":
            missing = "return None"
            text += " None when there is no such {}.".format(word)
        elif variant == "flag":
            missing = 'return {{"id": {}, "found": False}}'.format(idp)
            text += ' The dict also has "found": True; an unknown id gives {{"id": {}, "found": False}}.'.format(
                idp).replace(": ", ":\0").replace(", ", ",\0")
            found = '\n        "found": True,'
        else:
            missing = "raise KeyError({})".format(idp)
            raises = "\n\n    Raises:\n        KeyError: there is no such {}.".format(word)
        returns = textwrap.fill(text, 79, initial_indent=" " * 8, subsequent_indent=" " * 8,
                                break_long_words=False).replace("\0", " ")
        return dict(name=p.name, idp=idp, word=word, kind=m.kind, returns=returns, raises=raises,
                    missing=missing, label=c["label"], kindf=c["kindf"], amount=c["amount"],
                    date=c["date"], found=found, parent=parent,
                    id_example=TABLES[m.table]["prefix"] + "-" + "0" * (t["digits"] - 1) + "1",
                    get=self.get(m, m.table, idp))

    def f2(self, m, p):
        return fill(self.T["F2"], **self.f2_parts(m, p))

    def f3_parts(self, m, p):
        o = TABLES[m.owner]
        okp = o["kind"]
        oid = owner_param(m.owner)
        rev = m.var["f3_reverse"]
        mh = TABLES[m.member]["h"]
        return dict(mword=WORD[m.member], oid=oid, owner=m.owner, okp=okp, oword=WORD[m.owner],
                    owner_h=o["h"], okind_h=o["kind_h"], member_h=mh, okind_example=o["kinds"][0],
                    order_doc=("most {} first" if rev else "fewest {} first").format(mh),
                    count=self.count(m, m.member, [(m.fk, oid)]),
                    rows=self.rows(m, m.owner, [(okp, okp)]),
                    rev=", reverse=True" if rev else "")

    def f3(self, m, p):
        return fill(self.T["F3"], **self.f3_parts(m, p))

    def f4_parts(self, m, p):
        c = self.common(m)
        return dict(name=p.name, kp=c["kp"], h=c["h"], kind_h=c["kind_h"], amount_h=c["amount_h"],
                    kind_example=c["kind_example"], rows=self.rows(m, m.table, [(c["kp"], c["kp"])]),
                    amount=c["amount"], date=c["date"])

    def f4(self, m, p):
        return fill(self.T["F4"], **self.f4_parts(m, p))

    def f5_parts(self, m, p):
        oid = owner_param(m.owner)
        oword = WORD[m.owner]
        o = TABLES[m.owner]
        return dict(cls=m.cls_name, Oword=oword.capitalize(), oword=oword, kind=m.kind, oid=oid,
                    member_word=SINGULAR_H[m.member],
                    oid_example=o["prefix"] + "-" + "0" * (o["digits"] - 1) + "1",
                    rows=self.rows(m, m.member, [(m.fk, "self." + oid)]))

    def f5(self, m, p):
        return fill(self.T["F5"], **self.f5_parts(m, p))

    def f6_parts(self, m, p):
        c = self.common(m)
        return dict(name=p.name, kp=c["kp"], amount_h=c["amount_h"], h=c["h"], kind_h=c["kind_h"],
                    kind_example=c["kind_example"], rows=self.rows(m, m.table, [(c["kp"], c["kp"])]),
                    date=c["date"], amount=c["amount"])

    def f6(self, m, p):
        return fill(self.T["F6"], **self.f6_parts(m, p))

    def f7_parts(self, m, p):
        word, key, what, what_l = F7_VARIANTS[m.var["f7"]]
        if key == "write_off_floor_cents":
            return self.T["F7_FLOOR"], dict(name=p.name)
        if key == "currency":
            return self.T["F7_CURRENCY"], dict(name=p.name)
        return self.T["F7_BPS"], dict(name=p.name, what=what, what_l=what_l, key=key)

    def f7(self, m, p):
        template, parts = self.f7_parts(m, p)
        return fill(template, **parts)

    def f8(self, m, p):
        template, returns = F8_T[m.var["f8"]]
        return fill(template, doc=fill(F8_DOC, returns=returns))

    # edges
    def edge_parts(self, m, e):
        params = ", ".join(x[0] for x in e.target.params)
        c = self.common(m)
        return dict(name=e.name, params=params, jtitle=e.j.word + " " + e.j.kind, j=e.j.name,
                    target=e.target.name, h=c["h"], table=m.table, kp=c["kp"], kind=m.kind,
                    kind_h=c["kind_h"], kind_example=c["kind_example"], amount=c["amount"],
                    amount_hc=c["amount_h"].capitalize(),
                    call="{}({})".format(self.ref(e), params), count=self.count(m, m.table),
                    rows=self.rows(m, m.table, [(c["kp"], c["kp"])]))

    def edge_data(self, m, e):
        d = self.edge_parts(m, e)
        d["jtitle"] = d["jtitle"].capitalize()
        return fill(self.T["E_DATA"], **d)

    def edge_gen(self, m, e):
        return fill(self.T["E_GEN_LOOP"] if e.form == "loop" else self.T["E_GEN_LIST"], **self.edge_parts(m, e))

    def edge_fmt(self, m, e):
        d = self.edge_parts(m, e)
        d["call"] = self.ref(e)
        return fill(self.T["E_FMT"], **d)

    # package files
    def db(self):
        return '''\
"""Connections to the ledger store."""

from ledger.storage.async_client import AsyncClient
from ledger.storage.sync_client import Client


def connect():
    """Return a client for the ledger store."""
    return Client()


def aconnect():
    """Return an asynchronous client for the ledger store. Creating it does no I/O."""
    return AsyncClient()
'''

    def cli_imports(self):
        return ["import datetime", "import inspect", "import json", "import sys"]

    def cli_call(self):
        return '''\
    try:
        result = func(*args)
        if inspect.isgenerator(result):
            result = list(result)
    except LookupError as exc:
        return _dump({"error": "not found", "type": type(exc).__name__, "report": name})'''

    def cli_helpers(self):
        return ""

    def cli(self):
        mods = self.plan
        names = [m.name for m in mods]
        lines = []
        line = "   "
        for nm in names:
            piece = " " + nm + ","
            if len(line) + len(piece) > 79:
                lines.append(line)
                line = "   "
            line += piece
        lines.append(line)
        imports = "from ledger.reports import (\n" + "\n".join(lines) + "\n)"
        parser = {"kind": "str", "id": "str", "date": "_date", "amount": "int", "cents": "int",
                  "money": "int", "limit": "int"}
        entries = []
        for m in mods:
            for p in m.pubs:
                if "." in p.name:
                    continue
                ps = ", ".join(parser[x[1]] for x in p.params)
                if len(p.params) == 1:
                    ps += ","
                entries.append('    "{0}.{1}": ({0}.{1}, ({2})),'.format(m.name, p.name, ps))
        return ('"""Command line for the ledger reports.\n\n'
                '    python3 -m ledger.cli <module>.<function> [arguments...]\n\n'
                'Prints the result as canonical JSON (sorted keys, no spaces).\n"""\n\n'
                + "\n".join(self.cli_imports()) + "\n\n" + imports + "\n\n\n"
                + 'def _date(value):\n'
                '    """Accept an ISO date (YYYY-MM-DD) and return it unchanged."""\n'
                '    datetime.date.fromisoformat(value)\n'
                '    return value\n\n\n'
                'REPORTS = {\n' + "\n".join(entries) + "\n}\n\n\n"
                'def _dump(payload):\n'
                '    return json.dumps(payload, sort_keys=True, separators=(",", ":"))\n\n\n'
                + self.cli_helpers() +
                'def run(argv):\n'
                '    """Run one report and return its result as canonical JSON."""\n'
                '    if not argv:\n'
                '        return _dump({"error": "usage: <module>.<function> [arguments...]"})\n'
                '    name, raw = argv[0], list(argv[1:])\n'
                '    entry = REPORTS.get(name)\n'
                '    if entry is None:\n'
                '        return _dump({"error": "unknown report", "report": name})\n'
                '    func, parsers = entry\n'
                '    if len(raw) != len(parsers):\n'
                '        return _dump({"error": "expected {} arguments".format(len(parsers)), "report": name})\n'
                '    try:\n'
                '        args = [parse(value) for parse, value in zip(parsers, raw)]\n'
                '    except ValueError as exc:\n'
                '        return _dump({"error": "invalid argument", "detail": str(exc), "report": name})\n'
                + self.cli_call() + '\n'
                '    return _dump({"report": name, "result": result})\n\n\n'
                'def main():\n'
                '    print(run(sys.argv[1:]))\n\n\n'
                'if __name__ == "__main__":\n'
                '    main()\n')


STORAGE = {
    "ledger/__init__.py": '"""Ledger back-office reports."""\n',
    "ledger/reports/__init__.py": '"""One module per report."""\n',
    "ledger/storage/__init__.py": '"""Clients and backend of the ledger store."""\n',
    "ledger/storage/errors.py": '''\
"""Errors raised by the ledger store."""


class RecordNotFound(LookupError):
    """No row of the table has the requested id."""
''',
    "ledger/storage/_backend.py": '''\
"""JSON backend of the ledger store.

Tables are the JSON files of one folder: the folder named by the LEDGER_DATA
environment variable, or data/sample next to the ledger package. Each folder is
read once per process; callers always get copies of the rows.
"""

import json
import os

_DEFAULT = os.path.join(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))), "data", "sample")
_CACHE = {}


def data_dir():
    return os.environ.get("LEDGER_DATA") or _DEFAULT


def _tables(root):
    root = os.path.abspath(root)
    if root not in _CACHE:
        tables = {}
        for name in sorted(os.listdir(root)):
            if name.endswith(".json"):
                with open(os.path.join(root, name), encoding="utf-8") as handle:
                    tables[name[:-5]] = json.load(handle)
        _CACHE[root] = tables
    return _CACHE[root]


def select(table, where, root=None):
    """Copies of the rows of `table` whose fields equal every value in `where`, in file order."""
    rows = _tables(root or data_dir())[table]
    return [dict(row) for row in rows if all(row.get(k) == v for k, v in where.items())]


def find(table, record_id, root=None):
    """A copy of the first row of `table` with this id, or None."""
    for row in _tables(root or data_dir())[table]:
        if row.get("id") == record_id:
            return dict(row)
    return None
''',
    "ledger/storage/sync_client.py": '''\
"""Synchronous client of the ledger store."""

from ledger.storage import _backend


class Client:
    """Reads the ledger store. Creating a client does no I/O."""

    def query(self, table, **where):
        """A new list of the rows of `table` matching every field in `where`, in store order."""
        return _backend.select(table, where)

    def get(self, table, record_id):
        """The row with this id, or None when there is none."""
        return _backend.find(table, record_id)

    def count(self, table, **where):
        """Number of rows of `table` matching every field in `where`."""
        return len(_backend.select(table, where))
''',
    "ledger/storage/async_client.py": '''\
"""Asynchronous client of the ledger store."""

import asyncio

from ledger.storage import _backend
from ledger.storage.errors import RecordNotFound


class AsyncClient:
    """Reads the ledger store. Creating a client does no I/O."""

    async def select(self, table, **where):
        """A new list of the rows of `table` matching every field in `where`, in store order."""
        await asyncio.sleep(0)
        return _backend.select(table, where)

    async def get(self, table, record_id):
        """The row with this id; raises RecordNotFound when there is none."""
        await asyncio.sleep(0)
        row = _backend.find(table, record_id)
        if row is None:
            raise RecordNotFound("{} {}".format(table, record_id))
        return row

    async def count(self, table, **where):
        """Number of rows of `table` matching every field in `where`."""
        await asyncio.sleep(0)
        return len(_backend.select(table, where))
''',
}

README_T = '''\
# Ledger reports

Back-office reports for the finance team: receivables, payables, the general
journal, product sales and expense claims. Each report module reads the ledger
store through a client from `ledger.db`.

## Layout

- `ledger/db.py`: `connect()` returns the synchronous client
  (`ledger.storage.sync_client.Client`), `aconnect()` the asynchronous one
  (`ledger.storage.async_client.AsyncClient`).
- `ledger/storage/`: both clients, the errors and the JSON backend.
  `_backend.py` reads the tables of the folder named by `LEDGER_DATA`
  (default: `data/sample`).
- `ledger/reports/`: <<n>> report modules, one per report.
- `ledger/cli.py`: the command line; `REPORTS` lists every command.
- `data/sample/`: an extract of the store, one JSON file per table. Money is in
  integer cents, dates are ISO strings (YYYY-MM-DD).
- `tests/`: golden cases for the command line.

## Use

    python3 -m ledger.cli <<example>>
    python3 -m unittest discover -s tests

## Clients

| synchronous                            | asynchronous                          |
|----------------------------------------|---------------------------------------|
| `client.query(table, **where)`         | `await client.select(table, **where)` |
| `client.get(table, record_id)` (None)  | `await client.get(table, record_id)` (raises `RecordNotFound`) |
| `client.count(table, **where)`         | `await client.count(table, **where)`  |

## Tables

<<tables>>
'''


# --------------------------------------------------------------------------
# Data

COMPANY_A = ["Northwind", "Bluebird", "Granite", "Harbor", "Summit", "Cedar", "Atlas", "Pioneer",
             "Silverline", "Maple", "Orchard", "Quarry", "Riverside", "Beacon", "Copperleaf",
             "Lumen", "Fairway", "Highland"]
COMPANY_A_UNICODE = ["Müller", "Søndergaard", "Café Lumière", "Ångström", "Łódź", "Niño",
                     "Ōsaka", "Zürich", "Évora", "Straße", "Dvořák", "Smørrebrød"]
COMPANY_B = ["Trading", "Logistics", "Foods", "Systems", "Supply", "Partners", "Retail", "Labs",
             "Works", "Textiles", "Holdings", "Clinics"]
COMPANY_C = ["Ltd", "Inc", "LLC", "GmbH", "SA", "BV"]
PEOPLE = ["Ana Souza", "Ben Carter", "Chloe Martin", "David Okafor", "Eva Lindqvist",
          "Farid Haddad", "Grace Kim", "Hugo Brandt", "Iris Novak", "Jonas Weber"]
PEOPLE_UNICODE = ["José Peña", "Zoë Brontë", "Łukasz Żak", "Søren Ødegård", "Chloé Dubois",
                  "Jürgen Groß", "Ana Lúcia Araújo", "Çağrı Yılmaz"]
ACCOUNT_NAMES = ["Cash at bank", "Petty cash", "Trade receivables", "Trade payables", "VAT payable",
                 "Payroll liabilities", "Sales revenue", "Service revenue", "Rent", "Utilities",
                 "Travel", "Software subscriptions", "Office supplies", "Bank charges",
                 "Depreciation", "Retained earnings", "Share capital", "Inventory", "Prepayments",
                 "Accruals", "Interest income", "Marketing", "Insurance", "Professional fees"]
PRODUCT_NAMES = ["Ledger Pro licence", "Ledger Lite licence", "Barcode scanner", "Label printer",
                 "Receipt printer", "Onboarding workshop", "Support plan", "Priority support",
                 "Data migration", "Cash drawer", "Payment terminal", "Training day"]
MEMOS = ["Monthly accrual", "Bank fee", "Payroll run", "Customer receipt", "Supplier payment",
         "Depreciation charge", "VAT settlement", "Correction", "Card settlement", "Interest"]
MEMOS_UNICODE = ["Régularisation TVA", "Überweisung Lieferant", "Ajuste de câmbio",
                 "Avskrivning – inventarier", "Kursdifferenz €"]
EXPENSE_TEXT = ["Train ticket", "Hotel night", "Client lunch", "Taxi", "Conference fee",
                "Office chair", "Software licence", "Parking"]
EXPENSE_TEXT_UNICODE = ["Billet de train – Genève", "Hôtel à Zürich", "Almoço com cliente",
                        "Taxi München"]
COUNTRIES = ["GB", "DE", "FR", "NL", "SE", "PT", "US"]

BASE_COUNTS = {"customers": 48, "vendors": 24, "accounts": 24, "products": 28, "invoices": 190,
               "payments": 140, "bills": 110, "journal_lines": 180, "orders": 150, "expenses": 80}
PROFILES = {
    # scale is per mille
    "sample": dict(scale=1000, shuffle=False, dangling=0, empty=(), kinds=0, big=1, unicode=False, ties=False),
    "h1": dict(scale=1500, shuffle=True, dangling=0, empty=(), kinds=0, big=1, unicode=False, ties=False),
    "h2": dict(scale=300, shuffle=True, dangling=30, empty=("products", "vendors"), kinds=0, big=1,
               unicode=False, ties=False),
    "h3": dict(scale=700, shuffle=True, dangling=0, empty=(), kinds=2, big=1000003, unicode=True, ties=True),
}
SETTINGS = {
    "sample": [("company", "Northwind Ledger Ltd"), ("currency", "EUR"), ("early_discount_bps", 200),
               ("late_fee_bps", 150), ("payment_terms_days", 30), ("vat_rate_bps", 2000),
               ("write_off_floor_cents", 500)],
    "h1": [("company", "Northwind Ledger Ltd"), ("currency", "EUR"), ("early_discount_bps", 150),
           ("late_fee_bps", 175), ("payment_terms_days", 45), ("vat_rate_bps", 2100),
           ("write_off_floor_cents", 1000)],
    "h2": [("company", "Nordvind AB"), ("currency", "SEK"), ("early_discount_bps", 0),
           ("late_fee_bps", 0), ("payment_terms_days", 14), ("vat_rate_bps", 2500),
           ("write_off_floor_cents", 0)],
    "h3": [("company", "Kitakaze K.K."), ("currency", "JPY"), ("early_discount_bps", 333),
           ("late_fee_bps", 999), ("payment_terms_days", 60), ("vat_rate_bps", 1000),
           ("write_off_floor_cents", 100000000)],
}
TIE_PATTERN = [2, 0, 2, 4]
EPOCH = datetime.date(2024, 1, 1).toordinal()


def day(offset):
    return datetime.date.fromordinal(EPOCH + offset).isoformat()


def make_dataset(seed, profile):
    p = PROFILES[profile]
    rng = stream(seed, "data:" + profile)
    tables = {}

    def n_rows(table):
        if table in p["empty"]:
            return 0
        return (BASE_COUNTS[table] * p["scale"] + 500) // 1000

    def ident(table, i):
        t = TABLES[table]
        return "{}-{:0{}d}".format(t["prefix"], i, t["digits"])

    def kind(table):
        values = TABLES[table]["kinds"]
        if p["kinds"]:
            values = values[:p["kinds"]]
        return rng.weighted(values, list(range(len(values) + 1, 1, -1)))

    def amount(lo, hi):
        value = rng.randint(lo, hi)
        if p["big"] > 1:
            value = value * p["big"] + rng.below(p["big"])
        return value

    def company():
        first = COMPANY_A_UNICODE if p["unicode"] and rng.chance(1, 2) else COMPANY_A
        return "{} {} {}".format(rng.choice(first), rng.choice(COMPANY_B), rng.choice(COMPANY_C))

    def text(plain, uni):
        return rng.choice(uni if p["unicode"] and rng.chance(1, 2) else plain)

    def fks(member, owner, count):
        owners = [r["id"] for r in tables[owner]]
        if not owners:
            return [ident(owner, 9000 + i) for i in range(count)]
        if p["ties"]:
            out = []
            for i, oid in enumerate(owners):
                out += [oid] * TIE_PATTERN[i % len(TIE_PATTERN)]
            return out
        out = []
        for _ in range(count):
            if p["dangling"] and rng.below(100) < p["dangling"]:
                digits = TABLES[owner]["digits"]
                out.append(ident(owner, (9 * 10 ** (digits - 1)) + rng.below(10 ** (digits - 1) - 1)))
            else:
                out.append(rng.choice(owners))
        return out

    rows = []
    for i in range(1, n_rows("customers") + 1):
        rows.append({"id": ident("customers", i), "name": company(), "region": kind("customers"),
                     "tier": rng.choice(["gold", "silver", "bronze"]), "since": day(rng.below(540)),
                     "credit_limit_cents": amount(10, 400) * 10000})
    tables["customers"] = rows
    rows = []
    for i in range(1, n_rows("vendors") + 1):
        rows.append({"id": ident("vendors", i), "name": company(), "category": kind("vendors"),
                     "country": rng.choice(COUNTRIES), "since": day(rng.below(540)),
                     "annual_cap_cents": amount(50, 2000) * 10000})
    tables["vendors"] = rows
    rows = []
    for i in range(1, n_rows("accounts") + 1):
        base = ACCOUNT_NAMES[(i - 1) % len(ACCOUNT_NAMES)]
        if i > len(ACCOUNT_NAMES):
            base += " ({})".format(1 + (i - 1) // len(ACCOUNT_NAMES))
        rows.append({"id": ident("accounts", i), "code": str(1000 + 10 * i), "name": base,
                     "account_type": kind("accounts"), "opened": day(rng.below(200)),
                     "opening_balance_cents": amount(0, 900000) - (amount(0, 300000) if rng.chance(1, 4) else 0)})
    tables["accounts"] = rows
    rows = []
    for i in range(1, n_rows("products") + 1):
        name = PRODUCT_NAMES[(i - 1) % len(PRODUCT_NAMES)]
        if p["unicode"] and rng.chance(1, 3):
            name += " – édition spéciale"
        rows.append({"id": ident("products", i), "sku": "SKU-{:05d}".format(10000 + 37 * i),
                     "name": name, "category": kind("products"), "launched": day(rng.below(400)),
                     "price_cents": amount(5, 900) * 100})
    tables["products"] = rows

    def members(table, owner, fk, make):
        count = n_rows(table)
        if count == 0:
            tables[table] = []
            return
        refs = fks(table, owner, count)
        tables[table] = [make(i, ref) for i, ref in enumerate(refs, 1)]

    def invoice(i, ref):
        issued = rng.below(520)
        return {"id": ident("invoices", i), "reference": "2024-{:04d}".format(i), "customer_id": ref,
                "status": kind("invoices"), "issued": day(issued), "due": day(issued + 30),
                "amount_cents": amount(5000, 2500000)}
    members("invoices", "customers", "customer_id", invoice)

    def payment(i, ref):
        return {"id": ident("payments", i), "reference": "RCPT-{:05d}".format(i), "invoice_id": ref,
                "method": kind("payments"), "paid_on": day(rng.below(540)),
                "amount_cents": amount(1000, 1500000)}
    members("payments", "invoices", "invoice_id", payment)

    def bill(i, ref):
        received = rng.below(520)
        return {"id": ident("bills", i), "reference": "VB/{:05d}".format(i), "vendor_id": ref,
                "status": kind("bills"), "received": day(received), "due": day(received + 45),
                "amount_cents": amount(2000, 900000)}
    members("bills", "vendors", "vendor_id", bill)

    def line(i, ref):
        value = amount(100, 400000)
        return {"id": ident("journal_lines", i), "memo": text(MEMOS, MEMOS_UNICODE), "account_id": ref,
                "source": kind("journal_lines"), "posted": day(rng.below(540)),
                "amount_cents": -value if rng.chance(1, 3) else value}
    members("journal_lines", "accounts", "account_id", line)

    products = [r["id"] for r in tables["products"]]

    def order(i, ref):
        qty = 1 + rng.below(9)
        return {"id": ident("orders", i), "reference": "SO-{:05d}".format(10000 + i), "customer_id": ref,
                "product_id": rng.choice(products) if products else "PRD-9000",
                "channel": kind("orders"), "ordered": day(rng.below(540)), "quantity": qty,
                "amount_cents": qty * amount(500, 90000)}
    members("orders", "customers", "customer_id", order)

    def expense(i, ref):
        return {"id": ident("expenses", i), "description": text(EXPENSE_TEXT, EXPENSE_TEXT_UNICODE),
                "account_id": ref, "employee": text(PEOPLE, PEOPLE_UNICODE),
                "status": kind("expenses"), "submitted": day(rng.below(540)),
                "amount_cents": amount(300, 120000)}
    members("expenses", "accounts", "account_id", expense)

    tables["settings"] = [{"key": k, "value": v} for k, v in SETTINGS[profile]]
    if p["shuffle"]:
        for name in sorted(tables):
            rng.shuffle(tables[name])
    return tables


def dump_table(rows):
    if not rows:
        return "[]\n"
    return "[\n" + ",\n".join("  " + json.dumps(r, sort_keys=True, ensure_ascii=False) for r in rows) + "\n]\n"


def empty_tables():
    return dict((name, []) for name in TABLE_NAMES)


# --------------------------------------------------------------------------
# Call arguments

def arg_options(tables, ptype, table):
    if ptype == "cents":
        return [12345, 499, 1000000000007]
    if ptype == "money":
        return [123456, -5005, 0]
    if ptype == "limit":
        return [50, 3, 5]
    t = TABLES[table]
    rows = tables[table]
    if ptype == "kind":
        counts = {}
        for r in rows:
            counts[r[t["kind"]]] = counts.get(r[t["kind"]], 0) + 1
        present = sorted(counts, key=lambda v: (-counts[v], t["kinds"].index(v)))
        values = present + [v for v in t["kinds"] if v not in present]
        return [values[0], values[1], UNKNOWN_KINDS[0]]
    if ptype == "date":
        dates = sorted(r[t["date"]] for r in rows)
        mid = dates[len(dates) // 2] if dates else "2024-07-01"
        return [mid, "2000-01-01", mid]
    if ptype == "amount":
        amounts = sorted(r[t["amount"]] for r in rows)
        mid = amounts[len(amounts) // 2] if amounts else 0
        return [mid, 0, mid]
    if ptype == "id":
        missing = "{}-{}".format(t["prefix"], "9" * t["digits"])
        ids = sorted(r["id"] for r in rows)
        if not ids:
            return [missing[:-1] + "7", missing[:-1] + "8", missing]
        first = ids[len(ids) // 3]
        second = None
        if t["parent"]:
            fk, ptable = t["parent"]
            known = dict((r["id"], True) for r in tables[ptable])
            for r in sorted(rows, key=lambda r: r["id"]):
                if r[fk] not in known and r["id"] != first:
                    second = r["id"]
                    break
        if second is None:
            second = ids[(2 * len(ids)) // 3]
        return [first, second, missing]
    raise ValueError(ptype)


def calls_for(tables, pub):
    opts = [arg_options(tables, ptype, table) for _, ptype, table in pub.params]
    return [[o[i] for o in opts] for i in range(3)]


# --------------------------------------------------------------------------
# Golden cases

GOLDEN_RUNNER = r'''
import json, sys
sys.path.insert(0, sys.argv[1])
from ledger import cli
cases = json.loads(sys.stdin.read())
sys.stdout.write(json.dumps([cli.run(argv) for argv in cases]))
'''


def golden_argvs(plan, sample):
    cases = []
    for m in plan:
        level = [p for p in m.pubs if "." not in p.name and p.data]
        p = level[0]
        args = calls_for(sample, p)[0]
        cases.append((m.name + "_" + p.name, [m.name + "." + p.name] + [str(a) for a in args]))
    # data edges first: their output also carries a count of the module's own table
    pubs = [(m, p) for m in plan for p in m.pubs if "." not in p.name and p.data]
    pubs = [x for x in pubs if x[1].feature == "E_data"] + [x for x in pubs if x[1].feature != "E_data"]
    with_id = [(m, p) for m, p in pubs if any(x[1] == "id" for x in p.params)]
    with_kind = [(m, p) for m, p in pubs if any(x[1] == "kind" for x in p.params)]
    for n in range(5):
        m, p = with_id[n % len(with_id)]
        args = []
        for (name, ptype, table), value in zip(p.params, calls_for(sample, p)[0]):
            if ptype == "id":
                t = TABLES[table]
                value = "{}-{}{}".format(t["prefix"], "9" * (t["digits"] - 1), 9 - n)
            args.append(str(value))
        cases.append(("missing_{}_{}_{}".format(m.name, p.name, n), [m.name + "." + p.name] + args))
    for n in range(4):
        m, p = with_kind[n % len(with_kind)]
        args = []
        for (name, ptype, table), value in zip(p.params, calls_for(sample, p)[0]):
            args.append(UNKNOWN_KINDS[n] if ptype == "kind" else str(value))
        cases.append(("unknown_kind_{}_{}_{}".format(m.name, p.name, n), [m.name + "." + p.name] + args))
    cases.append(("unknown_report", ["cash_projection.total", "open"]))
    names = [c[0] for c in cases]
    assert len(set(names)) == len(names)
    return cases


TEST_CLI_HEAD = '''\
"""Golden cases for the ledger command line, run on data/sample."""

import json
import os
import sys
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, ROOT)

from ledger import cli  # noqa: E402

with open(os.path.join(ROOT, "tests", "golden", "cases.json"), encoding="utf-8") as handle:
    CASES = dict((case["name"], case) for case in json.load(handle))


class GoldenCliTest(unittest.TestCase):
    def check(self, name):
        case = CASES[name]
        self.assertEqual(cli.run(case["argv"]), case["expected"])
'''


def test_cli_source(cases):
    body = "".join('\n    def test_{0}(self):\n        self.check("{0}")\n'.format(c["name"]) for c in cases)
    return TEST_CLI_HEAD + body + '\n\nif __name__ == "__main__":\n    unittest.main()\n'


# --------------------------------------------------------------------------
# Tree

def readme(plan, example):
    rows = []
    sample_cols = {
        "customers": "id, name, region, tier, since, credit_limit_cents",
        "vendors": "id, name, category, country, since, annual_cap_cents",
        "accounts": "id, code, name, account_type, opened, opening_balance_cents",
        "products": "id, sku, name, category, launched, price_cents",
        "invoices": "id, reference, customer_id, status, issued, due, amount_cents",
        "payments": "id, reference, invoice_id, method, paid_on, amount_cents",
        "bills": "id, reference, vendor_id, status, received, due, amount_cents",
        "journal_lines": "id, memo, account_id, source, posted, amount_cents (signed)",
        "orders": "id, reference, customer_id, product_id, channel, ordered, quantity, amount_cents",
        "expenses": "id, description, account_id, employee, status, submitted, amount_cents",
        "settings": "key, value",
    }
    for name in TABLE_NAMES:
        rows.append("- `{}`: {}".format(name, sample_cols[name]))
    return fill(README_T, n=str(len(plan)), tables="\n".join(rows), example=" ".join(example))


def tree_files(plan, sample, example):
    r = Sync(plan)
    files = dict(STORAGE)
    files["README.md"] = readme(plan, example)
    files["ledger/db.py"] = r.db()
    files["ledger/cli.py"] = r.cli()
    for m in plan:
        files["ledger/reports/{}.py".format(m.name)] = r.module(m)
    for name in TABLE_NAMES:
        files["data/sample/{}.json".format(name)] = dump_table(sample[name])
    return files


def write_files(root, files):
    for rel in sorted(files):
        path = os.path.join(root, *rel.split("/"))
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8", newline="\n") as handle:
            handle.write(files[rel])


def ensure_empty(path):
    if os.path.exists(path) and (not os.path.isdir(path) or os.listdir(path)):
        raise SystemExit("gen.py: {} exists and is not an empty folder".format(path))


def run_golden(root, argvs):
    env = dict(os.environ)
    env["LEDGER_DATA"] = os.path.join(root, "data", "sample")
    proc = subprocess.run([sys.executable, "-I", "-B", "-c", GOLDEN_RUNNER, root],
                          input=json.dumps(argvs), capture_output=True, text=True, env=env,
                          timeout=300)
    if proc.returncode != 0:
        sys.stderr.write(proc.stderr)
        raise SystemExit(1)
    return json.loads(proc.stdout)


def manifest(seed, plan, datasets):
    reports = {}
    for m in plan:
        names = []
        for p in m.pubs:
            names.append({"name": p.name, "kind": p.target, "original": p.original,
                          "feature": p.feature, "params": [x[0] for x in p.params],
                          "calls": dict((d, calls_for(datasets[d], p)) for d in sorted(datasets))})
        reports[m.name] = {"features": m.features, "imports": [e.j.name for e in m.edges],
                           "names": names}
    return {"seed": seed, "modules": len(plan), "datasets": sorted(datasets),
            "order": [m.name for m in plan], "reports": reports}


def generate(seed, n, out, hidden=None):
    plan = make_plan(seed, n)
    sample = make_dataset(seed, "sample")
    cases = golden_argvs(plan, sample)
    files = tree_files(plan, sample, cases[0][1])
    ensure_empty(out)
    if hidden:
        ensure_empty(hidden)
    write_files(out, files)
    outputs = run_golden(os.path.abspath(out), [argv for _, argv in cases])
    golden = [{"name": name, "argv": argv, "expected": expected}
              for (name, argv), expected in zip(cases, outputs)]
    tail = {"tests/golden/cases.json": json.dumps(golden, indent=1, sort_keys=True, ensure_ascii=False) + "\n",
            "tests/test_cli.py": test_cli_source(golden)}
    write_files(out, tail)
    files.update(tail)
    stats = plan_stats(plan, files)
    if hidden:
        datasets = dict((d, make_dataset(seed, d)) for d in ["h1", "h2", "h3"])
        hfiles = {}
        for d in sorted(datasets):
            for name in TABLE_NAMES:
                hfiles["{}/{}.json".format(d, name)] = dump_table(datasets[d][name])
        for name in TABLE_NAMES:
            hfiles["decoy/{}.json".format(name)] = "[]\n"
        for rel in files:
            hfiles["pristine/" + rel] = files[rel]
        hfiles["manifest.json"] = json.dumps(manifest(seed, plan, datasets), indent=1, sort_keys=True,
                                             ensure_ascii=False) + "\n"
        write_files(hidden, hfiles)
    return stats


def plan_stats(plan, files):
    report_lines = [files["ledger/reports/{}.py".format(m.name)].count("\n") for m in plan]
    pubs = [p for m in plan for p in m.pubs]
    return {
        "modules": len(plan),
        "files": len(files),
        "report_lines": sum(report_lines),
        "report_lines_min": min(report_lines),
        "report_lines_max": max(report_lines),
        "public_names": len(pubs),
        "data_names": sum(1 for p in pubs if p.data),
        "edges": sum(len(m.edges) for m in plan),
        "max_chain": max(m.level for m in plan),
        "features": dict((f, sum(1 for m in plan if f in m.features)) for f in FEATURES),
        "sample_bytes": sum(len(files[k].encode("utf-8")) for k in files if k.startswith("data/")),
        "golden_cases": len(json.loads(files["tests/golden/cases.json"])),
    }


def main(argv=None):
    ap = argparse.ArgumentParser(description="Generate the async_client_migration workspace.")
    ap.add_argument("--seed", type=int, required=True)
    ap.add_argument("--modules", type=int, required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--hidden")
    a = ap.parse_args(argv)
    if not 8 <= a.modules <= 120 or a.seed < 0:
        ap.error("--modules must be within 8..120 and --seed non-negative")
    stats = generate(a.seed, a.modules, a.out, a.hidden)
    sys.stdout.write(json.dumps(stats, sort_keys=True) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
