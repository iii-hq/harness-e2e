"""The gap_search fixture of harness-e2e: writes the `shopapi` service and the
list of its handlers that use a request field without validating it first,
and proves that list by running every handler.

    python3 -I - write ROOT SEED   writes the service into ROOT (absent or
                                   empty) and prints the truth as JSON
    python3 -I - prove ROOT SEED   runs every handler of ROOT with a good
                                   request and with one bad field at a time;
                                   prints the problems, exit 1 when any

The program is read from standard input. The service depends only on SEED.
Python 3.9+, standard library only.

A handler uses a field without validating it when a request whose field
holds a bad value reaches the store, the event outbox or a 2xx answer with
that value. Every planted handler does so for exactly one field; every other
handler answers 400 to a bad value in any field, before any effect. The
truth: {"seed", "handlers": [{"route", "function", "file", "form",
"planted", "method", "sample", "query", "body", "fields"}]}.
"""

import json
import os
import random
import sys

BAD_INT = -7731


class Field:
    def __init__(self, name, kind, args=(), good=None):
        self.name, self.kind, self.args, self.good = name, kind, args, good

    def rule(self):
        if self.kind == "choice":
            return "choice(%s)" % ", ".join(json.dumps(option) for option in self.args)
        if self.kind in ("int", "digits"):
            return "%s(%d, %d)" % ("integer" if self.kind == "int" else "digits", *self.args)
        if self.kind == "text":
            return "text(%d)" % self.args
        if self.kind == "ref":
            return 'ref("%s")' % self.args
        return {"email": "email_address()", "amount": "amount()", "date": "iso_date()"}[self.kind]

    def bad(self):
        return {
            "choice": "bogus-7731",
            "email": "not-an-email-7731",
            "int": BAD_INT,
            "amount": BAD_INT * 100,
            "date": "2026-13-77",
            "ref": "../7731",
            "digits": str(BAD_INT),
        }.get(self.kind) or "Q" * (self.args[0] + 1)

    def bounds(self):
        return self.args if self.kind == "int" else (1, 10000000)


def choice(name, *options):
    return Field(name, "choice", options, options[1])


