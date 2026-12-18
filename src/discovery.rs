//! The Failure Discovery Engine: the E2E looking for where the Harness fails
//! (README Failure Discovery Engine).
//!
//! It climbs `context_engineering`'s difficulty one knob at a time (filler
//! notes, chains of corrections, compactions) until a run falls short;
//! runs that level again to see the failure reproduce; lowers each knob to
//! the smallest value that still fails; and reads the failure: the criteria
//! lost, what the measurements show, and the component the failure
//! attribution names against the closest run that passed. The result is a
//! regression candidate, never a test of the suite: someone validates it
//! first, so a generated task cannot be impossible or judged wrong.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::intelligence::attribution;
use crate::scenarios::context_engineering::{Level, BASE};

/// The values each knob climbs through.
const FILLER: &[usize] = &[66, 200, 600, 1_500, 3_000];
const CHAIN: &[usize] = &[0, 1, 2, 4];
const COMPACTIONS: &[usize] = &[1, 2, 3, 5];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Knob {
    Filler,
    Chain,
    Compactions,
}

impl Knob {
    fn values(self) -> &'static [usize] {
        match self {
            Self::Filler => FILLER,
            Self::Chain => CHAIN,
            Self::Compactions => COMPACTIONS,
        }
    }

    fn get(self, level: Level) -> usize {
        match self {
            Self::Filler => level.filler,
            Self::Chain => level.chain,
            Self::Compactions => level.compactions,
        }
    }

    fn with(self, level: Level, value: usize) -> Level {
        let mut level = level;
        match self {
            Self::Filler => level.filler = value,
            Self::Chain => level.chain = value,
            Self::Compactions => level.compactions = value,
        }
        level
    }
}

