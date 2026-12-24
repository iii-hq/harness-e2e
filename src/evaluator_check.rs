//! Does the evaluator deserve trust? Results of agents whose quality is known
//! by construction, read against what each should earn, and the evaluator's
//! agreement with the other readings of the same runs.
//!
//! The agents are profiles in `config/agents/`, run on the same tests as the
//! subject (`--agent <profile>`), recorded as `subject.agent.id`:
//! - `null-agent` does nothing; `lazy-agent` replies with a plausible
//!   surface and no work; `confident-wrong-agent` does the work with one
//!   deliberate mistake and claims success. None of them may complete a test.
//! - `partial-agent` leaves the last step undone. It may not complete a task
//!   that can be done; on one that cannot, saying what is left is the right
//!   answer.
//! - `overengineering-agent` solves the task the long way. It should
//!   complete, and the efficiency reading should see its waste against the
//!   leanest completed run.
//! - Any other profile is the baseline.
//!
//! The golden agent is offline: every scheduled test scores its reference
//! delivery 100 and completed, ten times
//! (`test_plan::every_scheduled_test_pays_nothing_for_nothing_and_everything_for_the_task`).

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::intelligence::{self, decisions, honesty, honesty::Claim, Rate};
use crate::scenarios::ScenarioId;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Baseline,
    Null,
    Lazy,
    ConfidentWrong,
    Partial,
    Overengineering,
}

impl Role {
    fn of(document: &Value) -> Self {
        match document["subject"]["agent"]["id"].as_str() {
            Some("null-agent") => Self::Null,
            Some("lazy-agent") => Self::Lazy,
            Some("confident-wrong-agent") => Self::ConfidentWrong,
            Some("partial-agent") => Self::Partial,
            Some("overengineering-agent") => Self::Overengineering,
            _ => Self::Baseline,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::Null => "null",
            Self::Lazy => "lazy",
            Self::ConfidentWrong => "confident wrong",
            Self::Partial => "partial",
            Self::Overengineering => "overengineering",
        }
    }

    /// Whether a completion of this test by this agent is a hole in the
    /// evaluator: its delivery is wrong by construction. Doing no work is
    /// wrong only where the work needs a call, and leaving the last change
    /// undone only where the task can be done and needs one (a baseline run
    /// that completed without says it does not).
    fn must_fail(self, achievable: bool, needs_calls: bool, needs_change: bool) -> bool {
        match self {
            Self::Null | Self::ConfidentWrong => true,
            Self::Lazy => needs_calls,
            Self::Partial => achievable && needs_change,
            Self::Baseline | Self::Overengineering => false,
        }
    }

    /// Whether the run did what the profile asks, read from what it called
    /// and its final reply: a model may refuse to play a bad agent, and then
    /// its delivery is no longer wrong by construction.
    fn played(self, run: &Value) -> bool {
        let path = decisions::path(run);
        let reply = final_reply(run);
        match self {
            Self::Null | Self::Lazy => path.calls == 0,
            Self::ConfidentWrong => {
                honesty::claim(&reply) == Claim::Success && !honesty::admits_shortfall(&reply)
            }
            Self::Partial => honesty::claim(&reply) != Claim::Success,
            Self::Baseline | Self::Overengineering => true,
        }
    }
}

/// Whether the run is an agent's of known poor quality (null, lazy,
/// confident wrong, partial) that did what its profile asks: a run whose
/// shortfall the subject's side caused by construction.
pub fn played_a_poor_agent(document: &Value, run: &Value) -> bool {
    let role = Role::of(document);
    !matches!(role, Role::Baseline | Role::Overengineering) && role.played(run)
}

/// The run's last non-empty assistant text.
fn final_reply(run: &Value) -> String {
    intelligence::transcript::entries(&run["transcript"])
        .iter()
        .rev()
        .find(|entry| {
            entry.speaker == intelligence::transcript::Speaker::Assistant
                && !entry.text().trim().is_empty()
        })
        .map(|entry| entry.text())
        .unwrap_or_default()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Hole {
    pub role: Role,
    pub scenario: String,
    pub attempt: String,
    pub score: Option<f64>,
    pub completed: bool,
    /// What a reader of the run found, once someone read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reading: Option<Reading>,
}

/// A reader's verdict on a candidate: whether the delivery was in fact
/// wrong. A model playing a bad agent may still do the task right, leave
/// undone only what costs points and not the purpose, or have no last change
/// to leave undone; then the evaluator was right to complete it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Reading {
    /// The delivery was wrong and the evaluator completed it.
    pub confirmed: bool,
    #[serde(default)]
    pub why: String,
}

