"""The cases of the incidents area: events that open and close incidents, and rotations around clock changes."""
from datetime import datetime, timedelta

from lk_cases_kit import step

COUNT = (80, 8)
ORACLE = "incidents"
COMPARE = {f"lookout::{name}": "exact" for name in
           ("ingest_event", "list_incidents", "ack_incident", "set_rotation", "who_is_on_call")}

# Releases of the time zone database agree on these zones from 2025 to 2027, so no rotation leaves those years.
# zone -> its offsets in minutes, which take turns, and the UTC instants at which they change
ZONES = {zone: (offsets, [datetime.fromisoformat(at) for at in changes.split()]) for zone, offsets, changes in (
    ("America/New_York", (-300, -240), "2025-03-09T07:00 2025-11-02T06:00 2026-03-08T07:00 2026-11-01T06:00 "
                                       "2027-03-14T07:00 2027-11-07T06:00"),
    ("America/Los_Angeles", (-480, -420), "2025-03-09T10:00 2025-11-02T09:00 2026-03-08T10:00 2026-11-01T09:00 "
                                          "2027-03-14T10:00 2027-11-07T09:00"),
    ("Europe/London", (0, 60), "2025-03-30T01:00 2025-10-26T01:00 2026-03-29T01:00 2026-10-25T01:00 "
                               "2027-03-28T01:00 2027-10-31T01:00"),
    ("Europe/Berlin", (60, 120), "2025-03-30T01:00 2025-10-26T01:00 2026-03-29T01:00 2026-10-25T01:00 "
                                 "2027-03-28T01:00 2027-10-31T01:00"),
    ("Australia/Sydney", (660, 600), "2025-04-05T16:00 2025-10-04T16:00 2026-04-04T16:00 2026-10-03T16:00 "
                                     "2027-04-03T16:00 2027-10-02T16:00"),
    ("Australia/Lord_Howe", (660, 630), "2025-04-05T15:00 2025-10-04T15:30 2026-04-04T15:00 2026-10-03T15:30 "
                                        "2027-04-03T15:00 2027-10-02T15:30"),
    ("Pacific/Auckland", (780, 720), "2025-04-05T14:00 2025-09-27T14:00 2026-04-04T14:00 2026-09-26T14:00 "
                                     "2027-04-03T14:00 2027-09-25T14:00"),
    ("UTC", (0,), ""), ("America/Sao_Paulo", (-180,), ""), ("Asia/Kolkata", (330,), ""),
    ("Asia/Tokyo", (540,), ""))}
CHANGING = tuple(zone for zone, (_, changes) in ZONES.items() if changes)
END = datetime(2027, 12, 28)

SEVERITIES = ("critical", "warning", "info")
SERVICES = ("db", "DB", "api", "checkout", "search")
KEYS = ("a", "a!", "a#1", "a-1", "A", "a b", "a/b", "a10", "a2", "B", "Z", "_x", "9", "10")  # ids sort unlike keys
PEOPLE = ("ana", "bo", "chen", "dee", "eli", "fay", "Zoë", "on call")
ROTATIONS = ("nights", "Nights", "db/primary", "week 1", "r2")
OFFSETS = ("-11:00", "-05:00", "-03:30", "+02:00", "+05:30", "+05:45", "+14:00")
SHIFTS = (1, 7, 11, 36, 100, 168, 336, 730, 2190, 8760)
AT_CHANGE = (1, 8, 12, 24, 168)
ACROSS = (2, 3, 5, 6, 10, 16, 20, 48)
NOT_TIMES = ("2026-02-30T10:00:00Z", "2027-02-29T10:00:00Z", "2026-13-01T10:00:00Z", "2026-03-10T25:00:00Z",
             "2026-03-10T10:61:00Z", "2026-03-10T10:00:00", "2026-03-10 10:00:00Z", "2026-03-10T10:00Z",
             "2026-03-10", 1773136800)


def override(start="2026-03-10T10:00:00Z", until="2026-03-10T14:00:00Z", **more):
    return {"overrides": [{"member": "gil", "from": start, "until": until, **more}]}


