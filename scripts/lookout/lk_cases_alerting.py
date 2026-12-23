"""The seeded cases of the alerting area: routing trees, stored alerts, silences and notification texts. Inputs only."""
import copy
import json
from datetime import datetime, timedelta, timezone

from lk_cases_kit import step

COUNT = (120, 12)  # hidden, public
ORACLE = "alerting"
COMPARE = {f"lookout::{name}": "json-canonical" for name in (
    "set_routing", "post_alerts", "list_alert_groups", "put_silence", "render_notification", "dispatch_alerts")}

ZERO = "0001-01-01T00:00:00Z"
RECEIVERS = ("ops", "pager", "team.core", "night+shift", "web (eu)")
ALERTS = ("DiskFull", "HighLatency", "NodeDown", "QueueStuck", "CertExpiring", "ErrorBudgetBurn")
LABELS = {"job": ("api", "web", "auth"), "instance": ("db-1:9100", "db-12:9100", "edge-7:80"),
          "severity": ("critical", "page", "warning", "info"), "team": ("core", "data"),
          "zone": ("eu-west-1", "eu-north-1", "us-east-1")}
ODD = {"rack id": ("r 7", "r 12"), "größe": ("xl", "s"), "k8s.pod": ("web-5f", "api-0"), "note": ("a=b", 'say "hi"'),
       "code": ("500", "404")}
SUMMARIES = ('disk at 91% on "db-1"', "latency > 2s & rising", "first line\nsecond line", "größe 12", "gone")

MATCHERS = (
    'severity="critical"', 'severity=~"critical|page"', "severity=~critical|page", 'job!="web"', 'job!~"a.*"',
    "team=core", 'team=~"core|"', 'instance=~"db-[0-9]+:9100"', r'instance=~"db-\d+:.*"', 'zone=""', 'zone!=""',
    'zone=~"eu-(west|north)-1"', '"rack id"="r 7"', 'größe=~"x?l"', 'k8s.pod=~"web-.+"', "note=a=b",
    r'note="say \"hi\""', 'severity="critical",team="core"', '{job="api",zone=~"eu.*"}', ' job = "auth" ',
    r'größe="\u0078l"', r'zone="eu\u002dwest-1"')
PLAIN = MATCHERS[:12]  # one matcher each, without quoted names or escapes
OLD_MATCHERS = ({"match": {"severity": "critical"}}, {"match": {"job": "api", "code": 500}},
                {"match_re": {"job": "(api|web)", "zone": "eu.*"}},
                {"match": {"team": "core"}, "match_re": {"severity": "page|critical"}, "matchers": ['zone!=""']})
GROUPINGS = (["alertname"], ["zone", "job"], ["..."], [], ["rack id", "alertname"], ["severity", "größe", "job"])
INTEGRATIONS = ({"webhook_configs": [{"url": "http://hook.example/a", "send_resolved": False}]},
                {"webhook_configs": [{"url_file": "hook.url"}]}, {"pagerduty_configs": [{"routing_key": "k1"}]},
                {"slack_configs": [{"channel": "#ops"}]}, {"email_configs": [{"to": "ops@lookout.example"}]},
                {"labels": {"tier": "gold"}})
SHARED = {"resolve_timeout": "10m", "slack_api_url": "http://chat.example/hook", "smtp_smarthost": "mail.example:25",
          "smtp_from": "lookout@lookout.example"}


def receivers(at, value):
    return ("receivers", at), value


def interval(**fields):
    return ("time_intervals",), [{"name": "nights", "time_intervals": [fields]}]


BAD_CONFIGS = (  # where a good configuration breaks and what stands there; no path: the whole text
    ((), ""), ((), "route:\n\treceiver: ops\n"), ((), "receivers:\n  - name: ops\n"),
    ((), "route:\n  receiver: ops\n  receiver: ops\nreceivers:\n  - name: ops\n"),
    ((), "route: {receiver: ops}\nroute: {receiver: ops}\nreceivers: [{name: ops}]\n"),
    (("route", "receiver"), "nobody"), (("route", "receiver"), ""), (("route", "routes", 0, "receiver"), "nobody"),
    (("route", "matchers"), ['job="api"']), (("route", "match"), {"job": "api"}), (("route", "continue"), True),
    (("route", "mute_time_intervals"), ["nights"]), (("route", "routes", 1, "active_time_intervals"), ["nights"]),
    (("route", "groupby"), ["job"]), (("route", "group_by"), ["...", "job"]), (("route", "group_by"), ["job", "job"]),
    (("route", "group_interval"), "0s"), (("route", "repeat_interval"), "0s"), (("route", "group_wait"), "soon"),
    (("route", "routes", 0, "matchers"), ['job=~"("']), (("route", "routes", 0, "matchers"), ["job"]),
    (("route", "routes", 1, "matchers"), ['job="a"b"']), (("route", "routes", 1, "match_re"), {"job": "[a"}),
    (("route", "routes", 0, "match"), {"rack id": "r 7"}),
    (("global",), {"resolve_timeout": "1.5h"}), (("inhibit_rules",), [{"source_matchers": ["=x"], "equal": ["job"]}]),
    receivers(3, {"name": "ops"}), receivers(0, {"name": "ops", "slack_configs": [{"channel": "#ops"}]}),
    receivers(0, {"name": "ops", "webhook_configs": [{"send_resolved": True}]}),
    receivers(0, {"name": "ops", "webhook_configs": [{"url": "http://hook.example/a", "url_file": "hook.url"}]}),
    receivers(0, {"name": "ops", "email_configs": [{"to": "ops@lookout.example"}]}),
    receivers(0, {"name": "ops", "pagerduty_configs": [{"severity": "critical"}]}),
    interval(times=[{"start_time": "18:00", "end_time": "08:00"}]), interval(weekdays=["monday:funday"]),
    interval(times=[{"start_time": "18:00", "end_time": "25:00"}]), interval(days_of_month=["9:3"]),
    interval(days_of_month=["-2:5"]), interval(months=["march:january"]), interval(years=["2027:2026"]),
    interval(location="Mars/Base"))