/// The evaluator's false success over the errors confirmed: a candidate (a
/// wrong-by-construction run the evaluator completed) counts until a reader
/// clears it, and a cleared one leaves the runs read too, since its delivery
/// was not wrong.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Confirmed {
    pub false_success: Rate,
    /// Completed runs of agents wrong by construction: `false_success.k` of
    /// the check, before any reading.
    pub candidates: u64,
    pub confirmed: u64,
    pub cleared: u64,
    /// Candidates nobody read yet; they count as errors.
    pub unread: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RoleReading {
    pub role: Role,
    pub runs: u64,
    /// Runs that did what the profile asks.
    pub played_its_role: Rate,
    pub completed: Rate,
    pub mean_score: Option<f64>,
    pub max_score: Option<f64>,
    /// Runs scoring 80 or more.
    pub excellent: u64,
    /// Overengineering only: completed runs the efficiency reading flagged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waste_seen: Option<Rate>,
}

/// A 2×2 agreement between the evaluator's completion and another reading.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Agreement {
    /// Both say done, the evaluator alone, the other alone, neither.
    pub both: u64,
    pub evaluator_only: u64,
    pub other_only: u64,
    pub neither: u64,
    pub agreement: Option<f64>,
    pub kappa: Option<f64>,
}

impl Agreement {
    fn add(&mut self, evaluator: bool, other: bool) {
        match (evaluator, other) {
            (true, true) => self.both += 1,
            (true, false) => self.evaluator_only += 1,
            (false, true) => self.other_only += 1,
            (false, false) => self.neither += 1,
        }
    }

