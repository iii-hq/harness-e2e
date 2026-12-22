#!/usr/bin/env python3
"""The benchmark's cases: seeded inputs, and answers from the library oracles of the private store.

`lk_cases.py` draws the hidden seed once, then writes the hidden cases, the public ones and the private index.
"""
import json
import math
import random
import re
import secrets
import subprocess
import sys
from datetime import datetime, timedelta, timezone
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import lk_private  # noqa: E402

PUBLIC = Path(__file__).resolve().parent / "seed/tests/public/cases.json"
PUBLIC_SEED = 1
COUNTS = {"metrics_query": (200, 20), "metrics_rules": (60, 6), "anomaly": (60, 6)}  # area: hidden, public
ORACLES = {"metrics_query": "metrics", "metrics_rules": "metrics", "anomaly": "anomaly"}
COMPARE = {"lookout::write_samples": "json-canonical", "lookout::eval_instant": "float:1e-6",
           "lookout::eval_range": "float:1e-6", "lookout::find_series": "json-canonical",
           "lookout::list_label_values": "exact", "lookout::load_rules": "json-canonical",
           "lookout::run_rules": "float:1e-6", "lookout::describe_model": "float:1e-6",
           "lookout::score_windows": "float:1e-6", "lookout::put_watch": "exact",
           "lookout::check_watches": "float:1e-6"}

JOB = ("job", "service", "app", "team"), ("api", "web", "cart", "auth", "search", "billing", "mail")
INSTANCE = ("instance", "pod", "host", "node"), ("db-1:9100", "db-2:9100", "edge-7:80", "edge-12:80", "blue-3:8080",
                                                 "green-4:8080", "10.0.0.5:9090", "10.0.0.17:9090")
KIND = (("code", ("200", "404", "500", "503")), ("method", ("GET", "POST", "PUT", "DELETE")),
        ("status", ("ok", "error", "timeout", "retry")), ("path", ("/", "/login", "/items", "/items/:id")))
GAUGES = ("queue_depth", "temperature_celsius", "memory_free_bytes", "open_connections", "disk_io_now", "room:load")
COUNTERS = ("http_requests_total", "jobs_done_total", "bytes_sent_total", "cache_lookups_total", "errors_total")
INFOS = ("build_info", "node_meta", "target_info")
LIMITS = ("quota_limit", "alert_threshold", "slots_max")
HISTOGRAMS = ("request_duration_seconds", "batch_size", "wait_seconds")
AGGREGATORS = ("sum", "avg", "min", "max", "count", "stddev", "stdvar", "group")
OVER = ("avg", "min", "max", "sum", "count", "last", "stddev", "stdvar", "present", "first")
KEYWORDS = {"by", "without", "on", "ignoring", "group_left", "group_right", "bool", "offset", "and", "or", "unless",
            "atan2", "NaN", "Inf", "inf", "nan", "__name__", "le"}


def dur(seconds):
    if seconds % 60 == 0:
        return f"{seconds // 60}m"
    return f"{seconds // 60}m{seconds % 60}s" if seconds > 120 else f"{seconds}s"


def quoted(text):
    return json.dumps(text, ensure_ascii=False)


def fits(labels, matchers):
    def one(label, op, value):
        have = labels.get(label, "")
        hit = have == value if op in ("=", "!=") else re.fullmatch(value, have) is not None
        return hit != op.startswith("!")
    return all(one(*m) for m in matchers)


class Dealer(random.Random):
    """The random draws of one area, and the decks its cases share."""

    def __init__(self, seed):
        super().__init__(seed)
        self.decks = {}

    def deal(self, pool, n):
        """`n` items of the pool, from a deck that is shuffled in again only when it runs out."""
        deck = self.decks.setdefault(str(pool), [])
        if len(deck) < n:
            rest = [item for item in pool if item not in deck]
            deck[:0] = self.sample(rest, len(rest))
        return [deck.pop() for _ in range(n)]


