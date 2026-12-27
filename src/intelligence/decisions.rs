//! Decision efficiency: whether the agent took a reasonable path for the task,
//! and what a successful outcome costs.
//!
//! A run's path is measured from its root transcript and metrics. Waste is
//! read against the task, not in the absolute: a successful run is compared
//! with the leanest successful run of the same scenario in the same set of
//! results, whatever its subject. A failed run's whole cost bought nothing,
//! which [`Efficiency::cost_per_success`] counts.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::transcript::{entries, reads_only, Speaker};
use super::Rate;

/// The path one run took.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Path {
    pub calls: u32,
    /// Calls that only read: listings, file reads, searches, descriptions.
    pub reads: u32,
    /// Agents it started (`harness::spawn`).
    pub spawns: u32,
    /// Planning steps (`harness::todo` and the like).
    pub planning: u32,
    /// Calls made again, the same function with the same arguments, after
    /// the same call had failed.
    pub repeated_failures: u32,
    /// Calls before the first one that changed something and worked.
    pub before_first_change: u32,
    /// The subject's cost in USD, when priced.
    pub cost_usd: Option<f64>,
    /// The share of that cost spent in child sessions.
    pub child_cost_share: Option<f64>,
}

pub fn path(run: &Value) -> Path {
    let transcript = &run["transcript"];
    let mut path = Path::default();
    for entry in entries(transcript) {
        if entry.speaker != Speaker::Assistant {
            continue;
        }
        for call in entry.calls().into_iter().filter(|call| !call.partial) {
            path.calls += 1;
            if call.function.contains("spawn") {
                path.spawns += 1;
            }
            if call.function.contains("todo") || call.function.ends_with("::plan") {
                path.planning += 1;
            } else if reads_only(call.function) {
                path.reads += 1;
            }
        }
    }
    let outcomes = crate::scenarios::common::function_outcomes(transcript);
    // The first call that changed something and worked: a refused or
    // malformed call changed nothing.
    path.before_first_change = outcomes
        .iter()
        .position(|outcome| !reads_only(&outcome.function_id) && outcome.is_error == Some(false))
        .unwrap_or(outcomes.len()) as u32;
    let mut failed = Vec::new();
    for outcome in outcomes {
        let call = (outcome.function_id, outcome.arguments);
        if failed.contains(&call) {
            path.repeated_failures += 1;
        }
        if outcome.is_error == Some(true) && !failed.contains(&call) {
            failed.push(call);
        }
    }
    path.cost_usd = run["cost"]["subject_usd"].as_f64();
    let root = run["metrics"]["root_session_id"].as_str();
    let sessions = run["metrics"]["by_session"].as_array();
    if let (Some(root), Some(sessions), Some(cost)) = (root, sessions, path.cost_usd) {
        let children = sessions
            .iter()
            .filter(|session| session["session_id"].as_str() != Some(root))
            .filter_map(|session| session["cost_usd"].as_f64())
            .fold(0.0, |sum, cost| sum + cost);
        path.child_cost_share = (cost > 0.0).then(|| (children / cost).min(1.0));
    }
    path
}

/// How far past the leanest successful run counts as waste.
// ponytail: one fixed factor for every scenario; per-scenario budgets if a
// task's leanest run proves an outlier.
const WASTE_FACTOR: f64 = 3.0;

/// What a successful run did beyond the leanest successful run of its task.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Waste {
    /// Started agents where another successful run started none.
    pub over_delegation: bool,
    /// Read more than three times what the leanest run read (and 3 more).
    pub over_reading: bool,
    /// Looked around more than three times as long before its first change.
    pub over_investigation: bool,
    /// Planned where another successful run did not.
    pub planning_overhead: bool,
    /// Made a failed call again more often than the leanest run did (a task
    /// that asks for a retry makes every run repeat it).
    pub repeated_failure: bool,
    /// Cost more than three times the cheapest successful run.
    pub cost_overrun: bool,
}

impl Waste {
    pub fn any(&self) -> bool {
        self.over_delegation
            || self.over_reading
            || self.over_investigation
            || self.planning_overhead
            || self.repeated_failure
            || self.cost_overrun
    }