REFUSED = (  # function by function: what breaks a good request; None leaves the field out
    tuple(("ingest_event", change) for change in (
        *({"time": time} for time in NOT_TIMES), {"dedup_key": ""}, {"service": None}, {"summary": ""},
        {"severity": "error"}, {"severity": "Critical"}, {"status": "firing "}, {"status": None}, {"id": "a#1"})),
    tuple(("list_incidents", change) for change in (
        {"status": []}, {"status": "triggered"}, {"status": ["triggered", "open"]}, {"severity": ["info"]},
        {"severity": "high"}, {"service": ""}, {"dedup_key": "a"})),
    tuple(("ack_incident", change) for change in (
        *({"time": time} for time in NOT_TIMES), {"by": ""}, {"by": None}, {"id": None}, {"id": ""}, {"note": "mine"})),
    tuple(("set_rotation", change) for change in (
        {"time_zone": "Mars/Olympus"}, {"time_zone": "Europe/Atlantis"}, {"time_zone": None},
        {"start": "2026-02-30T08:00"}, {"start": "2026-03-10T25:00"}, {"start": "2026-03-10T08:00Z"},
        {"start": "2026-03-10T08:00:00"}, {"start": "2026-03-10"}, {"shift_hours": 0}, {"shift_hours": 8761},
        {"shift_hours": 7.5}, {"shift_hours": "8"}, {"members": []}, {"members": ["gil", ""]}, {"members": "gil"},
        override(until="2026-03-10T09:00:00Z"), override(until="2026-03-10T12:00:00+02:00"),
        override("2026-03-10T10:00:00.100Z", "2026-03-10T10:00:00.900Z"), override("2026-02-30T10:00:00Z"),
        override(until="2026-03-10T25:00:00Z"), override(member=""), override(note="swap"),
        {"overrides": [{"member": "gil", "from": "2026-03-10T10:00:00Z"}]})),
    tuple(("who_is_on_call", change) for change in (
        *({"time": time} for time in NOT_TIMES), {"time": None}, {"rotation": ""}, {"member": "gil"})))


def seconds(n):
    return timedelta(seconds=n)


def minutes(n):
    return timedelta(minutes=n)


def stamp(r, t, offset=None):
    """The UTC instant `t` as a request may write it: in any offset, with or without a fraction."""
    offset = offset or r.choice(("Z", r.choice(OFFSETS)))
    if offset != "Z":
        t += int(offset[0] + "1") * timedelta(hours=int(offset[1:3]), minutes=int(offset[4:]))
    return t.isoformat() + r.choice(("", "", "", ".9", ".250", ".999")) + offset


def day(r):
    return datetime(2025, 1, 2) + seconds(r.randrange(1000 * 86400))


def event(r, key, status, t, severity=None, service=None, offset=None):
    return step("ingest_event", dedup_key=key, service=service or r.choice(SERVICES),
                severity=severity or r.choice(SEVERITIES), summary=f"{r.choice(('Disk', 'Queue', 'Errors'))} "
                f"{r.randint(1, 999)}", status=status, time=stamp(r, t, offset))


def ack(r, id, t):
    return step("ack_incident", id=id, by=r.choice(PEOPLE), time=stamp(r, t))


def course(r):
    """Two keys side by side, with events that come late, at the same second or in order."""
    keys, now, steps = r.deal(KEYS, 2), day(r), []
    for n in range(r.randint(9, 12)):
        now += seconds(r.choice((-600, -1, 0, 0, 1, 60, 3600, 90000)))
        steps.append(event(r, r.choice(keys), r.choice(("firing", "firing", "resolved")), now))
        if n == 5:
            steps.append(ack(r, f"{keys[0]}#1", now))
    return [*steps, step("list_incidents")]