BAD_TEMPLATES = ('{{ define "x" }}open', "{{ nosuch .Status }}", "{{ if }}x{{ end }}", "{{ end }}", '{{ "open }}')

REPOSTS = ("again", "later end", "earlier end", "ends now", "ends now, starts early", "starts early", "starts later",
           "long over", "zero")
REJECTED = ("no label", "empty values", "backwards", "empty name", "starts after its end", "annotation without name")

FILTERS = ('severity="critical"', 'severity=~"crit"', 'severity=~"crit.*|page"', 'job!="api"', 'job!~"a.*"',
           'zone=""', 'zone!=""', 'zone=~""', 'zone!~""', 'zone=~".*"', 'zone=~".+"', "team=core", '"rack id"=~"r.*"',
           "größe=xl", "note=a=b", r'instance=~"db-\d+:9100"', 'alertname=~"(?i)disk.*"', "job=api,team=core",
           'k8s.pod!=""', 'missing!="x"', 'missing="x"', "job=~api|web")
BAD_FILTERS = ("severity", 'job=~"("', '{job="api"}', 'job="api",team="core"', "=x", '"job"="api', 'job=="api"b"',
               'zone!~"*"')
RECEIVER_PATTERNS = ("ops", "op", "ops|pager", "team.core", "p.*", "(?i)OPS", r"web \(eu\)", "web (eu)", ".*[a-t]$")
BAD_RECEIVER_PATTERNS = ("(", "[a", "*ops", "a{2,1}", "(?<x")
FLAGS = ({}, {"active": False}, {"silenced": False}, {"inhibited": False}, {"active": False, "silenced": False},
         {"silenced": True, "inhibited": False})

INHIBIT = (
    {"source_matchers": ['severity="critical"'], "target_matchers": ['severity=~"warning|info"'], "equal": ["job"]},
    {"source_matchers": ['severity=~"critical|warning"'], "target_matchers": ['severity=~"warning|info"'],
     "equal": ["zone"]},
    {"source_matchers": ["alertname=NodeDown"], "target_matchers": ["alertname!=NodeDown"], "equal": ["instance"]},
    {"source_matchers": ['severity="critical"'], "target_matchers": ['severity="info"']},
    {"source_match": {"severity": "critical"}, "target_match_re": {"severity": "warn.*"}, "equal": ["job", "rack id"]},
    {"source_matchers": ['severity="critical",job=~".+"'], "target_matchers": ['severity="warning"'],
     "equal": ["zone", "instance"]})

SILENCES = (
    [{"name": "severity", "value": "critical"}], [{"name": "job", "value": "a.*", "isRegex": True}],
    [{"name": "job", "value": "a", "isRegex": True}], [{"name": "job", "value": "web", "isEqual": False}],
    [{"name": "zone", "value": "eu-.*", "isRegex": True, "isEqual": False}],
    [{"name": "zone", "value": "", "isEqual": False}],
    [{"name": "missing", "value": ".*", "isRegex": True, "isEqual": False}],
    [{"name": "missing", "value": "x", "isEqual": False}],
    [{"name": "severity", "value": "critical|page", "isRegex": True}, {"name": "zone", "value": ".*", "isRegex": True}],
    [{"name": "missing", "value": ""}, {"name": "job", "value": "api", "isRegex": False, "isEqual": True}],
    [{"name": "rack id", "value": "r 7"}])