# folder, path, table, singular, choice field, two more fields
RESOURCES = [
    ("accounts", "users", "users", "user", choice("role", "member", "admin", "viewer"),
     Field("email", "email", (), "desk@example.com"), Field("display_name", "text", (80,), "Warehouse Desk")),
    ("accounts", "teams", "teams", "team", choice("plan", "free", "team", "enterprise"),
     Field("name", "text", (60,), "Night Shift"), Field("seat_limit", "int", (1, 500), 25)),
    ("accounts", "api-keys", "api_keys", "api_key", choice("scope", "read", "write", "admin"),
     Field("label", "text", (40,), "nightly export"), Field("ttl_days", "int", (1, 365), 90)),
    ("catalog", "products", "products", "product", choice("status", "draft", "active", "archived"),
     Field("title", "text", (120,), "Steel water bottle"), Field("price_cents", "amount", (), 2499)),
    ("catalog", "categories", "categories", "category", choice("visibility", "public", "hidden"),
     Field("name", "text", (60,), "Outdoor"), Field("position", "int", (0, 1000), 12)),
    ("catalog", "price-lists", "price_lists", "price_list", choice("currency", "USD", "EUR", "BRL"),
     Field("name", "text", (60,), "Wholesale 2026"), Field("markup_pct", "int", (0, 300), 35)),
    ("orders", "orders", "orders", "order", choice("channel", "web", "phone", "partner"),
     Field("customer_id", "ref", ("cus",), "cus_7h2k9m4p"), Field("quantity", "int", (1, 999), 3)),
    ("orders", "carts", "carts", "cart", choice("source", "web", "app"),
     Field("customer_id", "ref", ("cus",), "cus_3n8q1w5z"), Field("item_count", "int", (0, 200), 4)),
    ("orders", "returns", "returns", "return", choice("reason", "damaged", "wrong_item", "late", "other"),
     Field("order_id", "ref", ("ord",), "ord_00000042"), Field("refund_cents", "amount", (), 1599)),
    ("billing", "invoices", "invoices", "invoice", choice("terms", "net15", "net30", "net60"),
     Field("customer_id", "ref", ("cus",), "cus_5t6y7u8i"), Field("due_date", "date", (), "2026-04-30")),
    ("billing", "payments", "payments", "payment", choice("method", "card", "transfer", "wallet"),
     Field("invoice_id", "ref", ("inv",), "inv_00000017"), Field("amount_cents", "amount", (), 12000)),
    ("billing", "coupons", "coupons", "coupon", choice("kind", "percent", "fixed"),
     Field("code", "text", (24,), "SPRING26"), Field("percent_off", "int", (1, 90), 15)),
    ("shipping", "shipments", "shipments", "shipment", choice("speed", "standard", "express"),
     Field("order_id", "ref", ("ord",), "ord_00000042"), Field("weight_grams", "int", (1, 30000), 1200)),
    ("shipping", "addresses", "addresses", "address", choice("country", "US", "BR", "DE", "JP"),
     Field("line1", "text", (120,), "12 Harbor Road"), Field("postal_code", "text", (12,), "94107")),
    ("shipping", "pickups", "pickups", "pickup", choice("window", "morning", "afternoon"),
     Field("shipment_id", "ref", ("shi",), "shi_00000008"), Field("pickup_date", "date", (), "2026-05-02")),
    ("support", "tickets", "tickets", "ticket", choice("priority", "low", "normal", "high", "urgent"),
     Field("subject", "text", (140,), "Label printer offline"), Field("contact_email", "email", (), "help@example.com")),
    ("support", "ticket-comments", "ticket_comments", "ticket_comment", choice("visibility", "public", "internal"),
     Field("ticket_id", "ref", ("tic",), "tic_00000031"), Field("message", "text", (2000,), "Restarted the spooler.")),
    ("reports", "exports", "exports", "export", choice("format", "csv", "json", "xlsx"),
     Field("start_date", "date", (), "2026-01-01"), Field("end_date", "date", (), "2026-03-31")),
    ("reports", "schedules", "schedules", "schedule", choice("frequency", "daily", "weekly", "monthly"),
     Field("report_name", "text", (80,), "Weekly sales"), Field("hour", "int", (0, 23), 6)),
    ("admin", "webhooks", "webhooks", "webhook", choice("event", "order.created", "invoice.paid", "ticket.closed"),
     Field("url", "text", (300,), "https://hooks.example.com/orders"), Field("timeout_ms", "int", (100, 30000), 5000)),
]
LIMIT = Field("limit", "digits", (1, 100), "20")

# (form, planted), most constrained first. Every other handler is `plain`.
CREATE_FORMS = [
    ("dup_check", True), ("inline", False), ("misspelled", True), ("direct", True),
    ("helper_one", True), ("helper_two", True), ("helper_partial", True), ("branch_one", True),
    ("branch_one", True), ("after_use", True), ("decorator", False), ("helper_clean", False),
    ("branch_before", False), ("branch_both", False), ("discarded", False),
    ("record_clean", False), ("drafts_clean", False),
]
UPDATE_FORMS = [
    ("inline", False), ("direct", True), ("key_tuple", True), ("const_clean", False),
    ("optional_clean", False),
]
LIST_FORMS = [("direct", True), ("alias_var", True), ("after_use", True), ("alias_clean", False)]


def eligible(form, resource):
    kinds = (resource[5].kind, resource[6].kind)
    if form == "dup_check":
        return kinds[0] == kinds[1]
    if form == "inline":
        return "int" in kinds or "amount" in kinds
    return True


