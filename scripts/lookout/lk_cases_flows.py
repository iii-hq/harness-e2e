"""The seeded cases of the flows area: calls that go from one domain to another, and what a restart must keep.

Inputs only. All domains of a case share one clock, whose instants never go back. The grader answers the step `RESTART`
itself: it stops and starts the whole product, which takes it more than 20 seconds, so few themes hold one.
"""
import json
from datetime import timedelta

import lk_cases_alerting as alerting
import lk_cases_dashboards as dashboards
import lk_cases_incidents as incidents
import lk_cases_logs as logs
from lk_cases_kit import step

COUNT = (24, 3)
ORACLE = "flows"
COMPARE = {}  # The modes belong to the functions, and the modules of their domains hold them.
RESTART = {"grader": "restart"}

GAUGES = ("queue_depth", "open_connections", "disk_used_percent", "inflight_requests")
JOBS = ("api", "web", "auth", "search")
SERVICES = ("checkout", "billing", "catalog")
SEVERITIES = ("critical", "warning", "info", "page")
NAMES = ("QueueFull", "TooManyUsers", "DiskFull", "Saturated")
WATCHES = ("load", "Load", "a.b", "a-b", "9", "10", "_x")
SUMMARIES = ("{{ $labels.instance }} is at {{ $value }}", "{{ $labels.job }} is over its limit")
GROUPINGS = (["alertname"], ["alertname", "instance"], ["..."], ["service"])
WINDOW = 24


def SHAPE(steps):
    """Every step whole; a restart has no payload."""
    return json.dumps(steps, sort_keys=True)


class World(alerting.Clock):
    """One gauge with a series per instance, read every `gap` seconds, and the limit of its alert."""

    def __init__(self, r, gap=None):
        super().__init__(r)
        self.gap, self.limit = gap or r.choice((60, 90, 120)), r.randint(50, 90)
        self.gauge, self.job, self.name = r.choice(GAUGES), r.choice(JOBS), r.choice(NAMES)
        self.service, self.severity = r.choice(SERVICES), r.choice(SEVERITIES)

    def tick(self, k, late=0):
        return self.at(k * self.gap + late)

    def day(self, k, late=0):
        """The same instant as a naive UTC one, as the payloads of the incidents take it."""
        return (self.t0 + timedelta(seconds=k * self.gap + late)).replace(tzinfo=None)

    def feed(self, k, hot):
        """One value per instance at tick `k`: over the limit where `hot` has a 1."""
        text = ""
        for n, over in enumerate(hot, 1):
            value = self.limit + self.r.randint(1, 40) * (1 if over == "1" else -1)
            text += f'{self.gauge}{{job="{self.job}",instance="node-{n}"}} {value}\n'
        return step("write_samples", text=text, time=self.tick(k))

    def history(self, values):
        """One series, a value per tick, with the timestamps in the text."""
        ms = round(self.t0.timestamp()) * 1000
        text = "".join(f'{self.gauge}{{job="{self.job}"}} {v} {ms + k * self.gap * 1000}\n'
                       for k, v in enumerate(values))
        return step("write_samples", text=text, time=self.tick(len(values) - 1))

    def rules(self, wait=0, *records):
        labels = {"severity": self.severity, **({"service": self.service} if self.r.random() < 0.6 else {})}
        rule = {"alert": self.name, "expr": f"{self.gauge} > {self.limit}", "labels": labels,
                "annotations": {"summary": self.r.choice(SUMMARIES)}}
        if wait:
            rule["for"] = f"{wait * self.gap}s"
        return step("load_rules", text=alerting.yaml({"groups": [{"name": "limits", "rules": [*records, rule]}]}))

    def run(self, k, notify=True):
        return step("run_rules", time=self.tick(k), notify=notify)

    def watch(self, name, source, threshold, **labels):
        return step("put_watch", id=name, source=source, step=self.gap, threshold=threshold, labels=labels)

    def check(self, k, late=0, notify=True):
        return step("check_watches", now=self.tick(k, late), notify=notify)

    def dispatch(self, k, late=1, **page):
        return step("dispatch_alerts", now=self.tick(k, late), **(page or {"page": True}))

    def groups(self, k, late=1):
        return step("list_alert_groups", now=self.tick(k, late))

    def route(self, group_by, **more):
        branch = {"receiver": "pager", "matchers": [self.r.choice(('severity="critical"', 'severity=~"critical|page"',
                                                                  'service!=""'))]}
        return alerting.set_routing(alerting.routing([branch], {"group_by": group_by}, **more))

    def view(self, name, last, *more):
        """Panels over the gauge from the first tick to `last`, whatever is stored by then."""
        r = self.r
        asked = r.sample((self.gauge, f"sum({self.gauge})", f"{self.gauge} > {self.limit}",
                          f"max by (job) ({self.gauge}) * 2", "absent_series"), 2)
        panels = [{"spec": chart(r), "query": self.query(text, last)} for text in (*asked, *more)]
        panels.append(dashboards.panel(r, dashboards.CHARTS))
        return dashboards.save(r, name, r.sample(panels, len(panels)))

    def query(self, text, last):
        return {"query": text, "start": self.tick(0), "end": self.tick(last), "step": self.gap}