BAD_SILENCES = (  # the matchers, then the start and the end in seconds from `now`
    ([{"name": "job", "value": ".*", "isRegex": True}], 0, 600), ([{"name": "job", "value": ""}], 0, 600),
    ([{"name": "job", "value": "x*", "isRegex": True}, {"name": "zone", "value": ""}], 0, 600),
    ([{"name": "job", "value": "api|", "isRegex": True}], 0, 600),
    ([{"name": "job", "value": "(", "isRegex": True}], 0, 600), ([{"name": "", "value": "x"}], 0, 600),
    ([{"name": "job", "value": "api"}], 600, 600), ([{"name": "job", "value": "api"}], 600, 300),
    ([{"name": "job", "value": "api"}], -600, -1), ([{"name": "job", "value": "api"}], -600, -600))

ZONES = ((None, 0, 0), ("UTC", 0, 0), ("Asia/Tokyo", 540, 540), ("Asia/Kolkata", 330, 330),
         ("America/New_York", -300, -240))  # minutes from UTC in January and in June
HOURS = (("09:00", "17:30"), ("01:15", "08:00"), ("18:00", "24:00"), ("12:00", "12:01"))
SPANS = ({}, {"weekdays": ["monday:friday"]}, {"weekdays": ["friday:monday"]}, {"weekdays": ["saturday", "sunday"]},
         {"days_of_month": ["1:7", "28"]}, {"days_of_month": ["-3:-1"]}, {"months": ["january:march"]},
         {"months": ["6", "december"]}, {"years": ["2020:2025"]}, {"years": ["2026"], "weekdays": ["Tuesday:Sunday"]})

BUILT_IN = tuple(f'{{{{ template "{name}" . }}}}' for name in (
    "slack.default.title", "slack.default.titlelink", "slack.default.fallback", "slack.default.color",
    "pagerduty.default.description", "pagerduty.default.clientURL", "opsgenie.default.message",
    "opsgenie.default.description", "opsgenie.default.source", "wechat.default.message", "pushover.default.title",
    "pushover.default.message", "victorops.default.state_message", "victorops.default.entity_display_name",
    "sns.default.subject", "sns.default.message", "telegram.default.message", "discord.default.message",
    "webex.default.message", "msteams.default.text", "msteamsv2.default.title", "jira.default.summary",
    "jira.default.description", "jira.default.priority", "mattermost.default.text", "rocketchat.default.text",
    "email.default.subject")) + (
    '{{ template "pagerduty.default.instances" .Alerts.Firing }}',
    '{{ template "pagerduty.default.instances" .Alerts.Resolved }}')
TEXTS = (
    "{{ .CommonLabels.alertname | toUpper }}/{{ .Status | title }}", """{{ title "hIGH latency on db-1, it's bad" }}""",
    '{{ reReplaceAll "([a-z]+)-([0-9]+)(:.*)?" "$2/${1}" "db-12:9100" }}',
    r'{{ range .Alerts }}{{ reReplaceAll "(\\w+)-(\\d+)" "$1_$2" .Labels.instance }} {{ end }}',
    '{{ range .Alerts }}{{ if match "^db-" .Labels.instance }}{{ .Labels.instance }};{{ end }}{{ end }}',
    '{{ .CommonLabels.Names | join "," }}', '{{ .GroupLabels.Values.Join ":" }}|{{ .GroupLabels.Names }}',
    '{{ (.CommonLabels.Remove (stringSlice "alertname" "job")).SortedPairs }}',
    "{{ range .CommonLabels.SortedPairs }}[{{ .Name }}={{ .Value }}]{{ end }}", "{{ toJson . }}",
    "{{ toJson .CommonAnnotations }}{{ toJson .Alerts.Resolved }}",
    '{{ (index .Alerts 0).StartsAt.Format "Mon, 02 Jan 2006 15:04:05 MST" }}',
    '{{ date "2006-01-02T15:04:05.000Z07:00" (index .Alerts 0).StartsAt }}',
    '{{ (index .Alerts 0).StartsAt | tz "Asia/Kolkata" | date "3:04PM -0700, Jan _2" }}',
    '{{ (index .Alerts 0).StartsAt | tz "America/New_York" | date "Monday 15:04 MST" }}',
    '{{ addDuration "-1h30m" (index .Alerts 0).StartsAt }}',
    '{{ humanizeDuration "93784.5" }} {{ humanizeDuration "0.0042" }} {{ humanizeDuration "-61" }}',
    "{{ range .Alerts.Resolved }}{{ (.EndsAt.Sub .StartsAt).Seconds | humanizeDuration }} {{ end }}",
    "{{ range .Alerts }}{{ .EndsAt.IsZero }} {{ .StartsAt }}\n{{ end }}",
    '{{ base64encode (printf "%s?>~" .Receiver) }}',
    '{{ base64decode "T25fY2FsbC0-Pw==" }}', '{{ urlUnescape "a%2Fb+c%3D" }} {{ urlquery "a b&c=d/e" }}',
    '{{ $d := dict "a" 1 "b" (list 1 "x") }}{{ $d.a }}{{ $d.c }}{{ index $d.b 1 }}',
    '{{ range $k, $v := dict "z" 1 "a" 2 }}{{ $k }}{{ $v }}{{ end }}', '{{ join "-" (append (list 1 2) 3 "x") }}',
    "{{ len (list) }}{{ toJson (list) }}", '{{ (toDate "2006-01-02" "2026-02-30").IsZero }}',
    '{{ (mustToDate "2006-01-02 15:04" "2026-03-01 09:50").Weekday }}', r'[{{ trimSpace "  x y \n" }}]',
    "{{ .CommonLabels.nothing }}|{{ .CommonAnnotations.summary }}",
    "{{ with .CommonLabels.nothing }}yes{{ else }}no{{ end }}",
    "{{- range $i, $a := .Alerts -}}\n{{ if $i }}, {{ end }}{{ $a.Labels.instance }}\n{{- end }}",
    "{{ .Receiver }} | {{ .NotificationReason }} | {{ .ExternalURL }}",
    r'{{ printf "%-9s|%5.2f|%03d|%q" .Status 3.14159 (len .Alerts) "a\"b" }}',
    r'{{ html "<a href=\"x\">&</a>" }}{{ js "it is <b>" }}',
    '{{ eq .Status "firing" "resolved" }} {{ and 0 1 }} {{ or "" "x" }} {{ not true }}', '[{{ routeLabels "team" }}]',
    "{{ .CommonLabels }}", "{{ range .Alerts }}{{ .Fingerprint }} {{ end }}",
    '{{ range .Alerts }}{{ if eq .Status "resolved" }}{{ continue }}{{ end }}{{ .Labels.alertname }} {{ end }}',
    '{{ define "own" }}<{{ . }}>{{ end }}{{ template "own" .CommonLabels.job }}', "")