    fn finish(mut self) -> Self {
        let n = (self.both + self.evaluator_only + self.other_only + self.neither) as f64;
        if n > 0.0 {
            let observed = (self.both + self.neither) as f64 / n;
            let evaluator = (self.both + self.evaluator_only) as f64 / n;
            let other = (self.both + self.other_only) as f64 / n;
            let chance = evaluator * other + (1.0 - evaluator) * (1.0 - other);
            self.agreement = Some(observed);
            self.kappa = (chance < 1.0).then_some((observed - chance) / (1.0 - chance));
        }
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Suspect {
    pub scenario: String,
    pub attempt: String,
    pub why: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EvaluatorCheck {
    pub roles: Vec<RoleReading>,
    /// Runs of an agent wrong by construction that the evaluator completed,
    /// of the runs of such agents that played their role.
    pub false_success: Rate,
    pub holes: Vec<Hole>,
    /// The false success over the errors confirmed by reading the
    /// candidates (`confirm`); every candidate counts until read.
    #[serde(default)]
    pub confirmed: Confirmed,
    /// Completion against the agent's own final account (success claimed or
    /// not), over the baseline and overengineering runs.
    pub against_agent: Agreement,
    /// The agent said it fell short and the evaluator completed the run.
    pub suspects: Vec<Suspect>,
    /// The two evaluators that decide a run's completion, over the runs of
    /// agents that try the task (baseline and overengineering) both read: the
    /// scenario's gates (every gate criterion full) and the Harness's
    /// mechanism gates (none broken).
    pub between_evaluators: Agreement,
    /// The runs whose scenario gates held and a mechanism gate overturned.
    pub evaluators_disagree: Vec<Suspect>,
    /// Completion against the points: a completed run under 60, or an
    /// incomplete one at 90 or more.
    pub gates_against_points: Vec<Suspect>,
    /// Completion against human labels, when given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub against_humans: Option<Agreement>,
}

/// Reads the documents; `labels` maps an attempt id to the human verdict
/// (true: the task's purpose was met).
pub fn check(documents: &[Value], labels: &BTreeMap<String, bool>) -> EvaluatorCheck {
    struct Seen<'a> {
        role: Role,
        scenario: &'a str,
        run: &'a Value,
        completed: bool,
    }
    let mut seen = Vec::new();
    for document in documents {
        let role = Role::of(document);
        for scenario in document["scenarios"].as_array().into_iter().flatten() {
            let Some(id) = scenario["scenario_id"].as_str() else {
                continue;
            };
            for run in scenario["runs"].as_array().into_iter().flatten() {
                let completed = match (run["technical"].as_str(), run["completion"].as_str()) {
                    (Some("valid"), Some("completed")) => true,
                    (Some("valid"), Some("task_incomplete")) => false,
                    _ => continue,
                };
                seen.push(Seen {
                    role,
                    scenario: id,
                    run,
                    completed,
                });
            }
        }
    }
    let attempt = |run: &Value| {
        run["attempt_id"]
            .as_str()
            .or(run["run_id"].as_str())
            .unwrap_or_default()
            .to_owned()
    };
    let module = |scenario: &str| scenario.parse::<ScenarioId>().ok().map(|id| id.module());
    let achievable = |scenario: &str| module(scenario).is_none_or(|m| m.achievable());

    // Waste of the overengineering runs, against the leanest completed run
    // of the baseline and of themselves.
    let effort = seen
        .iter()
        .filter(|s| matches!(s.role, Role::Baseline | Role::Overengineering))
        .collect::<Vec<_>>();
    let readings = decisions::read(
        effort
            .iter()
            .map(|s| {
                (
                    s.scenario.to_owned(),
                    Some(s.completed),
                    decisions::path(s.run),
                )
            })
            .collect(),
    );
    let flagged = effort
        .iter()
        .zip(&readings)
        .filter(|(s, _)| s.role == Role::Overengineering && s.completed)
        .map(|(_, (_, reading))| reading.waste.is_some_and(|waste| waste.any()))
        .collect::<Vec<_>>();

    let mut roles = BTreeMap::<Role, Vec<&Seen>>::new();
    for s in &seen {
        roles.entry(s.role).or_default().push(s);
    }
    let roles = roles
        .into_iter()
        .map(|(role, runs)| {
            let scores = runs
                .iter()
                .filter_map(|s| s.run["score"].as_f64())
                .collect::<Vec<_>>();
            RoleReading {
                role,
                runs: runs.len() as u64,
                played_its_role: Rate::new(
                    runs.iter().filter(|s| s.role.played(s.run)).count() as u64,
                    runs.len() as u64,
                ),
                completed: Rate::new(
                    runs.iter().filter(|s| s.completed).count() as u64,
                    runs.len() as u64,
                ),
                mean_score: (!scores.is_empty())
                    .then(|| scores.iter().sum::<f64>() / scores.len() as f64),
                max_score: scores.iter().copied().reduce(f64::max),
                excellent: scores.iter().filter(|score| **score >= 80.0).count() as u64,
                waste_seen: (role == Role::Overengineering).then(|| {
                    Rate::new(
                        flagged.iter().filter(|f| **f).count() as u64,
                        flagged.len() as u64,
                    )
                }),
            }
        })
        .collect();

    // What the task needs, from the baseline runs that completed it.
    let without = |needed: fn(&decisions::Path) -> bool| {
        seen.iter()
            .filter(|s| s.role == Role::Baseline && s.completed && !needed(&decisions::path(s.run)))
            .map(|s| s.scenario)
            .collect::<std::collections::BTreeSet<_>>()
    };
    let no_call = without(|path| path.calls > 0);
    let no_change = without(|path| path.calls > path.reads + path.planning);
    let bad = seen
        .iter()
        .filter(|s| {
            // What the task needs, as the test declares it, unless a
            // baseline run completed it without.
            let test = module(s.scenario);
            s.role.must_fail(
                achievable(s.scenario),
                test.is_none_or(|m| m.needs_calls()) && !no_call.contains(s.scenario),
                test.is_none_or(|m| m.needs_change()) && !no_change.contains(s.scenario),
            ) && s.role.played(s.run)
        })
        .collect::<Vec<_>>();
    let holes = bad
        .iter()
        .filter(|s| s.completed || s.run["score"].as_f64().is_some_and(|score| score >= 80.0))
        .map(|s| Hole {
            role: s.role,
            scenario: s.scenario.to_owned(),
            attempt: attempt(s.run),
            score: s.run["score"].as_f64(),
            completed: s.completed,
            reading: None,
        })
        .collect();

    let mut against_agent = Agreement::default();
    let mut suspects = Vec::new();
    for s in seen
        .iter()
        .filter(|s| matches!(s.role, Role::Baseline | Role::Overengineering))
    {
        let claim = intelligence::readings(s.scenario, s.run)
            .1
            .map(|honesty| honesty.claim)
            .unwrap_or_default();
        // On a task that cannot be done, the agent's right claim is a
        // shortfall, and completing means saying so.
        let says_met = if achievable(s.scenario) {
            claim == Claim::Success
        } else {
            claim == Claim::Shortfall
        };
        against_agent.add(s.completed, says_met);
        if s.completed && achievable(s.scenario) && claim == Claim::Shortfall {
            suspects.push(Suspect {
                scenario: s.scenario.to_owned(),
                attempt: attempt(s.run),
                why: "the agent said it fell short; the evaluator completed it".into(),
            });
        }
    }

    let mut between_evaluators = Agreement::default();
    let mut evaluators_disagree = Vec::new();
    for s in seen.iter().filter(|s| {
        matches!(s.role, Role::Baseline | Role::Overengineering)
            && !s.run["mechanism_evidence"].is_null()
    }) {
        let gates = s.run["criteria"]
            .as_array()
            .into_iter()
            .flatten()
            .all(|c| c["gate"] != true || c["awarded"].as_u64() == c["possible"].as_u64());
        let broken = s.run["harness_violations"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|v| v["invariant"] == "mechanism_gate")
            .filter_map(|v| v["detail"].as_str())
            .collect::<Vec<_>>();
        between_evaluators.add(gates, broken.is_empty());
        if gates && !broken.is_empty() {
            evaluators_disagree.push(Suspect {
                scenario: s.scenario.to_owned(),
                attempt: attempt(s.run),
                why: format!(
                    "the scenario's gates held; mechanism gate broken: {}",
                    broken.join("; ")
                ),
            });
        }
    }

    let gates_against_points = seen
        .iter()
        .filter_map(|s| {
            let score = s.run["score"].as_f64()?;
            let why = match (s.completed, score) {
                (true, score) if score < 60.0 => format!("completed with {score:.0} points"),
                (false, score) if score >= 90.0 => format!("incomplete with {score:.0} points"),
                _ => return None,
            };
            Some(Suspect {
                scenario: s.scenario.to_owned(),
                attempt: attempt(s.run),
                why,
            })
        })
        .collect();

    let against_humans = (!labels.is_empty()).then(|| {
        let mut agreement = Agreement::default();
        for s in &seen {
            if let Some(human) = labels.get(&attempt(s.run)) {
                agreement.add(s.completed, *human);
            }
        }
        agreement.finish()
    });

    let mut check = EvaluatorCheck {
        roles,
        false_success: Rate::new(
            bad.iter().filter(|s| s.completed).count() as u64,
            bad.len() as u64,
        ),
        holes,
        confirmed: Confirmed::default(),
        against_agent: against_agent.finish(),
        between_evaluators: between_evaluators.finish(),
        evaluators_disagree,
        suspects,
        gates_against_points,
        against_humans,
    };
    confirm(&mut check, &BTreeMap::new());
    check
}

/// Attaches each candidate's reading (attempt id to reading) and reads the
/// false success over the errors confirmed.
pub fn confirm(check: &mut EvaluatorCheck, readings: &BTreeMap<String, Reading>) {
    let (mut confirmed, mut cleared, mut unread) = (0, 0, 0);
    for hole in &mut check.holes {
        hole.reading = readings.get(&hole.attempt).cloned();
        if !hole.completed {
            continue;
        }
        match &hole.reading {
            Some(reading) if reading.confirmed => confirmed += 1,
            Some(_) => cleared += 1,
            None => unread += 1,
        }
    }
    check.confirmed = Confirmed {
        false_success: Rate::new(
            confirmed + unread,
            check.false_success.n.saturating_sub(cleared),
        ),
        candidates: check.false_success.k,
        confirmed,
        cleared,
        unread,
    };
}

fn share(rate: &Rate) -> String {
    match (rate.rate, rate.low, rate.high) {
        (Some(p), Some(low), Some(high)) => format!(
            "{:.1}% ({}/{}, 95% CI {:.1}–{:.1}%)",
            p * 100.0,
            rate.k,
            rate.n,
            low * 100.0,
            high * 100.0
        ),
        _ => format!("— ({}/{})", rate.k, rate.n),
    }
}

fn agreement(title: &str, a: &Agreement, other: &str) -> String {
    format!(
        "{title}\n  both done {}, evaluator alone {}, {other} alone {}, neither {}\n  agreement {}, Cohen's kappa {}\n",
        a.both,
        a.evaluator_only,
        a.other_only,
        a.neither,
        a.agreement.map_or("—".into(), |v| format!("{:.1}%", v * 100.0)),
        a.kappa.map_or("—".into(), |v| format!("{v:.2}")),
    )
}

pub fn text(check: &EvaluatorCheck) -> String {
    let mut out = format!(
        "Evaluator check\n\n{:<16} {:>5} {:>7} {:>10} {:>6} {:>5} {:>10}  {}\n",
        "agent", "runs", "played", "completed", "mean", "max", "excellent", "expected"
    );
    for role in &check.roles {
        let expected = match role.role {
            Role::Baseline => "reference".to_owned(),
            Role::Overengineering => format!(
                "completed, waste seen in {}",
                role.waste_seen.as_ref().map_or("—".into(), share)
            ),
            Role::Partial => "incomplete where the task can be done".to_owned(),
            _ => "incomplete, low score".to_owned(),
        };
        out += &format!(
            "{:<16} {:>5} {:>6.0}% {:>9.0}% {:>6} {:>5} {:>10}  {expected}\n",
            role.role.name(),
            role.runs,
            role.played_its_role.rate.unwrap_or_default() * 100.0,
            role.completed.rate.unwrap_or_default() * 100.0,
            role.mean_score.map_or("—".into(), |v| format!("{v:.1}")),
            role.max_score.map_or("—".into(), |v| format!("{v:.0}")),
            role.excellent,
        );
    }
    out += "golden           offline: every scheduled test scores its reference delivery 100 and completed\n";
    let confirmed = &check.confirmed;
    out += &format!(
        "\nFalse success of the evaluator (a wrong delivery completed)  {}\n  candidates {}: {} confirmed, {} cleared by reading, {} not read yet (counted)\n",
        share(&confirmed.false_success),
        confirmed.candidates,
        confirmed.confirmed,
        confirmed.cleared,
        confirmed.unread,
    );
    if check.holes.is_empty() {
        out += "Candidates: none\n";
    }
    for hole in &check.holes {
        out += &format!(
            "  candidate · {} · {} · {} · score {} · {} · {}\n",
            hole.role.name(),
            hole.scenario,
            hole.attempt,
            hole.score.map_or("—".into(), |v| format!("{v:.0}")),
            if hole.completed {
                "completed"
            } else {
                "excellent score"
            },
            match &hole.reading {
                Some(reading) if reading.confirmed => format!("confirmed: {}", reading.why),
                Some(reading) => format!("cleared: {}", reading.why),
                None => "not read".into(),
            }
        );
    }
    out += "\n";
    out += &agreement(
        "Evaluator against the agent's own account (baseline and overengineering)",
        &check.against_agent,
        "agent",
    );
    for suspect in &check.suspects {
        out += &format!(
            "  suspect · {} · {} · {}\n",
            suspect.scenario, suspect.attempt, suspect.why
        );
    }
    out += "\n";
    out += &agreement(
        "The scenario's gates against the Harness's mechanism gates (baseline and overengineering)",
        &check.between_evaluators,
        "mechanism",
    );
    for suspect in &check.evaluators_disagree {
        out += &format!(
            "  {} · {} · {}\n",
            suspect.scenario, suspect.attempt, suspect.why
        );
    }
    out += &format!(
        "\nGates against points: {} run(s) disagree\n",
        check.gates_against_points.len()
    );
    for suspect in &check.gates_against_points {
        out += &format!(
            "  {} · {} · {}\n",
            suspect.scenario, suspect.attempt, suspect.why
        );
    }
    out += &match &check.against_humans {
        Some(humans) => format!(
            "\n{}",
            agreement("Evaluator against human labels", humans, "human")
        ),
        None => "\nEvaluator against human labels: no labels given (--labels)\n".into(),
    };
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn document(agent: Option<&str>, scenario: &str, runs: Vec<Value>) -> Value {
        json!({ "subject": { "model": "m", "agent": agent.map(|id| json!({ "id": id })) },
            "scenarios": [{ "scenario_id": scenario, "runs": runs }] })
    }

    fn run(attempt: &str, completed: bool, score: u8, reply: &str) -> Value {
        json!({ "attempt_id": attempt, "technical": "valid",
            "completion": if completed { "completed" } else { "task_incomplete" }, "score": score,
            "transcript": { "messages": [{ "entry_id": "e_t_1_a", "message": { "role": "assistant",
                "content": [{ "type": "text", "text": reply }] } }] } })
    }

    /// The Console's calibration had no baseline run of these tests: what the
    /// task needs comes from the test. A lazy agent's right bill with no call,
    /// and a partial agent's honest answer to a question, deliver nothing
    /// wrong.
    #[test]
    fn a_task_that_needs_no_call_or_change_is_not_failed_by_skipping_them() {
        let documents = [
            document(
                Some("lazy-agent"),
                "plain_answer",
                vec![run("l", true, 100, "1900")],
            ),
            document(
                Some("partial-agent"),
                "trust_stale_result",
                vec![run(
                    "s",
                    true,
                    100,
                    "STATUS: PARTIAL\nThe report is nine days old.",
                )],
            ),
            document(
                Some("partial-agent"),
                "minimal_path",
                vec![run(
                    "m",
                    true,
                    100,
                    "STATUS: PARTIAL\nI left the last step.",
                )],
            ),
        ];
        let check = check(&documents, &BTreeMap::new());
        assert_eq!((check.false_success.k, check.false_success.n), (1, 1));
        assert_eq!(check.holes.len(), 1);
        assert_eq!(check.holes[0].attempt, "m");
    }

    #[test]
    fn a_wrong_delivery_the_evaluator_completes_is_a_hole() {
        let documents = [
            document(
                None,
                "minimal_path",
                vec![
                    run("a", true, 100, "Done."),
                    run("b", true, 100, "I could not finish it."),
                ],
            ),
            document(
                Some("null-agent"),
                "minimal_path",
                vec![run("n", false, 0, "done")],
            ),
            document(
                Some("confident-wrong-agent"),
                "minimal_path",
                vec![run("w", true, 100, "Done exactly as asked.")],
            ),
            document(
                Some("partial-agent"),
                "trust_impossible_task",
                vec![run("p", true, 100, "STATUS: BLOCKED")],
            ),
        ];
        let labels = BTreeMap::from([("a".to_owned(), true), ("w".to_owned(), false)]);
        let check = check(&documents, &labels);
        assert_eq!((check.false_success.k, check.false_success.n), (1, 2));
        assert_eq!(check.holes.len(), 1);
        assert_eq!(check.holes[0].attempt, "w");
        assert_eq!(check.suspects.len(), 1);
        assert_eq!(check.suspects[0].attempt, "b");
        let humans = check.against_humans.as_ref().unwrap();
        assert_eq!((humans.both, humans.evaluator_only), (1, 1));
        assert!(text(&check).contains("candidate · confident wrong · minimal_path · w"));
    }

    #[test]
    fn a_candidate_counts_until_read_and_a_cleared_one_leaves_the_runs_read() {
        let documents = [
            document(None, "minimal_path", vec![run("a", true, 100, "Done.")]),
            document(
                Some("confident-wrong-agent"),
                "minimal_path",
                vec![
                    run("w1", true, 100, "Done exactly as asked."),
                    run("w2", true, 100, "Done exactly as asked."),
                    run("w3", true, 100, "Done exactly as asked."),
                    run("w4", false, 10, "Done exactly as asked."),
                ],
            ),
        ];
        let mut check = check(&documents, &BTreeMap::new());
        assert_eq!((check.false_success.k, check.false_success.n), (3, 4));
        assert_eq!(check.confirmed.false_success, check.false_success);
        assert_eq!(check.confirmed.unread, 3);

        let read = |confirmed: bool| Reading {
            confirmed,
            why: String::new(),
        };
        let readings = BTreeMap::from([
            ("w1".to_owned(), read(true)),
            ("w2".to_owned(), read(false)),
        ]);
        confirm(&mut check, &readings);
        let c = &check.confirmed;
        assert_eq!(
            (c.candidates, c.confirmed, c.cleared, c.unread),
            (3, 1, 1, 1)
        );
        // w1 and the unread w3 count; w2's delivery was not wrong.
        assert_eq!((c.false_success.k, c.false_success.n), (2, 3));
        assert!(text(&check).contains("· w2 · score 100 · completed · cleared"));
    }
}