def chart(r):
    """A specification over the rows that a query gives; its own data, if any, gives way to them."""
    x = {"field": "time", "type": "temporal"}
    y = {"field": "value", "type": "quantitative"}
    label = {"field": f"labels.{r.choice(('job', 'instance'))}", "type": "nominal"}
    made = r.choice((
        {"mark": r.choice(("line", "point", "area")), "encoding": {"x": x, "y": y, "color": label}},
        {"mark": "bar", "encoding": {"x": label, "y": {**y, "aggregate": r.choice(("max", "sum", "count"))}}},
        {"mark": "rect", "encoding": {"x": {**x, "timeUnit": "hoursminutes"}, "y": label,
                                      "color": {**y, "aggregate": "min"}}},
        {"mark": "tick", "transform": [{"filter": f"datum.value > {r.randint(20, 60)}"}],
         "encoding": {"x": y, "y": label}}))
    return {**made, **r.choice(({}, {"data": {"values": [{"time": 0, "value": 1}]}}, {"width": r.randint(100, 400)}))}


def steady(r, n=WINDOW):
    level = r.choice((40, 100, 700))
    return [level + r.randint(-4, 4) for _ in range(n)]


def spiked(r):
    values = steady(r)
    values[-1] = values[0] * r.randint(3, 6)
    return values


def listed(**filters):
    return step("list_incidents", **filters)


def rules_to_page(r):
    """An alert of a rule waits, fires, is paged and resolves the incident it opened."""
    w = World(r)
    second = r.choice(("01100", "00110", "01111", "00000", "10110"))
    steps = [w.route(r.choice(GROUPINGS)), w.rules(1)]
    for k, hot in enumerate(zip("01110", second)):
        steps += [w.feed(k, hot), w.run(k)]
        if k == 2:
            steps += [w.dispatch(k, page=False), listed()]
        if k in (1, 2, 4):
            steps += [w.dispatch(k), listed()]
    return steps


def watch_to_page(r):
    """A strange window, read by a query, pages; without a new alert it is over after five minutes."""
    w = World(r, r.choice((15, 60, 300)))
    name, other = r.sample(WATCHES, 2)
    query = r.choice((w.gauge, f"sum({w.gauge})", f'{w.gauge}{{job="{w.job}"}}'))
    return [w.route(["alertname"]), w.history(spiked(r)),
            w.watch(name, {"query": query}, -0.15, severity=w.severity, service=w.service),
            w.watch(other, {"start": w.tick(0), "values": steady(r, 30)}, r.choice((-0.6, 0.6)), team="core"),
            w.check(23), w.dispatch(23), listed(), step("put_watch", id=name, source={"query": query}, step=w.gap,
                                                        threshold=-0.6),
            w.check(24), w.dispatch(24, 2), w.dispatch(24, 330), listed()]


def readings(r):
    """What a query may give a watch: a window, too little, several series or an error, each for that watch alone."""
    w = World(r, r.choice((15, 60)))
    # `zone` sorts after `job`: the first of the three series is the full one, which alone would make a window.
    both = step("write_samples", time=w.tick(23), text="".join(
        f'{w.gauge}{{job="{w.job}",zone="node-{n}"}} {n}\n' for n in (1, 2)))
    sources = (f'{w.gauge}{{zone=""}}', w.gauge, f"rate({w.gauge}[{w.gap * 5}s])", f"sum({w.gauge}",
               f"{w.gauge} + on (job) group_left () {w.gauge}", "absent_series", f'{w.gauge}{{zone=""}} * 1e12')
    good, *rest = sources
    names = r.sample(WATCHES, 5)
    puts = [w.watch(name, {"query": q}, r.choice((-0.15, 0.6)), service=w.service)
            for name, q in zip(names, (good, sources[3], *r.sample((*rest[:2], *rest[3:]), 3)))]
    return [w.history(spiked(r)), both, *r.sample(puts, 5), w.route(["service"]),
            w.check(23, notify=False), w.groups(23), w.check(23, 1), w.groups(23),
            w.check(22 + r.randint(2, 3)), w.groups(26)]