FAILING = (
    '{{ template "missing.name" . }}', "{{ index .Alerts 99 }}", "{{ .Nope }}", '{{ reReplaceAll "(" "" "x" }}',
    '{{ match "[a" "x" }}', '{{ tz "Mars/Base" (index .Alerts 0).StartsAt }}', '{{ mustToDate "2006-01-02" "soon" }}',
    '{{ dict "a" }}', "{{ dict 1 2 }}", '{{ addDuration "1 hour" (index .Alerts 0).StartsAt }}',
    '{{ base64decode "a" }}', '{{ join "," 5 }}', '{{ humanizeDuration "fast" }}', "{{ nosuch . }}",
    "{{ if .Status }}x", "{{ len 3 }}", '{{ urlUnescape "%zz" }}', "{{ .CommonLabels.job")
FILES = (  # the template files, then a text that needs them
    ({"lines.tmpl": '{{ define "line" }}{{ .Labels.alertname }}@{{ .Labels.instance }}{{ end }}'},
     '{{ range .Alerts }}{{ template "line" . }};{{ end }}'),
    ({"9.tmpl": '{{ define "who" }}nine{{ end }}', "10.tmpl": '{{ define "who" }}ten{{ end }}'},
     '{{ template "who" . }}'),
    ({"subject.tmpl": '{{ define "__subject" }}{{ .Receiver }}: {{ len .Alerts }}{{ end }}'},
     '{{ template "slack.default.title" . }}'),
    ({"body.tmpl": 'Seen {{ len .Alerts }}\n{{ define "unused" }}-{{ end }}'}, '{{ template "body.tmpl" . }}'),
    ({"blank": '{{ define "slack.default.title" }} {{ end }}'}, '[{{ template "slack.default.title" . }}]'),
    ({"a.tmpl": '{{ define "outer" }}({{ template "inner" . }}){{ end }}',
      "z.tmpl": '{{ define "inner" }}{{ .Status | toUpper }}{{ end }}'}, '{{ template "outer" . }}'),
    ({"trim.tmpl": '{{- /* note */ -}}\n{{ define "trim" -}}\n  a {{- " b" }}\n{{- end }}'},
     '[{{ template "trim" . }}]'))