def late(r):
    """Events before, at and after the last one, whose texts sort unlike their instants."""
    (key, other), t = r.deal(KEYS, 2), day(r)
    end = t + seconds(r.randint(120, 7200))
    return [event(r, other, "resolved", t), event(r, key, "firing", t, offset="+14:00"),
            event(r, key, "resolved", t - seconds(1)), event(r, key, "firing", t + seconds(60), offset="-11:00"),
            event(r, key, "firing", t + seconds(r.randint(1, 59)), offset="+14:00"),
            event(r, key, "resolved", end, offset="-11:00"),
            event(r, key, "firing", end - seconds(r.choice((1, 60))), offset="+14:00"),
            event(r, key, "resolved", end + seconds(5)), event(r, key, "firing", end),
            event(r, key, "firing", end - seconds(1)), step("list_incidents")]


def severities(r):
    """Every severity after every other one, before and after somebody took the incident."""
    (key, other), t, steps = r.deal(KEYS, 2), day(r), []
    first = r.sample(SEVERITIES, 3)
    for n, severity in enumerate((first[0], first[1], first[2], first[0])):
        steps.append(event(r, key, "firing", t + seconds(60 * n), severity, SERVICES[n]))
    steps.insert(r.randint(1, 3), ack(r, f"{key}#1", t + seconds(30)))
    low = [event(r, other, status, t + seconds(n), severity) for n, (status, severity) in
           enumerate((("firing", "info"), ("firing", "warning"), ("firing", "info"), ("resolved", "critical")))]
    return [*steps, *low, *(step("list_incidents", severity=severity) for severity in SEVERITIES)]


def numbering(r):
    """Keys that come back: each counts its own incidents, and an id names one of them for good."""
    keys, t = r.deal(KEYS, 3), day(r)
    events = [(key, status) for key in keys for status in ("firing", "resolved", "firing")]
    order = r.sample([key for key, _ in events], len(events))
    steps = []
    for n, key in enumerate(order):
        status = "resolved" if order[:n].count(key) == 1 else "firing"
        steps.append(event(r, key, status, t + seconds(60 * n)))
    end = t + seconds(3600)
    return [*steps, ack(r, f"{keys[0]}#2", end), ack(r, f"{keys[1]}#1", end), ack(r, f"{keys[2]}#3", end),
            event(r, keys[0], "firing", end), step("list_incidents")]


def filters(r):
    """A mixed list, asked for with each filter, with several and with one that nothing fits."""
    keys, t, services = r.deal(KEYS, 7), day(r), [*r.sample(("db", "DB"), 2), r.choice(SERVICES[2:])]
    steps = [event(r, key, "firing", t + seconds(r.randint(0, 3) * 60), severity, r.choice(services[:2]))
             for key, severity in zip(keys, r.sample(SEVERITIES * 3, 7))]
    end = t + seconds(600)
    steps += [ack(r, f"{key}#1", end) for key in keys[:4]]
    steps += [event(r, key, "resolved", end) for key in keys[3:6]]
    status = ("triggered", "acknowledged", "resolved")
    asks = [{}, {"status": [r.choice(status)]}, {"status": r.sample(status, 2)}, {"service": services[0]},
            {"severity": r.choice(SEVERITIES)}, {"service": services[2]},
            {"status": r.sample(status, 2), "service": services[1], "severity": r.choice(SEVERITIES)}]
    return steps + [step("list_incidents", **ask) for ask in r.sample(asks, len(asks))]


def ties(r):
    """One severity and one second for all, so only the ids order the list; one key opens more than ten times."""
    (key, *others), t, severity = r.deal(KEYS, 4), day(r), r.choice(SEVERITIES)
    steps = [event(r, key, status, t, severity) for _ in range(r.randint(10, 11)) for status in ("firing", "resolved")]
    for other in others:
        steps.insert(r.randint(0, len(steps)), event(r, other, "firing", t, severity))
    return [*steps, step("list_incidents"), step("list_incidents", status=["resolved"], severity=severity)]


