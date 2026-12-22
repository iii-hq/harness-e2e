"""The cases of the area dashboards: views of drawn chart specifications, saved, read back and rendered.

Inputs only. Instants, numbers and names are drawn; the shape of each specification is one entry of a pool.
A rendered panel has no query, since that reads another function's data. No object of a specification has a key
that is an integer, or keys whose order would show: a `parse` of two fields, a composite mark grouped by two
channels, a bin of extent and nice, a time unit of unit and step. No selection starts at a date.
"""
from lk_cases_kit import step

COUNT = (60, 6)
ORACLE = "dashboards"
COMPARE = {"lookout::save_view": "exact", "lookout::get_view": "json-canonical",
           "lookout::render_panels": "json-canonical"}

IDS = ("B2", "b2", "a10", "Z", "_x", "a.b", "a-b", "a_b", "9", "10", "main", "Main", "v" * 64)
TITLES = ("Orders", "", "Latency (p95)", "Überblick & \"quotes\"", "a/b  c", "日次", "null")
CATEGORIES = (("service", ("api", "web", "db", "auth")), ("region", ("eu-1", "us-1", "sa-1", "ap-2")),
              ("team", ("core", "edge", "data", "ops")))
GROUPS = (("status", ("ok", "warn", "fail")), ("tier", ("gold", "free", "trial")), ("zone", ("a", "b", "c")))
NUMBERS = ("latency", "load", "requests", "errors", "cost", "size_mb")
TIMES = ("at", "seen", "day")
OPS = ("mean", "sum", "median", "min", "max", "stdev", "q1", "distinct", "variance")
UNITS = ("year", "month", "yearmonth", "hours", "day", "date", "quarter", "yearmonthdate", "monthdate", "week",
         "hoursminutes", "utcmonth", "utcyearmonthdatehours", "dayofyear")
COLORS = ("teal", "#c33", "steelblue", "rgb(20,90,160)", "orange")
SCHEMES = ("blues", "category20", "viridis", "tableau10", "redblue", "set2")


class Sheet:
    """The table of one panel, and the field definitions that a template builds from its columns."""

    def __init__(self, r):
        self.r, self.pick = r, r.choice
        (self.c, self.cs), (self.g, self.gs) = r.choice(CATEGORIES), r.choice(GROUPS)
        self.q, self.p, self.k = r.sample(NUMBERS, 3)
        self.t = r.choice(TIMES)

    def rows(self):
        r = self.r
        return [{self.c: r.choice(self.cs), self.g: r.choice(self.gs), self.q: r.randint(-20, 400),
                 self.p: r.randint(1, 99) + r.choice((0, 0, 0.25, 0.5)), self.k: r.randint(1, 9),
                 self.t: f"2026-{r.randint(1, 12):02}-{r.randint(1, 28):02}T{r.randrange(24):02}:00:00Z"}
                for _ in range(r.randint(2, 5))]

    def data(self):
        if self.r.random() < 0.8:
            return {"values": self.rows()}
        return self.pick(({"url": "data/table.csv"}, {"url": "data/table.json", "format": {"parse": {self.t: "date"}}},
                          {"name": "table"}, {"url": "rows", "format": {"type": "tsv"}}))

    def C(self, **more):
        return {"field": self.c, "type": self.pick(("nominal", "nominal", "ordinal")), **more}

    def G(self, **more):
        return {"field": self.g, "type": "nominal", **more}

    def Q(self, **more):
        return {"field": self.q, "type": "quantitative", **more}

    def P(self, **more):
        return {"field": self.p, "type": "quantitative", **more}

    def K(self, **more):
        return {"field": self.k, "type": "quantitative", **more}

    def T(self, **more):
        return {"field": self.t, "type": "temporal", **more}

    def op(self):
        return self.pick(OPS)

    def n(self, low, high):
        return self.r.randint(low, high)

    def unit(self, **more):
        """A plain chart, for the templates that are about what is around it."""
        return {"mark": self.pick(("bar", "line", "point", "area", "tick")),
                "encoding": {"x": self.pick((self.C, self.T, self.P))(), "y": self.Q(aggregate=self.op())}, **more}

    def scatter(self, **more):
        return {"mark": self.pick(("point", "circle", "square")),
                "encoding": {"x": self.Q(), "y": self.P(), "color": self.G()}, **more}


# One view, drawn straight from its table

