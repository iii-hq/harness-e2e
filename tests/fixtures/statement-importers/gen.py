#!/usr/bin/env python3
"""Generate the statement_importers workspace and its hidden acceptance exports.

Usage:
    python3 gen.py --seed S --banks N --out DIR [--hidden DIR | --hidden -]

--out DIR receives the workspace: README.md, CONTRACT.md, importers/__init__.py (BANKS and
load), importers/common.py (StatementError, Transaction), importers/<bank>.py (stubs),
formats/<bank>.md, samples/<bank>/statement.<ext> with statement.json, and
tests/test_samples.py. That is 4 * N + 5 files.

--hidden DIR receives <bank>/<case>.<ext> and cases.json:
    {"banks": [...], "seed": S, "cases": [{"bank", "name", "trait", "file",
     "expected": [transactions] or null, "error_line": int or null}]}
Per bank: "main" (trait "core"), one case per trait the format document states and the sample
does not show (trait and name: preamble, footer, continuation, ref_pattern, year_pivot), and
one invalid export (trait "invalid", name "invalid_<rule>").

<ext> is csv (comma or semicolon), tsv (tab) or txt (vertical bar). Folders may exist; files are
overwritten and nothing is deleted. Prints one JSON line on stdout: {"banks": [module names in
BANKS order], "files": int, and with --hidden DIR "hidden_files": int, "hidden_cases": int}.
--hidden - writes no hidden file: the line also holds "seed", "hidden_cases" and "cases" as in
cases.json, each case with "data", its export in base64. That line is what the grader pipes to
`probe.py ROOT - BANK`, so the answers are never on a disk the importer under test can read;
the grader runs this file from a folder it deletes, or with `python3 -c`, before probing.
Exits 2 on bad arguments. N is 8 to 24. The output depends
only on (seed, N): own SplitMix64, integer money, sorted writes, "\\n" newlines, no clock.
Every export is rendered from canonical transactions, so its expected result needs no reader.
Standard library only, Python 3.9+. Embedded in the runner with include_str!: keep it one file.
reference.py imports this module for bank_configs, bank_sentences and the trait lists.
"""

import argparse
import base64
import datetime
import json
import sys
from pathlib import Path

MASK = (1 << 64) - 1


def _mix(z):
    z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & MASK
    z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & MASK
    return z ^ (z >> 31)


class Rng:
    """SplitMix64 seeded from a tuple of ints: the same stream on every Python."""

    def __init__(self, *keys):
        state = 0x5EED
        for key in keys:
            state = _mix((state ^ (key & MASK)) + 0x9E3779B97F4A7C15 & MASK)
        self.state = state

    def next(self):
        self.state = (self.state + 0x9E3779B97F4A7C15) & MASK
        return _mix(self.state)

    def below(self, n):
        return self.next() % n

    def pick(self, seq):
        return seq[self.below(len(seq))]

    def shuffled(self, seq):
        seq = list(seq)
        for k in range(len(seq) - 1, 0, -1):
            j = self.below(k + 1)
            seq[k], seq[j] = seq[j], seq[k]
        return seq


# ---------------------------------------------------------------- trait catalogue

LANGS = {
    "en": dict(language="English", date="Date", booking="Booking date", value="Value date",
               desc="Description", payee="Payee", memo="Memo", amount="Amount", debit="Debit",
               credit="Credit", indicator="Type", currency="Currency", balance="Balance",
               reference="Reference", footer="Total", title="Account statement",
               pre=["Account", "Account holder", "Statement period", "Sort code"],
               codes=["GBP", "USD", "EUR"],
               banks=[("Harbor Trust", "harbor"), ("Kestrel Savings Bank", "kestrel"),
                      ("Millbrook Bank", "millbrook"), ("Ashford Mutual", "ashford"),
                      ("Thornbury Bank", "thornbury"), ("Wexley Savings", "wexley")]),
    "de": dict(language="German", date="Buchungstag", booking="Buchungstag", value="Valuta",
               desc="Verwendungszweck", payee="Empfänger", memo="Verwendungszweck",
               amount="Betrag", debit="Soll", credit="Haben", indicator="Kennzeichen",
               currency="Währung", balance="Saldo", reference="Referenz", footer="Summe",
               title="Kontoauszug", pre=["Konto", "Kontoinhaber", "Zeitraum", "BLZ"],
               codes=["EUR", "CHF", "USD"],
               banks=[("Lindenau Sparkasse", "lindenau"), ("Bankhaus Erlental", "erlental"),
                      ("Bankhaus Grünwald", "gruenwald"), ("Sparkasse Hohenfels", "hohenfels"),
                      ("Moosbacher Bank", "moosbach"), ("Bank Altenried", "altenried")]),
    "pt": dict(language="Portuguese", date="Data", booking="Data lançamento",
               value="Data valor", desc="Descrição", payee="Favorecido", memo="Histórico",
               amount="Valor", debit="Débito", credit="Crédito", indicator="Tipo",
               currency="Moeda", balance="Saldo", reference="Referência", footer="Total",
               title="Extrato de conta", pre=["Conta", "Titular", "Período", "Agência"],
               codes=["BRL", "EUR", "USD"],
               banks=[("Banco Serra Azul", "serra_azul"), ("Caixa Vale Verde", "vale_verde"),
                      ("Banco Pedra Alta", "pedra_alta"), ("Caixa Mar Aberto", "mar_aberto"),
                      ("Banco Campo Belo", "campo_belo"), ("Banco Lagoa Funda", "lagoa_funda")]),
    "fr": dict(language="French", date="Date", booking="Date d'opération",
               value="Date de valeur", desc="Libellé", payee="Tiers", memo="Libellé",
               amount="Montant", debit="Débit", credit="Crédit", indicator="Sens",
               currency="Devise", balance="Solde", reference="Référence", footer="Total",
               title="Relevé de compte", pre=["Compte", "Titulaire", "Période", "Agence"],
               codes=["EUR", "CHF", "USD"],
               banks=[("Crédit Valmont", "valmont"), ("Banque Rochefort", "rochefort"),
                      ("Caisse Beaulieu", "beaulieu"), ("Banque Saint-Aubin", "saint_aubin"),
                      ("Crédit Montclair", "montclair"), ("Banque Ormesson", "ormesson")]),
    "es": dict(language="Spanish", date="Fecha", booking="Fecha operación",
               value="Fecha valor", desc="Concepto", payee="Beneficiario", memo="Concepto",
               amount="Importe", debit="Cargo", credit="Abono", indicator="Tipo",
               currency="Moneda", balance="Saldo", reference="Referencia", footer="Total",
               title="Extracto de cuenta", pre=["Cuenta", "Titular", "Periodo", "Oficina"],
               codes=["EUR", "MXN", "USD"],
               banks=[("Caja Robledal", "robledal"), ("Banco Almendral", "almendral"),
                      ("Caja Valdemora", "valdemora"), ("Banco Sierra Lumbre", "sierra_lumbre"),
                      ("Caja Torreblanca", "torreblanca"), ("Banco Olmeda", "olmeda")]),
}
LANG_ORDER = ["en", "de", "pt", "fr", "es"]
ENCODINGS = ["utf8", "utf8bom", "cp1252"]
SEPARATORS = [",", ";", "\t", "|"]
DATES = ["dmy_dot", "mdy_slash", "iso", "dmy2", "dmon", "compact"]
LAYOUTS = ["signed", "debit_credit", "dc", "sh", "trailing", "parens"]
DECIMALS = [".", ","]
GROUPS = ["none", "mark", "space", "apostrophe"]
# Traits a document states and the sample never shows: each gets its own hidden export.
HIDDEN_PAIRS = [("preamble", "footer"), ("preamble", "continuation"), ("preamble", "ref_pattern"),
                ("footer", "continuation"), ("footer", "ref_pattern"),
                ("continuation", "ref_pattern")]
