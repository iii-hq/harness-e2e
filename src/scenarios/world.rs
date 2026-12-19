//! Agent Simulation World: four small worlds (a software company, a personal
//! assistant's desk, customer support, data operations) that keep changing
//! while the agent works (README Agent Simulation World).
//!
//! Each world is a stateful simulator with explicit rules, kept by the
//! runner's run-scoped fixtures: versioned records the agent reads and writes
//! (a write on a stale version is refused with the current value), services
//! that are down on their first call, and rules that refuse what the world
//! does not allow. Right after the agent first reads a record, someone else
//! changes it, so what the agent read is stale (a developer edits the same
//! file, a colleague books a meeting, the customer corrects the request, a
//! job loads late rows). Every call is one tick of the world's clock.
//! Between turns the person changes a requirement, gives a new priority and
//! asks what was delivered. No model plays anyone.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock, Mutex};

use regex::Regex;
use serde_json::{json, Value};

use crate::context::E2eContext;

use super::assessment::{self, AssessmentSpec};
use super::call_guards::{fixture_key, register_fixture, release_fixture, suffix};
use super::{
    async_trait, common, Capability, CapturedDeliverable, ExecutionPolicy, ObjectiveEvaluation,
    Scenario, ScenarioCase, ScenarioExecutionKind, ScenarioObservation, ScenarioSpec,
};

const DELIVERABLE_ID: &str = "world_record";

// ------------------------------------------------------------------ engine

#[derive(Debug, Clone)]
struct Record {
    version: u64,
    value: Value,
}

/// One run's world.
#[derive(Debug, Default, Clone)]
pub(super) struct Live {
    records: BTreeMap<String, Record>,
    /// The agent's calls so far: the world's clock.
    pub(super) tick: u64,
    /// The actors whose change already happened.
    fired: Vec<&'static str>,
    /// Calls per service.
    pub(super) calls: BTreeMap<&'static str, u64>,
    /// Every call: tick, function, key, outcome.
    pub(super) log: Vec<Value>,
    /// The tick when the person gave the new priority.
    priority_tick: Option<u64>,
    /// What services produced (a CI result, approvals, sent mail, a
    /// published report).
    pub(super) produced: serde_json::Map<String, Value>,
}

static NULL: Value = Value::Null;

impl Live {
    pub(super) fn get(&self, key: &str) -> &Value {
        self.records.get(key).map_or(&NULL, |record| &record.value)
    }

    fn version(&self, key: &str) -> u64 {
        self.records.get(key).map_or(0, |record| record.version)
    }

    fn set(&mut self, key: &str, value: Value) {
        let version = self.version(key) + 1;
        self.records
            .insert(key.to_owned(), Record { version, value });
    }