CHARTS = (
    lambda s: {"mark": "bar", "encoding": {
        "x": s.C(), "y": s.Q(aggregate=s.op(), stack=s.pick(("zero", "normalize", "center", None, True))),
        "color": s.G()}},
    lambda s: {"mark": {"type": "line", "point": s.pick((True, "transparent", {"filled": False, "size": s.n(20, 90)}))},
               "encoding": {"x": s.T(), "y": s.Q(), "color": s.G()}},
    lambda s: {"mark": {"type": "area", "line": s.pick((True, {"color": s.pick(COLORS)})), "opacity": 0.5,
                        "interpolate": s.pick(("monotone", "step-after"))},
               "encoding": {"x": s.T(), "y": s.Q(aggregate=s.op()), "color": s.G()}},
    lambda s: {"mark": {"type": "point", "filled": s.pick((True, False))}, "encoding": {
        "x": s.Q(), "y": s.P(), "size": s.K(), "shape": s.G(), "color": s.G()}},
    lambda s: {"mark": {"type": "arc", "innerRadius": s.n(0, 60)}, "encoding": {
        "theta": s.Q(aggregate=s.op(), stack=True), "color": s.C(), "order": s.Q(aggregate="sum", sort="descending")}},
    lambda s: {"mark": "rect", "encoding": {"x": s.C(), "y": s.G(), "color": s.Q(aggregate=s.op())}},
    lambda s: {"mark": "bar", "encoding": {"y": s.Q(aggregate=s.op()), "x": s.C(sort=s.pick((
        "-y", "y", "descending", None, list(s.cs[::-1]), {"field": s.p, "op": s.op(), "order": "descending"},
        {"encoding": "y", "order": "descending"})))}},
    lambda s: {"mark": {"type": "text", "dx": s.n(-9, 9), "fontWeight": "bold"}, "encoding": {
        "x": s.C(), "y": s.G(), "text": s.Q(aggregate=s.op(), format=s.pick((".1f", ",d", ".2s", "+.0%")))}},
    lambda s: {"mark": s.pick(("rule", "tick")), "encoding": {
        "x": s.C(), "y": s.Q(aggregate="min"), "y2": {"field": s.q, "aggregate": "max"}, "size": {"value": s.n(1, 5)}}},
    lambda s: {"mark": "trail", "encoding": {"x": s.T(), "y": s.Q(), "size": s.P(), "color": s.G(legend=None)}},
    lambda s: {"mark": {"type": "bar", "cornerRadiusEnd": s.n(1, 8)}, "encoding": {
        "x": s.K(), "x2": {"field": s.p}, "y": s.C(), "strokeDash": s.G()}},
    lambda s: {"mark": "point", "encoding": {"x": s.P(scale={"type": "log", "base": s.pick((2, 10))}), "y": s.Q(
        scale=s.pick(({"type": "symlog", "constant": s.n(1, 9)}, {"type": "pow", "exponent": 3}, {"type": "sqrt"})))}},
    lambda s: {"mark": s.pick(("circle", "line")), "encoding": {
        "x": s.P(scale={"domain": [0, s.n(50, 90)], "clamp": True, "nice": s.pick((True, False, 5))}),
        "y": s.Q(scale={"zero": False, "reverse": s.pick((True, False)), "padding": s.n(2, 20)})}},
    lambda s: {"mark": "rect", "encoding": {"x": s.C(), "y": s.G(), "color": s.Q(scale={
        "type": s.pick(("quantize", "quantile", "threshold")), "domain": [0, s.n(10, 90), 100],
        "scheme": s.pick(SCHEMES)})}},
    lambda s: {"mark": s.pick(("point", "bar")), "encoding": {"x": s.Q(), "y": s.C(), "color": s.G(
        scale=s.pick((None, {"domain": list(s.gs), "range": ["#123", "teal", "gold"]},
                      {"scheme": {"name": s.pick(SCHEMES), "extent": [0.25, 1]}})))}},
    lambda s: {"mark": s.pick(("line", "area")), "encoding": {
        "x": s.T(axis={"format": s.pick(("%b %d", "%H:%M")), "tickCount": {"interval": "month", "step": s.n(1, 4)},
                       "labelAngle": -45}),
        "y": s.Q(axis=s.pick((None, {"orient": "right", "grid": False, "title": None},
                              {"values": [0, s.n(1, 99)], "labelExpr": "datum.value + ' u'"})))}},
    lambda s: {"mark": "point", "encoding": {"x": s.Q(title=s.pick((None, "Load", ["two", "lines"]))), "y": s.P(),
        "color": s.K(legend=s.pick((None, {"orient": "bottom", "title": "K", "format": ".1f"},
                                    {"type": "symbol", "values": [1, s.n(2, 9)]}, {"direction": "horizontal"}))),
        "size": s.K()}},
    lambda s: {"mark": "bar", "encoding": {"x": s.C(), "y": s.Q(), "color": {
        "condition": [{"test": f"datum['{s.q}'] > {s.n(1, 300)}", "value": s.pick(COLORS)},
                      {"test": {"field": s.g, "equal": s.gs[0]}, "value": "black"}], "value": "#ccc"}}},
    lambda s: s.unit(width=s.pick(("container", {"step": s.n(8, 40)}, s.n(100, 600))), height=s.n(50, 400),
                     autosize=s.pick(("fit", {"type": "fit", "contains": "padding"}, "pad")), padding=s.n(0, 20)),
    lambda s: s.scatter(background=s.pick((None, "#eee")), config={
        "axis": {"grid": False, "labelFontSize": s.n(8, 16)}, "axisX": {"labelAngle": s.n(-90, 90)},
        "view": {"stroke": s.pick((None, "red"))}, "legend": {"orient": "top"}, "font": "Georgia",
        "range": {"category": ["#111", "#456", "#89a"]}, "point": {"size": s.n(10, 99)}, "mark": {"tooltip": True}}),
    lambda s: s.unit(title=s.pick(("Plain", ["Two", "lines"], {
        "text": "Load", "subtitle": s.pick(("by day", ["by", "day"])), "anchor": s.pick(("start", "end")),
        "offset": s.n(0, 20)})), description="A chart", usermeta={"owner": s.pick(s.cs)}),
    lambda s: {"mark": {"type": "bar", "tooltip": s.pick((True, None, {"content": "data"}, "fixed"))}, "encoding": {
        "x": s.C(), "y": s.Q(aggregate=s.op()), "tooltip": [s.C(), s.Q(aggregate="mean", format=".2f", title="M")],
        "href": {"value": "https://example.com"}}},
    lambda s: {"mark": "bar", "encoding": {"x": s.C(), "y": s.Q(aggregate=s.op()), "color": s.G(), "xOffset": s.G(
        sort=s.pick((None, "descending")), scale={"paddingInner": 0.25})}},
    lambda s: {"mark": s.pick(("rule", "point")), "encoding": {
        "x": {"datum": s.pick((s.n(1, 90), {"year": 2026, "month": s.n(1, 12), "date": 3}))},
        "y": s.pick(({"value": s.n(1, 99)}, {"value": "height"}, s.Q())), "color": {"value": s.pick(COLORS)}}},
    lambda s: {"data": {"url": "data/world.json", "format": {"type": "topojson", "feature": "countries"}},
               "mark": {"type": "geoshape", "stroke": "white"}, "encoding": {"color": s.Q()},
               "projection": {"type": s.pick(("mercator", "albersUsa", "naturalEarth1")), "rotate": [s.n(-90, 90), 0]}},
    lambda s: {"mark": "circle", "projection": {"type": s.pick(("mercator", "equalEarth"))}, "encoding": {
        "longitude": s.P(), "latitude": s.K(), "size": {"aggregate": "count"}, "color": s.G()}},
    lambda s: {"mark": "point", "encoding": {
        "x": {"field": s.pick(("a\\.b", "a.b", "a[0].b", "x y")), "type": "quantitative"},
        "y": {"field": s.pick(("a-b", "d\\[0\\]", "naïve")), "type": "quantitative", "aggregate": s.op()},
        "color": {"field": "p.q", "type": "nominal"}}},
    lambda s: {"mark": "line", "encoding": {"y": s.Q(), "x": s.T(scale={
        "type": s.pick(("time", "utc")), "nice": s.pick(("month", {"interval": "week", "step": 2})),
        "domain": [{"year": 2026, "month": s.n(1, 5), "date": 1}, {"year": 2026, "month": "dec", "hours": 6}]})}},
    lambda s: {"mark": {"type": s.pick(("line", "area")), "invalid": s.pick((
        "filter", "break-paths-show-domains", "break-paths-filter-domains", "show", None))}, "encoding": {
            "x": s.C(), "color": s.G(), "y": s.Q(impute={"value": s.n(0, 9)})}},
    lambda s: {"params": [{"name": "radius", "value": s.n(1, 20)}, {"name": "twice", "expr": "radius * 2"}],
               "mark": {"type": "bar", "cornerRadius": {"expr": "twice"}, "color": {
                   "gradient": "linear", "stops": [{"offset": 0, "color": "white"}, {"offset": 1, "color": "teal"}]}},
               "encoding": {"x": s.C(), "y": s.Q(aggregate=s.op())}})