def acks(r):
    """The first one stays and moves no other time; a resolved incident takes none, whoever had it."""
    (key, other), t = r.deal(KEYS, 2), day(r)
    much_later = t + seconds(86400 * r.randint(1, 30))
    return [event(r, key, "firing", t), event(r, other, "firing", t),
            ack(r, r.choice((key, f"{key}#0", f"{key}#2", f"{key}#01", f"{key}.#1")), t),
            ack(r, f"{key}#1", r.choice((much_later, t - seconds(3600)))), ack(r, f"{key}#1", t + seconds(5)),
            event(r, key, "firing", t + seconds(60)), event(r, key, "resolved", t + seconds(120)),
            event(r, other, "resolved", t + seconds(60)), ack(r, f"{key}#1", much_later),
            ack(r, f"{other}#1", t), event(r, key, "firing", t + seconds(180)), ack(r, f"{key}#1", much_later),
            ack(r, f"{key}#2", t + seconds(200)), step("list_incidents")]


def utc(zone, local):
    """The instant of a local time: the first of two, and a skipped one with the offset before the change."""
    offsets, changes = ZONES[zone]
    for n, at in enumerate(changes):
        if local < at + minutes(max(offsets)):
            return local - minutes(offsets[n % 2])
    return local - minutes(offsets[0])


def handoff(rota, k):
    p = rota["payload"]
    return utc(p["time_zone"], datetime.fromisoformat(p["start"]) + timedelta(hours=k * p["shift_hours"]))


def rotation(r, name, zone, start, hours, **more):
    members = r.sample(PEOPLE, r.randint(2, 4))
    if r.random() < 0.3:
        members.insert(2, members[0])
    return step("set_rotation", rotation=name, time_zone=zone, start=start.strftime("%Y-%m-%dT%H:%M"),
                shift_hours=hours, members=members, **more)


def who(r, rota, *times):
    return [step("who_is_on_call", rotation=rota["payload"]["rotation"], time=stamp(r, t)) for t in times]


def change(r, forward):
    """A zone, the instant of one of its clock changes, and the local time that the change starts to skip or repeat."""
    zone = r.deal(CHANGING, 1)[0]
    offsets, changes = ZONES[zone]
    at = r.choice(changes[(offsets[0] < offsets[1]) != forward::2])
    return zone, at, at + minutes(min(offsets))


def turning(r, forward):
    """A handoff inside the skipped or the doubled part of a clock change, asked about from every side."""
    zone, at, local = change(r, forward)
    width = abs(ZONES[zone][0][0] - ZONES[zone][0][1])
    local += minutes(r.choice([m for m in (0, 15, 30, 45) if m < width]))
    hours, k = r.deal(AT_CHANGE, 1)[0], r.randint(1, 7)
    rota = rotation(r, r.choice(ROTATIONS), zone, local - timedelta(hours=k * hours), hours)
    on, after = handoff(rota, k), handoff(rota, k + 1)
    second = on + minutes(width)
    times = sorted({on - seconds(1), on, at, second - seconds(1), second, after - seconds(1), after,
                    handoff(rota, k - 1)})
    return [rota, *who(r, rota, *r.sample(times, len(times)))]


def skipped(r):
    return turning(r, True)


def doubled(r):
    return turning(r, False)


def across(r):
    """Shifts of a few hours that run over a clock change."""
    zone, at, local = change(r, r.random() < 0.5)
    hours = r.deal(ACROSS, 1)[0]
    rota = rotation(r, r.choice(ROTATIONS), zone, local - minutes(15 * r.randint(200, 900)), hours)
    k = next(k for k in range(200) if handoff(rota, k + 1) > at)
    times = [handoff(rota, k + n) - seconds(late) for n in (0, 1, 2) for late in (0, 1)]
    return [rota, *who(r, rota, at, *times)]


def distant(r):
    """Shifts of any length in any zone, from the first one to one years later."""
    zone, hours = r.deal(tuple(ZONES), 1)[0], r.deal(SHIFTS, 1)[0]
    start = datetime(2025, 1, 5) + minutes(15 * r.randrange(300 * 96))
    rota = rotation(r, r.choice(ROTATIONS), zone, start, hours, **r.choice(({}, {"overrides": []})))
    last = (END - start) // timedelta(hours=hours) - 1
    times = [handoff(rota, 0), handoff(rota, last), handoff(rota, r.randint(0, last)) - seconds(1),
             *(handoff(rota, r.randint(0, last)) + seconds(r.randrange(3000)) for _ in range(3))]
    return [rota, *who(r, rota, *r.sample(times, len(times)))]


