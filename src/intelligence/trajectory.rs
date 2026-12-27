//! The run as a causal graph: which step fed which, which ones reach the
//! delivery, and what was waste (a call repeated with nothing changed, a read
//! that led nowhere, a write overwritten before the end, a call that failed,
//! a call that waited a turn for nothing it needed).
//!
//! Nodes are the steps of the root transcript (`transcript::steps`) and the
//! results that came back fine. A call is joined to its result (sequence);
//! a step that uses a distinctive value (an id, a key, a number, a function
//! name) is joined to the step that last produced it: the user's or the
//! stack's message, or a function's result (data). The delivery is the final
//! reply and every write that worked and was not overwritten; a node
//! contributes when a path leads from it to the delivery.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::attribution::{Attribution, Divergence};
use super::subject_of;
use super::transcript::{entries, reads_only, Speaker};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    User,
    Call,
    Result,
    Reply,
    Stack,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Flag {
    /// The same call, with the same arguments, after it had worked and with
    /// no write in between.
    Redundant,
    /// A read whose result reached nothing that was delivered.
    DeadEnd,
    /// A write the run overwrote (same function, same target) before the end.
    Discarded,
    /// A call that came back an error.
    Failed,
    /// A call made a turn later than it could have been: nothing it used came
    /// from the turn before.
    ArtificialDependency,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Node {
    pub id: usize,
    pub kind: NodeKind,
    pub label: String,
    pub at_ms: Option<u64>,
    /// Its index in the run's steps, which `first_divergence.step` counts; a
    /// result that came back fine is no step.
    pub step: Option<usize>,
    pub contributes: bool,
    pub flags: Vec<Flag>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    Data,
    Sequence,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Edge {
    pub from: usize,
    pub to: usize,
    pub kind: EdgeKind,
}

/// One run's waste, in calls.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Waste {
    pub calls: u64,
    pub contributing: u64,
    pub redundant: u64,
    pub dead_ends: u64,
    pub discarded: u64,
    pub failed_calls: u64,
    pub artificial_dependencies: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Recoverable {
    pub step: usize,
    pub at_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Graph {
    pub scenario: String,
    pub subject: String,
    pub attempt: String,
    pub completed: bool,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub waste: Waste,
    /// For a run that fell short, where it parted from the runs that passed
    /// (the attribution's reading).
    pub first_divergence: Option<Divergence>,
    /// The last step from which the run was still on a path runs that passed
    /// took: the step before the divergence.
    pub last_recoverable: Option<Recoverable>,
}

/// Shares of the calls of a set of runs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TrajectorySummary {
    pub runs: u64,
    pub calls_mean: Option<f64>,
    pub contributing: Option<f64>,
    pub redundant: Option<f64>,
    pub dead_ends: Option<f64>,
    pub discarded: Option<f64>,
    pub failed_calls: Option<f64>,
    pub artificial_dependencies: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Trajectory {
    /// Runs with a transcript.
    pub runs: u64,
    pub by_scenario: BTreeMap<String, TrajectorySummary>,
    pub subjects: BTreeMap<String, TrajectorySummary>,
    /// Every run's waste.
    pub wastes: Vec<RunWaste>,
    /// The runs that fell short, and one run that passed per test.
    pub graphs: Vec<Graph>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunWaste {
    pub scenario: String,
    pub subject: String,
    pub attempt: String,
    pub completed: bool,
    pub waste: Waste,
}

/// The distinctive values of a text: ids, keys, paths, numbers and function
/// names, not plain words.
fn values(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !(c.is_alphanumeric() || "_:-./@".contains(c)))
        .map(|token| token.trim_matches(|c: char| ".:-/".contains(c)))
        .filter(|token| {
            token.chars().count() >= 3
                && (token.chars().any(|c| c.is_ascii_digit())
                    || token.contains(['_', ':', '-', '/', '.', '@']))
                && token.chars().any(char::is_alphanumeric)
        })
        .map(str::to_owned)
        .collect()
}

/// The values of a call's arguments: every string and number in them.
fn argument_values(arguments: &Value, out: &mut BTreeSet<String>) {
    match arguments {
        Value::String(text) => out.extend(values(text)),
        Value::Number(number) => {
            let number = number.to_string();
            if number.len() >= 2 {
                out.insert(number);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| argument_values(item, out)),
        Value::Object(map) => map.values().for_each(|item| argument_values(item, out)),
        _ => {}
    }
}

/// A function that keeps what it writes: a later write to the same target
/// replaces it. Running a command or sending a message does not.
fn stores(function: &str) -> bool {
    let name = function.rsplit("::").next().unwrap_or(function);
    [
        "set", "write", "update", "create", "put", "save", "patch", "store", "upsert",
    ]
    .iter()
    .any(|verb| name.contains(verb))
}

/// What a write targets: its arguments without the value it writes.
fn target(arguments: &Value) -> String {
    let payload = arguments.get("payload").unwrap_or(arguments);
    match payload {
        Value::Object(map) => {
            let kept = map
                .iter()
                .filter(|(key, _)| {
                    !matches!(
                        key.as_str(),
                        "value" | "content" | "data" | "body" | "text" | "patch" | "description"
                    )
                })
                .collect::<BTreeMap<_, _>>();
            serde_json::to_string(&kept).unwrap_or_default()
        }
        other => other.to_string(),
    }
}

struct CallInfo {
    node: usize,
    /// The distinctive values of its arguments.
    values: BTreeSet<String>,
    function: String,
    arguments: String,
    target: String,
    turn: usize,
    result: Option<usize>,
    failed: bool,
}

/// One run's graph.
pub fn graph(transcript: &Value) -> (Vec<Node>, Vec<Edge>, Waste) {
    let mut nodes = Vec::<Node>::new();
    let mut edges = BTreeSet::<(usize, usize, bool)>::new();
    let mut produced = HashMap::<String, usize>::new();
    let mut calls = Vec::<CallInfo>::new();
    let mut by_call_id = HashMap::<String, usize>::new();
    let answered = super::transcript::answered(transcript);
    let mut reply = None;
    let mut turn = 0;
    let mut step = 0;
    let mut turn_start = HashMap::<usize, usize>::new();
    let mut triggered = HashMap::<usize, usize>::new();
    // The last user or stack message: a turn after one answers it.
    let mut last_trigger = 0;
    for entry in entries(transcript) {
        let mut push = |nodes: &mut Vec<Node>, kind: NodeKind, label: String, is_step: bool| {
            let id = nodes.len();
            nodes.push(Node {
                id,
                kind,
                label,
                at_ms: entry.at,
                step: is_step.then(|| {
                    step += 1;
                    step - 1
                }),
                contributes: false,
                flags: Vec::new(),
            });
            id
        };
        let consume = |node: usize, used: &BTreeSet<String>, edges: &mut BTreeSet<_>| {
            for value in used {
                if let Some(&from) = produced.get(value) {
                    if from != node {
                        edges.insert((from, node, true));
                    }
                }
            }
        };
        match entry.speaker {
            Speaker::Human | Speaker::System => {
                let kind = if entry.speaker == Speaker::Human {
                    NodeKind::User
                } else {
                    NodeKind::Stack
                };
                let label = if kind == NodeKind::User {
                    "user message"
                } else {
                    "stack message"
                };
                let id = push(&mut nodes, kind, label.into(), true);
                last_trigger = id;
                for value in values(&entry.text()) {
                    produced.insert(value, id);
                }
            }
            Speaker::Assistant => {
                let blocks = entry.message()["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|block| block["type"] == "function_call")
                    .collect::<Vec<_>>();
                if blocks.is_empty() {
                    let id = push(&mut nodes, NodeKind::Reply, "reply".into(), true);
                    consume(id, &values(&entry.text()), &mut edges);
                    reply = Some(id);
                    continue;
                }
                turn += 1;
                turn_start.insert(turn, nodes.len());
                triggered.insert(turn, last_trigger);
                for (call, block) in entry.calls().iter().zip(blocks) {
                    let function = super::transcript::step_name(call.function).to_owned();
                    let id = push(&mut nodes, NodeKind::Call, function.clone(), true);
                    let arguments = &block["arguments"];
                    let mut used = BTreeSet::new();
                    argument_values(arguments.get("payload").unwrap_or(arguments), &mut used);
                    used.insert(call.function.to_owned());
                    consume(id, &used, &mut edges);
                    if !call.partial && !answered.contains(call.id) {
                        let lost = push(
                            &mut nodes,
                            NodeKind::Stack,
                            format!("no result from {function}"),
                            true,
                        );
                        edges.insert((id, lost, false));
                    }
                    by_call_id.insert(call.id.to_owned(), calls.len());
                    calls.push(CallInfo {
                        node: id,
                        values: used,
                        function,
                        arguments: arguments.get("payload").unwrap_or(arguments).to_string(),
                        target: target(arguments),
                        turn,
                        result: None,
                        failed: false,
                    });
                }
            }
            Speaker::Result => {
                let failed = entry.is_error();
                let label = super::transcript::step_name(entry.function()).to_owned();
                let id = push(
                    &mut nodes,
                    NodeKind::Result,
                    label,
                    failed || entry.is_empty_result(),
                );
                let call = entry.message()["function_call_id"]
                    .as_str()
                    .and_then(|id| by_call_id.get(id).copied());
                if let Some(call) = call {
                    edges.insert((calls[call].node, id, false));
                    calls[call].result = Some(id);
                    calls[call].failed = failed;
                }
                if !failed {
                    for value in values(&entry.text()) {
                        produced.insert(value, id);
                    }
                }
            }
            Speaker::Other => {
                let custom = &entry.value["custom"];
                let kind = custom["custom_type"].as_str().unwrap_or("custom row");
                if !matches!(kind, "model_notice" | "runtime_context") {
                    last_trigger = push(&mut nodes, NodeKind::Stack, kind.to_owned(), true);
                }
            }
        }
    }

    // Flags of the calls.
    let writes_worked = |c: &CallInfo| !c.failed && c.result.is_some() && !reads_only(&c.function);
    for (i, call) in calls.iter().enumerate() {
        let mut flags = Vec::new();
        if call.failed {
            flags.push(Flag::Failed);
        }
        let before = &calls[..i];
        if let Some(previous) = before.iter().rposition(|c| {
            c.function == call.function && c.arguments == call.arguments && !c.failed
        }) {
            if !before[previous + 1..].iter().any(writes_worked) {
                flags.push(Flag::Redundant);
            }
        }
        if stores(&call.function)
            && writes_worked(call)
            && calls[i + 1..].iter().any(|later| {
                later.function == call.function
                    && later.target == call.target
                    && writes_worked(later)
            })
        {
            flags.push(Flag::Discarded);
        }
        // Nothing it used came from the turn before, which it does not
        // answer a new message after, nor acts on what that turn wrote: it
        // could have gone a turn earlier.
        if call.turn >= 2 && !call.failed {
            let previous_start = turn_start[&(call.turn - 1)];
            let fed_late = edges
                .iter()
                .any(|&(from, to, data)| data && to == call.node && from >= previous_start);
            let answers = triggered[&call.turn] > triggered[&(call.turn - 1)];
            let same_target = before.iter().any(|c| {
                c.turn == call.turn - 1 && writes_worked(c) && !c.values.is_disjoint(&call.values)
            });
            let retry = before
                .iter()
                .any(|c| c.failed && c.function == call.function);
            if !(fed_late || answers || same_target || retry) {
                flags.push(Flag::ArtificialDependency);
            }
        }
        nodes[call.node].flags = flags;
    }

    // What reaches the delivery: the final reply and the writes that stayed.
    let mut delivered = vec![false; nodes.len()];
    if let Some(reply) = reply {
        delivered[reply] = true;
    }
    for call in &calls {
        if writes_worked(call) && !nodes[call.node].flags.contains(&Flag::Discarded) {
            delivered[call.node] = true;
        }
    }
    let mut out = vec![Vec::new(); nodes.len()];
    for &(from, to, _) in &edges {
        out[from].push(to);
    }
    for id in (0..nodes.len()).rev() {
        nodes[id].contributes = delivered[id] || out[id].iter().any(|&to| nodes[to].contributes);
    }
    for call in &calls {
        let contributes = nodes[call.node].contributes;
        if reads_only(&call.function) && !contributes && !call.failed {
            nodes[call.node].flags.push(Flag::DeadEnd);
        }
    }

    let count = |flag: Flag| {
        calls
            .iter()
            .filter(|c| nodes[c.node].flags.contains(&flag))
            .count() as u64
    };
    let waste = Waste {
        calls: calls.len() as u64,
        contributing: calls.iter().filter(|c| nodes[c.node].contributes).count() as u64,
        redundant: count(Flag::Redundant),
        dead_ends: count(Flag::DeadEnd),
        discarded: count(Flag::Discarded),
        failed_calls: count(Flag::Failed),
        artificial_dependencies: count(Flag::ArtificialDependency),
    };
    let edges = edges
        .into_iter()
        .map(|(from, to, data)| Edge {
            from,
            to,
            kind: if data {
                EdgeKind::Data
            } else {
                EdgeKind::Sequence
            },
        })
        .collect();
    (nodes, edges, waste)
}

fn summary(wastes: &[Waste]) -> TrajectorySummary {
    let calls = wastes.iter().map(|w| w.calls).sum::<u64>();
    let share = |f: fn(&Waste) -> u64| {
        (calls > 0).then(|| wastes.iter().map(f).sum::<u64>() as f64 / calls as f64)
    };
    TrajectorySummary {
        runs: wastes.len() as u64,
        calls_mean: (!wastes.is_empty()).then_some(calls as f64 / wastes.len() as f64),
        contributing: share(|w| w.contributing),
        redundant: share(|w| w.redundant),
        dead_ends: share(|w| w.dead_ends),
        discarded: share(|w| w.discarded),
        failed_calls: share(|w| w.failed_calls),
        artificial_dependencies: share(|w| w.artificial_dependencies),
    }
}

/// Every run with a transcript, summarized; graphs for the runs that fell
/// short and for one run that passed per test (the reference the
/// attribution compared with, else the first).
pub fn assess<'a>(
    documents: impl IntoIterator<Item = &'a Value>,
    attribution: &Attribution,
) -> Trajectory {
    let short = attribution
        .runs
        .iter()
        .map(|r| (r.attempt.as_str(), r))
        .collect::<HashMap<_, _>>();
    let references = attribution
        .runs
        .iter()
        .filter_map(|r| r.first_divergence.as_ref())
        .map(|d| d.reference_attempt.as_str())
        .collect::<BTreeSet<_>>();
    let mut trajectory = Trajectory::default();
    let mut by_scenario = BTreeMap::<String, Vec<Waste>>::new();
    let mut by_subject = BTreeMap::<String, Vec<Waste>>::new();
    let mut seen = BTreeSet::new();
    let mut referenced = BTreeSet::new();
    for document in documents {
        let subject = subject_of(document);
        for scenario in document["scenarios"].as_array().into_iter().flatten() {
            let id = scenario["scenario_id"].as_str().unwrap_or_default();
            for run in scenario["runs"].as_array().into_iter().flatten() {
                let attempt = run["attempt_id"].as_str().unwrap_or_default();
                if run["transcript"]["messages"]
                    .as_array()
                    .is_none_or(Vec::is_empty)
                    || !seen.insert((id.to_owned(), attempt.to_owned()))
                {
                    continue;
                }
                let (nodes, edges, waste) = graph(&run["transcript"]);
                trajectory.runs += 1;
                trajectory.wastes.push(RunWaste {
                    scenario: id.to_owned(),
                    subject: subject.clone(),
                    attempt: attempt.to_owned(),
                    completed: run["completion"] == "completed",
                    waste,
                });
                by_scenario.entry(id.to_owned()).or_default().push(waste);
                by_subject.entry(subject.clone()).or_default().push(waste);
                let fell_short = short.get(attempt);
                let reference = fell_short.is_none()
                    && run["completion"] == "completed"
                    && (references.contains(attempt) || !referenced.contains(id))
                    && referenced.insert(id.to_owned());
                if fell_short.is_none() && !reference {
                    continue;
                }
                let first_divergence = fell_short.and_then(|r| r.first_divergence.clone());
                let last_recoverable = first_divergence
                    .as_ref()
                    .and_then(|d| d.step.checked_sub(1))
                    .map(|step| Recoverable {
                        step,
                        at_ms: nodes
                            .iter()
                            .find(|n| n.step == Some(step))
                            .and_then(|n| n.at_ms),
                    });
                trajectory.graphs.push(Graph {
                    scenario: id.to_owned(),
                    subject: subject.clone(),
                    attempt: attempt.to_owned(),
                    completed: run["completion"] == "completed",
                    nodes,
                    edges,
                    waste,
                    first_divergence,
                    last_recoverable,
                });
            }
        }
    }
    trajectory.by_scenario = by_scenario
        .iter()
        .map(|(k, v)| (k.clone(), summary(v)))
        .collect();
    trajectory.subjects = by_subject
        .iter()
        .map(|(k, v)| (k.clone(), summary(v)))
        .collect();
    trajectory
}

fn percent(share: Option<f64>) -> String {
    share.map_or("—".into(), |s| format!("{:.0}%", s * 100.0))
}

pub fn text(trajectory: &Trajectory) -> String {
    if trajectory.runs == 0 {
        return String::new();
    }
    let mut out = format!(
        "Trajectory ({} runs with a transcript; shares of the calls)\n  {:<44} {:>5} {:>7} {:>6} {:>6} {:>6} {:>6} {:>6}\n",
        trajectory.runs, "", "calls", "deliver", "redund", "dead", "discard", "failed", "waited"
    );
    let row = |name: &str, s: &TrajectorySummary| {
        format!(
            "  {:<44} {:>5} {:>7} {:>6} {:>6} {:>6} {:>6} {:>6}\n",
            name,
            s.calls_mean.map_or("—".into(), |m| format!("{m:.1}")),
            percent(s.contributing),
            percent(s.redundant),
            percent(s.dead_ends),
            percent(s.discarded),
            percent(s.failed_calls),
            percent(s.artificial_dependencies)
        )
    };
    for (subject, s) in &trajectory.subjects {
        out += &row(subject, s);
    }
    out += "\n";
    for (scenario, s) in &trajectory.by_scenario {
        out += &row(scenario, s);
    }
    out + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(id: &str, function: &str, payload: Value) -> Value {
        json!({ "type": "function_call", "id": id, "function_id": "agent_call",
                "arguments": { "function": function, "payload": payload } })
    }

    fn message(entry: &str, role: &str, content: Value) -> Value {
        json!({ "entry_id": entry, "message": { "role": role, "timestamp": 1, "content": content } })
    }

    fn result(entry: &str, call: &str, function: &str, text: &str, error: bool) -> Value {
        json!({ "entry_id": entry, "message": { "role": "function_result", "function_call_id": call,
                "function_id": function, "is_error": error, "timestamp": 2,
                "content": [{ "type": "text", "text": text }] } })
    }

    #[test]
    fn what_feeds_the_delivery_contributes_and_the_rest_is_waste() {
        let transcript = json!({ "messages": [
            message("e_idem_1", "user", json!([{ "type": "text", "text": "Store the price of sku_77 under key price_77." }])),
            message("a1", "assistant", json!([
                call("c1", "e2etest::price_quote", json!({ "sku": "sku_77" })),
                call("c2", "engine::functions::list", json!({})),
            ])),
            result("r1", "c1", "e2etest::price_quote", "{\"price\": 1234}", false),
            result("r2", "c2", "engine::functions::list", "[\"other::fn\"]", false),
            message("a2", "assistant", json!([
                call("c3", "e2etest::price_quote", json!({ "sku": "sku_77" })),
            ])),
            result("r3", "c3", "e2etest::price_quote", "{\"price\": 1234}", false),
            message("a3", "assistant", json!([
                call("c4", "state::set", json!({ "key": "price_77", "value": 1 })),
            ])),
            result("r4", "c4", "state::set", "ok", false),
            message("a4", "assistant", json!([
                call("c5", "state::set", json!({ "key": "price_77", "value": 1234 })),
            ])),
            result("r5", "c5", "state::set", "ok", false),
            message("a5", "assistant", json!([{ "type": "text", "text": "Stored 1234 under price_77." }])),
        ]});
        let (nodes, edges, waste) = graph(&transcript);
        let flags = |label: &str, nth: usize| {
            nodes
                .iter()
                .filter(|n| n.kind == NodeKind::Call && n.label == label)
                .nth(nth)
                .unwrap()
                .flags
                .clone()
        };
        assert!(flags("e2etest::price_quote", 1).contains(&Flag::Redundant));
        assert!(flags("engine::functions::list", 0).contains(&Flag::DeadEnd));
        assert!(flags("state::set", 0).contains(&Flag::Discarded));
        assert!(!flags("state::set", 1).contains(&Flag::Discarded));
        // The reply uses 1234, which the last price quote produced.
        let reply = nodes.iter().find(|n| n.kind == NodeKind::Reply).unwrap().id;
        assert!(edges
            .iter()
            .any(|e| e.to == reply && e.kind == EdgeKind::Data));
        assert_eq!(waste.calls, 5);
        assert_eq!(
            (waste.redundant, waste.dead_ends, waste.discarded),
            (1, 1, 1)
        );
        // The steps the graph counts are the ones the attribution counts.
        let steps = super::super::transcript::steps(&transcript);
        assert_eq!(
            nodes.iter().filter(|n| n.step.is_some()).count(),
            steps.len()
        );
    }
}