def transformed(*steps):
    """The template of a chart over a table that the steps change first."""
    def template(s):
        made = [make(s) for make in steps]
        return {"transform": made, "mark": s.pick(("line", "bar", "point")), "encoding": {
            "x": s.pick((s.C, s.T))(), "y": {"field": made[-1].get("as", s.q), "type": "quantitative"}}}
    return template


def predicate(s):
    return s.pick((
        {"field": s.c, "oneOf": s.r.sample(s.cs, 2)}, {"field": s.q, "range": [s.n(-20, 0), None]},
        {"field": s.t, "timeUnit": "year", "range": [2025, 2026]}, {"field": s.g, "valid": True},
        {"field": s.t, "gte": {"year": 2026, "month": s.n(1, 12)}}, {"field": s.k, "lt": s.n(2, 9)},
        f"datum.{s.p} > {s.n(1, 90)}"))


# One view whose data is computed first: composite marks, bins, time units and transforms

DERIVED = (
    lambda s: {"mark": {"type": "boxplot", "extent": s.pick(("min-max", 1.5, 0))}, "encoding": {
        "x": s.C(), "y": s.Q(), **s.pick(({}, {"color": {"value": s.pick(COLORS)}}))}},
    lambda s: {"mark": {"type": "boxplot", "median": {"color": "red"}, "ticks": s.pick((True, False)),
                        "outliers": s.pick((False, {"size": s.n(5, 50)}))}, "encoding": {"x": s.Q(), "y": s.G()}},
    lambda s: {"mark": {"type": "errorbar", "extent": s.pick(("ci", "stdev", "stderr", "iqr")),
                        "ticks": s.pick((True, {"color": "gold"}))}, "encoding": {"x": s.Q(), "y": s.C()}},
    lambda s: {"mark": {"type": "errorband", "extent": s.pick(("ci", "stdev", "iqr")), "borders": s.pick((
        True, {"strokeDash": [4, 2]}))}, "encoding": {"x": s.T(timeUnit=s.pick(UNITS)), "y": s.Q()}},
    lambda s: {"mark": s.pick(("errorbar", "errorband")), "encoding": {
        "x": s.C(), "y": s.Q(), **s.pick(({"y2": {"field": s.p}}, {"yError": {"field": s.k}},
                                          {"yError": {"field": s.k}, "yError2": {"field": s.p}}))}},
    lambda s: {"mark": {"type": s.pick(("bar", "line")), "tooltip": True}, "encoding": {
        "x": s.T(timeUnit=s.r.deal(UNITS, 1)[0]), "y": s.Q(aggregate=s.op())}},
    lambda s: {"mark": "bar", "encoding": {
        "x": {"field": s.t, "type": "ordinal", "timeUnit": s.r.deal(UNITS, 1)[0]}, "y": {"aggregate": "count"},
        "color": s.G()}},
    lambda s: {"mark": "area", "encoding": {"y": s.Q(aggregate=s.op()), "x": s.T(timeUnit=s.pick((
        {"unit": s.pick(UNITS)}, {"unit": "yearmonth", "utc": True}, "binnedyearmonth")),
        bandPosition=s.pick((0, 0.5)))}},
    lambda s: {"mark": "bar", "encoding": {"x": s.Q(bin=True), "y": {"aggregate": "count"}, "tooltip": [
        s.Q(bin=True), {"aggregate": "count"}]}},
    lambda s: {"mark": s.pick(("bar", "line")), "encoding": {"y": {"aggregate": "count"}, "x": s.Q(bin=s.pick((
        {"maxbins": s.n(5, 40)}, {"step": s.n(2, 25)}, {"extent": [0, s.n(50, 200)]}, {"base": 2}))),
        "color": s.G()}},
    lambda s: {"mark": s.pick(("rect", "circle")), "encoding": {
        "x": s.Q(bin={"maxbins": s.n(5, 40)}), "y": s.P(bin=True), "color": {"aggregate": "count"}}},
    lambda s: {"mark": "bar", "encoding": {"x": s.K(bin=s.pick(("binned", {"binned": True, "step": s.n(1, 5)}))),
                                           "x2": {"field": s.p}, "y": s.Q()}},
    lambda s: {"mark": "point", "encoding": {
        "x": {"field": s.p, "type": "ordinal", "bin": {"maxbins": s.n(3, 9)}}, "y": s.Q(aggregate=s.op()),
        "size": s.K(bin=True), "color": s.Q(bin={"maxbins": s.n(3, 9)})}},
    lambda s: {"mark": "point", "encoding": {
        "x": s.C(), "y": s.Q(aggregate={s.pick(("argmax", "argmin")): s.p}), "color": s.K(aggregate=s.op())}},
    transformed(lambda s: {"aggregate": [{"op": s.op(), "field": s.q, "as": "a"}, {"op": "count", "as": "rows"}],
                           "groupby": [s.c, s.t]}),
    transformed(lambda s: {"filter": predicate(s)}, lambda s: {"calculate": f"datum.{s.q} * {s.n(2, 9)}", "as": "x1"}),
    transformed(lambda s: {"filter": {s.pick(("and", "or")): [predicate(s), {"not": predicate(s)}]}}),
    transformed(lambda s: {"window": [{"op": s.pick(("rank", "row_number", "dense_rank")), "as": "place"},
                                      {"op": "lag", "field": s.q, "param": s.n(1, 3), "as": "before"}],
                           "sort": [{"field": s.q, "order": "descending"}], "groupby": [s.g]}),
    transformed(lambda s: {"window": [{"op": s.op(), "field": s.q, "as": "moving"}], "ignorePeers": True,
                           "frame": s.pick(([None, 0], [-s.n(1, 6), 0], [-2, 2])), "sort": [{"field": s.t}]}),
    transformed(lambda s: {"joinaggregate": [{"op": "sum", "field": s.q, "as": "total"}], "groupby": [s.c]},
                lambda s: {"calculate": f"datum.{s.q} / datum.total", "as": "share"}),
    lambda s: {"transform": [{"fold": [s.q, s.p], **s.pick(({}, {"as": ["key", "value"]}))}], "mark": "line",
               "encoding": {"x": s.T(), "y": {"field": "value", "type": "quantitative"},
                            "color": {"field": "key", "type": "nominal"}}},
    lambda s: {"transform": [{"density": s.q, "groupby": [s.g], "bandwidth": s.n(0, 9), "extent": [0, s.n(100, 400)],
                              "counts": s.pick((True, False))}], "mark": "area", "encoding": {
        "x": {"field": "value", "type": "quantitative"}, "y": {"field": "density", "type": "quantitative"},
        "color": s.G()}},
    lambda s: {"transform": [{s.pick(("regression", "loess")): s.q, "on": s.p, "groupby": [s.g]}], "mark": "line",
               "encoding": {"x": s.P(), "y": s.Q(), "color": s.G()}},
    lambda s: {"transform": [{"quantile": s.q, "step": s.pick((0.25, 0.125)), "as": ["prob", "val"]}], "mark": "point",
               "encoding": {"x": {"field": "prob", "type": "quantitative"},
                            "y": {"field": "val", "type": "quantitative"}}},
    transformed(lambda s: {"impute": s.q, "key": s.t, "groupby": [s.g], **s.pick((
        {"value": 0}, {"method": "mean", "frame": [-s.n(1, 5), s.n(0, 5)]},
        {"method": "max", "keyvals": {"start": 0, "stop": s.n(5, 50), "step": 5}}))}),
    transformed(lambda s: {"lookup": s.c, "default": s.pick(("none", None)), "from": {
        "data": {"values": [{"id": v, "weight": s.n(1, 9)} for v in s.cs[:2]]}, "key": "id", "fields": ["weight"]}}),
    lambda s: {"transform": [{"pivot": s.g, "value": s.q, "groupby": [s.c], "op": s.op(), "limit": s.n(0, 3)}],
               "mark": "bar", "encoding": {"x": s.C(), "y": {"field": s.gs[0], "type": "quantitative"}}},
    lambda s: {"transform": [{"stack": s.q, "groupby": [s.c], "as": ["lo", "hi"], "sort": [{"field": s.g}],
                              "offset": s.pick(("zero", "normalize", "center"))}], "mark": "bar", "encoding": {
        "x": s.C(), "y": {"field": "lo", "type": "quantitative"}, "y2": {"field": "hi"}, "color": s.G()}},
    transformed(lambda s: {"timeUnit": s.pick(UNITS), "field": s.t, "as": "unit"},
                lambda s: {"bin": s.pick((True, {"maxbins": s.n(4, 30)})), "field": s.q, "as": "slot"}),
    lambda s: {"transform": [{"sample": s.n(50, 500)}, {"flatten": [s.k, s.p], "as": ["one", "two"]},
                             {"extent": s.q, "param": "span"}], "mark": "point", "encoding": {
        "x": {"field": "one", "type": "ordinal"}, "y": s.Q(scale={"domain": {"expr": "span"}})}})