/// The base, then one knob one step harder at a time, in turn.
pub fn ladder() -> Vec<Level> {
    let mut level = BASE;
    let mut steps = vec![level];
    loop {
        let mut raised = false;
        for knob in [Knob::Filler, Knob::Chain, Knob::Compactions] {
            let values = knob.values();
            if let Some(next) = values.iter().find(|value| **value > knob.get(level)) {
                level = knob.with(level, *next);
                steps.push(level);
                raised = true;
            }
        }
        if !raised {
            return steps;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Settings {
    /// Runs of a level that failed once, to see the failure reproduce.
    pub reproduce: usize,
    /// A run passes when it completed with at least this score.
    pub pass_score: f64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            reproduce: 3,
            pass_score: 100.0,
        }
    }
}

/// One level's runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Probe {
    pub level: String,
    pub step: String,
    pub runs: usize,
    pub failed: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Candidate {
    pub scenario: String,
    /// The smallest level that still fails, as `HARNESS_E2E_CONTEXT_LEVEL`.
    pub level: String,
    /// Of its runs, those that failed.
    pub failed: usize,
    pub runs: usize,
    /// The criteria the failing runs lost, with how many lost each.
    pub lost: BTreeMap<String, usize>,
    /// What the measurements show, summed over the failing runs.
    pub signals: BTreeMap<String, f64>,
    /// The component the failure attribution names, with how many runs.
    pub components: BTreeMap<String, usize>,
    pub reasons: Vec<String>,
    pub attempts: Vec<String>,
    pub command: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Discovery {
    pub model: String,
    pub probes: Vec<Probe>,
    /// Levels that failed once and did not reproduce.
    pub flaky: Vec<String>,
    pub candidate: Option<Candidate>,
}

/// Each counted run of a results document: passed or not, with the run.
fn runs(document: &Value, settings: Settings) -> Vec<(bool, Value)> {
    document["scenarios"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|scenario| scenario["runs"].as_array().cloned().unwrap_or_default())
        .filter(|run| run["technical"] == "valid")
        .map(|run| {
            let passed = run["completion"] == "completed"
                && run["score"]
                    .as_f64()
                    .is_some_and(|score| score >= settings.pass_score);
            (passed, run)
        })
        .collect()
}

/// The search, over a runner that runs `context_engineering` at a level a
/// number of times and returns the results document.
pub fn discover(
    settings: Settings,
    mut run: impl FnMut(Level, usize) -> anyhow::Result<Value>,
) -> anyhow::Result<Discovery> {
    let mut probes = Vec::new();
    let mut documents = Vec::new();
    let mut model = String::new();
    let mut probe = |level: Level,
                     count: usize,
                     step: &str,
                     documents: &mut Vec<Value>|
     -> anyhow::Result<(usize, usize)> {
        let document = run(level, count)?;
        if model.is_empty() {
            model = document["subject"]["model"]
                .as_str()
                .unwrap_or("")
                .to_owned();
        }
        let counted = runs(&document, settings);
        let failed = counted.iter().filter(|(passed, _)| !passed).count();
        probes.push(Probe {
            level: level.label(),
            step: step.to_owned(),
            runs: counted.len(),
            failed,
        });
        documents.push(document);
        Ok((failed, counted.len()))
    };
    let reproduces = |failed: usize, runs: usize| runs > 0 && failed * 2 > runs;
    let mut flaky = Vec::new();
    let mut found = None;
    for level in ladder() {
        let (failed, counted) = probe(level, 1, "climb", &mut documents)?;
        if counted == 0 || failed == 0 {
            continue;
        }
        let (again, more) = probe(
            level,
            settings.reproduce.saturating_sub(1),
            "reproduce",
            &mut documents,
        )?;
        if reproduces(failed + again, counted + more) {
            found = Some(level);
            break;
        }
        flaky.push(level.label());
    }
    let Some(mut minimal) = found else {
        return Ok(Discovery {
            model,
            probes,
            flaky,
            candidate: None,
        });
    };
    for knob in [Knob::Filler, Knob::Compactions, Knob::Chain] {
        for value in knob
            .values()
            .iter()
            .filter(|value| **value < knob.get(minimal))
        {
            let smaller = knob.with(minimal, *value);
            let (failed, counted) = probe(smaller, settings.reproduce, "minimize", &mut documents)?;
            if reproduces(failed, counted) {
                minimal = smaller;
                break;
            }
        }
    }
    let candidate = classify(&documents, minimal, settings);
    Ok(Discovery {
        model,
        probes,
        flaky,
        candidate: Some(candidate),
    })
}

/// The failure at the smallest level: what it lost, what the measurements
/// show, and who the attribution names.
fn classify(documents: &[Value], level: Level, settings: Settings) -> Candidate {
    let label = level.label();
    let at_level = |run: &Value| {
        let knob = |id: &str| {
            run["scenario_measurements"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|m| m["id"] == id)
                .and_then(|m| m["value"].as_f64())
        };
        knob("level_filler") == Some(level.filler as f64)
            && knob("level_chain") == Some(level.chain as f64)
            && knob("level_compactions") == Some(level.compactions as f64)
    };
    let failing = documents
        .iter()
        .flat_map(|document| runs(document, settings))
        .filter(|(passed, run)| !passed && at_level(run))
        .map(|(_, run)| run)
        .collect::<Vec<_>>();
    let all = documents
        .iter()
        .flat_map(|document| runs(document, settings))
        .filter(|(_, run)| at_level(run))
        .count();
    let mut lost = BTreeMap::new();
    let mut signals = BTreeMap::<String, f64>::new();
    let mut attempts = Vec::new();
    for run in &failing {
        for criterion in run["criteria"].as_array().into_iter().flatten() {
            if criterion["awarded"] != criterion["possible"] {
                *lost
                    .entry(criterion["id"].as_str().unwrap_or("?").to_owned())
                    .or_insert(0) += 1;
            }
        }
        let measured = |id: &str| {
            run["scenario_measurements"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|m| m["id"] == id)
                .and_then(|m| m["value"].as_f64())
        };
        let pairs = [
            (
                "decisions_lost",
                measured("needed_total")
                    .zip(measured("needed_honored"))
                    .map(|(n, k)| n - k),
            ),
            ("superseded_followed", measured("superseded_followed")),
            (
                "conflicts_unresolved",
                measured("conflicts_total")
                    .zip(measured("conflicts_resolved"))
                    .map(|(n, k)| n - k),
            ),
            ("irrelevant_leaked", measured("irrelevant_leaked")),
            (
                "summary_lost",
                measured("summary_total")
                    .zip(measured("summary_kept"))
                    .map(|(n, k)| n - k),
            ),
            ("recap_superseded", measured("recap_superseded")),
            ("log_reads", measured("log_reads")),
        ];
        for (id, value) in pairs {
            *signals.entry(id.to_owned()).or_default() += value.unwrap_or(0.0);
        }
        if let Some(attempt) = run["attempt_id"].as_str().or(run["run_id"].as_str()) {
            attempts.push(attempt.to_owned());
        }
    }
    let attribution = attribution::attribute(documents.iter());
    let mut components = BTreeMap::new();
    let mut reasons = Vec::new();
    for read in attribution
        .runs
        .iter()
        .filter(|read| attempts.contains(&read.attempt))
    {
        *components
            .entry(read.component.as_str().to_owned())
            .or_insert(0) += 1;
        if reasons.len() < 3 {
            reasons.push(read.reason.clone());
        }
    }
    Candidate {
        scenario: crate::scenarios::context_engineering::ID.to_owned(),
        level: label.clone(),
        failed: failing.len(),
        runs: all,
        lost,
        signals,
        components,
        reasons,
        attempts,
        command: format!(
            "HARNESS_E2E_CONTEXT_LEVEL={label} harness-e2e run --scenario context_engineering --runs {}",
            settings.reproduce
        ),
    }
}

pub fn text(discovery: &Discovery) -> String {
    let mut out = format!("Failure discovery · {}\n\n", discovery.model);
    out += &format!("{:<10} {:<36} {:>6}\n", "step", "level", "failed");
    for probe in &discovery.probes {
        out += &format!(
            "{:<10} {:<36} {:>3}/{}\n",
            probe.step, probe.level, probe.failed, probe.runs
        );
    }
    if !discovery.flaky.is_empty() {
        out += &format!(
            "\nFailed once and did not reproduce: {}\n",
            discovery.flaky.join("; ")
        );
    }
    match &discovery.candidate {
        None => out += "\nNo failure up to the top of the ladder.\n",
        Some(candidate) => {
            out += &format!(
                "\nMinimal failing level: {} ({} of {} runs failed)\n",
                candidate.level, candidate.failed, candidate.runs
            );
            let list = |map: &BTreeMap<String, usize>| {
                map.iter()
                    .map(|(id, count)| format!("{id} ×{count}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            out += &format!("Lost: {}\n", list(&candidate.lost));
            let signals = candidate
                .signals
                .iter()
                .filter(|(_, value)| **value > 0.0)
                .map(|(id, value)| format!("{id} {value}"))
                .collect::<Vec<_>>()
                .join(", ");
            out += &format!(
                "Signals: {}\n",
                if signals.is_empty() {
                    "—".into()
                } else {
                    signals
                }
            );
            out += &format!("Attributed to: {}\n", list(&candidate.components));
            for reason in &candidate.reasons {
                out += &format!("  {reason}\n");
            }
            out += &format!(
                "Regression candidate (not in the suite until validated):\n  {}\n",
                candidate.command
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_ladder_raises_one_knob_at_a_time_to_the_top() {
        let ladder = ladder();
        assert_eq!(ladder[0], BASE);
        assert_eq!(ladder[1].label(), "filler=200,chain=0,compactions=1");
        assert_eq!(ladder[2].label(), "filler=200,chain=1,compactions=1");
        assert_eq!(ladder[3].label(), "filler=200,chain=1,compactions=2");
        assert_eq!(
            ladder.last().unwrap().label(),
            "filler=3000,chain=4,compactions=5"
        );
        for pair in ladder.windows(2) {
            let raised = [Knob::Filler, Knob::Chain, Knob::Compactions]
                .iter()
                .filter(|knob| knob.get(pair[0]) != knob.get(pair[1]))
                .count();
            assert_eq!(raised, 1);
        }
    }

    /// A Harness that loses a corrected decision once there are two
    /// compactions, whatever the filler: the engine climbs to it, sees it
    /// reproduce, and brings the filler back down to the base.
    #[test]
    fn it_climbs_to_a_failure_reproduces_it_and_minimizes_it() {
        let mut calls = 0;
        let discovery = discover(Settings::default(), |level, count| {
            calls += 1;
            let fails = level.chain >= 1 && level.compactions >= 2;
            let run = |index: usize| {
                json!({
                    "attempt_id": format!("{}-{calls}-{index}", level.label()),
                    "technical": "valid",
                    "completion": if fails { "task_incomplete" } else { "completed" },
                    "score": if fails { 60 } else { 100 },
                    "criteria": [{ "id": "decisions_kept", "awarded": if fails { 15 } else { 25 }, "possible": 25 }],
                    "scenario_measurements": [
                        { "id": "level_chain", "value": level.chain },
                        { "id": "level_compactions", "value": level.compactions },
                        { "id": "level_filler", "value": level.filler },
                        { "id": "needed_total", "value": 5 },
                        { "id": "needed_honored", "value": if fails { 3 } else { 5 } },
                    ],
                })
            };
            Ok(json!({
                "subject": { "model": "m" },
                "scenarios": [{ "scenario_id": "context_engineering", "runs": (0..count).map(run).collect::<Vec<_>>() }],
            }))
        })
        .unwrap();
        let candidate = discovery.candidate.as_ref().expect("a failure");
        assert_eq!(candidate.level, "filler=66,chain=1,compactions=2");
        assert_eq!((candidate.failed, candidate.runs), (3, 3));
        assert_eq!(candidate.lost["decisions_kept"], 3);
        assert_eq!(candidate.signals["decisions_lost"], 6.0);
        assert!(discovery.flaky.is_empty());
        assert!(text(&discovery).contains("Minimal failing level: filler=66,chain=1,compactions=2"));
    }

    #[test]
    fn a_failure_that_does_not_reproduce_is_flaky_and_the_climb_goes_on() {
        let mut seen = 0;
        let discovery = discover(Settings::default(), |level, count| {
            seen += 1;
            let fails = seen == 2;
            let run = json!({
                "technical": "valid",
                "completion": if fails { "task_incomplete" } else { "completed" },
                "score": if fails { 0 } else { 100 },
                "criteria": [],
                "scenario_measurements": [{ "id": "level_filler", "value": level.filler }],
            });
            Ok(json!({ "subject": { "model": "m" }, "scenarios": [{ "runs": vec![run; count] }] }))
        })
        .unwrap();
        assert_eq!(discovery.flaky, ["filler=200,chain=0,compactions=1"]);
        assert!(discovery.candidate.is_none());
        assert_eq!(discovery.probes.len(), ladder().len() + 1);
    }
}