def assign(rng, forms):
    """{resource index: (form, planted)}: each form takes the first resource
    of a shuffled order that can hold it."""
    order = list(range(len(RESOURCES)))
    rng.shuffle(order)
    taken = {}
    for form, planted in forms:
        index = next(i for i in order if i not in taken and eligible(form, RESOURCES[i]))
        taken[index] = (form, planted)
    return taken


def req(field, source="body"):
    return 'require(%s, "%s", %s)' % (source, field.name, field.rule())


def record(*pairs):
    return "{%s}" % ", ".join('"%s": %s' % pair for pair in pairs)


def inline_check(field):
    low, high = field.bounds()
    return [
        '    raw = body.get("%s")' % field.name,
        "    if type(raw) is not int or not %d <= raw <= %d:" % (low, high),
        '        raise HttpError(400, "%s must be a whole number from %d to %d")' % (field.name, low, high),
    ]


class Lib:
    """What the shared helper modules gather from the handlers."""

    def __init__(self):
        self.records, self.forms, self.defaulted = [], [], {}


def create(resource, form, lib):
    _, path, table, singular, c, f1, f2 = resource
    head = ['@route("POST", "/%s")' % path, "def create_%s(req):" % singular, "    body = req.body"]
    put = '    return created(store.put("%s", %%s))' % table
    names = (c.name, f1.name, f2.name)
    checked = ["    %s = %s" % (f.name, req(f)) for f in (c, f1, f2)]
    if form == "plain":
        lines = checked + ['    record = store.put("%s", %s)' % (table, record(*zip(names, names)))]
        if len(table) % 2:
            lines.append('    events.publish("%s.created", record)' % table)
        return head + lines + ["    return created(record)"]
    if form == "decorator":
        rules = ", ".join("%s=%s" % (f.name, f.rule()) for f in (c, f1, f2))
        values = record(*((name, 'body["%s"]' % name) for name in names))
        return head[:1] + ["@body_schema(%s)" % rules] + head[1:] + [put % values]
    if form in ("helper_clean", "helper_partial"):
        last = req(f2) if form == "helper_clean" else 'body.get("%s")' % f2.name
        lib.forms.append([
            "def clean_%s(body):" % singular, "    return {",
            '        "%s": %s,' % (c.name, req(c)), '        "%s": %s,' % (f1.name, req(f1)),
            '        "%s": %s,' % (f2.name, last), "    }",
        ])
        return head[:2] + [put % ("clean_%s(req.body)" % singular)]
    if form in ("helper_one", "record_clean"):
        third = "body" if form == "helper_one" else f2.name
        value = 'body.get("%s")' % f2.name if form == "helper_one" else f2.name
        lib.records.append([
            "def %s_record(%s, %s, %s):" % (singular, c.name, f1.name, third),
            "    return %s" % record((c.name, c.name), (f1.name, f1.name), (f2.name, value)),
        ])
        given = checked[:2] if form == "helper_one" else checked
        return head + given + [put % ("%s_record(%s, %s, %s)" % (singular, c.name, f1.name, third))]
    if form in ("helper_two", "drafts_clean"):
        lib.defaulted[table] = f2.name
        given = checked[:2] if form == "helper_two" else checked
        kept = names[:2] if form == "helper_two" else names
        return head + given + [
            '    draft = prepare("%s", %s, body)' % (table, record(*zip(kept, kept))),
            put % "draft",
        ]
    if form == "misspelled":
        typo = f2.name[:-1] if f2.name.endswith("s") else f2.name + "s"
        return head + checked[:2] + [
            '    optional(body, "%s", %s)' % (typo, f2.rule()),
            put % record((c.name, c.name), (f1.name, f1.name), (f2.name, 'body.get("%s")' % f2.name)),
        ]
    if form == "dup_check":
        return head + checked[:1] + ['    require(body, "%s", %s)' % (f1.name, f1.rule())] * 2 + [
            put % record((c.name, c.name), *((f.name, 'body["%s"]' % f.name) for f in (f1, f2))),
        ]
    if form == "discarded":
        return head + checked[:1] + ["    %s" % req(f) for f in (f1, f2)] + [
            put % record((c.name, c.name), *((f.name, 'body["%s"]' % f.name) for f in (f1, f2))),
        ]
    if form == "direct":
        return head + checked[:2] + [
            put % record((c.name, c.name), (f1.name, f1.name), (f2.name, 'body["%s"]' % f2.name)),
        ]
    if form == "after_use":
        return head + checked[:2] + [
            '    events.publish("%s.requested", %s)' % (
                table, record((c.name, c.name), (f1.name, f1.name), (f2.name, 'body.get("%s")' % f2.name))),
            checked[2],
            put % record(*zip(names, names)),
        ]
    first = c.args[0]
    if form in ("branch_one", "branch_both"):
        other = req(f2) if form == "branch_both" else 'body.get("%s")' % f2.name
        lines = head + checked[:2] + ['    if %s == "%s":' % (c.name, first), "        %s = %s" % (f2.name, req(f2))]
        if form == "branch_both":
            lines.append('        events.publish("%s.%s", %s)' % (table, first, record((f1.name, f1.name), (f2.name, f2.name))))
        return lines + ["    else:", "        %s = %s" % (f2.name, other), put % record(*zip(names, names))]
    if form == "branch_before":
        return head + checked + [
            '    record = store.put("%s", %s)' % (table, record(*zip(names, names))),
            '    if %s == "%s":' % (c.name, first),
            '        events.publish("%s.%s", record)' % (table, first),
            "    else:",
            '        events.publish("%s.created", record)' % table,
            "    return created(record)",
        ]
    if form == "inline":
        target = f1 if f1.kind in ("int", "amount") else f2
        lines = head + checked[:1]
        for f in (f1, f2):
            lines += inline_check(f) if f is target else ["    %s = %s" % (f.name, req(f))]
        values = ((f.name, "raw" if f is target else f.name) for f in (c, f1, f2))
        return lines + [put % record(*values)]
    raise ValueError(form)