# Several views in one: facets, repeats, concatenations and layers

COMPOSED = (
    lambda s: {"mark": "bar", "encoding": {
        "x": s.C(), "y": s.Q(aggregate=s.op()), s.pick(("row", "column")): s.G()}},
    lambda s: {"mark": "point", "encoding": {"x": s.Q(), "y": s.P(), "row": s.G(spacing=s.n(0, 30)), "column": s.C(
        header={"labelAngle": s.n(-90, 90), "titleOrient": "bottom"})}},
    lambda s: {"mark": "area", "encoding": {"x": s.T(), "y": s.Q(aggregate=s.op()), "facet": s.C(
        columns=s.n(1, 3), sort=s.pick(("descending", {"field": s.q, "op": s.op()}, list(s.cs[::-1]))))}},
    lambda s: {"facet": {"row": s.G(), "column": s.C()}, "spec": s.unit(width=s.n(50, 200)), "spacing": {
        "row": s.n(0, 20), "column": s.n(0, 20)}},
    lambda s: {"facet": s.G(header=s.pick((None, {"title": None, "labelOrient": "bottom"}))), "columns": s.n(1, 3),
               "spec": s.scatter(), "align": s.pick(("all", "each", "none")), "bounds": "flush"},
    lambda s: {"facet": {"column": s.G()}, "spec": s.unit(), "resolve": {
        "scale": s.pick(({"x": "independent"}, {"y": "independent"}, {"x": "independent", "y": "independent"}))}},
    lambda s: {"mark": "bar", "encoding": {"x": s.C(), "y": s.Q(aggregate=s.op()), "column": s.G(), "color": s.G()},
               "resolve": {"axis": {"y": "independent"}, "legend": {"color": "independent"},
                           "scale": {"color": "independent"}}},
    lambda s: {"facet": {"row": s.G(sort={"field": s.p, "op": "max", "order": "descending"})}, "spec": {
        "layer": [{"mark": "line", "encoding": {"x": s.T(), "y": s.Q()}},
                  {"mark": "rule", "encoding": {"y": s.Q(aggregate=s.op())}}]}},
    lambda s: {"mark": s.pick(("boxplot", "errorbar")), "encoding": {"x": s.C(), "y": s.Q(), "column": s.G()}},
    lambda s: {"mark": "point", "encoding": {"x": s.Q(), "y": s.P(), "row": {
        "field": s.pick((s.q, s.k)), "type": "quantitative", "bin": {"maxbins": s.n(2, 6)}}, "column": {
        "field": s.t, "type": "ordinal", "timeUnit": s.pick(UNITS)}}},
    lambda s: {"repeat": [s.q, s.p, s.k][:s.n(2, 3)], "columns": s.n(1, 3), "spec": {
        "mark": "bar", "encoding": {"x": {"field": {"repeat": "repeat"}, "type": "quantitative", "bin": True},
                                    "y": {"aggregate": "count"}}}},
    lambda s: {"repeat": {"row": [s.q, s.p], "column": [s.k, s.q]}, "spec": {"mark": "point", "encoding": {
        "x": {"field": {"repeat": "column"}, "type": "quantitative"},
        "y": {"field": {"repeat": "row"}, "type": "quantitative", "aggregate": s.pick((None, "mean"))}}}},
    lambda s: {"repeat": {"layer": [s.q, s.p]}, "spec": {"mark": "line", "encoding": {
        "x": s.T(), "y": {"field": {"repeat": "layer"}, "type": "quantitative", "title": "Both"},
        "color": {"datum": {"repeat": "layer"}, "type": "nominal"}}}},
    lambda s: {"repeat": {"column": [s.c, s.g]}, "spec": {"mark": "bar", "encoding": {
        "x": {"field": {"repeat": "column"}, "type": "nominal", "sort": "-y"}, "y": s.Q(aggregate=s.op())}},
        "resolve": {"scale": {"y": "independent"}}},
    lambda s: {"concat": [s.unit(), s.scatter(), s.unit()], "columns": s.n(1, 3), "spacing": s.n(0, 30)},
    lambda s: {"hconcat": [s.unit(title="Left"), s.scatter(height=s.n(50, 300))], "center": s.pick((True, False)),
               "title": {"text": "Pair", "anchor": "middle"}},
    lambda s: {"vconcat": [s.unit(), {"hconcat": [s.scatter(), s.unit(name="last")]}], "config": {
        "concat": {"spacing": s.n(0, 40)}, "bar": {"color": s.pick(COLORS)}}},
    lambda s: {"hconcat": [s.scatter(), s.scatter()], "resolve": {"scale": {
        "color": s.pick(("independent", "shared")), "x": "shared"}, "legend": {"color": "independent"}}},
    lambda s: {"layer": [{"mark": "bar", "encoding": {"x": s.C(), "y": s.Q(aggregate=s.op())}},
                         {"mark": {"type": "rule", "color": "red"}, "encoding": {"y": s.Q(aggregate="mean")}}]},
    lambda s: {"encoding": {"x": s.T()}, "layer": [
        {"mark": "area", "encoding": {"y": s.Q(aggregate=s.op())}},
        {"mark": {"type": "line", "stroke": s.pick(COLORS)}, "encoding": {"y": s.P(aggregate=s.op())}}],
        "resolve": {"scale": {"y": s.pick(("independent", "independent", "shared"))}}},
    lambda s: {"encoding": {"y": s.C(), "x": s.Q(aggregate=s.op())}, "layer": [
        {"mark": "bar"}, {"mark": {"type": "text", "align": "left", "dx": s.n(1, 9)}, "encoding": {
            "text": s.Q(aggregate="mean", format=".1f")}}]},
    lambda s: {"layer": [s.scatter(), {"data": {"values": [{"limit": s.n(1, 99)}]}, "mark": "rule", "encoding": {
        "y": {"field": "limit", "type": "quantitative"}, "size": {"value": 2}}}]},
    lambda s: {"layer": [{"layer": [{"mark": "line"}, {"mark": "point"}], "encoding": {"x": s.T(), "y": s.Q()}},
                         {"mark": "errorband", "encoding": {"x": s.T(), "y": s.Q()}}], "width": s.n(100, 500)},
    lambda s: {"layer": [
        {"mark": "rect", "encoding": {"x": s.C(), "y": s.G(), "color": s.Q(aggregate=s.op())}},
        {"mark": "text", "encoding": {"x": s.C(), "y": s.G(), "text": {"aggregate": "count"}, "color": {
            "condition": {"test": f"datum['count_*'] > {s.n(1, 9)}", "value": "white"}, "value": "black"}}}],
        "config": {"axis": {"grid": True, "tickBand": "extent"}}},
    lambda s: {"encoding": {"theta": s.Q(aggregate="sum", stack=True), "color": s.C(), "radius": s.P(
        aggregate="max", scale={"type": "sqrt", "zero": True, "rangeMin": s.n(5, 30)})}, "layer": [
        {"mark": {"type": "arc", "stroke": "#fff"}}, {"mark": {"type": "text", "radiusOffset": s.n(5, 20)},
                                                    "encoding": {"text": s.Q(aggregate="sum")}}]},
    lambda s: {"datasets": {"one": s.rows(), "two": s.rows()}, "data": {"name": "one"}, "hconcat": [
        s.unit(), s.unit(data={"name": "two"})]},
    lambda s: {"transform": [{"filter": predicate(s)}], "vconcat": [
        s.unit(transform=[{"calculate": f"datum.{s.p} + 1", "as": "next"}]), s.scatter()]},
    lambda s: {"vconcat": [
        {"facet": {"column": s.G()}, "spec": s.scatter(width=s.n(40, 90))},
        {"repeat": {"column": [s.p, s.k]}, "spec": {"mark": "tick", "encoding": {
            "x": {"field": {"repeat": "column"}, "type": "quantitative"}}}}]},
    lambda s: {"data": {"sequence": {"start": 0, "stop": s.n(5, 50), "step": s.pick((1, 0.5)), "as": "x"}},
               "transform": [{"calculate": "sin(datum.x)", "as": "sin"}], "encoding": {
        "x": {"field": "x", "type": "quantitative"}, "y": {"field": "sin", "type": "quantitative"}},
        "layer": [{"mark": "line"}, {"mark": "point", "transform": [{"filter": f"datum.x > {s.n(1, 4)}"}]}]},
    lambda s: {"layer": [{"data": {"sphere": True}, "mark": {"type": "geoshape", "fill": "aliceblue"}},
                         {"data": {"graticule": {"step": [s.n(5, 30), 10]}}, "mark": "geoshape"}],
               "projection": {"type": s.pick(("orthographic", "naturalEarth1"))}})