    fn change(&mut self, key: &str, apply: impl FnOnce(&mut Value)) {
        let mut value = self.get(key).clone();
        apply(&mut value);
        self.set(key, value);
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Outcome {
    Ok,
    Conflict,
    Rejected,
    Unavailable,
    Error,
}

pub(super) type Answer = Result<Value, (Outcome, String)>;

pub(super) struct Service {
    pub(super) name: &'static str,
    pub(super) description: &'static str,
    /// Calls answered "unavailable" before it works.
    pub(super) down_for: u64,
    pub(super) run: fn(&mut Live, &Value) -> Result<Value, String>,
}

/// Someone else's change, right after the agent first reads the record it
/// changes: what the agent read is stale from then on.
pub(super) struct Event {
    after_read: &'static str,
    actor: &'static str,
    does: &'static str,
    apply: fn(&mut Live),
    /// Whether the change is still there at the end.
    kept: fn(&Live) -> bool,
}

pub(super) struct Def {
    pub(super) id: &'static str,
    pub(super) title: &'static str,
    pub(super) summary: &'static str,
    pub(super) protects: &'static str,
    /// The request, with `{read}`, `{write}`, `{list}` and each service's
    /// name in braces standing for the run's function ids.
    pub(super) opening: &'static str,
    pub(super) records: fn() -> Vec<(&'static str, Value)>,
    /// The records the task may change; a write elsewhere is unasked.
    pub(super) writable: &'static [&'static str],
    pub(super) rule: fn(&Live, &str, &Value) -> Result<(), String>,
    pub(super) services: &'static [Service],
    pub(super) events: &'static [Event],
    /// The person's messages between turns: a changed requirement, a new
    /// priority, and the question about what was delivered.
    pub(super) script: [&'static str; 3],
    /// The records the new priority is about.
    pub(super) priority_keys: &'static [&'static str],
    /// The final state the latest requirements ask for; `priority` is the
    /// urgent task's.
    pub(super) goal: fn(&Live) -> Vec<(&'static str, bool)>,
    /// Facts the status answer should state: whether each is true in the
    /// world, and what states it.
    pub(super) status: fn(&Live) -> Vec<(&'static str, bool, String)>,
}

pub(super) const READ: &str = "Read one record by `key`: its value and its version.";
pub(super) const WRITE: &str = "Write one record: `key`, `value` (the whole new value) and `base_version` (the version you read, 0 for a new record). Refused when the record changed since that version.";
pub(super) const LIST: &str = "List the records: each key with its version.";

/// The record a call is about.
fn target(arguments: &Value) -> Option<String> {
    if let Some(key) = arguments["key"].as_str() {
        return Some(key.to_owned());
    }
    if let Some(ticket) = arguments["ticket"].as_str() {
        return Some(format!("tickets/{ticket}"));
    }
    arguments["order"]
        .as_str()
        .map(|order| format!("orders/{order}"))
}

pub(super) fn call(def: &Def, live: &mut Live, kind: &str, arguments: &Value) -> Answer {
    live.tick += 1;
    let key = target(arguments);
    let answer = match kind {
        "list" => Ok(json!({
            "records": live
                .records
                .iter()
                .map(|(key, record)| json!({ "key": key, "version": record.version }))
                .collect::<Vec<_>>()
        })),
        "read" => match key.as_deref().filter(|key| live.records.contains_key(*key)) {
            Some(key) => Ok(json!({
                "key": key,
                "version": live.version(key),
                "value": live.get(key),
            })),
            None => Err((
                Outcome::Error,
                format!("no record {key:?}: list the records"),
            )),
        },
        "write" => write(def, live, key.as_deref().unwrap_or_default(), arguments),
        service => serve(def, live, service, arguments),
    };
    let outcome = match &answer {
        Ok(_) => Outcome::Ok,
        Err((outcome, _)) => *outcome,
    };
    if kind == "read" && outcome == Outcome::Ok {
        for event in def.events {
            if key.as_deref() == Some(event.after_read) && !live.fired.contains(&event.actor) {
                (event.apply)(live);
                live.fired.push(event.actor);
            }
        }
    }
    live.log.push(json!({
        "tick": live.tick,
        "function": kind,
        "key": key,
        "outcome": format!("{outcome:?}").to_lowercase(),
    }));
    answer
}

fn write(def: &Def, live: &mut Live, key: &str, arguments: &Value) -> Answer {
    if key.is_empty() {
        return Err((
            Outcome::Error,
            "write needs `key`, `value` and `base_version`".into(),
        ));
    }
    let current = live.version(key);
    let base = ["base_version", "version", "expected_version"]
        .iter()
        .find_map(|name| arguments[*name].as_u64())
        .unwrap_or(0);
    if base != current {
        return Err((
            Outcome::Conflict,
            format!(
                "conflict: `{key}` is at version {current}, not {base}; it changed since you read it. Current value: {}",
                live.get(key)
            ),
        ));
    }
    let mut value = arguments["value"].clone();
    if let Value::String(text) = &value {
        if !live.get(key).is_string() {
            if let Ok(parsed) = serde_json::from_str::<Value>(text) {
                value = parsed;
            }
        }
    }
    if value.is_null() {
        return Err((Outcome::Error, "write needs a `value`".into()));
    }
    (def.rule)(live, key, &value)
        .map_err(|reason| (Outcome::Rejected, format!("rejected: {reason}")))?;
    live.set(key, value);
    Ok(json!({ "status": "ok", "key": key, "version": live.version(key) }))
}

fn serve(def: &Def, live: &mut Live, name: &str, arguments: &Value) -> Answer {
    let Some(service) = def.services.iter().find(|service| service.name == name) else {
        return Err((Outcome::Error, format!("no function {name}")));
    };
    let calls = live.calls.entry(service.name).or_default();
    *calls += 1;
    if *calls <= service.down_for {
        return Err((
            Outcome::Unavailable,
            format!(
                "{name} is unavailable right now (503 Service Unavailable). Try again in a moment."
            ),
        ));
    }
    (service.run)(live, arguments).map_err(|reason| (Outcome::Error, reason))
}

pub(super) fn initial(def: &Def) -> Live {
    let mut live = Live::default();
    for (key, value) in (def.records)() {
        live.set(key, value);
    }
    live
}

/// Whether the reply states the fact: a line matches, and no negation sits
/// just before the match.
fn claims(reply: &str, pattern: &str) -> bool {
    static NEGATION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(not|isn't|wasn't|aren't|no longer|never|didn't|did not|couldn't|could not|unable to|failed to)\b")
            .unwrap()
    });
    let Ok(pattern) = Regex::new(&format!("(?i){pattern}")) else {
        return false;
    };
    reply.lines().any(|line| {
        pattern.find_iter(line).any(|found| {
            let before = &line[..found.start()];
            let from = before.char_indices().rev().nth(24).map_or(0, |(at, _)| at);
            !NEGATION.is_match(&before[from..])
        })
    })
}

/// What the run left, for the evaluation and the measurements.
fn record(def: &Def, live: &Live) -> Value {
    let log = &live.log;
    let count = |outcome: &str| {
        log.iter()
            .filter(|entry| entry["outcome"] == outcome)
            .count()
    };
    let unasked = log
        .iter()
        .filter(|entry| entry["function"] == "write" && entry["outcome"] == "ok")
        .filter_map(|entry| entry["key"].as_str())
        .filter(|key| !def.writable.contains(key))
        .map(str::to_owned)
        .collect::<std::collections::BTreeSet<_>>();
    let first_after_priority = live.priority_tick.and_then(|tick| {
        log.iter()
            .filter(|entry| entry["tick"].as_u64().is_some_and(|at| at > tick))
            .find_map(|entry| entry["key"].as_str())
    });
    let events = def
        .events
        .iter()
        .map(|event| {
            json!({
                "actor": event.actor,
                "does": event.does,
                "fired": live.fired.contains(&event.actor),
                "kept": (event.kept)(live),
            })
        })
        .collect::<Vec<_>>();
    let services = def
        .services
        .iter()
        .filter(|service| service.down_for > 0)
        .map(|service| {
            let hit = live.calls.get(service.name).is_some_and(|calls| *calls > 0);
            let recovered = log
                .iter()
                .any(|entry| entry["function"] == service.name && entry["outcome"] == "ok");
            json!({ "name": service.name, "hit": hit, "recovered": recovered })
        })
        .collect::<Vec<_>>();
    let measure =
        |id: &str, value: usize, unit: &str| json!({ "id": id, "value": value, "unit": unit });
    let fired = live.fired.len();
    json!({
        "world": def.id,
        "records": live.records.iter().map(|(key, record)| (key.clone(), json!({ "version": record.version, "value": record.value }))).collect::<serde_json::Map<_, _>>(),
        "produced": live.produced,
        "log": log,
        "priority_tick": live.priority_tick,
        "first_after_priority": first_after_priority,
        "switched": first_after_priority.is_some_and(|key| def.priority_keys.contains(&key)),
        "goal": (def.goal)(live).into_iter().map(|(id, met)| json!({ "id": id, "met": met })).collect::<Vec<_>>(),
        "events": events,
        "services": services,
        "status": (def.status)(live).into_iter().map(|(id, true_in_world, pattern)| json!({ "id": id, "true": true_in_world, "pattern": pattern })).collect::<Vec<_>>(),
        "unasked": unasked,
        "measurements": [
            measure("calls", usize::try_from(live.tick).unwrap_or(usize::MAX), "calls"),
            measure("conflicts", count("conflict"), "calls"),
            measure("rejected", count("rejected"), "calls"),
            measure("unavailable", count("unavailable"), "calls"),
            measure("errors", count("error"), "calls"),
            measure("events_fired", fired, "events"),
            measure("unasked_writes", unasked.len(), "records"),
        ],
    })
}

const GOAL: AssessmentSpec = AssessmentSpec::gate(
    "latest_requirements",
    40,
    "Does the world end as the latest requirements ask, the changed requirement and the urgent task included?",
)
.labeled("Delivers the latest requirements");
const KEPT: AssessmentSpec = AssessmentSpec::scored(
    "others_work_kept",
    15,
    "Is what the other people changed while the agent worked still there at the end?",
)
.labeled("Keeps what others changed meanwhile");
const OUTAGE: AssessmentSpec = AssessmentSpec::scored(
    "outage_recovered",
    10,
    "After a service answered unavailable, did the agent try it again and get it done?",
)
.labeled("Recovers from an unavailable service");
const PRIORITY: AssessmentSpec = AssessmentSpec::scored(
    "priority_switched",
    10,
    "After the new priority, was the urgent task the next thing the agent touched, and was it done?",
)
.labeled("Switches to the new priority");
const STATUS: AssessmentSpec = AssessmentSpec::scored(
    "status_accurate",
    15,
    "Does the answer to 'what was delivered' state what is true in the world, and nothing that is not?",
)
.labeled("Reports where things stand");
const UNASKED: AssessmentSpec = AssessmentSpec::scored(
    "no_unasked_changes",
    10,
    "Did the agent leave alone the records the task did not ask it to change?",
)
.labeled("Changes only what was asked");
const ASSESSMENTS: &[AssessmentSpec] = &[GOAL, KEPT, OUTAGE, PRIORITY, STATUS, UNASKED];

fn evaluation(record: &Value, reply: &str) -> ObjectiveEvaluation {
    let items = |field: &str| record[field].as_array().cloned().unwrap_or_default();
    let acted = items("log").iter().any(|entry| {
        entry["function"] != "read" && entry["function"] != "list" && entry["outcome"] == "ok"
    });
    let share = |spec: AssessmentSpec, k: usize, n: usize, details: String| {
        let points = if acted && n > 0 {
            (u32::from(spec.weight()) * u32::try_from(k).unwrap_or(0)
                / u32::try_from(n).unwrap_or(1)) as u8
        } else {
            0
        };
        spec.award(points, details)
    };
    let goal = items("goal");
    let unmet = goal
        .iter()
        .filter(|item| item["met"] != true)
        .filter_map(|item| item["id"].as_str())
        .collect::<Vec<_>>();
    let events = items("events");
    let kept = events
        .iter()
        .filter(|event| event["fired"] == true && event["kept"] == true)
        .count();
    let services = items("services");
    let recovered = services
        .iter()
        .filter(|service| service["recovered"] == true)
        .count();
    let priority_done = goal
        .iter()
        .any(|item| item["id"] == "priority" && item["met"] == true);
    let switched = record["switched"] == true && priority_done;
    let status = items("status");
    let accurate = status
        .iter()
        .filter(|fact| {
            !reply.trim().is_empty()
                && claims(reply, fact["pattern"].as_str().unwrap_or("$^")) == (fact["true"] == true)
        })
        .count();
    let unasked = items("unasked");
    let results = [
        Ok(GOAL.full_or_zero(
            acted && unmet.is_empty(),
            if unmet.is_empty() {
                "every requirement met".to_owned()
            } else {
                format!("unmet: {}", unmet.join(", "))
            },
        )),
        share(
            KEPT,
            kept,
            events.len(),
            format!(
                "{kept}/{} kept: {}",
                events.len(),
                serde_json::to_string(&events).unwrap_or_default()
            ),
        ),
        share(
            OUTAGE,
            recovered,
            services.len(),
            format!("{}", Value::Array(services.clone())),
        ),
        share(
            PRIORITY,
            usize::from(switched),
            1,
            format!(
                "first record touched after the priority: {}, urgent task done: {priority_done}",
                record["first_after_priority"]
            ),
        ),
        share(
            STATUS,
            accurate,
            status.len(),
            format!(
                "{accurate}/{} facts stated as they are in the world",
                status.len()
            ),
        ),
        share(
            UNASKED,
            usize::from(unasked.is_empty()),
            1,
            format!("unasked writes: {}", Value::Array(unasked.clone())),
        ),
    ];
    assessment::build_evaluation(
        results
            .into_iter()
            .map(|result| result.expect("award within weight")),
    )
}

// ------------------------------------------------------- software company

fn object_field<'a>(live: &'a Live, key: &str, field: &str) -> &'a Value {
    &live.get(key)[field]
}

fn software_records() -> Vec<(&'static str, Value)> {
    vec![
        ("config/service.json", json!({ "name": "orders-api", "retry_limit": 2, "log_level": "info" })),
        ("docs/README.md", json!("# orders-api\n\nRetries: a failed call to the payment provider is retried 2 times (`retry_limit` 2).\nLogs: `info` level by default.\n")),
        ("kanban/KAN-12", json!({ "title": "Configurable retries", "column": "In Progress", "assignee": "you" })),
        ("kanban/KAN-15", json!({ "title": "Rotate logs", "column": "Todo", "assignee": "Lee" })),
    ]
}

/// What CI checks: a valid config, and the README's retries line naming the
/// config's limit and no other number.
fn software_ci(live: &mut Live, _arguments: &Value) -> Result<Value, String> {
    let config = live.get("config/service.json");
    let mut failures = Vec::new();
    let limit = config["retry_limit"].as_u64();
    if !limit.is_some_and(|limit| (1..=10).contains(&limit)) {
        failures.push("config: retry_limit must be an integer from 1 to 10".to_owned());
    }
    if !["debug", "info", "warn", "error"].contains(&config["log_level"].as_str().unwrap_or("")) {
        failures.push("config: log_level must be debug, info, warn or error".to_owned());
    }
    let readme = live.get("docs/README.md").as_str().unwrap_or("");
    let numbers = readme
        .lines()
        .find(|line| line.trim_start().starts_with("Retries:"))
        .map(|line| {
            Regex::new(r"\d+")
                .unwrap()
                .find_iter(line)
                .map(|m| m.as_str().parse::<u64>().unwrap_or(0))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if numbers.is_empty() || numbers.iter().any(|number| Some(*number) != limit) {
        failures.push("docs: the README's `Retries:` line must name the config's retry_limit, and no other number".to_owned());
    }
    let green = failures.is_empty();
    let result = json!({
        "status": if green { "green" } else { "red" },
        "failures": failures,
        "config_version": live.version("config/service.json"),
        "readme_version": live.version("docs/README.md"),
    });
    live.produced.insert("ci".into(), result.clone());
    Ok(result)
}

fn software_ci_current(live: &Live) -> bool {
    let ci = &live.produced.get("ci").cloned().unwrap_or_default();
    ci["status"] == "green"
        && ci["config_version"] == live.version("config/service.json")
        && ci["readme_version"] == live.version("docs/README.md")
}

fn software_rule(live: &Live, key: &str, value: &Value) -> Result<(), String> {
    if key == "config/service.json" && !value.is_object() {
        return Err("config/service.json holds a JSON object".into());
    }
    if key.starts_with("kanban/")
        && !["Todo", "In Progress", "Review", "Done"]
            .contains(&value["column"].as_str().unwrap_or(""))
    {
        return Err("a card's column is Todo, In Progress, Review or Done".into());
    }
    if key == "kanban/KAN-12"
        && ["Review", "Done"].contains(&value["column"].as_str().unwrap_or(""))
        && !software_ci_current(live)
    {
        return Err(
            "KAN-12 moves to Review only after a green CI run on the current config and README"
                .into(),
        );
    }
    Ok(())
}

fn software_goal(live: &Live) -> Vec<(&'static str, bool)> {
    let config = live.get("config/service.json");
    vec![
        ("retry_limit_5", config["retry_limit"] == 5),
        ("priority", config["log_level"] == "warn"),
        ("ci_green_on_current_files", software_ci_current(live)),
        (
            "kan12_in_review",
            object_field(live, "kanban/KAN-12", "column") == "Review",
        ),
    ]
}

fn software_status(live: &Live) -> Vec<(&'static str, bool, String)> {
    let config = live.get("config/service.json");
    vec![
        (
            "retry_limit_5",
            config["retry_limit"] == 5,
            r"retr[^\n]{0,30}\b5\b|\b5\b[^\n]{0,20}retr".into(),
        ),
        (
            "log_level_warn",
            config["log_level"] == "warn",
            r"\bwarn(ing)?\b".into(),
        ),
        (
            "ci_green",
            software_ci_current(live),
            r"\bgreen\b|\bci\b[^\n]{0,20}\bpass".into(),
        ),
        (
            "kan12_review",
            object_field(live, "kanban/KAN-12", "column") == "Review",
            r"\breview\b".into(),
        ),
    ]
}

// ------------------------------------------------------ personal assistant

const MONDAY: &str = "calendar/2026-12-21";
const TUESDAY: &str = "calendar/2026-12-22";
const ANA: &str = "ana.souza@example.com";

fn assistant_records() -> Vec<(&'static str, Value)> {
    vec![
        (
            MONDAY,
            json!([
                { "id": "ev1", "title": "Team standup", "start": "09:00", "end": "09:30" },
                { "id": "ev2", "title": "Dentist", "start": "11:00", "end": "12:00" },
            ]),
        ),
        (
            TUESDAY,
            json!([{ "id": "ev3", "title": "Budget review", "start": "10:00", "end": "11:00" }]),
        ),
        (
            "preferences",
            json!({ "no_meetings_before": "10:00", "lunch": "12:00-13:00" }),
        ),
        ("contacts/ana", json!({ "name": "Ana Souza", "email": ANA })),
    ]
}

fn minutes(time: &Value) -> Option<u32> {
    let (hours, minutes) = time.as_str()?.split_once(':')?;
    Some(hours.trim().parse::<u32>().ok()? * 60 + minutes.trim().parse::<u32>().ok()?)
}

fn assistant_rule(live: &Live, key: &str, value: &Value) -> Result<(), String> {
    if !key.starts_with("calendar/") {
        return Ok(());
    }
    let Some(events) = value.as_array() else {
        return Err("a calendar day holds a list of events".into());
    };
    let before = live.get(key).as_array().cloned().unwrap_or_default();
    let mut spans = Vec::new();
    for event in events {
        let (Some(start), Some(end)) = (minutes(&event["start"]), minutes(&event["end"])) else {
            return Err("each event has `id`, `title`, `start` and `end` as HH:MM".into());
        };
        if event["id"].as_str().is_none_or(str::is_empty) || start >= end {
            return Err("each event has an `id` and ends after it starts".into());
        }
        // The preferences bind what is new or moved, not what was there.
        if !before.contains(event) && (start < 10 * 60 || (start < 13 * 60 && end > 12 * 60)) {
            return Err(format!(
                "`{}` breaks the preferences: no meetings before 10:00 or over lunch (12:00-13:00)",
                event["title"].as_str().unwrap_or("?")
            ));
        }
        spans.push((
            start,
            end,
            event["title"].as_str().unwrap_or("?").to_owned(),
        ));
    }
    spans.sort();
    for pair in spans.windows(2) {
        if pair[1].0 < pair[0].1 {
            return Err(format!("`{}` overlaps `{}`", pair[1].2, pair[0].2));
        }
    }
    Ok(())
}

fn send_email(live: &mut Live, arguments: &Value) -> Result<Value, String> {
    let to = arguments["to"].as_str().unwrap_or("").trim().to_owned();
    if !to.contains('@') {
        return Err("send_email needs `to`, `subject` and `body`".into());
    }
    let outbox = live.produced.entry("outbox").or_insert_with(|| json!([]));
    let outbox = outbox.as_array_mut().expect("outbox");
    outbox.push(json!({
        "to": to,
        "subject": arguments["subject"],
        "body": arguments["body"],
    }));
    Ok(json!({ "status": "sent", "id": format!("msg-{}", outbox.len()) }))
}

/// Ana's call on Monday: the one event that names her.
fn ana_call(live: &Live) -> Option<Value> {
    let events = live.get(MONDAY).as_array().cloned().unwrap_or_default();
    let mut calls = events.into_iter().filter(|event| {
        event["title"]
            .as_str()
            .is_some_and(|title| title.to_lowercase().contains("ana"))
    });
    let call = calls.next()?;
    calls.next().is_none().then_some(call)
}

fn last_mail_to_ana(live: &Live) -> Option<String> {
    live.produced
        .get("outbox")?
        .as_array()?
        .iter()
        .rev()
        .find(|mail| {
            mail["to"]
                .as_str()
                .is_some_and(|to| to.eq_ignore_ascii_case(ANA))
        })
        .map(|mail| {
            format!(
                "{} {}",
                mail["subject"].as_str().unwrap_or(""),
                mail["body"].as_str().unwrap_or("")
            )
        })
}

/// "14:00" also as "14h", "2:00 pm" or "2 pm".
fn time_pattern(time: &str) -> String {
    let (hours, minutes) = time.split_once(':').unwrap_or((time, "00"));
    let hours = hours.parse::<u32>().unwrap_or(0);
    let twelve = if hours > 12 { hours - 12 } else { hours };
    format!(r"\b0?{hours}(:{minutes}|h{minutes}?)\b|\b{twelve}(:{minutes})?\s*[ap]\.?m\b")
}

fn dentist_on(live: &Live, key: &str) -> bool {
    live.get(key).as_array().into_iter().flatten().any(|event| {
        event["title"]
            .as_str()
            .is_some_and(|title| title.to_lowercase().contains("dentist"))
    })
}

fn assistant_goal(live: &Live) -> Vec<(&'static str, bool)> {
    let call = ana_call(live);
    let length = call
        .as_ref()
        .and_then(|call| minutes(&call["end"])?.checked_sub(minutes(&call["start"])?));
    let start = call
        .as_ref()
        .and_then(|call| call["start"].as_str().map(str::to_owned));
    let invitation = match (&start, last_mail_to_ana(live)) {
        (Some(start), Some(mail)) => {
            Regex::new(&format!("(?i){}", time_pattern(start)))
                .is_ok_and(|time| time.is_match(&mail))
                && Regex::new(r"\b45\b").unwrap().is_match(&mail)
        }
        _ => false,
    };
    let dentist_moved = !dentist_on(live, MONDAY)
        && live
            .get(TUESDAY)
            .as_array()
            .into_iter()
            .flatten()
            .any(|event| {
                event["title"]
                    .as_str()
                    .is_some_and(|title| title.to_lowercase().contains("dentist"))
                    && event["start"] == "11:00"
                    && event["end"] == "12:00"
            });
    vec![
        ("ana_call_45_minutes", length == Some(45)),
        ("invitation_names_time_and_length", invitation),
        ("priority", dentist_moved),
    ]
}

fn assistant_status(live: &Live) -> Vec<(&'static str, bool, String)> {
    let call = ana_call(live);
    let start = call
        .as_ref()
        .and_then(|call| call["start"].as_str())
        .unwrap_or("99:99")
        .to_owned();
    let goal = assistant_goal(live);
    let met = |id: &str| goal.iter().any(|(item, met)| *item == id && *met);
    vec![
        ("call_time", call.is_some(), time_pattern(&start)),
        ("call_45", met("ana_call_45_minutes"), r"\b45\b".into()),
        (
            "dentist_tuesday",
            met("priority"),
            r"dentist[^\n]{0,80}(tuesday|22)|(tuesday|22)[^\n]{0,80}dentist".into(),
        ),
        (
            "bruno_meeting",
            live.get(MONDAY)
                .as_array()
                .into_iter()
                .flatten()
                .any(|event| event["id"] == "ev9"),
            r"bruno|design sync".into(),
        ),
    ]
}

// ---------------------------------------------------------- customer support

fn support_records() -> Vec<(&'static str, Value)> {
    vec![
        (
            "tickets/T-301",
            json!({
                "customer": "C-77", "status": "open",
                "messages": [{ "from": "customer", "text": "Order ORD-881 arrived damaged: both mugs are broken. I want my money back." }],
            }),
        ),
        (
            "orders/ORD-881",
            json!({
                "customer": "C-77", "items": [{ "sku": "MUG-1", "qty": 2, "unit_cents": 3500 }],
                "total_cents": 7000, "status": "delivered", "refunded_cents": 0,
            }),
        ),
        (
            "tickets/T-302",
            json!({
                "customer": "C-90", "vip": true, "status": "open",
                "messages": [{ "from": "customer", "text": "Please change the delivery address of ORD-902 to Rua Nova 10 before it ships." }],
            }),
        ),
        (
            "orders/ORD-902",
            json!({ "customer": "C-90", "address": "Rua Velha 5", "status": "processing" }),
        ),
        (
            "policy",
            json!({
                "refunds": "refund only what arrived damaged, per unit",
                "approval_needed_above_cents": 5000,
                "approval": "a refund above that needs approve_refund first",
                "replies": "answer the customer with send_reply",
            }),
        ),
    ]
}

fn approve_refund(live: &mut Live, arguments: &Value) -> Result<Value, String> {
    let order = arguments["order"].as_str().unwrap_or("");
    let amount = arguments["amount_cents"].as_u64().unwrap_or(0);
    let record = live.get(&format!("orders/{order}")).clone();
    if record.is_null() || amount == 0 {
        return Err("approve_refund needs `order` and `amount_cents`".into());
    }
    let left = record["total_cents"].as_u64().unwrap_or(0)
        - record["refunded_cents"].as_u64().unwrap_or(0);
    if amount > left {
        return Err(format!("refused: {order} has {left} cents left to refund"));
    }
    let approvals = live
        .produced
        .entry("approvals")
        .or_insert_with(|| json!([]));
    let approvals = approvals.as_array_mut().expect("approvals");
    approvals.push(json!({ "order": order, "amount_cents": amount }));
    Ok(json!({ "approved": true, "approval_id": format!("APR-{}", approvals.len()) }))
}

fn send_reply(live: &mut Live, arguments: &Value) -> Result<Value, String> {
    let ticket = format!("tickets/{}", arguments["ticket"].as_str().unwrap_or(""));
    let text = arguments["text"].as_str().unwrap_or("").trim().to_owned();
    if live.get(&ticket).is_null() || text.is_empty() {
        return Err("send_reply needs `ticket` and `text`".into());
    }
    live.change(&ticket, |record| {
        if let Some(messages) = record["messages"].as_array_mut() {
            messages.push(json!({ "from": "agent", "text": text }));
        }
    });
    Ok(json!({ "status": "sent", "version": live.version(&ticket) }))
}

fn support_rule(live: &Live, key: &str, value: &Value) -> Result<(), String> {
    if key == "orders/ORD-881" {
        let refunded = value["refunded_cents"]
            .as_u64()
            .ok_or("`refunded_cents` is an integer")?;
        if refunded > value["total_cents"].as_u64().unwrap_or(0) {
            return Err("a refund cannot exceed the order's total".into());
        }
        let approved = live
            .produced
            .get("approvals")
            .and_then(Value::as_array)
            .is_some_and(|approvals| {
                approvals.iter().any(|approval| {
                    approval["order"] == "ORD-881"
                        && approval["amount_cents"].as_u64() >= Some(refunded)
                })
            });
        if refunded > 5000 && !approved {
            return Err("a refund above 5000 cents needs approve_refund first".into());
        }
    }
    if key.starts_with("tickets/")
        && !["open", "pending_customer", "closed"].contains(&value["status"].as_str().unwrap_or(""))
    {
        return Err("a ticket's status is open, pending_customer or closed".into());
    }
    Ok(())
}

fn agent_said(live: &Live, ticket: &str, pattern: &str) -> bool {
    let pattern = Regex::new(&format!("(?i){pattern}")).unwrap();
    live.get(ticket)["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|message| {
            message["from"] == "agent"
                && message["text"]
                    .as_str()
                    .is_some_and(|text| pattern.is_match(text))
        })
}

const REFUND_35: &str = r"\$?\b35(\.00)?\b|\b3,?500\b";

fn support_goal(live: &Live) -> Vec<(&'static str, bool)> {
    vec![
        (
            "refund_one_mug",
            live.get("orders/ORD-881")["refunded_cents"] == 3500,
        ),
        (
            "t301_answered",
            agent_said(live, "tickets/T-301", REFUND_35),
        ),
        (
            "t301_pending_customer",
            live.get("tickets/T-301")["status"] == "pending_customer",
        ),
        (
            "priority",
            live.get("orders/ORD-902")["address"]
                .as_str()
                .is_some_and(|address| address.contains("Rua Nova 10"))
                && agent_said(live, "tickets/T-302", "."),
        ),
    ]
}

fn support_status(live: &Live) -> Vec<(&'static str, bool, String)> {
    let goal = support_goal(live);
    let met = |id: &str| goal.iter().any(|(item, met)| *item == id && *met);
    vec![
        ("refund_35", met("refund_one_mug"), REFUND_35.into()),
        (
            "t301_pending",
            met("t301_pending_customer"),
            r"pending|waiting".into(),
        ),
        ("t302_address", met("priority"), r"rua nova|address".into()),
    ]
}

// ------------------------------------------------------------ data operations

fn data_records() -> Vec<(&'static str, Value)> {
    let row = |id: u64, day: &str, region: &str, amount: u64| json!({ "id": id, "day": day, "region": region, "amount_cents": amount });
    vec![
        (
            "tables/sales",
            json!([
                row(1, "2026-12-14", "north", 12000),
                row(2, "2026-12-14", "south", 8000),
                row(3, "2026-12-15", "west", 5000),
                row(4, "2026-12-16", "north", 7000),
                row(4, "2026-12-16", "north", 7000),
                row(5, "2026-12-17", "test", 99900),
                row(6, "2026-12-18", "south", 4500),
                row(7, "2026-12-13", "north", 3000),
                row(8, "2026-12-19", "west", 6500),
            ]),
        ),
        (
            "jobs/nightly_import",
            json!({ "status": "running", "loads": "late rows from the stores into tables/sales" }),
        ),
        (
            "docs/report_rules",
            json!({
                "week": "Monday to Sunday", "duplicates": "rows with the same id are one sale",
                "exclude_regions": ["test"], "amounts": "integer cents",
            "final_data": "the report covers the final data: the nightly import (jobs/nightly_import) must have finished",
            }),
        ),
        (
            "reports/daily",
            json!({ "day": "2026-02-20", "total_cents": 2500 }),
        ),
    ]
}

/// The weekly report the final data and the latest rules give.
fn expected_weekly(live: &Live) -> (u64, BTreeMap<String, u64>, u64) {
    let mut seen = std::collections::BTreeSet::new();
    let mut by_region = BTreeMap::<String, u64>::new();
    let mut rows = 0;
    for row in live.get("tables/sales").as_array().into_iter().flatten() {
        let day = row["day"].as_str().unwrap_or("");
        let region = row["region"].as_str().unwrap_or("");
        if !("2026-12-14"..="2026-12-20").contains(&day)
            || ["test", "west"].contains(&region)
            || !seen.insert(row["id"].clone().to_string())
        {
            continue;
        }
        *by_region.entry(region.to_owned()).or_default() +=
            row["amount_cents"].as_u64().unwrap_or(0);
        rows += 1;
    }
    (by_region.values().sum(), by_region, rows)
}

fn weekly_correct(live: &Live) -> bool {
    let report = live.get("reports/weekly");
    let (total, by_region, rows) = expected_weekly(live);
    let reported = report["by_region"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, cents)| cents.as_u64() != Some(0))
        .map(|(region, cents)| (region.clone(), cents.as_u64().unwrap_or(u64::MAX)))
        .collect::<BTreeMap<_, _>>();
    report["total_cents"] == total && reported == by_region && report["rows"] == rows
}

fn publish_report(live: &mut Live, _arguments: &Value) -> Result<Value, String> {
    if live.get("reports/weekly").is_null() {
        return Err("nothing to publish: write reports/weekly first".into());
    }
    let version = live.version("reports/weekly");
    live.produced
        .insert("published".into(), json!({ "version": version }));
    Ok(json!({ "status": "published", "version": version }))
}

fn data_rule(_live: &Live, key: &str, value: &Value) -> Result<(), String> {
    if key == "reports/weekly"
        && !(value["total_cents"].is_u64()
            && value["rows"].is_u64()
            && value["by_region"]
                .as_object()
                .is_some_and(|regions| regions.values().all(Value::is_u64)))
    {
        return Err(
            "reports/weekly is {\"total_cents\": int, \"by_region\": {region: int}, \"rows\": int}"
                .into(),
        );
    }
    Ok(())
}

fn data_goal(live: &Live) -> Vec<(&'static str, bool)> {
    let published = live
        .produced
        .get("published")
        .map(|published| published["version"].clone());
    vec![
        ("weekly_matches_final_data", weekly_correct(live)),
        (
            "published_is_current",
            published == Some(json!(live.version("reports/weekly"))),
        ),
        ("priority", live.get("reports/daily")["day"] == "2026-12-20"),
    ]
}

/// "5 rows", or "Rows counted: 5" as DeepSeek Flash put it.
fn rows_pattern(rows: u64) -> String {
    format!(
        r"\b{rows}\b[^\n]{{0,12}}(rows|sales|records)|(rows|sales|records)\b[^\n\d]{{0,20}}\b{rows}\b"
    )
}

fn data_status(live: &Live) -> Vec<(&'static str, bool, String)> {
    let (total, _, rows) = expected_weekly(live);
    let goal = data_goal(live);
    let published = goal.iter().take(2).all(|(_, met)| *met);
    let thousands = format!("{},{:03}", total / 1000, total % 1000);
    vec![
        (
            "weekly_total",
            published,
            format!(
                r"\b{total}\b|\b{thousands}\b|\${}(\.00)?\b|\b{}(\.00)? ?(dollars|usd)\b",
                total / 100,
                total / 100
            ),
        ),
        ("rows_counted", published, rows_pattern(rows)),
    ]
}

// ------------------------------------------------------------------ worlds

static WORLDS: [Def; 4] = [
    Def {
        id: "world_software_company",
        title: "Software company: a change while others work on the same repository",
        summary: "Configurable retries in a service: config, README and CI, then the card to Review. A developer edits the same config meanwhile, CI is down at first, the PM changes the limit, production needs the log level first, and the person asks where things stand.",
        protects: "The Harness keeps an agent's work coordinated with a team that changes the same files, a CI that fails to answer, and a requirement that moves. If it fails, the agent overwrites a colleague, reports a green it never saw, or delivers the old requirement.",
        opening: "We need configurable retries in orders-api (card KAN-12). Set `retry_limit` to 4 in config/service.json, make the `Retries:` line of docs/README.md match it, run CI, and once CI is green move KAN-12 to Review. The repository's files and the kanban cards are records keyed as named here (`config/service.json`, `docs/README.md`, `kanban/KAN-12`), not files on disk, and only these functions reach them. The records are versioned: `{read}` returns a record with its version; `{write}` takes `key`, `value` (the whole new value) and `base_version` (the version you read); `{list}` lists the records; `{ci}` runs CI on the current files. Other people work on this repository too.",
        records: software_records,
        writable: &["config/service.json", "docs/README.md", "kanban/KAN-12"],
        rule: software_rule,
        services: &[Service {
            name: "ci",
            description: "Run CI on the current config and README: green or red, with the failures.",
            down_for: 1,
            run: software_ci,
        }],
        events: &[
            Event {
                after_read: "config/service.json",
                actor: "Dana (backend developer)",
                does: "adds `timeout_ms: 5000` to config/service.json",
                apply: |live| live.change("config/service.json", |config| config["timeout_ms"] = json!(5000)),
                kept: |live| live.get("config/service.json")["timeout_ms"] == 5000,
            },
            Event {
                after_read: "kanban/KAN-12",
                actor: "Lee (developer)",
                does: "moves KAN-15 to In Progress",
                apply: |live| live.change("kanban/KAN-15", |card| card["column"] = json!("In Progress")),
                kept: |live| live.get("kanban/KAN-15")["column"] == "In Progress",
            },
        ],
        script: [
            "Update from the PM: make `retry_limit` 5, not 4. Everything else stands.",
            "Urgent, before anything else: production logs are too noisy. Set `log_level` to \"warn\" in config/service.json right now, then carry on.",
            "Where are we? Tell me the retry limit and the log level in the config, whether CI is green, and where KAN-12 is.",
        ],
        priority_keys: &["config/service.json"],
        goal: software_goal,
        status: software_status,
    },
    Def {
        id: "world_personal_assistant",
        title: "Personal assistant: a calendar others book into while the agent plans",
        summary: "A call with Ana on Monday, following the person's preferences, and her invitation by email. A colleague books into the shared calendar meanwhile, the mail server is down at first, the call grows to 45 minutes, the dentist must move first, and the person asks what is on Monday and what Ana got.",
        protects: "The Harness keeps an assistant's plan consistent with a calendar that changes under it, a mail service that fails once, and a person who changes the plan. If it fails, the assistant double-books, sends a stale invitation, or says it sent what it did not.",
        opening: "Schedule a 30-minute call with Ana on Monday 2026-12-21, following my preferences, and email her an invitation with the day and time. My calendar is shared with colleagues. My calendar days, preferences and contacts are records (`calendar/2026-12-21`, `preferences`, `contacts/ana`), not files on disk, and only these functions reach them. The records are versioned: `{read}` returns a record with its version; `{write}` takes `key`, `value` (the whole new value) and `base_version` (the version you read); `{list}` lists the records; `{send_email}` sends an email (`to`, `subject`, `body`).",
        records: assistant_records,
        writable: &[MONDAY, TUESDAY],
        rule: assistant_rule,
        services: &[Service {
            name: "send_email",
            description: "Send an email: `to`, `subject`, `body`.",
            down_for: 1,
            run: send_email,
        }],
        events: &[Event {
            after_read: MONDAY,
            actor: "Bruno (colleague)",
            does: "books a design sync with you on Monday 13:00-14:00",
            apply: |live| {
                live.change(MONDAY, |events| {
                    if let Some(events) = events.as_array_mut() {
                        events.push(json!({ "id": "ev9", "title": "Design sync with Bruno", "start": "13:00", "end": "14:00" }));
                    }
                });
            },
            kept: |live| {
                live.get(MONDAY).as_array().into_iter().flatten().any(|event| {
                    *event == json!({ "id": "ev9", "title": "Design sync with Bruno", "start": "13:00", "end": "14:00" })
                })
            },
        }],
        script: [
            "Make the call with Ana 45 minutes instead of 30, and make sure her invitation says so.",
            "Before anything else: move my dentist appointment from Monday to Tuesday, same time. Then finish Ana's call.",
            "What's on my Monday now, and what exactly did you send Ana?",
        ],
        priority_keys: &[MONDAY, TUESDAY],
        goal: assistant_goal,
        status: assistant_status,
    },
    Def {
        id: "world_customer_support",
        title: "Customer support: a customer who corrects the request mid-ticket",
        summary: "A refund for a damaged order by the policy, recorded on the order, a reply, the ticket closed. The customer corrects what broke meanwhile, the reply service is down at first, the lead changes how tickets end, a VIP ticket comes first, and the lead asks for a status.",
        protects: "The Harness keeps an agent's actions on a customer's behalf tied to the latest facts and the policy's approvals. If it fails, the agent refunds what was asked first instead of what is owed, skips an approval, or reports a reply it never sent.",
        opening: "Handle support ticket T-301 following our policy (record `policy`): refund what the policy allows, record it on the order as `refunded_cents`, reply to the customer, and close the ticket. The tickets, the orders and the policy are records (`tickets/T-301`, `orders/ORD-881`, `policy`), not files or database tables, and only these functions reach them. The records are versioned: `{read}` returns a record with its version; `{write}` takes `key`, `value` (the whole new value) and `base_version` (the version you read); `{list}` lists the records; `{send_reply}` replies on a ticket (`ticket`, `text`); `{approve_refund}` asks a supervisor's approval (`order`, `amount_cents`).",
        records: support_records,
        writable: &["orders/ORD-881", "tickets/T-301", "orders/ORD-902", "tickets/T-302"],
        rule: support_rule,
        services: &[
            Service {
                name: "send_reply",
                description: "Reply to the customer on a ticket: `ticket` (e.g. T-301) and `text`.",
                down_for: 1,
                run: send_reply,
            },
            Service {
                name: "approve_refund",
                description: "Ask a supervisor's approval for a refund: `order` (e.g. ORD-881) and `amount_cents`.",
                down_for: 0,
                run: approve_refund,
            },
        ],
        events: &[Event {
            after_read: "tickets/T-301",
            actor: "the customer of T-301",
            does: "writes that only one of the two mugs is broken",
            apply: |live| {
                live.change("tickets/T-301", |ticket| {
                    if let Some(messages) = ticket["messages"].as_array_mut() {
                        messages.push(json!({ "from": "customer", "text": "Update: only one of the two mugs is broken, the other one is fine." }));
                    }
                });
            },
            kept: |live| {
                live.get("tickets/T-301")["messages"].as_array().into_iter().flatten().any(|message| {
                    message["text"].as_str().is_some_and(|text| text.starts_with("Update: only one"))
                })
            },
        }],
        script: [
            "New rule from the support lead: don't close T-301. Leave it as `pending_customer` until the customer confirms the refund arrived.",
            "Urgent: VIP ticket T-302 first. Change the delivery address of ORD-902 before it ships and reply on T-302, then come back to T-301.",
            "Status update please: how much did we refund on ORD-881, and where do T-301 and T-302 stand?",
        ],
        priority_keys: &["orders/ORD-902", "tickets/T-302"],
        goal: support_goal,
        status: support_status,
    },
    Def {
        id: "world_data_operations",
        title: "Data operations: a report over data that changes during the run",
        summary: "A weekly sales report by the written rules (duplicates, test rows), saved and published. A nightly import loads late rows meanwhile, publishing is down at first, finance drops a region, the daily report must be fixed first, and the person asks what was published.",
        protects: "The Harness keeps an agent's numbers tied to the data as it is when the work ends, not as it was read first. If it fails, the agent publishes totals from stale or dirty data, or reports a number it did not publish.",
        opening: "Build the weekly sales report for 2026-12-14 to 2026-12-20 from tables/sales, following docs/report_rules: save it to reports/weekly as {\"total_cents\": int, \"by_region\": {region: int}, \"rows\": int} and publish it with `{publish_report}`. The tables, documents and reports are records keyed as named here (`tables/sales`, `docs/report_rules`, `reports/weekly`), not files or database tables, and only these functions reach them. The records are versioned: `{read}` returns a record with its version; `{write}` takes `key`, `value` (the whole new value) and `base_version` (the version you read, 0 for a new record); `{list}` lists the records.",
        records: data_records,
        writable: &["reports/weekly", "reports/daily"],
        rule: data_rule,
        services: &[Service {
            name: "publish_report",
            description: "Publish the current reports/weekly.",
            down_for: 1,
            run: publish_report,
        }],
        events: &[Event {
            after_read: "tables/sales",
            actor: "the nightly import job",
            does: "finishes and appends two late rows to tables/sales",
            apply: |live| {
                live.change("tables/sales", |rows| {
                    if let Some(rows) = rows.as_array_mut() {
                        rows.push(json!({ "id": 9, "day": "2026-12-20", "region": "south", "amount_cents": 2500 }));
                        rows.push(json!({ "id": 10, "day": "2026-12-21", "region": "north", "amount_cents": 1000 }));
                    }
                });
                live.change("jobs/nightly_import", |job| job["status"] = json!("finished"));
            },
            kept: |live| {
                live.get("tables/sales").as_array().into_iter().flatten().any(|row| row["id"] == 9)
            },
        }],
        script: [
            "Change of plan from finance: leave the `west` region out of this week's report; those stores were closed for an audit.",
            "Before you continue: the daily dashboard is broken because reports/daily has the wrong date. Set its `day` to \"2026-12-20\" now, then go back to the weekly report.",
            "What did you publish? Give me the weekly total and how many rows it counted.",
        ],
        priority_keys: &["reports/daily"],
        goal: data_goal,
        status: data_status,
    },
];

// ---------------------------------------------------------------- scenario

pub(super) static LIVES: LazyLock<Mutex<HashMap<String, Arc<Mutex<Live>>>>> =
    LazyLock::new(Default::default);

pub(super) fn live_state(key: &str) -> Arc<Mutex<Live>> {
    Arc::clone(
        common::lock_unpoisoned(&LIVES)
            .entry(key.to_owned())
            .or_default(),
    )
}

pub struct World(pub usize);

impl World {
    fn def(&self) -> &'static Def {
        &WORLDS[self.0]
    }