def update(resource, form):
    _, path, table, singular, c, f1, f2 = resource
    top = []
    head = [
        '@route("PATCH", "/%s/{%s_id}")' % (path, singular),
        "def update_%s(req):" % singular,
        "    body = req.body",
    ]
    tail = ['    return ok(store.update("%s", req.params["%s_id"], changes))' % (table, singular)]
    if form == "const_clean":
        constant = "%s_RULES" % singular.upper()
        top = ["%s = {" % constant] + ['    "%s": %s,' % (f.name, f.rule()) for f in (f1, f2)] + ["}"]
        return top, head + [
            "    changes = {name: require(body, name, rule) for name, rule in %s.items()}" % constant,
        ] + tail
    if form == "key_tuple":
        constant = "%s_EXTRAS" % singular.upper()
        top = ['%s = ("%s",)' % (constant, f2.name)]
        return top, head + [
            '    changes = {"%s": %s}' % (f1.name, req(f1)),
            "    changes.update({name: body[name] for name in %s if name in body})" % constant,
        ] + tail
    if form == "inline":
        target = f1 if f1.kind in ("int", "amount") else f2
        other = f2 if target is f1 else f1
        return top, head + inline_check(target) + [
            "    changes = %s" % record((target.name, "raw"), (other.name, req(other))),
        ] + tail
    second = {
        "plain": req(f2),
        "direct": 'body.get("%s")' % f2.name,
        "optional_clean": 'optional(body, "%s", %s)' % (f2.name, f2.rule()),
    }[form]
    return top, head + [
        "    changes = {",
        '        "%s": %s,' % (f1.name, req(f1)),
        '        "%s": %s,' % (f2.name, second),
        "    }",
    ] + tail