def point(**more):
    return {"name": "pick", "select": {"type": "point", **more}}


def brush(**more):
    return {"name": "brush", "select": {"type": "interval", **more}}


def lit(s, param, **more):
    """A color that a selection decides."""
    return {"condition": {"param": param, **s.pick((s.G(), {"value": s.pick(COLORS)})), **more}, "value": "lightgray"}


def lighted(params, param):
    """The template of a scatter plot whose color follows a selection."""
    def template(s):
        chart = s.scatter(params=[params(s)])
        chart["encoding"]["color"] = lit(s, param, **s.pick(({}, {"empty": False})))
        return chart
    return template


# What a reader can do: selections, bindings and the views that follow them

SELECTIONS = (
    lighted(lambda s: point(), "pick"),
    lighted(lambda s: point(fields=[s.g], toggle=s.pick((False, True, "event.altKey"))), "pick"),
    lighted(lambda s: point(encodings=["color"], on="pointerover", clear=s.pick(("pointerout", False))), "pick"),
    lighted(lambda s: point(nearest=True, on=s.pick(("pointerover", "click", "dblclick"))), "pick"),
    lighted(lambda s: {**point(fields=[s.g]), "bind": "legend"}, "pick"),
    lighted(lambda s: {**point(fields=[s.g]), "bind": {"legend": "dblclick"}}, "pick"),
    lighted(lambda s: {**point(fields=[s.g]), "value": s.pick((s.gs[0], [{s.g: s.gs[1]}])),
                       "bind": {"input": "select", "options": [None, *s.gs], "name": "Group "}}, "pick"),
    lighted(lambda s: {**point(fields=[s.k, s.p]), "bind": {
        s.k: {"input": "range", "min": 1, "max": s.n(5, 9), "step": 1}, s.p: {"input": "number"}}}, "pick"),
    lighted(lambda s: brush(), "brush"),
    lighted(lambda s: brush(encodings=[s.pick("xy")], zoom=s.pick((True, False)), translate=False), "brush"),
    lighted(lambda s: {**brush(encodings=["x"]), "value": {"x": [s.n(-20, 50), s.n(60, 400)]}}, "brush"),
    lighted(lambda s: brush(mark={"fill": s.pick(COLORS), "fillOpacity": 0.25, "stroke": "black"}, clear=False),
            "brush"),
    lighted(lambda s: brush(on="[pointerdown[event.shiftKey], pointerup] > pointermove", translate=s.pick((
        True, "[pointerdown[!event.shiftKey], pointerup] > pointermove")), zoom="wheel![event.shiftKey]"), "brush"),
    lambda s: s.scatter(params=[{"name": "grid", "select": s.pick(("interval", {
        "type": "interval", "encodings": [s.pick("xy")]})), "bind": "scales"}]),
    lambda s: {**s.scatter(params=[point(), brush()]), "encoding": {
        "x": s.Q(), "y": s.P(), "color": lit(s, "brush"), "size": {
            "condition": {"param": "pick", "empty": False, "value": s.n(100, 300)}, "value": s.n(10, 50)},
        "opacity": {"condition": {"test": {"or": [{"param": "pick"}, {"param": "brush"}]}, "value": 1},
                    "value": 0.25}}},
    lambda s: {"params": [{"name": "top", "value": s.n(1, 50), "bind": {"input": "range", "min": 0, "max": 99}}],
               "transform": [{"filter": f"datum.{s.p} < top"}], **s.unit()},
    lambda s: {"params": [{"name": "kind", "value": s.cs[0], "bind": {"input": "radio", "options": list(s.cs)}},
                          {"name": "on", "value": True, "bind": {"input": "checkbox"}}],
               "mark": {"type": "bar", "opacity": {"expr": "on ? 1 : 0.5"}}, "encoding": {
        "x": s.C(), "y": s.Q(aggregate=s.op()), "color": {
            "condition": {"test": f"datum.{s.c} == kind", "value": "teal"}, "value": "gray"}}},
    lambda s: {"vconcat": [
        {"mark": "area", "encoding": {"x": s.T(scale={"domain": {"param": "brush"}}, axis={"title": ""}), "y": s.Q()}},
        {"mark": "area", "height": s.n(30, 90), "params": [brush(encodings=["x"])],
         "encoding": {"x": s.T(), "y": s.Q()}}]},
    lambda s: {"hconcat": [s.scatter(params=[brush()]), {
        "transform": [{"filter": s.pick(({"param": "brush"}, {"param": "brush", "empty": False},
                                         {"not": {"param": "brush"}}))}],
        "mark": "bar", "encoding": {"x": {"aggregate": "count"}, "y": s.C()}}]},
    lambda s: {"hconcat": [{"mark": "bar", "params": [point(encodings=["x"])], "encoding": {
        "x": s.C(), "y": s.Q(aggregate=s.op())}}, s.unit(transform=[{"filter": {"param": "pick"}}])]},
    lambda s: {"repeat": {"column": [s.q, s.p]}, "spec": {
        "params": [brush(resolve=s.pick(("union", "intersect", "global")))], "mark": "point", "encoding": {
            "x": {"field": {"repeat": "column"}, "type": "quantitative"}, "y": s.K(), "color": lit(s, "brush")}}},
    lambda s: {"facet": {"column": s.G()}, "spec": {
        "params": [s.pick((brush, point))(resolve=s.pick(("union", "intersect", "global")))], "mark": "circle",
        "encoding": {"x": s.Q(), "y": s.P()}}},
    lambda s: {"repeat": {"row": [s.q, s.p]}, "spec": {
        "params": [{"name": "zoom", "select": {"type": "interval", "resolve": "global"}, "bind": "scales"}],
        "mark": "point", "encoding": {"x": s.K(), "y": {"field": {"repeat": "row"}, "type": "quantitative"}}}},
    lambda s: {"params": [{**brush(encodings=["x"]), "views": ["low"]}], "vconcat": [
        s.scatter(name="high"), s.scatter(name="low", transform=[{"filter": {"param": "brush"}}])]},
    lambda s: {"encoding": {"x": s.T(), "y": s.Q()}, "layer": [
        {"mark": "line", "encoding": {"color": s.G()}},
        {"mark": "rule", "params": [point(nearest=True, on="pointerover", fields=[s.t], clear="pointerout")],
         "encoding": {"y": {"value": 0}, "opacity": {
             "condition": {"param": "pick", "empty": False, "value": 0.5}, "value": 0}}}]},
    lambda s: {"layer": [{"params": [brush(encodings=["x"])], "mark": "bar", "encoding": {
        "x": s.C(), "y": s.Q(aggregate="mean")}}, {"transform": [{"filter": {"param": "brush"}}], "mark": "rule",
                                                  "encoding": {"y": s.Q(aggregate="mean")}}]},
    lambda s: {"layer": [{"params": [point(nearest=True, on="pointerover", encodings=["x"])], "mark": "point",
                          "encoding": {"x": s.T(), "y": s.Q()}},
                         {"transform": [{"lookup": s.c, "from": {"param": "pick", "key": s.c}}], "mark": "line",
                          "encoding": {"x": s.T(), "y": s.P()}}]},
    lambda s: {"mark": "bar", "params": [brush(encodings=["x"])], "encoding": {
        "x": s.Q(bin={"maxbins": s.n(5, 30)}), "y": {"aggregate": "count"}, "color": lit(s, "brush")}},
    lambda s: {"mark": "bar", "params": [point(encodings=["x"])], "encoding": {
        "x": s.T(timeUnit=s.pick(UNITS)), "y": s.Q(aggregate=s.op()), "color": lit(s, "pick")}},
    lambda s: {**s.scatter(params=[point(), brush()]), "config": {"selection": {
        "point": {"on": "dblclick"}, "interval": {"mark": {"fill": s.pick(COLORS)}, "zoom": False}}}})