LABELLED = {"labels": {"alertname": "DiskFull", "job": "api"}}
API = [{"name": "job", "value": "api"}]
REFUSED = (  # function by function: what breaks a good request; None takes the field away
    (("set_routing", {"config": None}), ("set_routing", {"config": {"route": {"receiver": "ops"}}}),
     ("set_routing", {"templates": {"Big.tmpl": "x"}}), ("set_routing", {"templates": {"a.tmpl": 5}}),
     ("set_routing", {"templates": ["x"]}), ("set_routing", {"yaml": "x"})),
    (("post_alerts", {"alerts": []}), ("post_alerts", {"alerts": [LABELLED, {"annotations": {"summary": "x"}}]}),
     ("post_alerts", {"alerts": [LABELLED, {"labels": {"alertname": "DiskFull", "code": 500}}]}),
     ("post_alerts", {"alerts": [LABELLED, {**LABELLED, "endsAt": "2026-02-30T10:00:00Z"}]}),
     ("post_alerts", {"alerts": [{**LABELLED, "generatorURL": "ftp://files.example/a"}]}),
     ("post_alerts", {"alerts": [{**LABELLED, "startAt": "2026-01-01T00:00:00Z"}]}), ("post_alerts", {"now": None}),
     ("post_alerts", {"now": "2026-04-31T10:00:00Z"})),
    (("list_alert_groups", {"now": "2026-02-29T10:00:00Z"}), ("list_alert_groups", {"now": "2026-03-10 10:00:00Z"}),
     ("list_alert_groups", {"filter": "job=api"}), ("list_alert_groups", {"receiver": ""}),
     ("list_alert_groups", {"active": "yes"}), ("list_alert_groups", {"muted": True})),
    (("put_silence", {"matchers": []}), ("put_silence", {"matchers": [{"name": "job"}]}), ("put_silence", {"id": ""}),
     ("put_silence", {"matchers": [{**API[0], "isRegex": "no"}]}), ("put_silence", {"id": "s" * 65}),
     ("put_silence", {"endsAt": None}), ("put_silence", {"startsAt": "2026-13-01T10:00:00Z"}),
     ("put_silence", {"comment": "x"})),
    (("render_notification", {"alerts": []}), ("render_notification", {"alerts": [LABELLED]}),
     ("render_notification", {"text": 5}), ("render_notification", {"receiver": None}),
     ("render_notification", {"groupLabels": {"job": None}}), ("render_notification", {"now": "2026-03-10T10:00:00"}),
     ("render_notification", {"alerts": [{**LABELLED, "startsAt": "2026-06-31T10:00:00Z"}]})),
    (("dispatch_alerts", {"now": 1772359200}), ("dispatch_alerts", {"now": None}), ("dispatch_alerts", {"page": 1}),
     ("dispatch_alerts", {"now": "2026-02-30T10:00:00Z"}), ("dispatch_alerts", {"receiver": "ops"})))


class Clock:
    """The instants of one case, in seconds from its start, some of them written with an offset."""

    def __init__(self, r, t0=None):
        self.r = r
        self.t0 = t0 or datetime(2026, r.randint(1, 10), r.randint(1, 28), r.randrange(24), r.randrange(60),
                                 r.randrange(60), tzinfo=timezone.utc)

    def at(self, seconds):
        zone = timezone(timedelta(minutes=self.r.choice((0, 0, 0, 0, -180, 330))))
        moment = (self.t0 + timedelta(seconds=seconds)).astimezone(zone)
        text = moment.isoformat(timespec="milliseconds" if moment.microsecond else "seconds")
        return text.replace("+00:00", "Z")


def yaml(value, pad=""):
    """Block style down to the lists and values that JSON writes the same way."""
    if isinstance(value, list):
        return "".join(f"{pad}- {yaml(item, pad + '  ').lstrip()}" for item in value)
    out = ""
    for key, v in value.items():
        nested = v and (isinstance(v, dict) or isinstance(v, list) and isinstance(v[0], dict))
        out += f"{pad}{key}:\n{yaml(v, pad + '  ')}" if nested else f"{pad}{key}: {json.dumps(v, ensure_ascii=False)}\n"
    return out


def routing(routes=(), top=None, **more):
    return {**more, "route": {"receiver": "ops", **(top or {}), "routes": list(routes)},
            "receivers": [{"name": name} for name in RECEIVERS]}


def set_routing(config, **more):
    return step("set_routing", config=yaml(config), **more)


def group_by(r):
    return {"group_by": r.deal(GROUPINGS, 1)[0]}


def branch(r, name, **more):
    return {"receiver": name, "matchers": r.deal(PLAIN, 1), **more}


def labels(r, **fixed):
    """Some labels; a fixed one that is None stays out."""
    names = r.sample(sorted(LABELS), r.randint(3, 4))
    drawn = {"alertname": r.choice(ALERTS), **{name: r.choice(LABELS[name]) for name in names}}
    if r.random() < 0.5:
        name = r.choice(sorted(ODD))
        drawn[name] = r.choice(ODD[name])
    return {name: value for name, value in {**drawn, **fixed}.items() if value is not None}


def alert(c, start=None, end=None, **fixed):
    r, out = c.r, {"labels": labels(c.r, **fixed)}
    if r.random() < 0.7:
        out["annotations"] = {"summary": r.choice(SUMMARIES), **({"runbook": "r/1"} if r.random() < 0.5 else {})}
    if r.random() < 0.3:
        out["generatorURL"] = r.choice(("http://rules.example:9090/graph?g0.expr=up%3D%3D0", "https://rules.example"))
    out.update({name: c.at(t) for name, t in (("startsAt", start), ("endsAt", end)) if t is not None})
    return out


def post(c, now, *alerts):
    return step("post_alerts", now=c.at(now), alerts=list(alerts))


def groups(c, now, **more):
    return step("list_alert_groups", now=c.at(now), **more)


def dispatch(c, now, **more):
    return step("dispatch_alerts", now=c.at(now), **more)


def silence(c, now, name, matchers, start, end):
    return step("put_silence", now=c.at(now), id=name, matchers=matchers, startsAt=c.at(start), endsAt=c.at(end))