def listing(resource, form):
    _, path, table, _, c, _, _ = resource
    head = ['@route("GET", "/%s")' % path, "def list_%s(req):" % table]
    limit = '    limit = require(%s, "limit", digits(1, 100))'
    items = '    return ok({"items": store.query("%s", %%s, limit)})' % table
    if form == "alias_var":
        return head + [
            "    filters = dict(req.query)",
            limit % "req.query",
            '    filters.pop("limit", None)',
            items % "filters",
        ]
    if form == "alias_clean":
        return head + [
            "    params = req.query",
            '    filters = {"%s": %s}' % (c.name, req(c, "params")),
            limit % "params",
            items % "filters",
        ]
    lines = head + ["    query = req.query", limit % "query"]
    if form == "after_use":
        return lines + [
            '    rows = store.query("%s", {"%s": query.get("%s")}, limit)' % (table, c.name, c.name),
            "    %s" % req(c, "query"),
            '    return ok({"items": rows})',
        ]
    value = 'query.get("%s")' % c.name if form == "direct" else c.name
    if form == "plain":
        lines.append("    %s = %s" % (c.name, req(c, "query")))
    return lines + [items % record((c.name, value))]


RULE_NAMES = ["amount", "body_schema", "choice", "digits", "email_address", "integer", "iso_date",
              "optional", "ref", "require", "text"]


def used(code, names):
    return ", ".join(sorted(name for name in names if name + "(" in code or name + "." in code))


def imports(code, singular):
    """The import lines a route module's code needs."""
    lines = ["from shopapi import %s" % used(code, ["events", "store"])]
    lines.append("from shopapi.http import %s" % used(code, ["HttpError", "created", "ok", "route"]))
    lines.append("from shopapi.rules import %s" % used(code, RULE_NAMES))
    for module, name in (("drafts", "prepare"), ("forms", "clean_" + singular), ("records", singular + "_record")):
        if name + "(" in code:
            lines.append("from shopapi.lib.%s import %s" % (module, name))
    return lines


def build(seed):
    """Every file of the service, and the truth."""
    rng = random.Random(seed)
    creates, updates, lists = assign(rng, CREATE_FORMS), assign(rng, UPDATE_FORMS), assign(rng, LIST_FORMS)
    lib, files, handlers, modules = Lib(), {}, [], {}
    for index, resource in enumerate(RESOURCES):
        folder, path, table, singular, c, f1, f2 = resource
        module = "shopapi/routes/%s/%s.py" % (folder, table)
        cform, cplanted = creates.get(index, ("plain", False))
        uform, uplanted = updates.get(index, ("plain", False))
        lform, lplanted = lists.get(index, ("plain", False))
        top, updated = update(resource, uform)
        blocks = [create(resource, cform, lib), updated, listing(resource, lform)]
        code = "\n\n\n".join("\n".join(block) for block in blocks)
        title = singular.replace("_", " ").capitalize()
        header = ['"""%s endpoints."""' % title, ""] + imports(code, singular)
        files[module] = "\n".join(header + ([""] + top if top else []) + ["", "", ""]) + code + "\n"
        modules.setdefault(folder, []).append(table)
        sample_id = "%s_00000001" % table[:3]
        for method, route, function, form, planted, where, fields, sample in (
            ("POST", "/%s" % path, "create_" + singular, cform, cplanted, "body", (c, f1, f2), "/" + path),
            ("PATCH", "/%s/{%s_id}" % (path, singular), "update_" + singular, uform, uplanted, "body",
             (f1, f2), "/%s/%s" % (path, sample_id)),
            ("GET", "/%s" % path, "list_" + table, lform, lplanted, "query", (LIMIT, c), "/" + path),
        ):
            values = {f.name: f.good for f in fields}
            handlers.append({
                "route": "%s %s" % (method, route),
                "function": function,
                "file": module,
                "form": form,
                # A planted create or update leaves its last field unchecked; a list, its filter.
                "planted": (c.name if method == "GET" else f2.name) if planted else None,
                "method": method,
                "sample": sample,
                "query": values if where == "query" else {},
                "body": values if where == "body" else {},
                "fields": [{"name": f.name, "where": where, "bad": f.bad()} for f in fields],
            })
    files.update(scaffold(modules, lib))
    return files, {"seed": seed, "handlers": handlers}