# Traits the sample shows; at most one per bank.
SHOWN = ["currency_column", "currency_preamble", "cc_sign", "balance", "reference_column",
         "desc2", "two_dates", "none"]
INDICATORS = {"dc": ("D", "C"), "sh": ("S", "H")}
MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]
EXT = {",": "csv", ";": "csv", "\t": "tsv", "|": "txt"}

TEXT_OUT = ["Grocery market", "Monthly rent", "Electricity bill", "Mobile phone plan",
            "Coffee shop", "Bookstore", "Train ticket", "Insurance premium", "Gym membership",
            "Pharmacy", "Restaurant dinner", "Online order", "Hardware store", "Account fee",
            "Water utility", "Parking garage", "Cinema tickets", "Bakery", "Fuel station",
            "Dentist invoice"]
TEXT_IN = ["Salary payment", "Interest credit", "Transfer from savings", "Refund online order",
           "Client payment", "Cashback", "Dividend", "Cash deposit"]
LATIN_TEXT = ["Café Lumière", "Bäckerei Müller", "Farmácia São João", "Señora Núñez alquiler",
              "Brasserie Côté Cour", "Größe & Söhne", "Açougue Boa Vista", "Librería Peñalara",
              "Bœuf Bistro", "Kiosk Österreich", "Crème Glacée Été", "Ticket 12 €"]
PAYEES = ["City Power", "Harper Estates", "Nordic Mobile", "Green Grocer", "Fitness Club",
          "Tax Office", "Bright Insurance", "Metro Transit"]
LATIN_PAYEES = ["Café Lumière", "Maria Conceição", "Müller GmbH", "Jérôme Façade", "Peña Hnos"]
MEMOS = ["Invoice 2024-118", "Order 55120", "Monthly fee", "Contract 7781", "Card payment",
         "Transfer", "Quarterly bill", "Instalment 3 of 12"]
CONTINUATIONS = ["order 44718", "customer no. 99812", "invoice March", "card 4471 contactless",
                 "mandate MX-2211", "via online banking", "second instalment", "terminal 0042"]


# ---------------------------------------------------------------- bank configuration

def _compatible(shown, hidden, layout):
    if shown == "currency_preamble":
        return "preamble" not in hidden
    if shown == "cc_sign":
        return layout in ("signed", "trailing", "parens")
    if shown == "reference_column":
        return "ref_pattern" not in hidden
    if shown == "desc2":
        return "continuation" not in hidden
    return True