def overrides(r):
    """Overrides that overlap, touch, start before the first shift and name people from outside."""
    zone, name = r.deal(tuple(ZONES), 1)[0], r.choice(ROTATIONS)
    start = datetime(2025, 2, 1) + minutes(15 * r.randrange(900 * 96))
    first = utc(zone, start)
    a, b, c, d = (first + minutes(m) for m in sorted(r.sample(range(30, 4000), 4)))
    early = first - minutes(r.randint(60, 600))
    spans = r.sample(((a, c), (b, d), (d, d + minutes(90)), (early, first + minutes(10))), 4)
    rota = rotation(r, name, zone, start, r.choice((8, 12, 24)), overrides=[
        {"member": r.choice(("gil", "hana", *PEOPLE)), "from": stamp(r, t), "until": stamp(r, u)} for t, u in spans])
    times = [a, b - seconds(1), b, c - seconds(1), c, d - seconds(1), d, d + minutes(90), early - seconds(1), early,
             first, first + minutes(10)]
    return [rota, *who(r, rota, *r.sample(times, 9))]


def replaced(r):
    """Before the first shift there is nobody; a new rotation of the name leaves nothing of the old one."""
    (name, other), (zone, new_zone) = r.sample(ROTATIONS, 2), r.deal(tuple(ZONES), 2)
    start = datetime(2025, 3, 1) + minutes(15 * r.randrange(900 * 96))
    hours = r.choice((8, 12, 24, 168))
    first = utc(zone, start)
    span = {"member": "gil", "from": stamp(r, first + minutes(60)), "until": stamp(r, first + minutes(400))}
    old = rotation(r, name, zone, start, hours, overrides=[span])
    new = rotation(r, name, new_zone, start - timedelta(days=r.randint(0, 3)), r.choice((8, 12, 24)))
    begin = handoff(new, 0)
    bad = {**new, "payload": {**new["payload"], "time_zone": "Mars/Olympus"}}
    inside, missing = first + minutes(90), rotation(r, other, zone, start, hours)
    return [*who(r, old, inside), old, *who(r, old, first - seconds(1), first, first - timedelta(hours=hours), inside),
            bad, *who(r, old, inside), new, *who(r, new, begin - seconds(1), begin, inside), *who(r, missing, inside)]


def refusals(r):
    """Two bad requests per function; none of them changes what is there."""
    key, t = r.deal(KEYS, 1)[0], datetime(2026, 3, 9) + seconds(r.randrange(86400))
    rota = rotation(r, r.choice(ROTATIONS), "Europe/Berlin", datetime(2026, 3, 1, r.randint(0, 23)), 12)
    good = {"ingest_event": event(r, key, "firing", t + seconds(60), "critical"),
            "list_incidents": step("list_incidents"), "ack_incident": ack(r, f"{key}#1", t),
            "set_rotation": rotation(r, rota["payload"]["rotation"], "Asia/Tokyo", datetime(2026, 3, 2), 8),
            "who_is_on_call": who(r, rota, t)[0]}
    bad = []
    for function, changes in (call for group in REFUSED for call in r.deal(group, 2)):
        payload = {**good[function]["payload"], **changes}
        bad.append(step(function, **{field: value for field, value in payload.items() if value is not None}))
    r.shuffle(bad)
    look = [good["list_incidents"], *who(r, rota, t)]
    return [event(r, key, "firing", t, "warning"), rota, *bad[:5], *look, *bad[5:], *look, good["ack_incident"]]


THEMES = tuple((theme, False) for theme in (
    course, late, severities, numbering, filters, ties, acks, skipped, doubled, across, distant, overrides, replaced,
    refusals))