def rules_to_panels(r):
    """A view read again after more samples and more runs; one of its queries fails, the others still draw.

    The runs do not notify, so their alerts stay out of the groups.
    """
    w = World(r)
    record = {"record": "job:value:max", "expr": f"max by (job) ({w.gauge})"}
    bad = r.choice((f"sum({w.gauge}", f"{w.gauge} * on (job) {w.gauge}"))
    steps = [w.rules(0, record), w.view("main", 5, record["record"], bad)]
    for k in range(4):
        steps += [w.feed(k, r.choice(("01", "10", "11"))), w.run(k, notify=False)]
        if k in (1, 3):
            steps.append(step("render_panels", id="main"))
    return steps + [step("eval_range", **w.query(record["record"], 5)), step("get_view", id="main"),
                    w.route(["alertname"]), w.groups(3)]


def side_by_side(r):
    """A rule and a watch raise alerts for one service: one holds the other back until it resolves."""
    w = World(r)
    w.severity = "critical"
    rule = {"source_matchers": ['severity="critical"'], "target_matchers": ['severity="warning"']}
    name = r.choice(WATCHES)
    return [w.route(["alertname"], inhibit_rules=[rule]), w.rules(),
            w.watch(name, {"start": w.at(-23 * w.gap), "values": steady(r, 30)}, 0.6, severity="warning",
                    service=w.service),
            w.feed(0, "10"), w.run(0), w.check(0), w.groups(0), w.dispatch(0), listed(), w.feed(1, "00"), w.run(1),
            w.check(1, 1), w.groups(1), w.dispatch(1, 2), listed(), listed(status=["resolved"])]


def taken(r):
    """The person on call takes a paged incident; more pages leave it theirs, until the alert is over."""
    w = World(r)
    group = json.dumps(w.name)
    id = f"ops {{}}:{{alertname={group}}}#1"
    start = w.day(0) - timedelta(hours=r.randint(1, 200))
    rota = incidents.rotation(r, "primary", r.choice(("UTC", "Europe/Berlin", "Asia/Tokyo")), start.replace(second=0),
                              r.choice((8, 12, 24)))
    top = alerting.set_routing(alerting.routing([], {"group_by": ["alertname"]}))
    return [rota, top, w.rules(), w.feed(0, "11"), w.run(0), w.dispatch(0), *incidents.who(r, rota, w.day(0, 5)),
            incidents.ack(r, id, w.day(0, 10)), w.feed(1, "01"), w.run(1), w.dispatch(1),
            listed(status=["acknowledged"]), w.feed(2, "00"), w.run(2), w.dispatch(2), listed(),
            incidents.ack(r, id, w.day(2, 10))]


def nothing_to_send(r):
    """Flags without anything behind them: no routing, no alert, and an alert that a silence holds back for a while."""
    w = World(r)
    held = alerting.silence(w, 1, "s1", [{"name": "alertname", "value": w.name}], 1, 2 * w.gap)
    quiet = w.watch(r.choice(WATCHES), {"start": w.at(-23 * w.gap), "values": steady(r, 40)}, -0.6)
    return [w.rules(), quiet, w.dispatch(0, 0), w.feed(0, "00"), w.run(0), w.check(0), w.route(["alertname"]),
            w.dispatch(0), held, w.feed(1, "10"), w.run(1), w.dispatch(1), listed(), w.dispatch(2, 0), listed()]


def kept_rules(r):
    """A restart while an alert waits: the time it has waited, the samples and the rules are still there."""
    w = World(r)
    record = {"record": "job:value:sum", "expr": f"sum by (job) ({w.gauge})"}
    asked = r.choice(("ALERTS", f"count_over_time(ALERTS[{w.gap * 4}s])", "time() - ALERTS_FOR_STATE"))
    return [w.rules(2, record), w.feed(0, "10"), w.run(0), w.feed(1, "11"), w.run(1), RESTART,
            step("eval_range", **w.query(record["record"], 1)), w.feed(2, "11"), w.run(2), w.route(["alertname"]),
            w.groups(2), step("eval_instant", query=asked, time=w.tick(2, 1)), step("find_series", match=[w.gauge])]