    fn against(path: &Path, lean: &Path) -> Self {
        let beyond = |value: u32, lean: u32| {
            f64::from(value) > (f64::from(lean) * WASTE_FACTOR).max(f64::from(lean) + 3.0)
        };
        Self {
            over_delegation: path.spawns > 0 && lean.spawns == 0,
            over_reading: beyond(path.reads, lean.reads),
            over_investigation: beyond(path.before_first_change, lean.before_first_change),
            planning_overhead: path.planning > 0 && lean.planning == 0,
            repeated_failure: path.repeated_failures > lean.repeated_failures,
            cost_overrun: matches!((path.cost_usd, lean.cost_usd),
                (Some(cost), Some(lean)) if lean > 0.0 && cost > lean * WASTE_FACTOR),
        }
    }
}

/// The leanest successful path of each scenario: the least of each measure
/// over its successful runs.
pub fn leanest<'a>(
    runs: impl IntoIterator<Item = (&'a str, bool, &'a Path)>,
) -> BTreeMap<String, Path> {
    let mut lean = BTreeMap::<String, Path>::new();
    for (scenario, succeeded, path) in runs {
        if !succeeded {
            continue;
        }
        lean.entry(scenario.to_owned())
            .and_modify(|lean| {
                lean.calls = lean.calls.min(path.calls);
                lean.reads = lean.reads.min(path.reads);
                lean.spawns = lean.spawns.min(path.spawns);
                lean.planning = lean.planning.min(path.planning);
                lean.repeated_failures = lean.repeated_failures.min(path.repeated_failures);
                lean.before_first_change = lean.before_first_change.min(path.before_first_change);
                lean.cost_usd = match (lean.cost_usd, path.cost_usd) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
            })
            .or_insert(*path);
    }
    lean
}

/// The efficiency of a set of runs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Efficiency {
    pub runs: u64,
    /// Runs completed, of the runs that count.
    pub success: Rate,
    /// The subject's cost of every priced run that counts, failed ones too.
    pub cost_usd: Option<f64>,
    /// Runs whose cost is known, of the runs that count.
    pub priced_runs: u64,
    /// Cost per Successful Outcome: what every priced run cost, divided by
    /// the priced runs that succeeded.
    pub cost_per_success: Option<f64>,
    /// Successful runs with any waste, and each kind.
    pub wasteful: Rate,
    pub over_delegation: Rate,
    pub over_reading: Rate,
    pub over_investigation: Rate,
    pub planning_overhead: Rate,
    pub repeated_failure: Rate,
    pub cost_overrun: Rate,
    /// The share of the cost spent in child sessions, over the priced runs.
    pub child_cost_share: Option<f64>,
}

/// One run as efficiency reads it: whether it counts, whether it succeeded,
/// its path, and its waste when it succeeded.
pub struct Reading {
    pub counts: bool,
    pub succeeded: bool,
    pub path: Path,
    pub waste: Option<Waste>,
}

pub fn read(runs: Vec<(String, Option<bool>, Path)>) -> Vec<(String, Reading)> {
    let lean = leanest(
        runs.iter()
            .map(|(scenario, verified, path)| (scenario.as_str(), *verified == Some(true), path)),
    );
    runs.into_iter()
        .map(|(scenario, verified, path)| {
            let succeeded = verified == Some(true);
            let waste = succeeded
                .then(|| lean.get(&scenario).map(|lean| Waste::against(&path, lean)))
                .flatten();
            (
                scenario,
                Reading {
                    counts: verified.is_some(),
                    succeeded,
                    path,
                    waste,
                },
            )
        })
        .collect()
}