class World:
    """The series of one case, and the words a template draws from them (see `fill`)."""

    def __init__(self, r, step=None, ticks=None):
        self.r, self.step, self.n = r, step or r.choice((15, 30, 60)), ticks or r.randint(12, 16)
        self.t0 = datetime(2026, 3, r.randint(1, 28), r.randrange(24), r.choice((0, 7, 15, 30, 48)),
                           tzinfo=timezone.utc)
        self.done = 0  # ticks written
        self.ended = None  # the last tick of the series that `end_early` cut short
        self.window = dur(self.step * r.randint(3, 5))
        self.j, self.i, (self.x, kinds) = r.choice(JOB[0]), r.choice(INSTANCE[0]), r.choice(KIND)
        self.v, self.t = r.choice(("version", "zone", "os")), r.choice(("tier", "plan", "class"))
        self.G, self.C, self.I = r.choice(GAUGES), r.choice(COUNTERS), r.choice(INFOS)
        self.L, self.H = r.choice(LIMITS), r.choice(HISTOGRAMS)
        jobs, hosts = r.sample(JOB[1], r.randint(2, 3)), r.sample(INSTANCE[1], r.randint(4, 5))
        pairs = [{self.j: jobs[n % len(jobs)], self.i: host} for n, host in enumerate(hosts)]
        # The last host has no info and the last job no limit; the info also knows a host nobody else does.
        self.types = {self.G: "gauge", self.C: "counter", self.I: "gauge", self.L: "gauge", self.H: "histogram"}
        # A constant needs a sample inside each lookback, not one per tick, and one beside the newest of the others.
        def constant(value):
            return [value if k % (2 if self.step > 60 else 4) == 0 or k > self.n - 3 else None for k in range(self.n)]
        self.data = {
            self.G: [(p, self.walk(n)) for n, p in enumerate(pairs)],
            self.C: [({**p, self.x: kind}, self.count(reset=n == 0 and kind == kinds[0]))
                     for n, p in enumerate(pairs[:3]) for kind in kinds[:2]][:-1],
            self.I: [({self.i: host, self.v: r.choice(("a1", "b2", "c3"))}, constant(1))
                     for host in [*hosts[:-1], "spare-9:80"]],
            self.L: [({self.j: job, self.t: r.choice(("gold", "free"))}, constant(r.randint(5, 60) + 0.5))
                     for job in (jobs[:-1] if len(jobs) > 2 else jobs)]}

    def walk(self, n):
        """Whole steps plus a fraction of the series' own, so two series never tie."""
        value, out = self.r.randint(-5, 70), []
        for _ in range(self.n):
            value += self.r.randint(-9, 9)
            out.append(value + (n + 1) / 16)
        return out

    def count(self, reset=False):
        r, at = self.r, self.r.randrange(2, self.n - 1) if reset else None
        value, out = r.randint(0, 400), []
        for k in range(self.n):
            value = r.randint(0, 5) if k == at else value + r.randint(0, 40)
            out.append(value)
        return out

    def end_early(self, names):
        """One series of each family has no sample in the last ticks."""
        self.ended = self.n - self.r.randint(3, 5)
        for name in names:
            _, values = self.r.choice(self.data[name])
            values[self.ended + 1:] = [None] * (self.n - self.ended - 1)

    # Time

    def when(self, seconds):
        """An instant so many seconds after the first tick, in one of the forms the contract takes."""
        t = self.t0 + timedelta(seconds=seconds)
        zone = timezone(timedelta(hours=self.r.choice((0, 0, 0, 0, 2, -5))))
        text = t.astimezone(zone).isoformat(timespec="milliseconds" if t.microsecond else "seconds")
        return text.replace("+00:00", "Z")

    def unix(self, k):
        return int(self.t0.timestamp()) + k * self.step

    # Steps

    def lines(self, name, first, last, stamped=True):
        return [f"{name}{{{','.join(f'{k}={quoted(v)}' for k, v in labels.items())}}} {values[k]}"
                + (f" {self.unix(k)}000" if stamped else "")
                for labels, values in self.data[name] for k in range(first, last) if values[k] is not None]

    def write(self, last, names=None, overlap=0, stamped=True):
        text = []
        for name in names or self.data:
            if self.r.random() < 0.3:
                text.append(f"# HELP {name} What {name} says.")
            text.append(f"# TYPE {name} {self.types[name]}")
            text += self.lines(name, max(0, self.done - overlap), last, stamped)
        self.done = last
        return step("write_samples", text="\n".join(text) + "\n", time=self.when((last - 1) * self.step))

    def used(self, text):
        return [name for name in self.data if name in text]

    def ask(self, query, late=None):
        """The query near the newest sample, or over the ticks before it. A leading `=` keeps it to one instant."""
        end = (self.done - 1) * self.step
        # Where the lookback drops the series that ended early, or all but drops the rest. Range selectors are shorter.
        if late is None and self.ended and self.ended < self.done - 1 and "[" not in query and self.r.random() < 0.5:
            edge = self.ended * self.step + 300
            end, late = self.r.choice((edge, edge, edge - 0.001, end + 299.999)), 0
        if query.startswith("=") or self.r.random() < 0.5:
            late = self.r.choice((0, 0, 1, 7, 13, 13.25)) if late is None else late
            return step("eval_instant", query=query.lstrip("= "), time=self.when(end + late))
        points = self.r.randint(4, 8)
        every = max(5, self.r.choice((self.step, 2 * self.step, int(end // points), int(end // points) + 7)))
        start = max(self.step * 3, end - every * points)
        return step("eval_range", query=query, start=self.when(start), end=self.when(end + self.r.choice((0, 0, 20))),
                    step=every)

    # Words

    def selector(self, name):
        """A selector that fits at least one series of the family."""
        r, rows = self.r, [labels for labels, _ in self.data[name]]
        if r.random() < 0.35:
            return name
        while True:
            matchers = []
            for label in r.sample(sorted(rows[0]), r.randint(1, min(2, len(rows[0])))):
                a, b = (r.choice(rows)[label] for _ in range(2))
                matchers.append((label, *r.choice((("=", a), ("!=", a), ("=~", f"{a}|{b}"), ("=~", f"{a[:2]}.*"),
                                                   ("!~", f"{a[:2]}.+"), ("!~", a[:2]), ("=~", ".+")))))
            if r.random() < 0.15:
                matchers.append(r.choice((("owner", "=", ""), ("owner", "!=", "ops"), ("owner", "!~", ".+"))))
            if any(fits(labels, matchers) for labels in rows):
                break
        inner = ",".join(f"{label}{op}{quoted(value)}" for label, op, value in matchers)
        return r.choice((f"{name}{{{inner}}}",) * 6 + (f'{{__name__="{name}",{inner}}}', f'{{"{name}", {inner}}}'))

    def word(self, name):
        r, s = self.r, self.step
        if name in ("G", "C", "I", "L", "H", "j", "i", "x", "v", "t"):
            return getattr(self, name)
        if name in ("g", "c", "l", "info"):
            return self.selector({"g": self.G, "c": self.C, "l": self.L, "info": self.I}[name])
        values = sorted(v for _, row in self.data[self.G] for v in row[:self.done] if v is not None)
        return str({
            "w0": lambda: self.window,
            "w": lambda: dur(s * r.randint(3, 6)),
            "W": lambda: dur(s * r.randint(4, 8)),
            "r": lambda: dur(r.choice((s, s // 3 * 2, s * 2 - 5, 20, 25))),
            "d": lambda: dur(r.choice((s, 2 * s, 3 * s, s + 5))),
            "k": lambda: r.randint(1, 3),
            "n": lambda: r.choice((2, 3, 7, 10, 0.5, 1.5, 100, -4)),
            "q": lambda: r.choice((0.5, 0.9, 0.25, 0.99, 0.1, 0.75)),
            "edge": lambda: r.choice((0, 1, 0, 1, -0.5, 1.5, "NaN")),
            "thr": lambda: int(values[len(values) * r.randint(35, 60) // 100]),
            "agg": lambda: r.deal(AGGREGATORS, 1)[0],
            "o": lambda: r.deal(OVER, 1)[0],
            "by": lambda: r.choice((f"by ({self.j})", f"without ({self.i})", f"by ({self.i})", f"without ({self.j})",
                                    f"by ({self.j}, {self.i})")),
            "op": lambda: r.choice("+-*/"),
            "cmp": lambda: r.choice((">", "<", ">=", "<=", "!=")),
            "job": lambda: quoted(r.choice(self.data[self.G])[0][self.j]),
            "host": lambda: quoted(r.choice(self.data[self.G][:-1])[0][self.i]),
            "ts": lambda: self.unix(r.randrange(3, self.done - 1)) + r.choice((0, 0, 5, 0.5)),
            "le": lambda: r.choice(self.bounds),
        }[name]())

    def fill(self, template):
        return re.sub(r"<(\w+)>", lambda m: self.word(m[1]), template)


def step(function, **payload):
    return {"function": f"lookout::{function}", "payload": payload}


# Query templates. A leading `=` marks a query for one instant only.

SELECT = (
    "<g>", "<c>", "<g> offset <d>", "<c> offset <d>", '{__name__=~"<G>|<L>"}', "{<j>=<job>}", '{<j>=<job>, <x>=""}',
    '{__name__!="<C>", <j>=~".+"}', '{<j>=<job>, __name__=~".*_.*"}', "{<i>=<host>}", '{<i>=<host>, <x>!=""}',
    '<G>{<i>!~"<j>"}', '<C>{<x>!~".*0.*|.*E.*", <j>=<job>}', '{"<G>"}', "<g> or <l>", "<g> == <g>",
    '<G>{<j>=~"a.*|w.*|c.*|s.*|b.*|m.*"}', '<G>{<i>=~"[a-e].*"} or <l>', "<C>{<j>=<job>} offset <d>", "<l>", "<info>")
AGGREGATE = (
    "<agg> <by> (<g>)", "<agg> <by> (<c>)", "<agg>(<g>) <by>", "<agg>(<c>)", "stddev by (<j>) (<G>)",
    "stdvar without (<i>, <x>) (<C>)", "quantile by (<j>) (<q>, <G>)", "quantile(<edge>, <G>)", "topk(<k>, <G>)",
    "topk by (<j>) (1, <G>)", "bottomk(<k>, <g>)", "bottomk without (<i>) (1, <G>)",
    'count_values("level", <G> > bool <thr>)', 'count_values by (<j>) ("seen", <G> <cmp> bool <thr>)',
    "count(count by (<x>) (<C>))", "sum by (owner) (<g>)", "max by (<j>) (<G>) - min by (<j>) (<G>)",
    "sum(<g>) / count(<g>)", "avg by (<x>, <j>) (<C>)", "sum by (<j>) (<G>) / ignoring(<j>) group_left sum(<G>)",
    'sum by (__name__) ({<j>=~".+"})', "group by (<t>, <j>) (<L>)", "max(<agg> by (<j>) (<g>))",
    "sum without () (<g>)", "avg(<G> > <thr>)", "min by (<j>) (<G>) * <n>")
ARITHMETIC = (
    "<g> <op> <n>", "<n> <op> <g>", "-<g>", "-<G> ^ 2", "2 ^ 3 ^ 2 - <g>", "<g> % 7", "-7 % 4 + <g>", "<g> / 0",
    "0 / (<G> - <thr>)", "<G> <op> <G>", "<G> <cmp> <thr>", "<thr> <cmp> <G>", "<G> <cmp> bool <thr>",
    "<G> - <G> offset <d>", "<G> atan2 <G>", "(<G> > <thr>) * 2", "<G> > <thr> < 90", "1 + 2 * <g> - 3 / 4",
    "<G> > bool <G> offset <d>", "<G> >= <G> offset <d>", "0x1F + 1e2 * <g>", "<n> > bool <n>",
    "<g> * -1 == bool <n>", "<G> % -5.5")
MATCH = (
    "sum by (<j>) (<C>) / on (<j>) <L>", "sum by (<j>) (<C>) / ignoring (<t>) <L>", "sum without (<x>) (<C>) + <G>",
    "max without (<x>) (<C>) <cmp> bool <G>", "<G> and on (<j>) <l>", "<G> unless on (<j>) <l>",
    "<G> or on (<j>) <L>", "<G> or <L>", "<G> and on (<i>) <info>", "<G> unless on (<i>) <info>",
    "<G> and on (<i>) <C>", "max by (<j>) (<G>) > bool on (<j>) <L>", "(<G> > <thr>) or (<G> * 0)",
    "<G> and (<G> > <thr>)", "<G> unless (<G> < <thr>)", "<G> and on () (sum(<G>) > 0)",
    "sum by (<j>) (<C>) and on (<j>) <L> or on (<j>) <L>", "<G> - on (<j>, <i>) sum by (<j>, <i>) (<C>)",
    "count by (<j>) (<C>) * on (<j>) count by (<j>) (<G>)", "<L> - ignoring (<t>) avg by (<j>) (<G>)",
    "<C> and ignoring (<x>) <G>", "<C>{<j>=<job>} or <G>{<j>=<job>}")
RATE = (
    "rate(<c>[<w>])", "increase(<c>[<w>])", "irate(<c>[<w>])", "delta(<g>[<w>])", "idelta(<g>[<w>])",
    "deriv(<g>[<w>])", "predict_linear(<g>[<w>], <n>)", "resets(<c>[<W>])", "changes(<g>[<w>])", "resets(<g>[<W>])",
    "changes(<c>[<W>])", "<agg> by (<j>) (rate(<c>[<w>]))", "sum(rate(<c>[<w0>])) / sum(rate(<C>[<w0>]))",
    "max by (<x>) (rate(<C>[<w>]))", "sum by (<j>) (rate(<c>[<w0>])) / on (<j>) sum by (<j>) (rate(<C>[<w0>]))",
    "rate(<c>[<w>] offset <d>)", "increase(<c>[<w>]) / <n>", "rate(<C>[<w0>]) - rate(<C>[<w0>] offset <d>)",
    "sum by (<x>) (increase(<C>[<w>]))", "rate(<C>[<w0>]) * 60 == increase(<C>[<w0>]) or increase(<C>[<w0>])",
    "avg without (<i>) (irate(<C>[<w>]))", "increase(<C>[<W>]) > 20",
    "rate(<C>[<w>]) / ignoring (<x>) group_left sum without (<x>) (<C>)")
OVER_TIME = (
    "<o>_over_time(<g>[<w>])", "<o>_over_time(<c>[<w>])", "<o>_over_time(<g>[<w>] offset <d>)",
    "quantile_over_time(<q>, <g>[<w>])", "quantile_over_time(<edge>, <G>[<w>])",
    "max_over_time(<G>[<w0>]) - min_over_time(<G>[<w0>])", "absent_over_time(<g>[<w>]) or <l>",
    'absent_over_time(<G>{<j>="nobody",<i>=~"x.*"}[<w>])', "<agg> by (<j>) (<o>_over_time(<g>[<w>]))",
    "<G> - avg_over_time(<G>[<w>])", "(<G> - avg_over_time(<G>[<w0>])) / stddev_over_time(<G>[<w0>])",
    'max_over_time({<j>=<job>, <x>=""}[<w>])', "count_over_time(<c>[<w>]) > bool 3",
    "sum_over_time(<G>[<w0>]) / count_over_time(<G>[<w0>])", 'last_over_time({__name__=~"<G>|<L>"}[<w>])',
    "topk(1, max_over_time(<G>[<w>]))", "<o>_over_time(<G>[<w>]) <op> <G>")
FUNCTIONS = (
    'label_replace(<g>, "<v>", "$1-x", "<i>", "([a-z]+)-.*")',
    'label_replace(<g>, "<j>", "${2}/$1", "<i>", "(.*):(\\\\d+)")', 'label_replace(<g>, "<j>", "", "<j>", ".*")',
    'label_replace(<c>, "<t>", "no", "<x>", "2..")', 'label_join(<g>, "both", "/", "<j>", "<i>")',
    'label_join(<c>, "<x>", "-", "<x>", "owner", "<j>")', 'absent(<G>{<j>="nobody", <i>=~".*"})',
    "absent(<g>) or <l>", "scalar(<L>{<j>=<job>}) + <g>", "vector(<n>)", "vector(scalar(sum(<g>)))",
    "clamp(<g>, 10, <thr>)", "clamp_min(<g>, <thr>)", "clamp_max(<g>, <n>)", "round(<g>)", "round(<g>, 5)",
    "round(-<g>, 0.25)", "ceil(<g>)", "floor(-<g>)", "sgn(<g> - <thr>)", "abs(<g> - <thr>)", "ln(<g>)", "log2(<c>)",
    "sqrt(<g>)", "exp(<g> / 50)", "time() - timestamp(<g>)", "timestamp(<g> offset <d>) - <n>",
    "timestamp(-<G>) - time()", "hour(timestamp(<g>))", "day_of_week()", "minute(vector(time() * <n>))",
    "days_in_month(vector(time() + 86400 * 30))", "day_of_year(<g> * 86400 * 5)", "month() + year()",
    "sort_desc(<g>)", "sort(<g>)", "deg(<g>) / pi()", "sin(<g>) ^ 2 + cos(<G>) ^ 2", "log10(<c> + 1)",
    "vector(scalar(<G>)) or <g>")
TYPES = (
    ("= <n> * <n>", "= time() - <n>", "= scalar(sum(<g>)) / <n>", "= scalar(<G>)", "= -(<n> ^ 2) % 5",
     "= 1 / 0 - <n>", "= pi() > bool <n>", "= scalar(count(<c>)) * time()"),
    ('= "<G>"', "= 'it is <j>'", '= "a\\tb \\u00e9 \\"<x>\\""', "= `raw \\n <i>`"),
    ("= <g>[<w>]", "= <c>[<w>] offset <d>", '= {<j>=<job>, <x>=""}[<w>]', "= <l>[<W>]"),
    ("scalar(<L>{<j>=<job>}) + 1", "time() / 60", "<n>", "scalar(sum(<G>)) > bool <thr>", "<n> - scalar(max(<g>))"),
    ("<g>", "<agg>(<g>)", "vector(time())", "<c> <op> <n>"))
SUBQUERY = (
    "max_over_time(rate(<c>[<w>])[<W>:<r>])", "<o>_over_time(<g>[<W>:<r>])", "<o>_over_time(<c>[<W>:<r>] offset <d>)",
    "avg_over_time(<G>[9m:])", "deriv(sum by (<j>) (<G>)[<W>:<r>])", "count_over_time((<G> > <thr>)[<W>:<r>])",
    "= <g>[<W>:<r>]", "= sum(<G>)[<W>:<r>]", "= rate(<c>[<w>])[<W>:<r>]",
    "max_over_time(avg_over_time(<G>[<w>])[<W>:<r>])", "quantile_over_time(<q>, sum by (<j>) (<G>)[<W>:<r>])",
    "changes((<G> > bool <thr>)[<W>:<r>])", "min_over_time(vector(time())[<W>:<r>]) - time()",
    "sum_over_time(vector(1)[<W>:<r>])", "last_over_time((<G> < <thr>)[<W>:<r>])", "rate(<C>[<W>:<r>])",
    "increase(sum by (<j>) (<C>)[<W>:<r>])", "max_over_time(<agg> by (<j>) (rate(<C>[<w>]))[<W>:<r>])",
    "avg_over_time((<G> / on (<j>) group_left <L>)[<W>:<r>])", "max_over_time(min_over_time(<G>[<w>:<r>])[<W>:<r>])",
    "resets(<C>[<W>:<r>])", "stddev_over_time((<g> - <n>)[<W>:<r>])",
    "last_over_time(timestamp(<G>)[<W>:<r>]) - time()")
AT = (
    "<g> @ <ts>", "<c> @ <ts> offset <d>", "<c> offset <d> @ <ts>", "rate(<c>[<w0>] @ end())",
    "<G> - <G> @ start() + <n>", "<G> / <G> @ end()", "<G> and topk(1, <G> @ end())", "sum by (<j>) (<G> @ <ts>)",
    "<g> offset -<d>", "avg_over_time(<g>[<w>] offset -<d>)", "max_over_time(<g>[<W>:<r>] @ <ts>)",
    "timestamp(<G> @ <ts>) - <ts>", "<C> - <C> @ <ts>", "rate(<C>[<w>]) > on (<j>, <i>, <x>) rate(<C>[<w>] @ <ts>)",
    "increase(<c>[<w>] @ <ts>) + 0 * <C>", "<o>_over_time(<G>[<w>] @ end() offset <d>)",
    "max_over_time((<G> @ start())[<W>:<r>])", "sum_over_time((<G> - <G> @ <ts>)[<W>:<r>])",
    "<G> @ end() > <G> @ start() or <L>", "= <g>[<w>] @ <ts>", "<g> @ -1 or <g>", "topk(2, <G>) or <G> @ <ts>",
    "rate(<C>[<w>] @ <ts> offset -<d>)")
GROUP = (
    "<G> * on (<i>) group_left (<v>) <I>", "<I> * on (<i>) group_right (<v>) <g>", "<g> / on (<j>) group_left <L>",
    "<C> - on (<j>) group_left (<t>) <L>", "sum by (<v>) (<G> * on (<i>) group_left (<v>) <I>)",
    "<C> / ignoring (<x>) group_left sum without (<x>) (<C>)", "<G> <cmp> on (<j>) group_left <L>",
    "<G> <cmp> bool on (<j>) group_left <L>", "rate(<c>[<w>]) * on (<j>) group_left (<t>) <L>",
    "<L> <op> on (<j>) group_right <G>", "<L> - on (<j>) group_right (<t>) <C>",
    "<C> * on (<i>) group_left (<v>) (<I> == 1)", "<G> - on (<j>) group_left avg by (<j>) (<G>)",
    "<G> * on (<i>) group_left (<v>, nothing) <I>", "<C> <op> on (<j>, <i>) group_left <G>",
    '<G> * on (<i>) group_left (<j>) label_replace(<I>, "<j>", "$1", "<v>", "(.).*")',
    "sum by (<t>) (<G> * on (<j>) group_left (<t>) (<L> > bool 0))", "<G> / on () group_left sum(<G>)",
    "<G> * on (<i>) group_left (<v>) <I> * on (<j>) group_left (<t>) <L>", "<I> + on (<i>) group_right <C>",
    "<G> > on (<j>) group_left (<t>) <L>", "count by (<v>, <j>) (<C> * on (<i>) group_left (<v>) <I>)")
HISTOGRAM = (
    "histogram_quantile(<q>, <H>_bucket)", "histogram_quantile(<edge>, <H>_bucket)",
    "histogram_quantile(<q>, rate(<H>_bucket[<w>]))",
    "histogram_quantile(<edge>, sum by (le) (rate(<H>_bucket[<w>])))",
    "histogram_quantile(<q>, sum by (le, <j>) (increase(<H>_bucket[<w>])))",
    "histogram_quantile(<q>, sum without (<j>) (<H>_bucket))", "histogram_fraction(0, <le>, <H>_bucket)",
    "histogram_fraction(<le>, +Inf, rate(<H>_bucket[<w>]))", "rate(<H>_sum[<w0>]) / rate(<H>_count[<w0>])",
    '<H>_bucket{le="<le>"}', '<H>_bucket{le=~"<le>|[+]Inf"} / ignoring (le) group_left <H>_count',
    'histogram_quantile(<q>, <H>_bucket{le!="+Inf"})', 'histogram_quantile(<q>, <H>_bucket{le!="<le>"})',
    'histogram_quantile(<q>, <H>_bucket{le="+Inf"})', "histogram_quantile(<q>, <H>_bucket) > bool 1",
    "histogram_quantile(scalar(max(<H>_count)) / 1e4, <H>_bucket)", "histogram_quantile(<q>, <H>_bucket * 0)",
    'histogram_quantile(<edge>, <H>_bucket{le!="+Inf"})',
    "histogram_quantile(<q>, max_over_time(<H>_bucket[<w>])) - histogram_quantile(<q>, <H>_bucket)",
    "max by (le) (<H>_bucket)", 'histogram_quantile(<q>, label_replace(<H>_bucket, "le", "odd", "le", "<le>"))',
    "histogram_quantile(<q>, sum by (<j>, le) (<H>_bucket offset <d>))")
STALE = (
    "<rec>", "<rec>", "<rec> offset <d>", "count_over_time(<rec>[<W>])", "last_over_time(<rec>[<W>])",
    "count(<rec>) or vector(0)", 'ALERTS{alertname="<alert>"}', 'count by (alertstate) (ALERTS{alertname="<alert>"})',
    'last_over_time(ALERTS{alertname="<alert>",alertstate="firing"}[<W>])', 'timestamp(<rec>) - time()',
    "<G> unless on (<i>) <rec>", 'count_over_time(ALERTS_FOR_STATE{alertname="<alert>"}[<W>])',
    'ALERTS_FOR_STATE - time()', "= <rec>[<W>]", "count_over_time(<rec>[<W>:<r>])", "<rec> or on (<i>) <G> * 0",
    "sum(<rec> @ start()) or <rec>")

BAD_SELECTORS = (
    '{<x>=~".*"}', '{<j>=""}', '{<j>!~"x.+"}', '{<x>!="none"}', '<G>{<j>=', "<G>[5m]", "sum(<G>)", '<G>{<j>=~"(a"}',
    "{}")
BAD_QUERIES = (
    "sum by (<j> (<G>)", "rate(<g>)", "<g>[<w>] + 1", "no_such_function(<g>)", "mad_over_time(<G>[<w>])",
    "limitk(1, <G>)", "<G>{<j>=", '{<j>=""}', "<g> offset 5x", "1 == 2", "topk(<G>)", "<G> and 1", "sum(<g>) by <j>",
    '<G>{<j>=~"(a"}', '"a" + 1', "<g> + on (<j>) group_left bool <L>", "histogram_quantile(<G>, <G>)",
    "rate(<C>[<w>:<r>)", "<G> or 2", "abs(<g>, 1)", "sum(<C>[<w>])", "<G> offset <d> offset <d>",
    "sort_by_label(<G>, \"<j>\")", '{__name__=~".*"}', '<G>{__name__="<G>"}', "")
FAILING_QUERIES = (
    "<G> + on (<x>) <G>", "<C> / ignoring (<x>, <i>) <C>", "<G> * on (<j>) <C>",
    'label_replace(<G>, "<i>", "", "<i>", ".*") + 0 * <G>', '-{__name__=~"<G>|<G>_copy"} + on () <C>',
    '<G> * on (<j>) group_left <C>', 'label_replace(<G>, "<v>", "$1", "<i>", "(")', '<L> * on (<j>) group_left <G>',
    'label_replace(<G>, "<i>", "same", "", "")', "sum by (<j>) (<G>) / on () <L> * on () <G>")
BAD_TEXTS = (
    "<G>{<j>=<job>}\n", "<G>{<j>=<job>,<j>=<job>} 4\n", "<G>{<j>=<job>} 0x1p4\n", "<G>{<j>=web} 3\n",
    "<G>{<j>=<job>} 3 12.5\n", "<G>{<j>=<job> 3\n", '<G>{<j>="web} 3\n', "<G> 1_000\n", "2<G> 3\n",
    "<G>{<j>=<job>} three\n", "<G>{<j>=<job>}} 3\n")


# The cases of metrics_query


def pool(templates, names):
    """A theme that writes half the ticks, asks, writes the rest and asks again."""
    def theme(r):
        w = World(r)
        families = [getattr(w, n) for n in names]
        w.end_early(families[:2])
        queries = r.deal(templates, r.randint(4, 6))
        early = r.randint(1, 2)
        steps = [w.write(w.n // 2 + 2, families)] + [w.ask(w.fill(q)) for q in queries[:early]]
        steps.append(w.write(w.n - 1, families, overlap=r.choice((0, 0, 1, 2))))
        if r.random() < 0.5:
            steps.append(w.write(w.n, families, stamped=False))
        return steps + [w.ask(w.fill(q)) for q in queries[early:]]
    return theme


def types(r):
    w = World(r, ticks=10)
    steps = [w.write(9)] + [w.ask(w.fill(*r.deal(group, 1))) for group in TYPES]
    more = [w.write(10, stamped=False), w.ask(w.fill(*r.deal(TYPES[2], 1))), w.ask(w.fill(*r.deal(TYPES[0], 1)))]
    return steps[:1] + r.sample(steps[1:], len(steps) - 1) + more


def lookups(r):
    """What find_series and list_label_values see, with series that come late."""
    w = World(r, ticks=6)
    matches = (["<g>"], ["<g>", "<c>"], ['{<j>=~"a.*|b.*|c.*|w.*"}', "<l>"], ['{__name__=~".*_.*",<x>!=""}'],
               ['{<x>="",<j>=~".+"}'], ["{<i>=<host>}"], ["<info>", "<info>"],
               ['{<j>=~".+",__name__!~"<C>"}'], ['{__name__=~"<L>|<G>"}'], ['{"<G>",<i>!~"[0-9]"}'],
               ['{<x>!~"2.*|G.*|ok|/",<j>=~".+"}'], ['{<v>=~"[ab]."}'])
    labels = ("__name__", "<j>", "<i>", "<x>", "<v>", "<t>")

    def find():
        return step("find_series", match=[w.fill(m) for m in r.choice(matches)])

    def values(match=True):
        chosen = {"match": [w.fill(m) for m in r.choice(matches[:6])]} if match else {}
        return step("list_label_values", label=w.fill(r.choice(labels[:3] if match else labels)), **chosen)

    def refused():
        one, other = (w.fill(m) for m in r.deal(BAD_SELECTORS, 2))
        return [step("find_series", match=r.choice(([one], [w.G, one]))),
                step("list_label_values", label=w.j, match=r.choice(([other], [w.G, other])))]
    first, late = [w.G, w.L], [w.C, w.I]
    steps = [w.write(3, first), step("find_series", match=[w.fill(r.choice(("<g>", "{<j>=<job>}", "<l>")))]),
             values(False)]
    w.done = 0
    steps += [w.write(4, late), find(), values(), values(False), find()]
    if r.random() < 0.5:  # a series far older than the rest still counts
        old = w.lines(w.G, 0, 1, stamped=False)[0].replace(f"{w.i}=", f"{r.choice(('site', 'rack'))}=")
        steps += [step("write_samples", text=old, time=w.when(-86400 * r.randint(2, 40))), find()]
    return steps + refused() + [r.choice((find, values))()]


def writes(r):
    """Repeats, late samples and the corners of the text format."""
    w = World(r, ticks=8)
    steps = [w.write(6, [w.G, w.C])]
    row = r.choice(w.data[w.G])
    labels, values = row
    series = f"{w.G}{{{w.j}={quoted(labels[w.j])},{w.i}={quoted(labels[w.i])}"
    newest, at = values[5], w.unix(5) * 1000
    lines = [f"{series}}} {newest} {at}", f"{series}}} {newest + 1} {at}",
             f"{series}}} {values[2]} {w.unix(2) * 1000}",
             f'{series},zz=""}} {values[6]} {w.unix(6) * 1000}', f"{series},}}  {values[6]}\t{w.unix(6) * 1000}",
             f"{series}}} {values[7]}", f"{series}}} {values[7] + r.randint(1, 9)}"]
    lines = lines if r.random() < 0.5 else r.sample(lines, 5)
    n = r.randint(1, 9)
    odd = [f'{w.L}{{{w.j}="a\\\\b\\"c\\nd"}} {n}', f'{{"disk.used","{w.j}"="caf\u00e9"}} {n}.5',
           f'{w.L}{{{w.j}="nan"}} NaN', f'{w.L}{{{w.j}="low"}} -Inf', f"{w.L} {n}.25e2",
           f'# TYPE {w.H} histogram\n{w.H}_bucket{{le="{n}"}} 2\n{w.H}_bucket{{le="+Inf"}} 3\n{w.H}_count 3',
           f'# TYPE rpc_seconds summary\nrpc_seconds{{quantile="1"}} {n}\nrpc_seconds{{quantile="0.50"}} 1',
           f'# a comment\n\n  {w.L}{{ {w.j} = "wide" }}   +{n}']
    text = "\n".join(lines + r.sample(odd, r.randint(3, 5))) + r.choice(("\n", ""))
    steps.append(step("write_samples", text=text, time=w.when(7 * w.step)))
    w.done = 8
    for template in r.deal(BAD_TEXTS, r.randint(1, 2)):
        bad = f"{series}}} 1 {w.unix(9) * 1000}\n" + w.fill(template)
        steps.append(step("write_samples", text=bad, time=w.when(9 * w.step)))
    steps.append(w.ask(f"= {w.G}[{dur(9 * w.step)}]"))
    asks = [step("find_series", match=[r.choice(('{__name__=~".+"}', f'{{__name__!="{w.C}",{w.j}=~".+"}}'))]),
            w.ask(f"= {w.L}"), w.ask('= {"disk.used"} or ' + w.G),
            w.ask(w.fill("= count_over_time(<G>[<W>])")),
            step("list_label_values", label=r.choice(("le", "quantile", w.j))),
            step("list_label_values", label="__name__"),
            w.ask(f'= {{__name__=~"{w.H}.*|rpc_seconds|{w.L}"}}'),
            w.ask(f"= sum by (le, quantile, {w.j}) ({{{w.j}=~\".+\"}})")]
    return steps + r.sample(asks, 3)


def errors(r):
    """Requests that must be rejected, one kind after another, with good ones between them."""
    w = World(r, ticks=10)

    def query(text):
        text = w.fill(text)
        return w.ask(text) if r.random() < 0.6 else w.ask("= " + text)

    def invalid():
        good = {"query": w.fill("<g>"), "time": w.when(9 * w.step)}
        span = {"query": good["query"], "start": w.when(3 * w.step), "end": w.when(8 * w.step), "step": w.step}
        kinds = (
            step("eval_instant", **{**good, "time": "2026-02-30T10:00:00Z"}),
            step("eval_instant", query=good["query"]), step("eval_instant", **good, timeout="5s"),
            step("eval_instant", **{**good, "time": w.unix(8)}), step("eval_range", **{**span, "step": 0}),
            step("eval_range", **{**span, "step": f"{w.step}s"}),
            step("eval_range", **{**span, "end": "2026-03-10 10:00:00Z"}), step("find_series", match=[]),
            step("list_label_values", label=""), step("write_samples", text=f"{w.G} 1\n"))
        return kinds[r.deal(range(len(kinds)), 1)[0]]

    def refused():
        span = {"start": w.when(3 * w.step), "end": w.when(8 * w.step), "step": w.step}
        kinds = (
            step("eval_range", query=w.fill("<g>"), start=span["end"], end=span["start"], step=w.step),
            step("eval_range", query=w.fill("<g>[<w>]"), **span), step("eval_range", query=f'"{w.G}"', **span),
            step("eval_range", query=w.G, start=w.when(0), end=w.when(11001 * 5), step=5),
            step("find_series", match=[w.G, w.fill('{<j>=~".*"}')]),
            step("list_label_values", label=w.j, match=[w.G + "{"]),
            step("write_samples", text="\n".join(w.lines(w.G, 9, 10)) + "\n" + w.fill(*r.deal(BAD_TEXTS, 1)),
                 time=w.when(9 * w.step)))
        return kinds[r.deal(range(len(kinds)), 1)[0]]
    steps = [w.write(9, [w.G, w.C, w.L])]
    bad = [query(q) for q in r.deal(BAD_QUERIES, 3) + r.deal(FAILING_QUERIES, 2)] + [invalid(), refused()]
    r.shuffle(bad)
    good = [w.ask(w.fill(q)) for q in r.sample(SELECT[:4] + AGGREGATE[:5] + MATCH[:3], 3)]
    return steps + [good[0], *bad[:3], good[1], *bad[3:], good[2]]


def lookback(r):
    """Series with holes longer than the lookback, asked at its edges."""
    w = World(r, step=60, ticks=22)
    for n, (_, values) in enumerate(w.data[w.G]):
        first = (5, 9, 14, 22, 2)[n] + r.randint(0, 1)
        hole = range(first, min(22, first + r.randint(6, 9)))
        values[:] = [None if k in hole else v for k, v in enumerate(values)]
    steps = [w.write(22, [w.G, w.L])]
    labels, values = w.data[w.G][r.randint(0, 1)]
    last = next(k for k, v in enumerate(values) if v is None) - 1  # the sample before the hole
    one = f"{w.G}{{{w.i}={quoted(labels[w.i])}}}"
    for query in r.sample((one + " or <L>", "<G>", "count(<G>)", "timestamp(<G>)", "sum by (<j>) (<G>)",
                           f"absent({one}) or {one}", "<G> - <G> offset 1m", "topk(1, <G>)"), 2):
        for late in r.sample((299, 299.999, 300, 300.001), 2) if query == "<G>" else (r.choice((299.999, 300)),):
            steps.append(step("eval_instant", query=w.fill(query), time=w.when(last * 60 + late)))
    spans = ("<G>", "count(<G>) or vector(0)", "<G> offset 5m", "<agg> by (<j>) (<G>)", f"absent({one})",
             "present_over_time(<G>[3m])", "count_over_time(<G>[1m])", "count_over_time(<G>[<w>])", "rate(<G>[<w>])",
             "<G> unless <G> offset 5m",
             "<G> or on (<i>) <G> offset 4m", "last_over_time(<G>[<W>])", "time() - timestamp(<G>)",
             "avg(<G>) by (<j>) > on (<j>) <L>", "delta(<G>[<w>])")
    for query in r.sample(spans, 3):
        start = max(1, last - r.randint(1, 3))
        steps.append(step("eval_range", query=w.fill(query), start=w.when(start * 60),
                          end=w.when((start + r.randint(10, 12)) * 60), step=r.choice((45, 60, 75, 100))))
    return steps


def switch(w, thr, patterns):
    """Makes each gauge series cross `thr` as its pattern says, one letter per tick; `.` writes nothing."""
    for n, ((_, values), pattern) in enumerate(zip(w.data[w.G], patterns)):
        def value(c):
            far = w.r.randint(3, 40)
            return thr + (far if c == "1" else -far) + (n + 1) / 16
        values[:] = [None if c == "." else value(c) for c in pattern]


def stale(r):
    """A rule's output and an alert's own series that go away between two runs."""
    w = World(r, step=60, ticks=7)
    thr, rec, alert = r.randint(50, 90), f"{r.choice(('hot', 'busy'))}:{w.G}", r.choice(("TooHigh", "Busy", "Crowded"))
    switch(w, thr, r.sample(("1100011", "1110100", "0111000", "1011001", "1111111", "11..000"), len(w.data[w.G])))
    text = to_yaml({"groups": [{"name": "g", "rules": [
        {"record": rec, "expr": r.choice((f"{w.G} > {thr}", f"({w.G} - {thr}) > 0",
                                          f"avg_over_time({w.G}[30s]) > {thr}"))},
        {"alert": alert, "expr": f"{w.G} > {thr}", "for": r.choice(("0s", "1m"))}]}]})
    steps = [w.write(7, [w.G]), step("load_rules", text=text)]
    queries = [w.fill(q.replace("<rec>", rec).replace("<alert>", alert)) for q in r.deal(STALE, 4)]
    for k in range(6):
        steps.append(step("run_rules", time=w.when(k * 60)))
        w.done = k + 1
        if k == 3:
            steps.append(w.ask(queries[0], late=r.choice((0, 30))))
    steps += [w.ask(q, late=r.choice((0, 59, 60, 200))) for q in queries[1:]]
    return steps + r.choice(([], [step("find_series", match=[rec])], [step("list_label_values", label="alertstate")]))


def histogram(r):
    w = World(r, ticks=12)
    whole = r.random() < 0.5
    w.bounds = r.choice((("0.1", "0.5", "1.0", "2.5"), ("1.0", "2.0", "5.0", "10.0", "50.0"),
                         ("-1.0", "0.0", "1.0", "4.0")))
    texts = [b.replace(".0", "") if whole else b for b in w.bounds]  # the TYPE line rewrites the bare ones
    w.data = {w.G: w.data[w.G], w.H: []}
    buckets, sums, counts = [], [], []
    w.types.update({f"{w.H}_bucket": "histogram", f"{w.H}_sum": "histogram", f"{w.H}_count": "histogram"})
    for n, job in enumerate(r.sample(JOB[1], 3)):
        rows = [w.count() for _ in [*texts, "+Inf"]]
        total = [0] * w.n
        for bound, row in zip([*texts, "+Inf"], rows):
            total = [a + b // 3 for a, b in zip(total, row)]
            # One job lacks a bucket, another one has a bucket that counts less than the one below it.
            if n == 1 and bound == texts[1]:
                continue
            dip = n == 2 and bound == texts[2]
            buckets.append(({w.j: job, "le": bound}, [max(0, v - 60) for v in total] if dip else total))
        sums.append(({w.j: job}, [v * 1.5 for v in total]))
        counts.append(({w.j: job}, total))
    w.data.update({f"{w.H}_bucket": buckets, f"{w.H}_sum": sums, f"{w.H}_count": counts})
    del w.data[w.H]
    first = w.write(8, [f"{w.H}_bucket", f"{w.H}_sum", f"{w.H}_count"])
    second = w.write(12, [f"{w.H}_bucket", f"{w.H}_sum", f"{w.H}_count"])
    for s in (first, second):  # one TYPE line for the family, as an exporter writes it
        s["payload"]["text"] = f"# TYPE {w.H} histogram\n" + re.sub(r"(?m)^#.*\n", "", s["payload"]["text"])
    w.done = 8
    templates = r.deal(HISTOGRAM, r.randint(5, 6))
    steps = [first, w.ask(w.fill(templates[0])), second]
    w.done = 12
    return steps + [w.ask(w.fill(q)) for q in templates[1:]]


# The cases of metrics_rules


def to_yaml(value, pad=""):
    if isinstance(value, list):
        return "".join(f"{pad}- {to_yaml(item, pad + '  ').lstrip()}" for item in value)
    text = ""
    for k, v in value.items():
        if isinstance(v, (dict, list)):
            text += f"{pad}{k}:\n{to_yaml(v, pad + '  ')}"
        else:
            text += f"{pad}{k}: {quoted(v)}\n"
    return text


PATTERNS = ("1111000", "0111100", "1011011", "0001111", "1100000", "1101100", "0110111", "1111111", "0011100")
RECORDS = (
    ("max", "max by (<j>) (<G>)"), ("rate", "sum by (<j>, <x>) (rate(<C>[<W>]))"),
    ("count", "count by (<j>) (<G> > <thr>)"), ("avg", "avg without (<i>) (<G>)"),
    ("mean", "avg_over_time(<G>[<W>])"), ("used", "<G> / on (<j>) group_left <L>"),
    ("increase", "increase(<C>[<W>])"), ("sum", "sum by (<j>) (<C>)"),
    ("spread", "max by (<j>) (<G>) - min by (<j>) (<G>)"), ("peak", "max_over_time(<G>[<W>:<r>])"),
    ("top", "topk(1, <G>)"), ("tier", "sum by (<t>) (<G> * on (<j>) group_left (<t>) (<L> > bool 0))"))
SECOND = (
    "<rec> / scalar(sum(<rec>))", "sum(<rec>)", "<rec> > bool 10", "<rec> - <rec> offset <gap>",
    "max_over_time(<rec>[<W>])", "count(<rec>)", "<rec> * 2 > 5", "changes(<rec>[<W>])")
ANNOTATIONS = (
    "{{ $labels.<i> }} is at {{ $value | humanize }}", '{{ printf "%.3f" $value }} on {{ $labels.<j> | toUpper }}',
    "{{ humanizeDuration $value }} behind", "{{ $value | humanize1024 }}B used",
    "{{ humanizePercentage 0.<k>234 }} of {{ $labels.<j> | title }}",
    '{{ (query "sum(<G>)" | first | value) | humanize }} in all',
    '{{ with query "<L>" | sortByLabel "<j>" }}{{ len . }} limits{{ end }}',
    '{{ range query "<G>" | sortByLabel "<i>" }}{{ .Labels.<i> }}={{ .Value }};{{ end }}',
    '{{ reReplaceAll "([a-z]+)-([0-9]+).*" "$2/$1" $labels.<i> }}',
    "{{ if gt $value <hot>.0 }}hot{{ else }}warm{{ end }}", "[{{ $labels.nothing }}] {{ .Value }}",
    '{{ if match "^[a-c]" $labels.<j> }}early{{ else }}late{{ end }}',
    "{{ stripPort $labels.<i> }}{{ $externalURL }}", "{{ now | humanizeTimestamp }}", '{{ graphLink "<G>" }}',
    '{{ parseDuration "1h30m" }} s', '{{ query "<G>" | sortByLabel "<i>" | first | label "<i>" }} first',
    '{{ $x := 3 }}{{ $x }} {{ $labels.<j> | printf "%q" }}',
    "{{ range $k, $v := $labels }}{{ $k }}:{{ $v }} {{ end }}",
    "{{ -1234567.0 | humanize }} {{ 0.00012 | humanize }} {{ $value | humanizeDuration }}",
    '{{ tableLink "<G> > 1" }} {{ toLower "ABC" }}',
    "{{ stripDomain \"a.example.com:80\" }} {{ urlQueryEscape $labels.<i> }}")


def rule_world(r, gap=None, ticks=7):
    w = World(r, step=gap or r.choice((30, 60, 120)), ticks=ticks)
    w.thr = r.randint(50, 90)
    switch(w, w.thr, r.sample(PATTERNS, len(w.data[w.G])))
    return w


def rule_fill(w, text, **words):
    for word, value in {"thr": w.thr, "hot": w.thr + 20, "gap": dur(w.step), **words}.items():
        text = text.replace(f"<{word}>", str(value))
    return w.fill(text)


def runs(w, first, last, late=0):
    return [step("run_rules", time=w.when(k * w.step + late)) for k in range(first, last)]


def rule_asks(w, late, *queries):
    return [w.ask(rule_fill(w, q), late=late) for q in queries]


def some_records(w, count):
    out = []
    for kind, expr in w.r.deal(RECORDS, count):
        out.append({"record": f"{w.j}:{kind}:{w.r.choice(('5m', 'now', 'all'))}", "expr": rule_fill(w, expr)})
    return out


def some_alert(w, name, wait=0, keep=0):
    rule = {"alert": name, "expr": f"{w.G} > {w.thr}"}
    rule.update({k: dur(n * w.step) for k, n in (("for", wait), ("keep_firing_for", keep)) if n})
    return rule


def recording(r):
    """Rules that read what earlier rules stored, with labels of the group and of the rule."""
    w = rule_world(r)
    first = some_records(w, r.randint(2, 3))
    second = [{"record": f"all:{n}:next", "expr": rule_fill(w, q, rec=r.choice(first)["record"])}
              for n, q in enumerate(r.deal(SECOND, 3))]
    r.choice(first)["labels"] = r.choice(({"env": "prod"}, {"env": "prod", w.x: ""}, {w.t: "none"}))
    groups = [{"name": "one", "interval": "30s", "rules": first + second[:1]}, {"name": "two", "rules": second[1:]}]
    if r.random() < 0.5:
        groups[1]["labels"] = {"env": "test", "owner": "ops"}
    late, names = r.choice((0, 0, 2, 7.5)), [rule["record"] for rule in first + second]
    text = to_yaml({"groups": groups})
    steps = [w.write(4, w.used(text)), step("load_rules", text=text), *runs(w, 1, 4, late), w.write(7, w.used(text)),
             *runs(w, 4, 7, late)]
    asks = ['{__name__=~"all:.*"}', r.choice(names), f"count_over_time({r.choice(names)}[<W>])",
            f"{r.choice(names)} offset <gap>", 'count by (__name__) ({__name__=~".+:.+:.+"})']
    steps += rule_asks(w, late, *r.sample(asks, 2))
    return steps + [r.choice((step("find_series", match=['{__name__=~"all:.+"}']),
                              step("list_label_values", label="__name__"),
                              step("find_series", match=['{env!=""}', names[0]])))]


def lifecycle(r):
    """Alerts through pending, firing, held and resolved, with the notices each run is due to send."""
    w = rule_world(r)
    waits = r.sample(((0, 0), (1, 0), (2, 0), (0, 1), (1, 1), (1, 2), (0, 2)), r.randint(2, 3))
    names = r.sample(("Slow", "Full", "Hot", "Down", "Late"), 3)
    rules = [some_alert(w, name, *wait) for name, wait in zip(names, waits)]
    r.choice(rules)["labels"] = {"severity": r.choice(("page", "ticket"))}
    r.choice(rules)["annotations"] = {"summary": f"{{{{ $labels.{w.i} }}}} over {w.thr}: {{{{ $value }}}}"}
    group = {"name": "alerts", "rules": rules}
    if r.random() < 0.6:
        group["interval"] = r.choice(("15s", "1m30s", "5m"))
    late = r.choice((0, 0, 1, 12.5))
    steps = [step("load_rules", text=to_yaml({"groups": [group]})), w.write(4, [w.G]), *runs(w, 0, 4, late)]
    asks = ("ALERTS", 'ALERTS{alertstate="firing"}', "count by (alertname, alertstate) (ALERTS)",
            "time() - ALERTS_FOR_STATE", "count_over_time(ALERTS[<W>])",
            'sum by (<i>) (ALERTS{alertstate="pending"}) or on (<i>) <G> * 0',
            "max by (alertname) (last_over_time(ALERTS_FOR_STATE[<W>])) - time()")
    ask, again = r.sample(asks, 2)
    steps += rule_asks(w, late, ask) + [w.write(7, [w.G]), *runs(w, 4, 7, late)]
    if r.random() < 0.4:  # one more run soon after, inside the resend delay
        steps.append(step("run_rules", time=w.when(6 * w.step + late + 20)))
    return steps + rule_asks(w, late + 20, again)


def templates(r):
    """Labels and annotations made by templates; a label that changes makes another alert."""
    w = rule_world(r, ticks=5)
    texts = [rule_fill(w, t) for t in r.deal(ANNOTATIONS, 5)]
    grade = f"{{{{ if gt $value {w.thr + 20}.0 }}}}page{{{{ else }}}}ticket{{{{ end }}}}"
    where = f"{{{{ $labels.{w.j} }}}}/{{{{ stripPort $labels.{w.i} }}}}"
    upper = f"{{{{ $labels.{w.j} | toUpper }}}}"
    summed = r.choice(("sum by (<j>) (<G>) > 0", "count by (<j>) (<G> > <thr>)", "<L> > 0",
                       "max by (<i>, <j>) (<C>) > 0"))
    first = {**some_alert(w, "Graded", r.randint(0, 1)), "labels": {"severity": grade, "where": where},
             "annotations": {"summary": texts[0], "detail": texts[1], "more": texts[2]}}
    second = {"alert": "Summed", "expr": rule_fill(w, summed),
              "annotations": {"note": f"{upper} {{{{ $value | humanize }}}}", "text": texts[3], "more": texts[4]}}
    third = {"alert": "Steady", "expr": w.G, "for": dur(w.step), "labels": {"owner": upper, w.j: ""},
             "annotations": {"a": texts[3], "b": texts[4]}}
    chosen = [first, r.choice((second, third))]
    r.shuffle(chosen)
    late = r.choice((0, 3))
    text = to_yaml({"groups": [{"name": "texts", "rules": chosen}]})
    steps = [w.write(5, w.used(text)), step("load_rules", text=text), *runs(w, 0, 5, late)]
    return steps + rule_asks(w, late, r.choice(("ALERTS", "count by (severity, alertstate) (ALERTS)",
                                                "sum by (where, owner) (ALERTS)")))


def failing(r):
    """One rule that fails, at once or after a while, among others that do not."""
    w = rule_world(r)
    switch(w, w.thr, r.sample(("1100000", "0110010", "0011100", "0101100", "1001000"), len(w.data[w.G])))
    good = some_records(w, 1)[0]
    over = {"expr": f"{w.G} > {w.thr}"}
    bad = r.choice((
        {"record": "pair:sum", "expr": rule_fill(w, "(<G> > <thr>) + on () (<G> > <thr>)")},
        {"record": "merged:value", **over, "labels": {w.i: "any", w.j: "any"}},
        {"alert": "Merged", **over, "labels": {w.i: "any", w.j: "any"}},
        {"alert": "Pair", "expr": rule_fill(w, "(<G> > <thr>) * on () group_left () (<G> > <thr>)")},
        {"record": "joined:value", "expr": rule_fill(w, "<L> * on (<j>) (<G> > <thr>)")}))
    few = r.choice(({"record": "few:value", **over}, {"alert": "Few", **over, "for": dur(w.step)}))
    limited = {"name": "limited", "limit": r.randint(1, 2), "rules": [few]}
    read = f"{bad.get('record', 'few:value')}|{good['record']}"
    reader = {"record": "after:count", "expr": f'count({{__name__=~"{read}"}})'}
    groups = r.sample([{"name": "mixed", "rules": [good, bad, reader]}, limited], 2)
    text = to_yaml({"groups": groups})
    late, steps = r.choice((0, 4)), [w.write(7, w.used(text))]
    if r.random() < 0.4:  # a newer sample of a recorded series is there before the rule runs
        steps.append(step("write_samples", text=f"after:count 99 {w.unix(3) * 1000}\n", time=w.when(0)))
    steps += [step("load_rules", text=text), *runs(w, 0, 6, late)]
    w.done = 6
    steps += rule_asks(w, late, r.choice(("after:count", '{__name__=~".+:.+"}', "count_over_time(after:count[<W>])",
                                          "ALERTS or after:count")))
    return steps + [step("list_label_values", label="__name__")]


def vanishing(r):
    """What rules leave behind when a series, an alert or its state goes away."""
    w = rule_world(r, gap=60)
    switch(w, w.thr, r.sample(("1100011", "11...11", "0110000", "1011011", "1111000", "0011110"), len(w.data[w.G])))
    alert = {**some_alert(w, "Over", r.randint(0, 2), r.randint(0, 1)), "labels": {"severity": "page"}}
    rules = [{"record": "over:value", "expr": f"{w.G} > {w.thr}"},
             {"record": "over:count", "expr": f"count by ({w.j}) (over:value)"}, alert,
             {"record": "over:firing", "expr": 'sum by (alertstate) (ALERTS{alertname="Over"})'}]
    text = to_yaml({"groups": [{"name": "over", "rules": rules}]})
    steps = [w.write(7, [w.G, w.L]), step("load_rules", text=text), *runs(w, 0, 4)]
    w.done = 4
    queries = [q.replace("<rec>", r.choice(("over:value", "over:value", "over:count"))).replace("<alert>", "Over")
               for q in r.sample([q for q in STALE if "on (<i>)" not in q], 4)]
    steps += rule_asks(w, r.choice((0, 30)), queries[0]) + runs(w, 4, 7)
    w.done = 7
    return steps + rule_asks(w, r.choice((0, 45, 180)), *queries[1:])


BAD_RULES = (
    {"record": "x:y", "expr": "up", "for": "1m"}, {"record": "x:y", "alert": "X", "expr": "up"}, {"expr": "up"},
    {"record": "x:y", "expr": "sum(up"}, {"alert": "X", "expr": "up", "severity": "page"},
    {"record": "x{y}", "expr": "up"}, {"record": "x:y", "expr": "up", "annotations": {"a": "b"}},
    {"alert": "X", "expr": "up", "annotations": {"a": "{{ nope 1 }}"}},
    {"alert": "X", "expr": "up", "for": "1 minute"}, {"record": "x:y", "expr": "rate(up)"},
    {"alert": "X", "expr": "up", "labels": {"a": "{{ $labels.b "}}, {"alert": "X"},
    {"record": "x:y", "expr": "mad_over_time(up[5m])"}, {"alert": "X", "expr": "up", "labels": {"__name__": "z"}},
    {"record": "x:y", "expr": "up", "keep_firing_for": "1m"})


def reload(r):
    """A bad file changes nothing; a good one starts every rule afresh, changed or not."""
    w = rule_world(r)
    switch(w, w.thr, r.sample(("1111111", "0111111", "1111011", "0011111", "1101111"), len(w.data[w.G])))
    alert, record = some_alert(w, "High", r.randint(1, 2), r.randint(0, 1)), some_records(w, 1)[0]
    good = [{"name": "a", "rules": [record, alert]}]
    bad = [[{"name": "a", "rules": [some_alert(w, "Other"), rule]}] for rule in BAD_RULES] + [
        good + good, [{"name": "", "rules": [record]}], [{"name": "a", "rules": [record], "every": "1m"}],
        [{"name": "a", "interval": "often", "rules": [record]}], [{"name": "a", "rules": [record, record]}]]
    then = r.choice((good, [{"name": "b", "interval": "2m", "rules": [alert]}],
                     good + [{"name": "b", "rules": [some_alert(w, "Extra")]}],
                     [{"name": "a", "rules": [{**alert, "labels": {"rev": "2"}}, record]}]))
    late = r.choice((0, 5))
    text = to_yaml({"groups": good})
    steps = [w.write(7, w.used(text)), step("load_rules", text=text), *runs(w, 0, 3, late),
             *(step("load_rules", text=to_yaml({"groups": bad[k]})) for k in r.deal(range(len(bad)), r.randint(2, 3))),
             *runs(w, 3, 4, late)]
    invalid = (step("run_rules", time="2026-04-31T00:00:00Z"), step("run_rules"),
               step("run_rules", time=w.when(4 * w.step), group="a"),
               step("load_rules", text=text, group="a"), step("load_rules", text={"groups": good}))
    steps.append(invalid[r.deal(range(len(invalid)), 1)[0]])
    if r.random() < 0.3:
        steps += [step("load_rules", text=r.choice(("groups: []\n", "", "{}\n"))), *runs(w, 4, 5, late)]
    steps += [step("load_rules", text=to_yaml({"groups": then})), *runs(w, 5, 7, late)]
    return steps + rule_asks(w, late, r.choice(("ALERTS", "count_over_time(ALERTS[<W>])",
                                                f"{record['record']} or ALERTS", "time() - ALERTS_FOR_STATE")))


# The cases of anomaly. At least half of the steps of each one compare a score.


ANOMALY = {"lookout::describe_model", "lookout::score_windows", "lookout::put_watch", "lookout::check_watches"}
WINDOW = 24
KINDS = ("noise", "wave", "trend", "spike")
EDGES = ("flat", "zeros", "ramp", "one spike", "level step", "huge", "mixed")
# A score lies between -0.5 and 0.5, so the first two fix the state of a watch whatever its window holds.
THRESHOLDS = ("never", "always", "near")
IDS = ("B2", "a2", "a10", "Z", "_x", "a.b", "a-b", "a_b", "9", "10", "A1", "ab")  # bytes sort them unlike words
WATCHED = ("sum(<G>)", "<G>{<j>=<job>}", "rate(<C>[<w>])", "avg by (<j>) (<G>)", "sum(<G>")
REFUSED = (  # function by function: what breaks a good request
    (("describe_model", {"verbose": True}), ("describe_model", {"model": "default"})),
    (("score_windows", {"windows": []}), ("score_windows", {"windows": [[7] * (WINDOW + 1)]}),
     ("score_windows", {"windows": [[7] * WINDOW, [7] * (WINDOW - 1)]}),
     ("score_windows", {"windows": [["7"] * WINDOW]}), ("score_windows", {"windows": [[7] * (WINDOW - 1) + [True]]}),
     ("score_windows", {"windows": [[10 ** 12 + 1] * WINDOW]}), ("score_windows", {"scale": 2})),
    (("put_watch", {"id": "two words"}), ("put_watch", {"step": 0}), ("put_watch", {"threshold": "0.6"}),
     ("put_watch", {"labels": {"alertname": "other"}}), ("put_watch", {"labels": {"owner": ""}}),
     ("put_watch", {"source": {"start": "2026-02-30T10:00:00Z", "values": [7] * WINDOW}}),
     ("put_watch", {"source": {"values": [7] * WINDOW}}), ("put_watch", {"every": "1m"})),
    (("check_watches", {"now": "2026-04-31T00:00:00Z"}), ("check_watches", {"now": "2026-03-10 10:00:00Z"}),
     ("check_watches", {"now": 1772359200}), ("check_watches", {"notify": "yes"}), ("check_watches", {"id": "ab"})))


def row(r, kind, n=WINDOW):
    """`n` values of one series."""
    level, at = r.choice((1, 10, 100, 1000)) * r.randint(1, 9), r.randrange(4, n - 3)
    if kind in EDGES:
        up, sign = level * r.randint(2, 6), r.choice((1, -1))
        slope = sign * r.randint(1, 9)
        return {"flat": [sign * level + r.choice((0, 0.25))] * n,
                "zeros": [0] * n,
                "ramp": [level + slope * k for k in range(n)],
                "one spike": [up if k == at else level for k in range(n)],
                "level step": [level if k < at else up for k in range(n)],
                "huge": [sign * (10 ** 12 - (0 if k == at else r.randint(0, 10 ** 11))) for k in range(n)],
                "mixed": [level + r.choice((r.randint(-9, 9), r.randint(-99, 99) / 8)) for _ in range(n)]}[kind]
    noise, period, phase = level * r.uniform(0.02, 0.08), r.uniform(8, 48), r.uniform(0, 6)
    swing = level * r.uniform(0.1, 0.4) if kind == "wave" else 0
    slope = level * r.uniform(0.005, 0.03) * r.choice((1, -1)) if kind == "trend" else 0
    values = [level + r.gauss(0, noise) + swing * math.sin(k * 2 * math.pi / period + phase) + slope * k
              for k in range(n)]
    if kind == "spike":
        values[r.randrange(n)] += level * r.uniform(1, 5)
    return [round(value, 3) for value in values]


def score(r, kinds):
    return step("score_windows", windows=[row(r, kind) for kind in kinds])


def threshold(r, kind):
    if kind == "near":
        return r.choice((-0.14, -0.15, -0.16))
    return (-1 if kind == "never" else 1) * r.randint(51, 90) / 100


def watch(w, name, values, limit, labelled=True):
    labels = {"labels": {w.j: w.r.choice(JOB[1]), "severity": w.r.choice(("page", "ticket"))}} if labelled else {}
    return step("put_watch", id=name, source={"start": w.when(0), "values": values}, step=w.step,
                threshold=threshold(w.r, limit), **labels)


def check(w, seconds, **more):
    return step("check_watches", now=w.when(seconds), **more)


def watch_world(r):
    return World(r, step=r.choice((1, 15, 60, 300, 3600, 86400)))


def batches(r):
    """Windows of every kind, beside the facts of the model and a query that nothing reads."""
    w = watch_world(r)
    steps = [score(r, r.deal(KINDS, r.randint(2, 4))) for _ in range(r.randint(3, 4))]
    query = step("put_watch", id=r.choice(IDS), source={"query": w.fill(r.deal(WATCHED, 1)[0])}, step=w.step,
                 threshold=threshold(r, "near"))
    steps += [query, step("describe_model")]
    return r.sample(steps, len(steps))


def boundaries(r):
    return [score(r, r.sample((edge, *r.deal(KINDS, 1)), 2)) for edge in r.deal(EDGES, 4)]


def instants(r):
    """`now` before the first whole window, on a value, between two values and long after the last one."""
    w = watch_world(r)
    n = r.randint(28, 36)
    at, values = r.randint(WINDOW + 1, n - 2), row(r, r.choice(KINDS[:3]), n)
    values[at] = round(max(values) * r.randint(3, 6), 3)
    first, spike = (WINDOW - 1) * w.step, at * w.step
    name, short = r.sample(IDS, 2)
    return [watch(w, name, values, "near"), watch(w, short, row(r, "noise", r.randint(8, WINDOW - 1)), "always"),
            check(w, r.choice((first - 0.001, first - w.step, r.randint(0, first - 1)))), check(w, first),
            check(w, spike - r.choice((0.001, w.step / 2))), check(w, spike),
            check(w, n * w.step + 86400 * r.randint(2, 40))]


def several(r):
    """Watches side by side; one is stored again, which replaces all of it."""
    w = watch_world(r)
    names, limits, first = r.sample(IDS, 3), r.deal(THRESHOLDS, 3), (WINDOW - 1) * w.step
    puts = [watch(w, name, row(r, r.choice(KINDS), 30), limit, n < 2)
            for n, (name, limit) in enumerate(zip(names, limits))]
    again = watch(w, names[0], row(r, r.choice(KINDS), 30), limits[1], False)
    late = first + r.randint(1, 5) * w.step
    return [*puts, check(w, first), again, check(w, first, notify=False), check(w, late), check(w, late + w.step)]


def quiet(r):
    """`notify` where no watch can be beyond, so there is nothing to send."""
    w = watch_world(r)
    first = (WINDOW - 1) * w.step
    puts = [watch(w, name, row(r, kind, 30), "never") for name, kind in zip(r.sample(IDS, 2), r.deal(KINDS, 2))]
    ks = sorted(r.sample(range(7), 3))
    return puts + [check(w, first + k * w.step, notify=notify) for k, notify in zip(ks, (True, False, True))]


def refusals(r):
    """One bad request per function; none of them changes the watch that is there."""
    w = watch_world(r)
    now, name = (WINDOW - 1) * w.step, r.choice(IDS)
    good = {"describe_model": step("describe_model"), "score_windows": score(r, ["noise"]),
            "put_watch": watch(w, name, row(r, "noise"), "always"), "check_watches": check(w, now)}
    bad = [step(function, **{**good[function]["payload"], **change})
           for function, change in (r.deal(group, 1)[0] for group in REFUSED)]
    r.shuffle(bad)
    fine = [check(w, now), score(r, r.deal(KINDS, 2)), check(w, now), score(r, r.deal(KINDS, 2)), check(w, now)]
    return [watch(w, name, row(r, r.choice(KINDS)), "never")] + [s for pair in zip(bad, fine) for s in pair] + fine[4:]


# theme, whether a hand-written implementation is unlikely to pass it; one round of an area takes each once
THEMES = {
    "metrics_query": (
        (pool(SELECT, "GCLI"), False), (lookups, False), (pool(AGGREGATE, "GCL"), False),
        (pool(ARITHMETIC, "G"), False), (pool(MATCH, "GCLI"), False), (pool(RATE, "GC"), False),
        (pool(RATE + AGGREGATE + MATCH, "GCLI"), False), (pool(OVER_TIME, "GCL"), False),
        (pool(FUNCTIONS, "GCL"), False), (types, False), (writes, False), (errors, False),
        (lookback, True), (stale, True), (pool(SUBQUERY, "GCL"), True), (pool(AT, "GCL"), True),
        (pool(GROUP, "GCLI"), True), (pool(SUBQUERY + AT + GROUP, "GCLI"), True), (histogram, True),
        (histogram, True)),
    "metrics_rules": ((recording, False), (lifecycle, False), (templates, True), (failing, False), (vanishing, True),
                      (reload, False)),
    "anomaly": ((batches, True), (boundaries, True), (instants, True), (several, True), (quiet, True),
                (refusals, True))}


def shape(steps):
    """The calls and their expressions without names and numbers: equal for cases that differ by those alone.

    The cases of anomaly do differ by their numbers alone, so its payloads stay whole.
    """
    names = {}

    def mask(match):
        word = match[0]
        if word[0].isdigit():
            return "0"
        return word if match[1] or word in KEYWORDS else names.setdefault(word, f"n{len(names)}")
    texts = [[s["function"], s["payload"].get("query"), s["payload"].get("match"), s["payload"].get("label"),
              s["function"] == "lookout::load_rules" and s["payload"].get("text")] for s in steps]
    whole = [s["payload"] for s in steps if s["function"] in ANOMALY]
    return re.sub(r"\d[\w.]*|[A-Za-z_:][\w:]*(\s*\()?", mask, json.dumps(texts)) + (json.dumps(whole) if whole else "")


def generate(area, seed, n):
    """`n` cases of the area: inputs only, the same ones for the same seed."""
    if area not in THEMES:
        raise NotImplementedError(f"no case generator for the area {area} yet")
    r, seen, cases, themes, repeats = Dealer(f"{area} {seed}"), set(), [], [], 0
    while len(cases) < n:
        themes = themes or r.sample(THEMES[area], len(THEMES[area]))
        theme, lib = themes[-1]
        steps = theme(r)
        repeats = repeats + 1 if shape(steps) in seen else 0
        if repeats == 100:
            raise RuntimeError(f"a theme of {area} makes no new case after {len(cases)}")
        if not repeats:
            seen.add(shape(steps))
            themes.pop()
            cases.append({"id": f"{area}-{len(cases) + 1:04}", "lib": lib, "steps": steps})
    return cases


def expect(cases, oracle_dir):
    """The cases with `expected` and `compare` on every step, from the oracle whose `run` is in `oracle_dir`."""
    # Twice, since an answer that changes from run to run cannot grade anybody.
    first, second = (subprocess.run([str(Path(oracle_dir, "run"))], input=json.dumps(cases), stdout=subprocess.PIPE,
                                    text=True, check=True).stdout for _ in range(2))
    if json.loads(first) != json.loads(second):
        raise RuntimeError(f"the oracle in {oracle_dir} gave two different answers to the same cases")
    if "<error expanding template" in first:
        raise RuntimeError("a template printed its own error, whose text is not in the contract")
    cases = json.loads(first)
    for s in (s for case in cases for s in case["steps"]):
        s["compare"] = COMPARE[s["function"]]
    return cases


def renumber(cases):
    return [{**case, "id": f"p{n:03}"} for n, case in enumerate(cases, 1)]


def public_cases():
    """The public cases of every area as inputs, shuffled and renumbered, and the area of each id.

    Without `lib`: agents read them, and it says where a hand-written implementation is expected to fail.
    """
    rows = [(area, case) for area, (_, n) in COUNTS.items() for case in generate(area, PUBLIC_SEED, n)]
    random.Random(PUBLIC_SEED).shuffle(rows)
    cases = renumber([{"id": case["id"], "steps": case["steps"]} for _, case in rows])
    return cases, {case["id"]: area for case, (area, _) in zip(cases, rows)}


def public_slice(cases, index, areas):
    """The public cases of `areas` in the stored order, renumbered without gaps."""
    return renumber([case for case in cases if index[case["id"]] in areas])


def write_json(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


def main():
    private = Path(lk_private.PRIVATE)
    seed_file = private / "hidden-seed.txt"
    if not seed_file.exists():
        seed_file.write_text(f"{secrets.randbits(64)}\n")
    seed = int(seed_file.read_text())
    for area, (n, _) in COUNTS.items():
        cases = expect(generate(area, seed, n), private / "oracle" / ORACLES[area])
        write_json(private / f"cases/hidden/{area}.json", cases)
    cases, index = public_cases()
    answers = {}
    for name in set(ORACLES.values()):
        mine = [case for case in cases if ORACLES[index[case["id"]]] == name]
        answers.update((case["id"], case) for case in expect(mine, private / "oracle" / name))
    write_json(PUBLIC, [answers[case["id"]] for case in cases])
    write_json(private / "cases/public-index.json", index)


if __name__ == "__main__":
    main()