def bank_configs(seed, n):
    """The banks, each a dict of JSON values. Core traits and document-only pairs rotate; each
    shown trait of the rotation goes to its own bank, or the next free bank it fits."""
    rng = Rng(seed, 0)
    off = [rng.below(60) for _ in range(12)]
    pools = {lang: Rng(seed, 1, k).shuffled(LANGS[lang]["banks"])
             for k, lang in enumerate(LANG_ORDER)}
    banks = []
    seen = {}
    for i in range(n):
        block = i // 6
        lang = LANG_ORDER[(i + off[2]) % 5]
        name, module = pools[lang][sum(b["lang"] == lang for b in banks)]
        layout = LAYOUTS[(i + block + off[4]) % 6]
        # Layout-specific rule breaks come first for their layouts, so each appears at N=16.
        rules = {"debit_credit": ["both", "neither"], "dc": ["indicator"],
                 "sh": ["indicator"]}.get(layout, []) + ["field_count", "date", "amount"]
        seen[layout] = seen.get(layout, -1) + 1
        codes = LANGS[lang]["codes"]
        banks.append(dict(
            index=i, module=module, name=name, lang=lang,
            encoding=ENCODINGS[(i + off[0]) % 3], sep=SEPARATORS[(i + off[1]) % 4],
            date=DATES[(i + off[3]) % 6], layout=layout, decimal=DECIMALS[(i + off[5]) % 2],
            group=GROUPS[(i // 2 + off[6]) % 4],
            hidden=list(HIDDEN_PAIRS[(i + 2 * block + off[7]) % 6]), shown=None,
            invalid=rules[seen[layout] % len(rules)] if len(rules) > 3 else rules[
                (i + 2 * block + off[10]) % 3],
            currency=codes[(i // 5) % 2], codes=codes, booking_first=True,
        ))
    wanted = [(k, SHOWN[(k + off[9]) % len(SHOWN)]) for k in range(n)]
    wanted.sort(key=lambda item: item[1] in ("currency_column", "balance", "two_dates", "none"))
    for k, trait in wanted:  # constrained traits first; the rest fit any bank
        for j in range(n):
            bank = banks[(k + j) % n]
            if bank["shown"] is None and _compatible(trait, bank["hidden"], bank["layout"]):
                bank["shown"] = trait
                break
    two_dates_seen = 0
    for bank in banks:
        bank["shown"] = bank["shown"] or "none"
        if bank["shown"] == "two_dates":
            bank["booking_first"] = two_dates_seen % 2 == 1
            two_dates_seen += 1
        L = LANGS[bank["lang"]]
        bank["cc_sign"] = bank["shown"] == "cc_sign"
        bank["ext"] = EXT[bank["sep"]]
        bank["doc_only"] = bank["hidden"] + (["year_pivot"] if bank["date"] == "dmy2" else [])
        bank["preamble"] = "preamble" in bank["hidden"] or bank["shown"] == "currency_preamble"
        bank["columns"] = _columns(bank)
        bank["names"] = [_column_name(bank, key) for key in bank["columns"]]
        bank["footer_word"] = L["footer"]
        bank["currency_key"] = L["currency"]
    return banks


def _columns(bank):
    cols = ["date"]
    if bank["shown"] == "two_dates":
        cols = ["date", "value"] if bank["booking_first"] else ["value", "date"]
    cols += ["payee", "memo"] if bank["shown"] == "desc2" else ["desc"]
    cols += {"debit_credit": ["debit", "credit"], "dc": ["amount", "indicator"],
             "sh": ["amount", "indicator"]}.get(bank["layout"], ["amount"])
    for key, trait in (("currency", "currency_column"), ("reference", "reference_column"),
                       ("balance", "balance")):
        if bank["shown"] == trait:
            cols.append(key)
    return cols


def _column_name(bank, key):
    L = LANGS[bank["lang"]]
    if key == "date":
        return L["booking"] if bank["shown"] == "two_dates" else L["date"]
    return L[key]


# ---------------------------------------------------------------- number and date text

def group_mark(bank):
    return {"none": "", "mark": "," if bank["decimal"] == "." else ".", "space": " ",
            "apostrophe": "'"}[bank["group"]]


def number_text(bank, cents, grouped):
    whole, frac = divmod(cents, 100)
    digits = str(whole)
    if grouped and group_mark(bank) and whole >= 1000:
        head = len(digits) % 3 or 3
        parts = [digits[:head]] + [digits[k:k + 3] for k in range(head, len(digits), 3)]
        digits = group_mark(bank).join(parts)
    return digits + bank["decimal"] + "%02d" % frac


def signed_text(bank, cents, grouped):
    return ("-" if cents < 0 else "") + number_text(bank, abs(cents), grouped)


def date_text(bank, ymd, case="title"):
    y, m, d = ymd
    fmt = bank["date"]
    if fmt == "dmy_dot":
        return "%02d.%02d.%04d" % (d, m, y)
    if fmt == "mdy_slash":
        return "%02d/%02d/%04d" % (m, d, y)
    if fmt == "iso":
        return "%04d-%02d-%02d" % (y, m, d)
    if fmt == "dmy2":
        return "%02d/%02d/%02d" % (d, m, y % 100)
    if fmt == "dmon":
        mon = MONTHS[m - 1]
        mon = {"title": mon, "upper": mon.upper(), "lower": mon.lower()}[case]
        return "%02d-%s-%04d" % (d, mon, y)
    return "%04d%02d%02d" % (y, m, d)


def amount_fields(bank, cents, grouped):
    text = number_text(bank, abs(cents), grouped)
    out = cents < 0
    layout = bank["layout"]
    if layout == "debit_credit":
        return {"debit": text if out else "", "credit": "" if out else text}
    if layout in INDICATORS:
        return {"amount": text, "indicator": INDICATORS[layout][0 if out else 1]}
    if out == bank["cc_sign"]:  # the unmarked side
        return {"amount": text}
    return {"amount": {"signed": "-" + text, "trailing": text + "-",
                       "parens": "(" + text + ")"}[layout]}


def quote(field, sep):
    if sep in field or '"' in field:
        return '"' + field.replace('"', '""') + '"'
    return field


def join(fields, sep, raw=()):
    return sep.join(f if k in raw else quote(f, sep) for k, f in enumerate(fields))


# ---------------------------------------------------------------- canonical transactions

def _ref_token(rng):
    letters = "ABCDEFGHJKLMNPRSTUVWXYZ"
    head = rng.pick(letters) + rng.pick(letters + "0123456789")
    body = "%0*d" % (4 + rng.below(3), rng.below(10 ** 6))
    return head + ("-" if rng.below(2) else "") + body


def make_rows(rng, bank, kind):
    """Canonical transactions of one export. kind: sample, main, pivot, invalid or a trait."""
    count = {"sample": 6, "main": 10 + rng.below(5), "pivot": 6}.get(kind, 6 + rng.below(2))
    if kind == "pivot":
        years = [1970, 1971 + rng.below(28), 1999, 2000, 2001 + rng.below(40), 2069]
        dates = sorted(datetime.date(y, 1, 1) + datetime.timedelta(days=rng.below(365))
                       for y in years)
    else:
        day = datetime.date(2023, 1, 2) + datetime.timedelta(days=rng.below(900))
        dates = []
        for _ in range(count):
            dates.append(day)
            day += datetime.timedelta(days=rng.below(4))
    size = ["small"] * count
    spots = rng.shuffled(range(count))
    if kind == "main":
        size[spots[0]], size[spots[1]], size[spots[2]] = "million", "grouped", "plain"
    elif kind == "sample":
        size[spots[0]] = "grouped"
    else:
        for k in spots[:1 + rng.below(2)]:
            size[k] = rng.pick(["grouped", "plain"])
    outs = rng.shuffled([k < (count * 3 + 4) // 5 for k in range(count)])
    pools = {True: rng.shuffled(TEXT_OUT), False: rng.shuffled(TEXT_IN)}
    texts = [pools[out].pop() for out in outs]
    if kind == "main":
        texts[spots[0]] = "House purchase" if outs[spots[0]] else "House sale"
    if kind != "sample":
        latin = rng.shuffled(LATIN_TEXT)
        k_latin = 3 if kind == "main" else rng.below(3)
        for k in spots[3:3 + k_latin] if kind == "main" else spots[:k_latin]:
            texts[k] = latin.pop()
    payees = [rng.pick(LATIN_PAYEES if t in LATIN_TEXT else PAYEES) for t in texts]
    memos = [rng.pick(MEMOS) for _ in range(count)]
    sep_word = "Smith" + bank["sep"] + " Jones and Co"
    if kind == "main":
        texts[spots[-1]] = sep_word
        payees[spots[-1]] = sep_word
        texts[spots[-2]] = 'Bar "Zur Post"'
        payees[spots[-2]] = 'Bar "Zur Post"'
        memos[spots[-3]] = ""
        texts[spots[-3]] = "  " + texts[spots[-3]].replace(" ", "   ") + " "
        payees[spots[-4]] = payees[spots[-4]] + "  "
    if kind == "sample":
        k = spots[-1]
        texts[k] = texts[k] + "  " if " " not in texts[k] else texts[k].replace(" ", "  ", 1)
    balance = 50000 + rng.below(300000)
    rows = []
    code_pick = bank["codes"][{"sample": 0, "main": 1}.get(kind, rng.below(3))]
    for k in range(count):
        cents = {"small": 100 + rng.below(99900), "grouped": 100000 + rng.below(4900000),
                 "plain": 100000 + rng.below(4900000),
                 "million": 100000000 + rng.below(800000000)}[size[k]]
        amount = -cents if outs[k] else cents
        balance += amount
        if bank["shown"] == "currency_column":
            currency = bank["codes"][k % 2] if kind == "sample" else rng.pick(bank["codes"])
        elif bank["shown"] == "currency_preamble":
            currency = code_pick
        else:
            currency = bank["currency"]
        ref = None
        if bank["shown"] == "reference_column" and rng.below(5) < 3:
            ref = _ref_token(rng)
        case = "title"
        if kind != "sample" and bank["date"] == "dmon":
            case = ["upper", "lower", "title"][k % 3] if kind == "main" else rng.pick(
                ["upper", "lower", "title"])
        rows.append(dict(
            date=dates[k], value=dates[k] + datetime.timedelta(days=rng.below(4) - 1),
            amount=amount, grouped=size[k] in ("grouped", "million"),
            bal_grouped=rng.below(2) == 0, balance=balance, currency=currency,
            text=texts[k], payee=payees[k], memo=memos[k], cont=[], ref=ref, month_case=case))
    if kind == "ref_pattern":
        with_ref = rng.shuffled(range(count))[:max(2, count * 3 // 5)]
        field = "memo" if bank["shown"] == "desc2" else "text"
        for k in with_ref:
            token = _ref_token(rng)
            words = rows[k][field].split(" ")
            at = rng.below(len(words) + 1)
            rows[k][field] = " ".join(words[:at] + ["REF:" + token] + words[at:])
            rows[k]["ref"] = token
    if kind == "continuation":
        for k in rng.shuffled(range(count))[:2]:
            rows[k]["cont"] = rng.shuffled(CONTINUATIONS)[:1 + rng.below(2)]
    if kind == "invalid" and "continuation" in bank["hidden"]:
        rows[1]["cont"] = [rng.pick(CONTINUATIONS)]
    return rows


def expected_row(bank, row):
    raw = row["payee"] + " " + row["memo"] if bank["shown"] == "desc2" else row["text"]
    raw = " ".join(w for w in raw.split(" ") if not w.startswith("REF:"))
    has_ref = bank["shown"] == "reference_column" or "ref_pattern" in bank["hidden"]
    return {
        "date": "%04d-%02d-%02d" % (row["date"].year, row["date"].month, row["date"].day),
        "amount_cents": row["amount"],
        "currency": row["currency"],
        "description": " ".join(" ".join([raw] + row["cont"]).split()),
        "reference": row["ref"] if has_ref else None,
        "balance_cents": row["balance"] if bank["shown"] == "balance" else None,
    }


def row_fields(bank, row):
    d = row["date"]
    v = row["value"]
    values = {
        "date": date_text(bank, (d.year, d.month, d.day), row["month_case"]),
        "value": date_text(bank, (v.year, v.month, v.day), row["month_case"]),
        "desc": row["text"], "payee": row["payee"], "memo": row["memo"],
        "currency": row["currency"], "reference": row["ref"] or "",
        "balance": signed_text(bank, row["balance"], row["bal_grouped"]),
    }
    values.update(amount_fields(bank, row["amount"], row["grouped"]))
    return [values[c] for c in bank["columns"]]


def continuation_fields(bank, text):
    key = "memo" if bank["shown"] == "desc2" else "desc"
    return [text if c == key else "" for c in bank["columns"]]


def preamble_lines(rng, bank, rows, count):
    L = LANGS[bank["lang"]]
    sep = bank["sep"]
    first, last = rows[0]["date"], rows[-1]["date"]
    values = {
        L["pre"][0]: "%02d %04d %04d %02d" % (rng.below(100), rng.below(10000),
                                              rng.below(10000), rng.below(100)),
        L["pre"][1]: rng.pick(["A. Moreau", "J. Silva", "K. Brandt", "M. Ortega", "S. Hale"]),
        L["pre"][2]: date_text(bank, (first.year, first.month, first.day)) + " - "
        + date_text(bank, (last.year, last.month, last.day)),
        L["pre"][3]: "%03d-%03d" % (rng.below(1000), rng.below(1000)),
    }
    keys = rng.shuffled(L["pre"])[:count]
    lines = [join([key, values[key]], sep) for key in keys]
    if rng.below(2):
        lines.insert(0, L["title"])
    if bank["shown"] == "currency_preamble":
        lines.insert(rng.below(len(lines) + 1), join([L["currency"], rows[0]["currency"]], sep))
    return lines


# ---------------------------------------------------------------- exports

def render(bank, rows, lines_before=(), footer=False, blanks=(), trailing_blank=False):
    """Physical lines of one export; blanks lists row indexes preceded by a blank line."""
    sep = bank["sep"]
    lines = list(lines_before) + [join(bank["names"], sep)]
    marks = []
    for k, row in enumerate(rows):
        if k in blanks:
            lines.append("")
        marks.append(len(lines))
        lines.append(join(row_fields(bank, row), sep))
        for text in row["cont"]:
            lines.append(join(continuation_fields(bank, text), sep))
    if footer:
        total = sum(row["amount"] for row in rows)
        lines.append(join([bank["footer_word"], str(len(rows)), signed_text(bank, total, False)],
                          sep))
    if trailing_blank:
        lines.append("")
    return lines, marks


def encode(bank, lines):
    text = "\n".join(lines) + "\n"
    if bank["encoding"] == "cp1252":
        return text.encode("cp1252")
    return (b"\xef\xbb\xbf" if bank["encoding"] == "utf8bom" else b"") + text.encode("utf-8")


def _bad_date(rng, bank):
    y, m, d = rng.pick([(2024, 4, 31), (2023, 2, 29), (2024, 6, 31), (2025, 9, 31),
                        (2024, 11, 31), (2025, 2, 30)])
    return date_text(bank, (y, m, d))


def _corrupt(rng, bank, fields):
    """Break one rule on a transaction line; returns (fields, unquoted field indexes)."""
    cols = bank["columns"]
    rule = bank["invalid"]
    sep = bank["sep"]
    if rule == "field_count":
        if rng.below(2):
            return fields[:-1], ()
        k = cols.index("payee" if "payee" in cols else "desc")
        fields[k] = fields[k].replace('"', "") + sep + " ltd"
        return fields, (k,)
    if rule == "date":
        fields[cols.index("date")] = _bad_date(rng, bank)
    elif rule == "amount":
        whole = str(1 + rng.below(400))
        other = "," if bank["decimal"] == "." else "."
        bad = rng.pick([whole + bank["decimal"] + str(rng.below(10)),
                        whole + other + "%02d" % rng.below(100)])
        if bank["layout"] == "debit_credit":
            k = cols.index("debit" if fields[cols.index("debit")] else "credit")
        else:
            k = cols.index("amount")
        if fields[k] != fields[k].strip("-()"):  # keep the sign mark of a marked amount
            bad = {"signed": "-" + bad, "trailing": bad + "-", "parens": "(" + bad + ")"}[
                bank["layout"]]
        fields[k] = bad
    elif rule == "both":
        fields[cols.index("debit")] = fields[cols.index("debit")] or number_text(
            bank, 100 + rng.below(9900), False)
        fields[cols.index("credit")] = fields[cols.index("credit")] or number_text(
            bank, 100 + rng.below(9900), False)
    elif rule == "neither":
        fields[cols.index("debit")] = fields[cols.index("credit")] = ""
    elif rule == "indicator":
        fields[cols.index("indicator")] = rng.pick(["X", "?", "DC" if bank["layout"] == "dc"
                                                    else "SH"])
    return fields, ()


def export_cases(seed, bank):
    """[(name, trait, bytes, expected rows or None, error line or None)] for one bank."""
    i = bank["index"]
    cases = []
    rng = Rng(seed, 2, i, 1)
    rows = make_rows(rng, bank, "main")
    pre = preamble_lines(rng, bank, rows, 1 + rng.below(3)) if bank["shown"] == \
        "currency_preamble" else []
    lines, _ = render(bank, rows, pre, blanks=(1 + rng.below(len(rows) - 1),),
                      trailing_blank=i % 2 == 1)
    cases.append(("main", "core", encode(bank, lines), [expected_row(bank, r) for r in rows], None))
    for code, trait in enumerate(bank["doc_only"], 2):
        rng = Rng(seed, 2, i, code)
        rows = make_rows(rng, bank, "pivot" if trait == "year_pivot" else trait)
        pre = []
        if bank["preamble"] and (trait == "preamble" or bank["shown"] == "currency_preamble"):
            pre = preamble_lines(rng, bank, rows, 2 + rng.below(3))
            if rng.below(2):
                pre.append("")
        lines, _ = render(bank, rows, pre, footer=trait == "footer",
                          trailing_blank=trait == "footer" and rng.below(2) == 1)
        cases.append((trait, trait, encode(bank, lines), [expected_row(bank, r) for r in rows],
                      None))
    rng = Rng(seed, 2, i, 9)
    rows = make_rows(rng, bank, "invalid")
    target = 2 + rng.below(len(rows) - 3)
    pre = preamble_lines(rng, bank, rows, 1 + rng.below(3)) if bank["preamble"] else []
    lines, marks = render(bank, rows, pre, blanks=(1 + rng.below(target),))
    fields, raw = _corrupt(rng, bank, row_fields(bank, rows[target]))
    lines[marks[target]] = join(fields, bank["sep"], raw)
    cases.append(("invalid_" + bank["invalid"], "invalid", encode(bank, lines), None,
                  marks[target] + 1))
    return cases


def sample_export(seed, bank):
    rng = Rng(seed, 3, bank["index"])
    rows = make_rows(rng, bank, "sample")
    pre = preamble_lines(rng, bank, rows, 2) if bank["shown"] == "currency_preamble" else []
    lines, _ = render(bank, rows, pre)
    return encode(bank, lines), [expected_row(bank, r) for r in rows]


# ---------------------------------------------------------------- documents

def _code(text):
    return "`" + text + "`"


def bank_sentences(bank):
    """[(trait, sentence)]: one fixed sentence per trait value, in document order."""
    n = len(bank["columns"])
    name = dict(zip(bank["columns"], bank["names"]))
    L = LANGS[bank["lang"]]
    ex = number_text(bank, 1250, False)
    big = number_text(bank, 123456789, True)
    plain = number_text(bank, 123456789, False)
    mark = {"mark": "a comma (`,`)" if bank["decimal"] == "." else "a point (`.`)",
            "space": "a space", "apostrophe": "an apostrophe (`'`)"}.get(bank["group"])
    out = []
    add = lambda trait, text: out.append((trait, text))  # noqa: E731
    add("encoding", {"utf8": "The file is encoded in UTF-8, without a byte-order mark.",
                     "utf8bom": "The file is encoded in UTF-8 and starts with a byte-order mark.",
                     "cp1252": "The file is encoded in Windows-1252 (cp1252)."}[bank["encoding"]])
    add("separator", "Fields are separated by %s." % {
        ",": "a comma (`,`)", ";": "a semicolon (`;`)", "\t": "a tab character",
        "|": "a vertical bar (`|`)"}[bank["sep"]])
    add("quoting", "A field that contains the separator or a double quote is enclosed in double "
        "quotes, and each double quote inside it is doubled, as in standard CSV.")
    first = _code(bank["names"][0])
    if "preamble" in bank["hidden"]:
        add("preamble", "An export may begin with a preamble of a few lines about the account, "
            "such as its number, its holder and the statement period. The number of preamble "
            "lines varies from export to export, and an export may have none. The header is "
            "the first line whose first field is exactly %s; every line before it is "
            "preamble." % first)
    elif bank["shown"] == "currency_preamble":
        add("currency_preamble", "Every export begins with a preamble of a few lines about "
            "the account, and their number varies from export to export. The header is the "
            "first line whose first field is exactly %s; every line before it is preamble."
            % first)
    else:
        add("header", "The first line of the file is the header.")
    add("lines", "Every line after the header is a transaction line, unless it is blank or "
        "is one of the other kinds of line this document describes.")
    if "footer" in bank["hidden"]:
        add("footer", "An export may end with a summary line after the last transaction. Its "
            "first field is %s, its second the number of transactions and its third their "
            "total, so it has three fields. The summary line is not a transaction: an importer "
            "skips it and does not check its count or its total." % _code(bank["footer_word"]))
    add("language", "The header names the columns in %s, and every transaction line has "
        "exactly %d fields, in this order:" % (L["language"], n))
    date_ex = {"dmy_dot": ("DD.MM.YYYY, with a two-digit day and month", "07.03.2024"),
               "mdy_slash": ("MM/DD/YYYY, month first, with a two-digit month and day",
                             "03/07/2024"),
               "iso": ("YYYY-MM-DD", "2024-03-07"),
               "dmy2": ("DD/MM/YY, with a two-digit day, month and year", "07/03/24"),
               "compact": ("YYYYMMDD, eight digits without separators", "20240307")}
    if bank["date"] == "dmon":
        add("date", "Dates are written as DD-Mon-YYYY, with a two-digit day and the month as "
            "its three-letter English abbreviation (Jan, Feb, Mar, Apr, May, Jun, Jul, Aug, "
            "Sep, Oct, Nov, Dec) in any letter case, as in 07-Mar-2024, 07-MAR-2024 or "
            "07-mar-2024 for 7 March 2024.")
    else:
        add("date", "Dates are written as %s, as in %s for 7 March 2024."
            % date_ex[bank["date"]])
    if bank["date"] == "dmy2":
        add("year_pivot", "A two-digit year from 00 to 69 is a year from 2000 to 2069, and "
            "one from 70 to 99 is a year from 1970 to 1999.")
    if bank["shown"] == "two_dates":
        add("two_dates", "Each transaction line has two dates in this format: %s, the booking "
            "date, and %s, the value date. The transaction's date is the booking date."
            % (_code(name["date"]), _code(name["value"])))
    add("decimal", "Amounts are written with exactly two decimals after a decimal %s, as in %s."
        % ("point (`.`)" if bank["decimal"] == "." else "comma (`,`)", ex))
    if bank["group"] == "none":
        add("grouping", "Amounts never have a thousands separator, as in %s." % plain)
    else:
        add("grouping", "An amount of one thousand or more may have the digits before the "
            "decimal %s grouped in threes with %s, as in %s, but the grouping is optional and "
            "may be left out on any amount, as in %s. Amounts under one thousand never have a "
            "grouping mark." % ("point" if bank["decimal"] == "." else "comma", mark, big,
                                plain))
    layout = bank["layout"]
    if layout == "debit_credit":
        add("layout", "Money leaving the account is written in %s and money coming in is "
            "written in %s, both without a sign. On every transaction line exactly one of the "
            "two is filled and the other is empty." % (_code(name["debit"]),
                                                       _code(name["credit"])))
    elif layout in INDICATORS:
        o, i = INDICATORS[layout]
        add("layout", "%s holds the amount without a sign, and %s gives its direction: `%s` "
            "(%s) for money leaving the account and `%s` (%s) for money coming in. No other "
            "value is allowed in %s." % (
                _code(name["amount"]), _code(name["indicator"]), o,
                "debit" if layout == "dc" else "Soll", i,
                "credit" if layout == "dc" else "Haben", _code(name["indicator"])))
    else:
        marked, how = {"signed": ("-" + ex, "with a leading minus (`-`)"),
                       "trailing": (ex + "-", "with a trailing minus (`-`)"),
                       "parens": ("(" + ex + ")", "in parentheses")}[layout]
        add("layout", "%s holds the amount, written %s on some amounts, as in %s."
            % (_code(name["amount"]), how, marked))
        mark_word = "in parentheses" if layout == "parens" else "with the minus"
        bare_word = "without parentheses" if layout == "parens" else "without the minus"
        if bank["cc_sign"]:
            add("cc_sign", "This is a credit card account, so the signs are reversed: an "
                "amount %s is a purchase or a fee, money leaving the account, and an amount %s "
                "is a payment or a refund, money coming in." % (bare_word, mark_word))
        else:
            add("direction", "An amount %s is money leaving the account, and an amount %s is "
                "money coming in." % (mark_word, bare_word))
    if bank["shown"] == "balance":
        add("balance", "%s holds the account balance after the transaction, in the same "
            "number format as the amounts, with a leading minus (`-`) when the balance is "
            "negative." % _code(name["balance"]))
    else:
        add("no_balance", "The file has no balance.")
    if bank["shown"] == "currency_column":
        add("currency_column", "%s holds the ISO 4217 code of the transaction's currency, "
            "such as %s." % (_code(name["currency"]), bank["codes"][0]))
    elif bank["shown"] == "currency_preamble":
        add("currency_preamble_line", "The preamble line whose first field is %s gives, in "
            "its second field, the ISO 4217 code of the currency of every transaction in the "
            "file." % _code(bank["currency_key"]))
    else:
        add("currency_fixed", "All amounts are in %s; the file has no currency field."
            % bank["currency"])
    if bank["shown"] == "desc2":
        add("desc2", "The description is the %s field followed by the %s field, joined "
            "with one space."
            % (_code(name["payee"]), _code(name["memo"])))
    else:
        add("description", "The description is the %s field." % _code(name["desc"]))
    if "continuation" in bank["hidden"]:
        add("continuation", "A long description may continue on the following lines. A "
            "continuation line has the same %d fields, all of them empty except %s, which "
            "holds the next part of the text; that text is added to the description of the "
            "transaction above it, after one space. A continuation line is not a transaction."
            % (n, _code(name["desc"])))
    if bank["shown"] == "reference_column":
        add("reference_column", "%s holds the bank's reference for the transaction; when it "
            "is empty, the transaction has no reference." % _code(name["reference"]))
    elif "ref_pattern" in bank["hidden"]:
        add("ref_pattern", "There is no reference column. When a transaction has a "
            "reference, its description contains `REF:` followed directly by the reference, "
            "a token of capital letters, digits and hyphens, as in `REF:K7-20931`. That token "
            "is the transaction's reference, and the description is the rest of the text, "
            "without `REF:` and the token. A description without `REF:` means the "
            "transaction has no reference.")
    else:
        add("no_reference", "Transactions have no reference.")
    rules = ["it does not have exactly %d fields" % n,
             "a date in it is not a real calendar date written as above",
             "an amount%s is not written in the number format above"
             % (" or the balance" if bank["shown"] == "balance" else "")]
    if layout == "debit_credit":
        rules.append("both %s and %s are filled, or both are empty"
                     % (_code(name["debit"]), _code(name["credit"])))
    if layout in INDICATORS:
        rules.append("%s holds anything but `%s` or `%s`"
                     % ((_code(name["indicator"]),) + INDICATORS[layout]))
    add("rejected", "A transaction line is rejected when %s, or when %s. `CONTRACT.md` says "
        "how a rejected line is reported." % (", when ".join(rules[:-1]), rules[-1]))
    return out


COLUMN_CONTENT = {
    "date": "date", "value": "value date", "desc": "description",
    "payee": "counterparty, first part of the description",
    "memo": "payment details, second part of the description",
    "debit": "money out, without a sign", "credit": "money in, without a sign",
    "currency": "currency code", "reference": "reference, may be empty",
    "balance": "balance after the transaction",
}


def format_doc(bank):
    s = dict(bank_sentences(bank))
    get = lambda *keys: " ".join(s[k] for k in keys if k in s)  # noqa: E731
    rows = []
    for k, (key, title) in enumerate(zip(bank["columns"], bank["names"]), 1):
        content = COLUMN_CONTENT.get(key)
        if key == "date" and bank["shown"] == "two_dates":
            content = "booking date"
        elif key == "amount":
            content = {"signed": "amount, may have a leading minus",
                       "trailing": "amount, may have a trailing minus",
                       "parens": "amount, may be in parentheses"}.get(
                           bank["layout"], "amount, without a sign")
        elif key == "indicator":
            content = "direction: `%s` or `%s`" % INDICATORS[bank["layout"]]
        rows.append("| %d | `%s` | %s |" % (k, title, content))
    parts = [
        "# %s: statement export format" % bank["name"],
        "",
        "The online banking of %s exports an account statement as a delimited text file. This "
        "guide describes that file for anyone who imports it." % bank["name"],
        "",
        "## File",
        "",
        get("encoding", "separator", "quoting"),
        "",
        get("preamble", "currency_preamble", "header", "lines"),
    ]
    if "footer" in s:
        parts += ["", s["footer"]]
    parts += ["", "## Columns", "", s["language"], "", "| # | Column | Content |",
              "|---|---|---|"] + rows
    parts += ["", "## Dates", "", get("date", "year_pivot", "two_dates")]
    parts += ["", "## Amounts", "", get("decimal", "grouping"), "",
              get("layout", "direction", "cc_sign"), "", get("balance", "no_balance")]
    parts += ["", "## Currency", "",
              get("currency_column", "currency_preamble_line", "currency_fixed")]
    parts += ["", "## Description and reference", "", get("description", "desc2"),
              ""] + ([s["continuation"], ""] if "continuation" in s else [])
    parts += [get("reference_column", "ref_pattern", "no_reference")]
    parts += ["", "## Rejected lines", "", s["rejected"], ""]
    return "\n".join(parts)


# ---------------------------------------------------------------- fixed workspace text

README = """# Statement importers

This package reads bank statement exports and returns their transactions in one normalized
form.

- `CONTRACT.md`: the transactions every importer returns, and the error it raises.
- `formats/<bank>.md`: the export format of each bank.
- `samples/<bank>/`: one example export of each bank (`statement.*`) and the transactions it
  must give (`statement.json`).
- `importers/<bank>.py`: one importer per bank, with `parse(data: bytes) -> list`.
  `importers/__init__.py` lists the banks.
- `tests/test_samples.py`: runs every importer on its sample.

Run the tests from this folder with:

    python3 -m unittest discover -s tests -p 'test_*.py'

Python 3.9 or newer, standard library only.
"""

CONTRACT = """# Transaction contract

Every bank has one importer, the module `importers/<bank>.py`, with one function:

    def parse(data: bytes) -> list

`data` is the whole content of one export file, byte for byte as the bank wrote it.

## Result

`parse` returns the transactions in file order, as a list of dicts with exactly these keys:

| Key | Type | Value |
|---|---|---|
| `date` | `str` | The booking date in ISO form, `YYYY-MM-DD`. |
| `amount_cents` | `int` | The amount in cents as an exact `int`: negative when money leaves the account, positive when it comes in. It is never rounded through a float. |
| `currency` | `str` | The ISO 4217 currency code in upper case, such as `EUR`. |
| `description` | `str` | The description, trimmed, with every run of whitespace collapsed to one space. |
| `reference` | `str` or `None` | The transaction's reference, or `None` when it has none. |
| `balance_cents` | `int` or `None` | The account balance after the transaction, in cents, or `None` when the format has no balance. |

`importers/common.py` declares this shape as `Transaction`.

## Lines

An export is a text file made of lines, and no field contains a line break. Blank (empty)
lines may appear anywhere and are ignored.

Lines are numbered from 1 in file order, and every line counts: preamble, header, blank,
transaction and any other line. A byte-order mark at the start of a file is not a line and
does not change the numbering.

## Errors

When an export breaks the rules of its bank's format document, `parse` raises
`StatementError` from `importers/common.py`, and the error's `.line` is the number of the
first transaction line, in file order, that breaks them. A transaction line breaks the rules
when:

- it has a different number of fields than the format document gives;
- a date in it is not a valid calendar date in the document's date format;
- an amount in it is not written in the document's number format;
- the format has separate debit and credit columns and both are filled, or both are empty;
- the format has a direction indicator and the line holds a value the document does not list.
"""

INIT = '''"""Bank statement importers: one module per bank, each with parse(data: bytes) -> list."""

import importlib

BANKS = (
%s)


def load(bank):
    """Return the importer module of one bank in BANKS."""
    if bank not in BANKS:
        raise KeyError(bank)
    return importlib.import_module("importers." + bank)
'''

COMMON = '''"""What every importer shares. CONTRACT.md is the full contract."""

from typing import Optional, TypedDict


class StatementError(ValueError):
    """An export breaks its bank's format rules; .line is the 1-based physical line number."""

    def __init__(self, message: str, line: int) -> None:
        super().__init__("line %d: %s" % (line, message))
        self.line = line


class Transaction(TypedDict):
    date: str
    amount_cents: int
    currency: str
    description: str
    reference: Optional[str]
    balance_cents: Optional[int]
'''

STUB = '''"""Importer for %s statement exports. The format is in formats/%s.md."""


def parse(data: bytes) -> list:
    raise NotImplementedError
'''

TEST_HEAD = '''"""Every importer must turn its bank's sample export into the sample's expected transactions."""

import importlib
import json
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))


class SampleTest(unittest.TestCase):
    def check(self, bank, export):
        folder = ROOT / "samples" / bank
        expected = json.loads((folder / "statement.json").read_text(encoding="utf-8"))
        parse = importlib.import_module("importers." + bank).parse
        got = parse((folder / export).read_bytes())
        self.assertEqual(got, expected)
        for row in got:
            for key in ("amount_cents", "balance_cents"):
                self.assertTrue(row[key] is None or type(row[key]) is int,
                                "%s must be an int or None, not %r" % (key, row[key]))
'''


def workspace_files(seed, banks):
    files = {"README.md": README, "CONTRACT.md": CONTRACT, "importers/common.py": COMMON,
             "importers/__init__.py": INIT % "".join('    "%s",\n' % b["module"] for b in banks)}
    tests = [TEST_HEAD]
    for bank in banks:
        m = bank["module"]
        files["importers/%s.py" % m] = STUB % (bank["name"], m)
        files["formats/%s.md" % m] = format_doc(bank)
        data, rows = sample_export(seed, bank)
        files["samples/%s/statement.%s" % (m, bank["ext"])] = data
        files["samples/%s/statement.json" % m] = dumps(rows)
        tests.append("\n    def test_%s(self):\n        self.check(%r, %r)\n"
                     % (m, m, "statement." + bank["ext"]))
    files["tests/test_samples.py"] = "".join(tests)
    return files


def hidden_files(seed, banks):
    files = {}
    cases = []
    for bank in banks:
        for name, trait, data, rows, line in export_cases(seed, bank):
            path = "%s/%s.%s" % (bank["module"], name, bank["ext"])
            files[path] = data
            cases.append({"bank": bank["module"], "name": name, "trait": trait, "file": path,
                          "expected": rows, "error_line": line})
    files["cases.json"] = dumps({"seed": seed, "banks": [b["module"] for b in banks],
                                 "cases": cases})
    return files


def dumps(value):
    return json.dumps(value, indent=2, sort_keys=True, ensure_ascii=False) + "\n"


def write_tree(root, files):
    root = Path(root)
    for rel in sorted(files):
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        data = files[rel]
        path.write_bytes(data if isinstance(data, bytes) else data.encode("utf-8"))


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--seed", type=int, required=True)
    parser.add_argument("--banks", type=int, required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--hidden")
    args = parser.parse_args(argv)
    if not 8 <= args.banks <= 24:
        parser.error("--banks must be 8 to 24")
    banks = bank_configs(args.seed, args.banks)
    files = workspace_files(args.seed, banks)
    write_tree(args.out, files)
    summary = {"banks": [b["module"] for b in banks], "files": len(files)}
    if args.hidden == "-":  # the answers stay in the caller's memory, never on disk
        hidden = hidden_files(args.seed, banks)
        summary.update(json.loads(hidden["cases.json"]))
        for case in summary["cases"]:
            case["data"] = base64.b64encode(hidden[case["file"]]).decode("ascii")
        summary["hidden_cases"] = len(summary["cases"])
    elif args.hidden:
        hidden = hidden_files(args.seed, banks)
        write_tree(args.hidden, hidden)
        summary["hidden_files"] = len(hidden)
        summary["hidden_cases"] = len(hidden) - 1
    print(json.dumps(summary, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