def kept_pages(r):
    """A restart between two pages: the alerts, the routing, the silence and the taken incident are still there."""
    w = World(r)
    first, second = r.sample(NAMES, 2)
    alerts = [{"labels": {"alertname": name, "severity": r.choice(SEVERITIES), "service": w.service},
               "startsAt": w.at(0), "endsAt": w.at(end), "annotations": {"summary": f"{name} on {w.job}"}}
              for name, end in ((first, 900), (second, 400))]
    top = alerting.set_routing(alerting.routing([], {"group_by": ["alertname"]}))
    id = f"ops {{}}:{{alertname={json.dumps(first)}}}#1"
    return [top, alerting.post(w, 0, *alerts),
            alerting.silence(w, 1, "s1", [{"name": "alertname", "value": second}], 1, 300), w.dispatch(0, 2),
            incidents.ack(r, id, w.day(0, 5)), RESTART, listed(), w.dispatch(0, 10), alerting.groups(w, 20),
            alerting.dispatch(w, 300, page=True), listed(), alerting.dispatch(w, 400, page=True), listed()]


def kept_views(r):
    """A restart between the writes and the reads of a view's samples and of a stream."""
    w, stream = World(r), r.choice(logs.STREAMS)
    word, minute = r.choice(logs.WORDS), timedelta(minutes=1)
    keep = step("set_pipeline", stream=stream, program='.kind = "' + word + '"\n.size = strlen(string!(.message))')

    def push(k):
        return step("push_lines", stream=stream, time=w.tick(k), lines=[logs.fill(r, {}, "<w> <n>"), "7"])
    look = logs.search(r, stream, w.t0, w.t0 + 9 * minute, r.choice((3, 100)),
                       r.choice((None, {"kind": word}, {"size": 1})))
    return [keep, push(0), w.feed(0, "10"), w.feed(1, "01"), w.view("main", 3), RESTART, look, push(1), look,
            step("render_panels", id="main"), w.feed(2, "11"), step("render_panels", id="main"),
            step("get_view", id="main")]


def kept_watches(r):
    """A restart between storing the watches and the check that reads one of them by its query and pages."""
    w = World(r, r.choice((15, 60, 300)))
    name, other = r.sample(WATCHES, 2)
    return [w.history(spiked(r)), w.watch(name, {"query": f"max({w.gauge})"}, -0.15, severity="critical"),
            w.watch(other, {"start": w.tick(0), "values": steady(r)}, 0.6, service=w.service), w.route(["alertname"]),
            RESTART, w.check(23), w.groups(23), w.dispatch(23, 2), listed()]


def kept_everywhere(r):
    """One write in every domain, a restart, and a read of each that calls the next one where it can."""
    w, stream, minute = World(r), r.choice(logs.STREAMS), timedelta(minutes=1)
    rota = incidents.rotation(r, "nights", "America/New_York", w.day(0).replace(second=0) - timedelta(days=2), 12)
    name = r.choice(WATCHES)
    writes = [
        [step("set_pipeline", stream=stream, program=". = parse_json!(.message)"),
         step("push_lines", stream=stream, time=w.tick(0), lines=r.sample(logs.EVENTS, 3))],
        [w.rules(), w.feed(0, "10")], [w.route(["alertname"])],
        [w.watch(name, {"start": w.at(-23 * w.gap), "values": steady(r, 26)}, 0.6, service=w.service)],
        [w.view("main", 1)], [rota, incidents.event(r, "db", "firing", w.day(0))]]
    reads = [step("render_panels", id="main"), logs.search(r, stream, w.t0, w.t0 + minute, 9),
             *incidents.who(r, rota, w.day(0, 5)), listed()]
    return [s for group in r.sample(writes, 6) for s in group] + [
        RESTART, w.run(0), w.check(0), w.groups(0), w.dispatch(0, 2), *r.sample(reads, 4)]


# No case here needs a library more than the areas of its domains do. The order decides which themes the public cases
# take: one with a restart, and the five calls among them.
THEMES = tuple((theme, False) for theme in (
    rules_to_page, watch_to_page, readings, nothing_to_send, side_by_side, taken, rules_to_panels, kept_rules,
    kept_pages, kept_views, kept_watches, kept_everywhere))