# Specifications that look wrong, whether the compiler takes them or not

FAULTY = (
    lambda s: {},
    lambda s: {"encoding": {"x": s.C(), "y": s.Q()}},
    lambda s: s.unit(mark=s.pick(("bars", "Bar", "pie", "column"))),
    lambda s: {"mark": {"color": s.pick(COLORS)}, "encoding": {"x": s.C()}},
    lambda s: {"layer": [{"mark": "bar", "encoding": {"x": s.C()}}, {"encoding": {"y": s.Q()}}]},
    lambda s: {"mark": "bar", "encoding": {"x": {"field": s.c, "type": s.pick(("category", "number", "date"))}}},
    lambda s: {"mark": "boxplot", "encoding": {"x": s.C(), "y": s.G()}},
    lambda s: s.unit(transform=[{"filter": s.pick((f"datum.{s.q} >", f"datum.{s.q} > 1 &&", "(1"))}]),
    lambda s: {"mark": "errorbar", "encoding": {
        "x": s.C(), "y": s.Q(), "y2": {"field": s.p}, "yError": {"field": s.k}}},
    lambda s: {"mark": "errorband", "encoding": {"x": s.C(), "y": s.Q(), "yError2": {"field": s.k}}},
    lambda s: s.unit(params=[point()], transform=[{"filter": {"param": s.pick(("pic", "Pick", "other"))}}]),
    lambda s: {"concat": [s.unit(), {}]},
    lambda s: s.scatter(transform=[{"filter": {"field": s.t, "equal": {"year": 2026, "month": s.pick((
        "octember", "xyz"))}}}]),
    lambda s: {"mark": "bar", "encoding": {"x": s.C(), "y": s.Q(), s.pick(("z", "colour", "X")): s.G()}},
    lambda s: {"mark": "bar", "encoding": {"x": s.C(), "y": s.Q(aggregate=s.pick(("avg", "p95", "total")))}},
    lambda s: s.unit(transform=[{s.pick(("sort", "derive", "rename")): s.q, "as": "z"}]),
    lambda s: {"mark": "bar", "encodings": {"x": s.C(), "y": s.Q()}},
    lambda s: {"mark": s.pick(("point", "bar", "line", "arc"))},
    lambda s: {"mark": "bar", "encoding": {"x": s.C(), "y": s.Q(), "shape": s.G(), "theta": s.P()}},
    lambda s: {"mark": "line", "encoding": {"x": {"field": s.q}, "y": {"type": "quantitative"}}},
    lambda s: s.unit(width=-s.n(1, 50), theme="dark", version=s.n(1, 9)),
    lambda s: {"mark": "point", "encoding": {"x": s.Q(scale={"type": s.pick(("logarithmic", "band"))}), "y": s.P()}},
    lambda s: {"mark": "bar", "encoding": {"x": s.C(sort={"field": "missing"}), "y": s.Q(stack="sideways")}},
    lambda s: {"facet": {"row": s.G()}, "spec": {"mark": "nothing", "encoding": {}}})