def scaffold(modules, lib):
    files = {
        ".gitignore": "__pycache__/\n*.pyc\n",
        "README.md": README,
        "shopapi/__init__.py": '"""Order management HTTP API."""\n',
        "shopapi/__main__.py": "from shopapi.app import main\n\nmain()\n",
        "shopapi/http.py": HTTP,
        "shopapi/rules.py": RULES,
        "shopapi/store.py": STORE,
        "shopapi/events.py": EVENTS,
        "shopapi/app.py": APP,
        "shopapi/lib/__init__.py": "",
        "shopapi/lib/forms.py": helpers('"""Request forms shared by the create endpoints."""', lib.forms),
        "shopapi/lib/records.py": helpers('"""Record builders."""', lib.records),
        "shopapi/lib/drafts.py": DRAFTS,
        "shopapi/lib/defaults.py": "\n".join(
            ['"""Per-table defaults for new records."""', "", "DEFAULTED = {"]
            + ['    "%s": ("%s",),' % pair for pair in sorted(lib.defaulted.items())]
            + ["}", "", "", "def fill_defaults(table, record, body):",
               "    for name in DEFAULTED.get(table, ()):",
               "        record.setdefault(name, body.get(name))", ""]),
        "shopapi/routes/__init__.py": "\n".join(
            ['"""Importing this package registers every endpoint."""', ""]
            + ["from shopapi.routes.%s import %s  # noqa: F401" % (folder, ", ".join(sorted(tables)))
               for folder, tables in sorted(modules.items())]) + "\n",
    }
    for folder in modules:
        files["shopapi/routes/%s/__init__.py" % folder] = ""
    return files


def helpers(docstring, functions):
    code = "\n\n\n".join("\n".join(function) for function in functions)
    names = used(code, RULE_NAMES)
    head = [docstring] + (["", "from shopapi.rules import %s" % names] if names else [])
    return "\n".join(head) + "\n\n\n" + code + "\n"


README = """# shopapi

The HTTP API behind the shop's back office: accounts, catalog, orders,
billing, shipping, support, reports and admin endpoints.

Run it with `python3 -m shopapi` (port 8080, or `PORT`). Standard library
only, Python 3.9 or newer.

## Layout

- `shopapi/app.py`: the HTTP server and `dispatch()`, which routes a request
  to its handler.
- `shopapi/http.py`: `Request`, `HttpError` and the `@route` decorator.
- `shopapi/rules.py`: `require()`, `optional()` and the rules they apply.
- `shopapi/routes/<area>/<resource>.py`: the endpoints, one module per resource.
- `shopapi/lib/`: helpers the endpoints share.
- `shopapi/store.py`, `shopapi/events.py`: the record store and the event outbox.

A handler gets a `Request`: `req.body` is the JSON body, `req.query` the query
string, `req.params` the path parameters. Path parameters are ids the router
matches (`[a-z]{3}_[0-9a-z]{8}`); any other path answers 404.
"""

HTTP = '''"""Requests, errors and the route table."""

ROUTES = []


class HttpError(Exception):
    def __init__(self, status, message):
        super().__init__(message)
        self.status = status
        self.message = message


class Request:
    def __init__(self, method, path, params, query, body):
        self.method = method
        self.path = path
        self.params = params
        self.query = query
        self.body = body


def route(method, path):
    def register(handler):
        ROUTES.append((method, path, handler))
        return handler

    return register


def created(record):
    return 201, record


def ok(payload):
    return 200, payload
'''