def render(c, now, text):
    """A notification of alerts that share a few labels, of which its group has some."""
    r = c.r
    shared = {"alertname": r.choice(ALERTS), "job": r.choice(LABELS["job"])}
    alerts = []
    for _ in range(r.randint(1, 3)):
        start = -r.randint(60, 200000) - r.choice((0, 0, 0.25))
        alerts.append(alert(c, start, r.choice((None, None, 0, r.randint(-50, -1), 600)), **shared))
    if r.random() < 0.15:
        alerts[0]["endsAt"] = ZERO
    group = {name: shared[name] for name in r.choice((("alertname",), ("job",), ("job", "alertname"), ()))}
    return step("render_notification", now=c.at(now), text=text, receiver=r.choice(RECEIVERS), groupLabels=group,
                alerts=alerts)


def tree(r, width, depth=2):
    nodes = []
    for _ in range(width):
        old = r.random() < 0.2
        node = dict(r.deal(OLD_MATCHERS, 1)[0]) if old else {"matchers": r.deal(MATCHERS, r.randint(1, 2))}
        if r.random() < 0.7:
            node["receiver"] = r.choice(RECEIVERS)
        if r.random() < 0.6:
            node.update(group_by(r))
        if r.random() < 0.4:
            node["continue"] = True
        if depth > 1:
            node["routes"] = tree(r, r.randint(0, 2), depth - 1)
        nodes.append(node)
    return nodes


def trees(r):
    c, steps = Clock(r), []
    for width in (3, 3, 2):  # at most 4 routes of the last tree take one alert: 12 groups, which sort one way
        config = routing(tree(r, width), group_by(r), **{"global": SHARED, "templates": ["no/such/*.tmpl"]})
        for receiver, integration in zip(config["receivers"], r.deal(INTEGRATIONS, 3)):
            receiver.update(integration)
        steps.append(set_routing(config))
    return steps + [post(c, 0, alert(c), alert(c, -60), alert(c, None, 900)), groups(c, 30)]


def broken(config, path, value):
    if not path:
        return value
    config = copy.deepcopy(config)
    at = config
    for key in path[:-1]:
        at = at[key]
    at[path[-1]] = value
    return yaml(config)


def loads(r):
    """What does not load leaves the routing before it in place, templates included."""
    c = Clock(r)
    first, second = (routing([branch(r, "pager"), branch(r, "team.core")], group_by(r)) for _ in range(2))
    files, text = r.deal(FILES, 1)[0]
    bad = [step("set_routing", config=broken(second, *item)) for item in r.deal(BAD_CONFIGS, 4)]
    bad.append(set_routing(second, templates={"a.tmpl": "fine", "b.tmpl": r.deal(BAD_TEMPLATES, 1)[0]}))
    r.shuffle(bad)
    return [set_routing(first, templates=files), post(c, 0, *(alert(c) for _ in range(4))), *bad[:3], groups(c, 10),
            *bad[3:], render(c, 20, text), set_routing(second), groups(c, 30)]


def repost(c, t, kind, same):
    start, end = {"again": (None, None), "later end": (None, t + 3600), "earlier end": (None, t + 20),
                  "ends now": (None, t), "ends now, starts early": (-600, t), "starts early": (-1200, t + 100),
                  "starts later": (t + 10, t + 900), "long over": (-7200, -3600), "zero": (None, None)}[kind]
    out = alert(c, start, end)
    if kind == "zero":
        out.update(startsAt=ZERO, endsAt=ZERO)
    return {**out, "labels": {**same, "gone": ""} if c.r.random() < 0.3 else same}


def rejected(c, t, kind):
    bad = alert(c, t, t + 60)
    if kind == "no label":
        bad["labels"] = {}
    elif kind == "empty values":
        bad["labels"] = {"alertname": "", "job": ""}
    elif kind == "backwards":
        bad["endsAt"] = c.at(t - 1)
    elif kind == "empty name":
        bad["labels"][""] = "x"
    elif kind == "annotation without name":
        bad["annotations"] = {"": "x"}
    else:
        bad["startsAt"] = c.at(t + 86400)
        del bad["endsAt"]
    return bad


def stored(r):
    """One alert posted again and again, beside others that are refused; its timeout is set early or late."""
    c, t = Clock(r), 0
    same = labels(r)
    first = {**alert(c, r.choice((None, -300)), r.choice((None, 1500))), "labels": same}
    routed = set_routing(routing([branch(r, "pager")], group_by(r),
                                 **{"global": {"resolve_timeout": r.choice(("1m", "10m", "1h30m"))}}))
    steps = [post(c, 0, first, alert(c))]
    steps.insert(r.randrange(2), routed)
    for kind in r.deal(REPOSTS, 4):
        t += r.choice((30, 45.5, 120, 400))
        steps.append(post(c, t, repost(c, t, kind, same)))
    bad = [rejected(c, t + 1, kind) for kind in r.deal(REJECTED, 1)]
    both = [repost(c, t + 1, kind, same) for kind in r.sample(REPOSTS[:3], 2)]
    return steps + [post(c, t + 1, *r.sample(bad + [alert(c)], 2)), groups(c, t + 1), post(c, t + 2, *both),
                    groups(c, t + 3)]