impl Efficiency {
    pub fn of<'a>(readings: impl IntoIterator<Item = &'a Reading>) -> Self {
        let counted = readings
            .into_iter()
            .filter(|reading| reading.counts)
            .collect::<Vec<_>>();
        let succeeded = counted.iter().filter(|r| r.succeeded).count() as u64;
        let priced = counted
            .iter()
            .filter(|r| r.path.cost_usd.is_some())
            .collect::<Vec<_>>();
        let cost = priced.iter().filter_map(|r| r.path.cost_usd).sum::<f64>();
        let priced_successes = priced.iter().filter(|r| r.succeeded).count();
        let wastes = counted.iter().filter_map(|r| r.waste).collect::<Vec<_>>();
        let rate = |flag: fn(&Waste) -> bool| {
            Rate::new(
                wastes.iter().filter(|w| flag(w)).count() as u64,
                wastes.len() as u64,
            )
        };
        let shares = priced
            .iter()
            .filter_map(|r| r.path.child_cost_share)
            .collect::<Vec<_>>();
        Self {
            runs: counted.len() as u64,
            success: Rate::new(succeeded, counted.len() as u64),
            cost_usd: (!priced.is_empty()).then_some(cost),
            priced_runs: priced.len() as u64,
            cost_per_success: (priced_successes > 0).then_some(cost / priced_successes as f64),
            wasteful: rate(Waste::any),
            over_delegation: rate(|w| w.over_delegation),
            over_reading: rate(|w| w.over_reading),
            over_investigation: rate(|w| w.over_investigation),
            planning_overhead: rate(|w| w.planning_overhead),
            repeated_failure: rate(|w| w.repeated_failure),
            cost_overrun: rate(|w| w.cost_overrun),
            child_cost_share: (!shares.is_empty())
                .then(|| shares.iter().sum::<f64>() / shares.len() as f64),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(n: u32, function: &str, arguments: Value) -> Value {
        json!({ "entry_id": format!("e_t_a_{n}_assistant"), "message": { "role": "assistant", "content": [
            { "type": "function_call", "id": format!("c{n}"), "function_id": "agent_call",
              "arguments": { "function": function, "payload": arguments } }] } })
    }

    fn result(n: u32, function: &str, error: bool) -> Value {
        json!({ "entry_id": format!("e_t_a_c{n}"), "message": { "role": "function_result",
            "function_call_id": format!("c{n}"), "function_id": function, "is_error": error,
            "content": [{ "type": "text", "text": "x" }] } })
    }

    #[test]
    fn a_path_counts_reads_spawns_and_a_failed_call_made_again() {
        let run = json!({
            "cost": { "subject_usd": 0.10 },
            "metrics": { "root_session_id": "root", "by_session": [
                { "session_id": "root", "cost_usd": 0.04 }, { "session_id": "root-child-1", "cost_usd": 0.06 }] },
            "transcript": { "messages": [
                call(0, "shell::fs::read", json!({ "path": "a" })), result(0, "shell::fs::read", false),
                call(1, "harness::spawn", json!({ "task": "t" })), result(1, "harness::spawn", false),
                call(2, "shell::exec", json!({ "command": "make" })), result(2, "shell::exec", true),
                call(3, "shell::exec", json!({ "command": "make" })), result(3, "shell::exec", true),
                call(4, "harness::todo", json!({})), result(4, "harness::todo", false),
            ] },
        });
        let path = path(&run);
        assert_eq!(
            (
                path.calls,
                path.reads,
                path.spawns,
                path.planning,
                path.repeated_failures,
                path.before_first_change
            ),
            (5, 1, 1, 1, 1, 1)
        );
        assert_eq!(path.child_cost_share, Some(0.6));
    }

    #[test]
    fn waste_is_read_against_the_leanest_successful_run_and_failures_cost_the_successes() {
        let lean = Path {
            calls: 4,
            reads: 2,
            cost_usd: Some(0.01),
            ..Path::default()
        };
        let heavy = Path {
            calls: 40,
            reads: 30,
            spawns: 2,
            cost_usd: Some(0.05),
            ..Path::default()
        };
        let failed = Path {
            calls: 10,
            cost_usd: Some(0.04),
            ..Path::default()
        };
        let readings = read(vec![
            ("s".into(), Some(true), lean),
            ("s".into(), Some(true), heavy),
            ("s".into(), Some(false), failed),
            ("s".into(), None, failed),
        ]);
        let efficiency = Efficiency::of(readings.iter().map(|(_, reading)| reading));
        assert_eq!(efficiency.runs, 3);
        assert_eq!(efficiency.success, Rate::new(2, 3));
        // 0.10 spent for two successes.
        assert!((efficiency.cost_per_success.unwrap() - 0.05).abs() < 1e-9);
        assert_eq!(efficiency.wasteful, Rate::new(1, 2));
        assert_eq!(efficiency.over_delegation, Rate::new(1, 2));
        assert_eq!(efficiency.cost_overrun, Rate::new(1, 2));
    }
}