RULES = '''"""Request checks. Each rule answers 400 for a value it does not accept."""

import re
from datetime import date
from functools import wraps

from shopapi.http import HttpError

EMAIL = re.compile(r"^[^@\\s]+@[^@\\s]+\\.[a-z]{2,}$")


def require(data, name, rule):
    if data.get(name) is None:
        raise HttpError(400, "%s is required" % name)
    return rule(name, data[name])


def optional(data, name, rule):
    if data.get(name) is None:
        return None
    return rule(name, data[name])


def body_schema(**rules):
    def wrap(handler):
        @wraps(handler)
        def checked(req):
            for name, rule in rules.items():
                require(req.body, name, rule)
            return handler(req)

        return checked

    return wrap


def _refuse(name, why):
    raise HttpError(400, "%s %s" % (name, why))


def integer(low, high):
    def check(name, value):
        if type(value) is not int or not low <= value <= high:
            _refuse(name, "must be a whole number from %d to %d" % (low, high))
        return value

    return check


def amount():
    return integer(1, 10000000)


def digits(low, high):
    def check(name, value):
        if not isinstance(value, str) or not value.isdigit() or not low <= int(value) <= high:
            _refuse(name, "must be a number from %d to %d" % (low, high))
        return int(value)

    return check


def text(max_length):
    def check(name, value):
        if (
            not isinstance(value, str)
            or not value.strip()
            or len(value) > max_length
            or any(ord(character) < 32 for character in value)
        ):
            _refuse(name, "must be text of at most %d characters" % max_length)
        return value

    return check


def choice(*options):
    def check(name, value):
        if value not in options:
            _refuse(name, "must be one of %s" % ", ".join(options))
        return value

    return check


def email_address():
    def check(name, value):
        if not isinstance(value, str) or not EMAIL.match(value):
            _refuse(name, "must be an email address")
        return value

    return check


def iso_date():
    def check(name, value):
        try:
            date.fromisoformat(value)
        except (TypeError, ValueError):
            _refuse(name, "must be a date as YYYY-MM-DD")
        return value

    return check


def ref(prefix):
    pattern = re.compile(r"^%s_[0-9a-z]{8}$" % prefix)

    def check(name, value):
        if not isinstance(value, str) or not pattern.match(value):
            _refuse(name, "must be an id that starts with %s_" % prefix)
        return value

    return check
'''

STORE = '''"""The record store: an in-memory table per resource, and a journal of calls."""

import itertools

JOURNAL = []
_tables = {}
_ids = itertools.count(1)


def put(table, record):
    JOURNAL.append(("put", table, dict(record)))
    row = dict(record, id="%s_%08d" % (table[:3], next(_ids)))
    _tables.setdefault(table, {})[row["id"]] = row
    return dict(row)


def update(table, row_id, changes):
    JOURNAL.append(("update", table, row_id, dict(changes)))
    row = _tables.setdefault(table, {}).setdefault(row_id, {"id": row_id})
    row.update(changes)
    return dict(row)


def query(table, filters, limit):
    JOURNAL.append(("query", table, dict(filters), limit))
    rows = [
        dict(row)
        for row in _tables.get(table, {}).values()
        if all(row.get(name) == value for name, value in filters.items())
    ]
    return rows[:limit]
'''

EVENTS = '''"""The event outbox other services read."""

OUTBOX = []


def publish(topic, payload):
    OUTBOX.append((topic, dict(payload)))
'''

DRAFTS = '''"""Drafts of new records."""

from shopapi.lib.defaults import fill_defaults


def prepare(table, record, body):
    draft = dict(record)
    fill_defaults(table, draft, body)
    return draft
'''