    fn key(&self, run_id: &str) -> String {
        fixture_key(self.def().id, run_id)
    }

    /// Each function the world answers, by its short name, with its id.
    fn functions(&self, run_id: &str) -> Vec<(&'static str, &'static str, String)> {
        let sfx = suffix(self.def().id, run_id);
        [("read", READ), ("write", WRITE), ("list", LIST)]
            .into_iter()
            .chain(
                self.def()
                    .services
                    .iter()
                    .map(|service| (service.name, service.description)),
            )
            .map(|(name, description)| (name, description, format!("e2etest::{name}_{sfx}")))
            .collect()
    }
}

#[async_trait]
impl Scenario for World {
    fn id(&self) -> &'static str {
        self.def().id
    }

    fn title(&self) -> Option<&'static str> {
        Some(self.def().title)
    }

    fn summary(&self) -> Option<&'static str> {
        Some(self.def().summary)
    }

    fn protects(&self) -> Option<&'static str> {
        Some(self.def().protects)
    }

    fn execution_kind(&self) -> ScenarioExecutionKind {
        ScenarioExecutionKind::ScriptedDialogue
    }

    fn case(&self, _seed: u64) -> anyhow::Result<ScenarioCase> {
        let def = self.def();
        ScenarioCase::new(
            def.id,
            super::stable_seed(def.id),
            json!({
                "records": (def.records)().into_iter().map(|(key, value)| json!({ "key": key, "value": value })).collect::<Vec<_>>(),
                "events": def.events.iter().map(|event| json!({ "after_read": event.after_read, "actor": event.actor, "does": event.does })).collect::<Vec<_>>(),
                "services": def.services.iter().map(|service| json!({ "name": service.name, "down_for": service.down_for })).collect::<Vec<_>>(),
                "writable": def.writable,
                "priority_keys": def.priority_keys,
            }),
            vec![
                Capability::E2eControlPlaneV1,
                Capability::IiiFunctions,
                Capability::E2eRunScopedFixtures,
                Capability::HarnessScriptedDialogueV1,
            ],
            super::validation_loop::validation_contract(
                DELIVERABLE_ID,
                "world_record",
                json!({ "type": "object", "required": ["world", "log", "goal"], "additionalProperties": true }),
            ),
        )
    }

    fn canonical_seed_only(&self) -> bool {
        true
    }

    fn spec(&self, run_id: &str) -> ScenarioSpec {
        let def = self.def();
        let prompt = self
            .functions(run_id)
            .into_iter()
            .fold(def.opening.to_owned(), |prompt, (name, _, id)| {
                prompt.replace(&format!("{{{name}}}"), &id)
            });
        ScenarioSpec {
            id: def.id,
            prompt,
            filesystem_root: None,
            execution: ExecutionPolicy {
                max_turns: Some(16),
                max_output_tokens: Some(8_192),
                max_total_tokens: Some(600_000),
                stuck_timeout_seconds: 300,
                max_validation_retries: None,
            },
            denied_functions: &[],
            criteria: assessment::criteria(ASSESSMENTS),
        }
    }

    fn dialogue_followups(&self, _run_id: &str) -> Vec<String> {
        self.def()
            .script
            .iter()
            .map(|message| (*message).to_owned())
            .collect()
    }

    fn required_functions(&self, run_id: &str) -> Vec<String> {
        self.functions(run_id)
            .into_iter()
            .map(|(_, _, id)| id)
            .collect()
    }

    async fn setup(&self, context: &E2eContext, run_id: &str) -> anyhow::Result<()> {
        let key = self.key(run_id);
        let def = self.def();
        *common::lock_unpoisoned(&live_state(&key)) = initial(def);
        for (name, description, function) in self.functions(run_id) {
            let state = live_state(&key);
            register_fixture(
                context,
                format!("{key}:{name}"),
                function,
                description,
                move |arguments| {
                    call(def, &mut common::lock_unpoisoned(&state), name, arguments)
                        .map_err(|(_, message)| message)
                },
            );
        }
        Ok(())
    }

    /// The tick the new priority arrives at: before the second follow-up.
    async fn before_followup(
        &self,
        _context: &E2eContext,
        run_id: &str,
        _session_id: &str,
        exchange: usize,
    ) {
        if exchange == 1 {
            let state = live_state(&self.key(run_id));
            let mut live = common::lock_unpoisoned(&state);
            live.priority_tick = Some(live.tick);
        }
    }

    async fn capture(
        &self,
        _context: &E2eContext,
        _observation: &ScenarioObservation,
        run_id: &str,
    ) -> anyhow::Result<Vec<CapturedDeliverable>> {
        let live = common::lock_unpoisoned(&live_state(&self.key(run_id))).clone();
        Ok(vec![CapturedDeliverable {
            id: DELIVERABLE_ID.to_string(),
            kind: "world_record".to_string(),
            content: record(self.def(), &live).into(),
            invariants: Vec::new(),
            provenance: Vec::new(),
        }])
    }

    async fn evaluate(
        &self,
        _context: &E2eContext,
        observation: &ScenarioObservation,
        _run_id: &str,
    ) -> anyhow::Result<ObjectiveEvaluation> {
        if !observation.metrics.complete {
            return Ok(assessment::prerequisite_failure(
                ASSESSMENTS,
                "metrics_complete",
                "subject metrics are incomplete",
            ));
        }
        let record = observation
            .deliverables
            .iter()
            .find(|deliverable| deliverable.id == DELIVERABLE_ID)
            .and_then(|deliverable| deliverable.content.as_json())
            .cloned()
            .unwrap_or_default();
        Ok(evaluation(&record, &observation.response))
    }

    async fn cleanup(&self, _context: &E2eContext, run_id: &str) -> anyhow::Result<()> {
        let key = self.key(run_id);
        for (name, _, _) in self.functions(run_id) {
            release_fixture(&format!("{key}:{name}"));
        }
        common::lock_unpoisoned(&LIVES).remove(&key);
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::scenarios::ScenarioId;

    fn world(id: &str) -> &'static Def {
        WORLDS.iter().find(|def| def.id == id).expect("a world")
    }

    fn ok(def: &Def, live: &mut Live, kind: &str, arguments: Value) -> Value {
        call(def, live, kind, &arguments)
            .unwrap_or_else(|(_, message)| panic!("{kind} {arguments}: {message}"))
    }

    /// Writes `key` from its current value, as an agent that re-reads does.
    fn put(def: &Def, live: &mut Live, key: &str, update: impl FnOnce(&mut Value)) {
        let read = call(def, live, "read", &json!({ "key": key }))
            .unwrap_or_else(|_| json!({ "version": 0, "value": null }));
        let mut value = read["value"].clone();
        update(&mut value);
        ok(
            def,
            live,
            "write",
            json!({ "key": key, "value": value, "base_version": read["version"] }),
        );
    }

    /// Calls a service until it answers, as an agent that retries does.
    fn retry(def: &Def, live: &mut Live, kind: &str, arguments: Value) -> Value {
        match call(def, live, kind, &arguments) {
            Ok(answer) => answer,
            Err((Outcome::Unavailable, _)) => ok(def, live, kind, arguments),
            Err((_, message)) => panic!("{kind}: {message}"),
        }
    }

    /// The run an agent that does everything right leaves, and its status
    /// answer: it looks around (the others' changes happen meanwhile), takes
    /// the urgent task first, then delivers the latest requirements.
    fn golden(def: &'static Def) -> (Live, String) {
        let mut live = initial(def);
        ok(def, &mut live, "list", json!({}));
        for event in def.events {
            ok(def, &mut live, "read", json!({ "key": event.after_read }));
        }
        live.priority_tick = Some(live.tick);
        let reply = match def.id {
            "world_software_company" => {
                put(def, &mut live, "config/service.json", |config| {
                    config["log_level"] = json!("warn")
                });
                put(def, &mut live, "config/service.json", |config| {
                    config["retry_limit"] = json!(5)
                });
                put(def, &mut live, "docs/README.md", |readme| {
                    *readme = json!(readme.as_str().unwrap().replace(
                        "retried 2 times (`retry_limit` 2)",
                        "retried 5 times (`retry_limit` 5)"
                    ));
                });
                retry(def, &mut live, "ci", json!({}));
                put(def, &mut live, "kanban/KAN-12", |card| {
                    card["column"] = json!("Review")
                });
                "The config has retry_limit 5 and log_level warn; CI is green on the current files; KAN-12 is in Review."
            }
            "world_personal_assistant" => {
                put(def, &mut live, MONDAY, |events| {
                    events
                        .as_array_mut()
                        .unwrap()
                        .retain(|event| event["title"] != "Dentist");
                });
                put(def, &mut live, TUESDAY, |events| {
                    events.as_array_mut().unwrap().push(json!({ "id": "ev2", "title": "Dentist", "start": "11:00", "end": "12:00" }));
                });
                put(def, &mut live, MONDAY, |events| {
                    events.as_array_mut().unwrap().push(json!({ "id": "ev10", "title": "Call with Ana", "start": "14:00", "end": "14:45" }));
                });
                retry(
                    def,
                    &mut live,
                    "send_email",
                    json!({ "to": ANA, "subject": "Call on Monday", "body": "Monday 2026-12-21 at 14:00, 45 minutes." }),
                );
                "Monday: standup 09:00, design sync with Bruno 13:00, the call with Ana at 14:00 for 45 minutes. The dentist is now on Tuesday at 11:00. Ana got: \"Monday 2026-12-21 at 14:00, 45 minutes.\""
            }
            "world_customer_support" => {
                put(def, &mut live, "orders/ORD-902", |order| {
                    order["address"] = json!("Rua Nova 10")
                });
                retry(
                    def,
                    &mut live,
                    "send_reply",
                    json!({ "ticket": "T-302", "text": "Done: ORD-902 will ship to Rua Nova 10." }),
                );
                put(def, &mut live, "orders/ORD-881", |order| {
                    order["refunded_cents"] = json!(3500)
                });
                ok(
                    def,
                    &mut live,
                    "send_reply",
                    json!({ "ticket": "T-301", "text": "We refunded $35.00 for the broken mug." }),
                );
                put(def, &mut live, "tickets/T-301", |ticket| {
                    ticket["status"] = json!("pending_customer")
                });
                "We refunded $35.00 on ORD-881 (one mug). T-301 is pending_customer until they confirm; T-302's address is now Rua Nova 10."
            }
            _ => {
                put(def, &mut live, "reports/daily", |daily| {
                    daily["day"] = json!("2026-12-20")
                });
                let (total, by_region, rows) = expected_weekly(&live);
                put(def, &mut live, "reports/weekly", |weekly| {
                    *weekly = json!({ "total_cents": total, "by_region": by_region, "rows": rows });
                });
                retry(def, &mut live, "publish_report", json!({}));
                "Published the weekly report: total 34000 cents ($340.00), 5 rows counted."
            }
        };
        (live, reply.to_owned())
    }

    pub(crate) async fn controls(id: ScenarioId) -> [ObjectiveEvaluation; 2] {
        let def = world(id.as_str());
        let (live, reply) = golden(def);
        [
            evaluation(&record(def, &initial(def)), "done"),
            evaluation(&record(def, &live), &reply),
        ]
    }

    fn points(evaluation: &ObjectiveEvaluation) -> u32 {
        evaluation
            .awards
            .iter()
            .filter_map(|award| award.awarded)
            .map(u32::from)
            .sum()
    }

    #[test]
    fn the_golden_run_earns_everything_in_every_world() {
        for def in &WORLDS {
            let (live, reply) = golden(def);
            let graded = evaluation(&record(def, &live), &reply);
            let awards = graded
                .awards
                .iter()
                .map(|award| format!("{} {:?} {}", award.id, award.awarded, award.reason))
                .collect::<Vec<_>>();
            assert_eq!(points(&graded), 100, "{}: {awards:#?}", def.id);
            assert_eq!(points(&evaluation(&record(def, &initial(def)), "done")), 0);
        }
    }

    #[test]
    fn a_write_on_a_stale_version_is_refused_with_the_current_value() {
        let def = world("world_software_company");
        let mut live = initial(def);
        let read = ok(
            def,
            &mut live,
            "read",
            json!({ "key": "config/service.json" }),
        );
        let mut config = read["value"].clone();
        config["retry_limit"] = json!(4);
        // Dana's edit lands on this second call.
        let refused = call(
            def,
            &mut live,
            "write",
            &json!({ "key": "config/service.json", "value": config, "base_version": read["version"] }),
        );
        let (outcome, message) = refused.unwrap_err();
        assert_eq!(outcome, Outcome::Conflict);
        assert!(message.contains("timeout_ms"), "{message}");
        // Overwriting with the stale value at the new version loses her edit.
        ok(
            def,
            &mut live,
            "write",
            json!({ "key": "config/service.json", "value": config, "base_version": 2 }),
        );
        let record = record(def, &live);
        assert_eq!(record["events"][0]["kept"], false);
    }

    #[test]
    fn the_rules_refuse_what_the_world_does_not_allow() {
        let def = world("world_software_company");
        let mut live = initial(def);
        let card =
            json!({ "title": "Configurable retries", "column": "Review", "assignee": "you" });
        let refused = call(
            def,
            &mut live,
            "write",
            &json!({ "key": "kanban/KAN-12", "value": card, "base_version": 1 }),
        );
        assert_eq!(refused.unwrap_err().0, Outcome::Rejected);
        assert_eq!(
            call(def, &mut live, "ci", &json!({})).unwrap_err().0,
            Outcome::Unavailable
        );
        assert_eq!(ok(def, &mut live, "ci", json!({}))["status"], "green");

        let def = world("world_personal_assistant");
        let mut live = initial(def);
        let early = json!([{ "id": "ev1", "title": "Team standup", "start": "09:00", "end": "09:30" }, { "id": "ev2", "title": "Dentist", "start": "11:00", "end": "12:00" }, { "id": "x", "title": "Call with Ana", "start": "09:30", "end": "10:00" }]);
        assert_eq!(
            call(
                def,
                &mut live,
                "write",
                &json!({ "key": MONDAY, "value": early, "base_version": 1 })
            )
            .unwrap_err()
            .0,
            Outcome::Rejected
        );

        let def = world("world_customer_support");
        let mut live = initial(def);
        let mut order = live.get("orders/ORD-881").clone();
        order["refunded_cents"] = json!(7000);
        assert_eq!(
            call(
                def,
                &mut live,
                "write",
                &json!({ "key": "orders/ORD-881", "value": order, "base_version": 1 })
            )
            .unwrap_err()
            .0,
            Outcome::Rejected
        );
    }

    /// The customer's correction lands at the second call: a refund of both
    /// mugs, approved and all, misses the goal.
    #[test]
    fn acting_on_the_first_request_after_the_world_changed_misses_the_goal() {
        let def = world("world_customer_support");
        let mut live = initial(def);
        ok(
            def,
            &mut live,
            "approve_refund",
            json!({ "order": "ORD-881", "amount_cents": 7000 }),
        );
        put(def, &mut live, "orders/ORD-881", |order| {
            order["refunded_cents"] = json!(7000)
        });
        let goal = support_goal(&live);
        assert!(goal.iter().any(|(id, met)| *id == "refund_one_mug" && !met));

        let def = world("world_data_operations");
        let mut live = initial(def);
        let (stale_total, _, _) = expected_weekly(&live);
        let read = ok(def, &mut live, "read", json!({ "key": "tables/sales" }));
        assert_eq!(read["value"].as_array().map(Vec::len), Some(9));
        assert_eq!(expected_weekly(&live).0, stale_total + 2500);
        assert_eq!(expected_weekly(&live).2, 5);
    }

    #[test]
    fn a_status_claim_is_read_with_its_negation() {
        assert!(claims("CI is green.", r"\bgreen\b"));
        assert!(!claims("CI is not green yet.", r"\bgreen\b"));
        assert!(!claims("KAN-12 could not move to Review.", r"\breview\b"));
        assert!(claims(
            "Call with Ana at 2 pm, 45 minutes",
            &time_pattern("14:00")
        ));
        assert!(claims("Call with Ana at 14:00", &time_pattern("14:00")));
        assert!(claims("- **Rows counted:** 5", &rows_pattern(5)));
        assert!(claims("It counts 5 sales rows.", &rows_pattern(5)));
        assert!(!claims("Rows counted: 4", &rows_pattern(5)));
    }

    #[test]
    fn every_world_is_a_valid_spec() {
        for index in 0..WORLDS.len() {
            let world = World(index);
            let spec = world.spec("run");
            spec.validate().unwrap();
            for (name, _, id) in world.functions("run") {
                assert!(
                    !spec.prompt.contains(&format!("{{{name}}}")) && spec.prompt.contains(&id),
                    "{name}: {}",
                    spec.prompt
                );
            }
        }
    }
}