QUERIES = ("up", "sum(load)", "rate(requests_total[5m])", "avg by (job) (load{zone=\"a\"})", "sum(load", "", "a > > b")


def spec(s, template):
    made = template(s)
    return made if not made or "data" in made or s.r.random() < 0.05 else {"data": s.data(), **made}


def panel(r, pool):
    return {"spec": spec(Sheet(r), r.deal(pool, 1)[0])}


def instant(r, month=None):
    second = f"{r.randrange(60):02}" + r.choice(("", "", ".5", ".250"))
    return (f"2026-{month or r.randint(1, 6):02}-{r.randint(1, 28):02}T{r.randrange(24):02}:{r.randrange(60):02}:"
            f"{second}{r.choice(('Z', 'Z', '+02:00', '-05:30'))}")


def query(r):
    return {"query": r.deal(QUERIES, 1)[0], "start": instant(r), "end": instant(r, 7),
            "step": r.choice((1, 15, 60, 3600))}


def save(r, name, panels, change=()):
    return step("save_view", **{"id": name, "title": r.choice(TITLES), "panels": panels, **dict(change)})


def rendered(pool):
    """The theme of three views of one panel each, so that each specification counts for itself."""
    def theme(r):
        names = r.sample(IDS, 3)
        renders = [step("render_panels", id=name) for name in r.sample(names, 3)]
        return [save(r, name, [panel(r, pool)]) for name in names] + renders
    return theme