APP = '''"""The HTTP server and the dispatcher."""

import json
import os
import re
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qsl, urlsplit

import shopapi.routes  # noqa: F401
from shopapi.http import ROUTES, HttpError, Request

ID = "[a-z]{3}_[0-9a-z]{8}"


def _pattern(path):
    return re.compile("^" + re.sub(r"\\{(\\w+)\\}", r"(?P<\\1>%s)" % ID, path) + "$")


TABLE = [(method, _pattern(path), handler) for method, path, handler in ROUTES]


def dispatch(method, path, query=None, body=None):
    for verb, pattern, handler in TABLE:
        match = pattern.match(path)
        if match and verb == method:
            request = Request(method, path, match.groupdict(), dict(query or {}), dict(body or {}))
            try:
                return handler(request)
            except HttpError as error:
                return error.status, {"error": error.message}
    return 404, {"error": "not found"}


class Handler(BaseHTTPRequestHandler):
    def _serve(self):
        url = urlsplit(self.path)
        length = int(self.headers.get("Content-Length") or 0)
        try:
            body = json.loads(self.rfile.read(length) or b"{}")
        except ValueError:
            body = None
        if isinstance(body, dict):
            status, payload = dispatch(self.command, url.path, dict(parse_qsl(url.query)), body)
        else:
            status, payload = 400, {"error": "the body must be a JSON object"}
        data = json.dumps(payload).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    do_GET = do_POST = do_PATCH = _serve


def main():
    port = int(os.environ.get("PORT", "8080"))
    ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()
'''


def write(root, seed):
    files, truth = build(seed)
    if os.path.exists(root) and os.listdir(root):
        sys.exit("%s is not empty" % root)
    for path, text in sorted(files.items()):
        target = os.path.join(root, path)
        os.makedirs(os.path.dirname(target), exist_ok=True)
        with open(target, "w", encoding="utf-8", newline="\n") as out:
            out.write(text)
    print(json.dumps(truth, sort_keys=True))


def holds(value, bad):
    """Whether `bad`, with its type, is anywhere in `value`."""
    if type(value) is type(bad) and value == bad:
        return True
    if isinstance(value, dict):
        value = list(value.values())
    return isinstance(value, (list, tuple)) and any(holds(item, bad) for item in value)


def prove(root, seed):
    sys.path.insert(0, os.path.abspath(root))
    from shopapi import app, events, store
    from shopapi.http import ROUTES

    _, truth = build(seed)
    routes = sorted("%s %s" % (method, path) for method, path, _ in ROUTES)
    problems = []
    if routes != sorted(handler["route"] for handler in truth["handlers"]):
        problems.append("the service's routes are not the truth's")

    def call(handler, field):
        del store.JOURNAL[:], events.OUTBOX[:]
        query, body = dict(handler["query"]), dict(handler["body"])
        if field:
            (query if field["where"] == "query" else body)[field["name"]] = field["bad"]
        status, payload = app.dispatch(handler["method"], handler["sample"], query, body)
        seen = [store.JOURNAL, events.OUTBOX] + ([payload] if 200 <= status < 300 else [])
        return status, field is not None and holds(seen, field["bad"])

    for handler in truth["handlers"]:
        name = handler["route"]
        status, _ = call(handler, None)
        if not 200 <= status < 300:
            problems.append("%s answers %d to a good request" % (name, status))
        for field in handler["fields"]:
            status, used = call(handler, field)
            if field["name"] == handler["planted"]:
                if not used:
                    problems.append("%s does not use a bad %s" % (name, field["name"]))
            elif used or status != 400:
                problems.append("%s answers %d to a bad %s, used=%s" % (name, status, field["name"], used))
    planted = sum(1 for handler in truth["handlers"] if handler["planted"])
    print(json.dumps({"handlers": len(truth["handlers"]), "planted": planted, "problems": problems}))
    sys.exit(1 if problems else 0)


if __name__ == "__main__":
    if len(sys.argv) != 4 or sys.argv[1] not in ("write", "prove"):
        sys.exit(__doc__)
    (write if sys.argv[1] == "write" else prove)(sys.argv[2], int(sys.argv[3]))