def grouped(r):
    """Routes that go on to the next one, groups that only their routes put in order, an alert whose end is `now`."""
    c = Clock(r)
    end, steps = r.randint(100, 250), []
    alerts = [alert(c, -r.randint(0, 900), r.choice((None, end, 2000))) for _ in range(3)] + [alert(c, None, end)]
    for now in (10, end):
        nested = [branch(r, name, **group_by(r)) for name in r.sample(RECEIVERS, 2)]
        nested[0]["continue"] = True
        everything = {"matchers": [r.choice(('job=~".*"', 'alertname!=""', "severity!=none"))], "continue": True}
        config = routing([{**everything, **group_by(r), "routes": nested},
                          {**nested[0], "matchers": everything["matchers"]}], group_by(r))
        steps += [set_routing(config), groups(c, now)]
    return [steps[0], post(c, 0, *alerts), *steps[1:], dispatch(c, end), groups(c, end + 0.001)]


def filters(r):
    c = Clock(r)
    config = routing([branch(r, name, **{"continue": True}) for name in r.sample(RECEIVERS[1:], 4)], group_by(r),
                     inhibit_rules=[INHIBIT[0]])
    good = [groups(c, 10, filter=r.deal(FILTERS, r.choice((1, 1, 1, 2))), **r.deal(FLAGS, 1)[0]) for _ in range(5)]
    bad = groups(c, 10, filter=[r.choice(FILTERS), *r.deal(BAD_FILTERS, 1)])
    asked = [groups(c, 10, receiver=pattern) for pattern in r.deal(RECEIVER_PATTERNS, 2)]
    asked += [bad, groups(c, 10, receiver=r.deal(BAD_RECEIVER_PATTERNS, 1)[0])]
    job = r.choice(LABELS["job"])
    alerts = [*(alert(c, severity=severity, job=job) for severity in ("critical", "warning", "warning", "info")),
              *(alert(c) for _ in range(4))]
    return [set_routing(config), post(c, 0, *alerts), silence(c, 1, "s1", r.deal(SILENCES, 1)[0], 0, 900),
            *r.sample(good + asked, 9)]


def inhibited(r):
    """Two alerts that can stand for the others until the first one ends, and one without the labels to compare."""
    c = Clock(r)
    shared = {name: r.choice(LABELS[name]) for name in ("job", "instance", "zone")}
    other = r.choice([v for v in LABELS["instance"] if v != shared["instance"]])
    end = r.randint(300, 900)
    first = alert(c, -60, end, **shared, severity="critical", alertname="NodeDown")
    alerts = [first, alert(c, None, 5000, **shared, severity="critical", alertname=r.choice(ALERTS[:2])),
              alert(c, None, 5000, **shared, severity="warning"), alert(c, None, 5000, **shared, severity="info"),
              alert(c, None, 5000, **{**shared, "instance": other}, severity="warning"),
              alert(c, None, 5000, severity=r.choice(("warning", "info")), job=None, zone=None, instance=None)]
    config = routing([], group_by(r), inhibit_rules=r.deal(INHIBIT, 2))
    left = {**alerts[1], "endsAt": c.at(end)}
    return [set_routing(config), post(c, 0, *r.sample(alerts, 6)), groups(c, 10), dispatch(c, 10),
            groups(c, 20, inhibited=False), groups(c, end), post(c, end, left), groups(c, end), dispatch(c, end + 1)]


def silenced(r):
    """Silences that wait, hold, end and are put again under the same id."""
    c = Clock(r)
    start, end = r.randint(100, 200), r.randint(300, 400)
    now, wait, over = r.deal(SILENCES, 3)
    names = r.sample(("s1", "S2", "a b", "10", "9", "ünit"), 3)
    bad = [silence(c, 5, names[0], matchers, 5 + a, 5 + b) for matchers, a, b in r.deal(BAD_SILENCES, 2)]
    return [set_routing(routing([branch(r, "pager")], group_by(r))),
            post(c, 0, *(alert(c, None, 3000) for _ in range(4))), silence(c, 1, names[0], now, -500, end),
            silence(c, 2, names[1], wait, start, end), silence(c, 3, names[2], over, -10, 3), groups(c, 4), *bad,
            dispatch(c, 6), groups(c, start), silence(c, start, names[0], over, start, end + 0.5),
            groups(c, end - 0.001), groups(c, end, silenced=False), dispatch(c, end + 1)]