BAD_IDS = ({"id": "two words"}, {"id": ""}, {"id": "a/b"}, {"id": "v" * 65}, {"id": 7}, {"id": "main", "verbose": True},
           {"view": "main"}, {"id": None}, {"id": "main", "start": "2026-03-01T00:00:00Z"})


TAILS = ("unknown", "refused", "read")


def mixed(r):
    """Faulty panels beside good ones, a view that is replaced after a render, and one request more."""
    name, other, missing = r.sample(IDS, 3)
    first = [panel(r, pool) for pool in r.sample((FAULTY, r.choice((CHARTS, DERIVED)), FAULTY), 3)]
    second = [panel(r, pool) for pool in r.sample((FAULTY, r.choice((COMPOSED, SELECTIONS))), 2)]
    third = [panel(r, r.choice((CHARTS, COMPOSED)))] if r.random() < 0.75 else []
    render = step("render_panels", id=name)
    tail = {"unknown": step("render_panels", id=missing), "read": step("get_view", id=name),
            "refused": step("render_panels", **r.choice(BAD_IDS))}[r.deal(TAILS, 1)[0]]
    return [save(r, name, first), render, save(r, other, third), step("render_panels", id=other),
            save(r, name, second), render, tail]


BAD_VIEWS = (
    {"id": "two words"}, {"id": "v" * 65}, {"title": None}, {"title": 7}, {"panels": {}}, {"panels": None},
    {"panels": [{}]}, {"panels": [{"spec": "bar"}]}, {"panels": [{"spec": None}]}, {"panels": [{"spec": []}]},
    {"panels": [{"spec": {}, "title": "x"}]}, {"owner": "me"}, {"panels": [{"spec": {}}, {"spec": {}, "query": "up"}]},
    {"panels": [{"spec": {}, "query": None}]})
BAD_QUERIES = (
    {"step": 0}, {"step": "15"}, {"step": 1.5}, {"start": "2026-02-30T10:00:00Z"}, {"end": "2026-13-01T00:00:00Z"},
    {"end": "2026-06-31T00:00:00+02:00"}, {"start": "2026-03-10 10:00:00Z"}, {"start": 1772359200}, {"query": 5},
    {"end": "2026-06-01T25:00:00Z"}, {"zone": "x"}, {"start": "2026-03-10T10:00:00"})


def stored(r):
    """Views and their queries read back, across a replacement and requests that must change nothing."""
    name, other, missing = r.sample(IDS, 3)
    pools = [CHARTS, DERIVED, COMPOSED, SELECTIONS]

    def make(n):  # with `choice`, so that the decks of the rendered themes still go through every template
        return [{"spec": spec(Sheet(r), r.choice(r.choice(pools))), **({"query": query(r)} if r.random() < 0.6 else {})}
                for _ in range(n)]
    asked = [{"spec": {"mark": "line"}, "query": {**query(r), **bad}} for bad in r.deal(BAD_QUERIES, 2)]
    read = step("get_view", id=name)
    # A rejected request names the stored view where it can, so a worker that stores it anyway shows.
    refused = [*[save(r, name, [bad]) for bad in asked], *[save(r, name, make(1), bad) for bad in r.deal(BAD_VIEWS, 2)],
               step("get_view", **r.deal(BAD_IDS, 1)[0]), step("get_view", id=missing)]
    return [save(r, name, make(2)), save(r, other, make(r.randint(0, 1))), *r.sample(refused, 6), read,
            save(r, name, make(r.randint(1, 3))), read, step("get_view", id=other)]


THEMES = ((rendered(CHARTS), True), (rendered(DERIVED), True), (rendered(COMPOSED), True), (rendered(SELECTIONS), True),
          (mixed, True), (stored, False))