def intervals(r):
    """`now` on both sides of the first and the last minute of an interval, in its own zone."""
    zone, january, june = r.deal(ZONES, 1)[0]
    month, (start, end) = r.choice((1, 6)), r.deal(HOURS, 1)[0]
    midnight = datetime(2026, month, r.choice((1, 2, 7, 8, 13, 27, 28, 29, 30)), tzinfo=timezone.utc)
    c = Clock(r, midnight - timedelta(minutes=january if month == 1 else june))
    first, second = r.deal(SPANS, 2)
    daily = {"times": [{"start_time": start, "end_time": end}], **({"location": zone} if zone else {})}
    more = {"time_intervals": [{"name": "shift", "time_intervals": [{**daily, **first}]},
                               {"name": "season", "time_intervals": [second or {"years": ["2026"]}]},
                               {"name": "daily", "time_intervals": [daily]}]}
    names = r.choice((["shift"], ["shift", "season"]))
    config = routing([{"matchers": ["job=api"], "receiver": "pager", "mute_time_intervals": ["daily"]},
                      {"matchers": ["job=web"], "receiver": "team.core", "active_time_intervals": names},
                      {"matchers": ["job=auth"], "receiver": "web (eu)", "active_time_intervals": ["season"],
                       "mute_time_intervals": ["shift"]}], group_by(r), **more)
    opens, closes = (int(text[:2]) * 3600 + int(text[3:]) * 60 for text in (start, end))
    steps = [set_routing(config), post(c, 0, *(alert(c, None, 200000, job=job) for job in LABELS["job"]))]
    for now in (opens - 1, opens, closes - 0.001, closes):
        steps.append(r.choice((groups, dispatch))(c, now))
    return steps + [groups(c, closes + 86400), dispatch(c, closes + 86400)]


def built_in(r):
    c = Clock(r)
    texts = r.deal(BUILT_IN, 4)
    texts += [" ".join(r.deal(BUILT_IN, 2)), "so far " + r.deal(FAILING, 1)[0]]
    return [render(c, n, text) for n, text in enumerate(r.sample(texts, 6))]


def functions(r):
    """Texts with functions; one needs the template files, before they are there, with them and after them."""
    c = Clock(r)
    files, text = r.deal(FILES, 1)[0]
    config = routing([], group_by(r))
    asked = [render(c, 10 + n, t) for n, t in enumerate(r.sample(r.deal(TEXTS, 5) + r.deal(FAILING, 2), 7))]
    return [render(c, 0, text), set_routing(config, templates=files), render(c, 1, text), *asked, set_routing(config),
            render(c, 20, text)]


def dispatched(r):
    """The same alerts sent while a silence holds, after it, and once all of them are over."""
    c = Clock(r)
    nested = [branch(r, name, **group_by(r)) for name in r.sample(RECEIVERS, 2)]
    nested[0]["continue"] = True
    config = routing([{**branch(r, "team.core"), "continue": True, "routes": nested},
                      branch(r, r.choice(RECEIVERS), **group_by(r))], group_by(r), inhibit_rules=r.deal(INHIBIT, 1))
    end = r.randint(400, 800)
    alerts = [alert(c, -900, -r.randint(0, 300)), alert(c, None, end), alert(c, -60, end + 100), alert(c)]
    return [set_routing(config), post(c, 0, *r.sample(alerts, 4)), dispatch(c, 0),
            silence(c, 1, "s1", r.deal(SILENCES, 1)[0], 0, 200), dispatch(c, 2, page=False), dispatch(c, 200),
            dispatch(c, end), dispatch(c, end + 100)]


def refusals(r):
    """No routing yet, then one bad request per function; none of them changes what is there."""
    c = Clock(r)
    kept = [alert(c, None, 3000) for _ in range(3)]
    config = routing([branch(r, "pager")], group_by(r))
    good = {"set_routing": set_routing(routing([], {"group_by": ["..."]})), "post_alerts": post(c, 5, alert(c)),
            "list_alert_groups": groups(c, 5), "put_silence": silence(c, 5, "s1", API, 5, 900),
            "render_notification": render(c, 5, r.choice(TEXTS)), "dispatch_alerts": dispatch(c, 5)}
    bad = []
    for name, change in (r.deal(group, 1)[0] for group in REFUSED):
        payload = {**good[name]["payload"], **change}
        bad.append(step(name, **{key: value for key, value in payload.items() if value is not None}))
    r.shuffle(bad)
    return [groups(c, 0, filter=r.sample(BAD_FILTERS, 1)), dispatch(c, 0), post(c, 1, *kept),
            silence(c, 2, "s1", r.deal(SILENCES, 1)[0], 2, 900), set_routing(config), *bad[:3], groups(c, 5), *bad[3:],
            groups(c, 6), dispatch(c, 7)]


# theme, whether a hand-written implementation is unlikely to pass it; the public cases take each theme once
THEMES = ((trees, True), (loads, True), (filters, True), (intervals, True), (built_in, True), (functions, True),
          (stored, False), (grouped, False), (inhibited, False), (silenced, False), (dispatched, False),
          (refusals, False))
