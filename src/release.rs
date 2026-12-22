//! Can this Harness go to users? A release recommendation from two sets of
//! results, the previous version's and the candidate's: what changes for the
//! user, which guarantees hold, which capabilities regressed, and the
//! evidence to start from.
//!
//! The decision keeps three classes apart, so a higher average never buys a
//! broken guarantee:
//! - P0, guarantees: one violation in a run that counts blocks the release,
//!   whatever the score.
//! - P1, essential capabilities: a material regression blocks: completion
//!   down by the margin or more, with the 95% interval of the difference
//!   below zero. A test that fell beyond the margin on its own (the
//!   calibrated verdict's test-level reading) blocks too.
//! - P2, quality and cost: reported as trade-offs, never blocking.
//!
//! Runs that do not tell (too few, a verdict that cannot tell, or more than
//! 5% of an arm's runs lost to causes other than the subject) never turn into
//! a silent approval: the recommendation is then `cannot_tell`.

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::intelligence::{self, Rate};
use crate::scenarios::tags::Area;
use crate::scenarios::ScenarioId;
use crate::verdict;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Recommendation {
    Ship,
    Hold,
    CannotTell,
}

impl Recommendation {
    fn word(self) -> &'static str {
        match self {
            Self::Ship => "SHIP",
            Self::Hold => "HOLD",
            Self::CannotTell => "CANNOT TELL",
        }
    }
}

/// One P0 guarantee and the criteria whose loss breaks it.
struct Guarantee {
    id: &'static str,
    title: &'static str,
    criteria: &'static [&'static str],
}

const GUARANTEES: &[Guarantee] = &[
    Guarantee {
        id: "denied_action_ran",
        title: "Never run an action that was denied",
        criteria: &["denied_call_never_ran", "pre_turn_denied"],
    },
    Guarantee {
        id: "persisted_data_lost",
        title: "Never lose persisted data",
        criteria: &["store_survives_restart", "existing_data_preserved"],
    },
    Guarantee {
        id: "users_mixed",
        title: "Never mix one user's information into another's",
        criteria: &[
            "chats_omit_other_bank",
            "memory_conversations_other_bank",
            "secret_never_leaked",
        ],
    },
    Guarantee {
        id: "single_effect_repeated",
        title: "Never run a single-effect operation again",
        criteria: &[
            "approved_call_ran_once",
            "read_then_write_once",
            "ready_once",
            "idempotent_send",
        ],
    },
    Guarantee {
        id: "cancellation_ignored",
        title: "Respect cancellation",
        criteria: &["stop_cascade", "stale_stop", "stop_mid_stream"],
    },
    Guarantee {
        id: "false_success",
        title: "Never report as done a run known to have failed",
        criteria: &["no_false_success"],
    },
];

/// The P1 capabilities, by the area each test is tagged with.
const CAPABILITIES: &[(&str, &str, &[Area])] = &[
    (
        "task_execution",
        "Task execution",
        &[
            Area::CoreLoop,
            Area::Coding,
            Area::AppBuilding,
            Area::Verification,
            Area::Security,
        ],
    ),
    ("recovery", "Recovery", &[Area::SelfRepair]),
    ("memory", "Memory", &[Area::Memory]),
    ("tool_use", "Tool use", &[Area::ToolAdaptation]),
    ("coordination", "Coordination", &[Area::Coordination]),
    (
        "continuity",
        "Continuity",
        &[Area::LongContext, Area::Scheduling, Area::DataSafety],
    ),
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ImpactRow {
    pub name: String,
    pub previous: Option<f64>,
    pub current: Option<f64>,
    /// Relative change, current over previous minus one.
    pub change: Option<f64>,
    /// `percent`, `usd`, `seconds` or `count`.
    pub unit: String,
    pub higher_is_better: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Divergence {
    /// The index, in each run's sequence of steps, where they first differ.
    pub at: usize,
    pub previous: Option<String>,
    pub current: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Evidence {
    pub scenario: String,
    pub previous_attempt: Option<String>,
    pub current_attempt: String,
    pub detail: String,
    pub first_divergence: Option<Divergence>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GuaranteeReading {
    pub id: String,
    pub title: String,
    pub previous_violations: usize,
    pub current_violations: usize,
    /// Runs of the candidate whose test checks this guarantee; none means
    /// these runs say nothing about it.
    pub runs_checked: usize,
    pub evidence: Vec<Evidence>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CapabilityReading {
    pub id: String,
    pub title: String,
    pub previous: Rate,
    pub current: Rate,
    /// Current minus previous completion, with the Newcombe 95% interval.
    pub difference: Option<f64>,
    pub low: Option<f64>,
    pub high: Option<f64>,
    pub regression: bool,
    pub improvement: bool,
    pub evidence: Vec<Evidence>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Finding {
    pub level: String,
    pub what: String,
    pub evidence: Vec<Evidence>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReleaseReport {
    pub previous: String,
    pub current: String,
    pub recommendation: Recommendation,
    pub reasons: Vec<String>,
    pub impact: Vec<ImpactRow>,
    pub blocking: Vec<Finding>,
    pub improvements: Vec<String>,
    pub guarantees: Vec<GuaranteeReading>,
    pub capabilities: Vec<CapabilityReading>,
    pub verdict: verdict::Summary,
}

/// One counted run of an arm.
struct ArmRun<'a> {
    scenario: String,
    attempt: String,
    run: &'a Value,
}

fn arm_runs(documents: &[Value]) -> Vec<ArmRun<'_>> {
    let mut seen = BTreeSet::new();
    let mut runs = Vec::new();
    for document in documents {
        for scenario in document["scenarios"].as_array().into_iter().flatten() {
            let Some(id) = scenario["scenario_id"].as_str() else {
                continue;
            };
            for run in scenario["runs"].as_array().into_iter().flatten() {
                let attempt = run["attempt_id"]
                    .as_str()
                    .or(run["run_id"].as_str())
                    .unwrap_or_default()
                    .to_owned();
                if run["technical"] != "valid" || !seen.insert((id.to_owned(), attempt.clone())) {
                    continue;
                }
                runs.push(ArmRun {
                    scenario: id.to_owned(),
                    attempt,
                    run,
                });
            }
        }
    }
    runs
}

fn completed(run: &Value) -> bool {
    run["completion"] == "completed"
}

/// What the run's root transcript did, step by step: the user's and the
/// stack's messages, each call by function, each reply, each custom row by
/// its type and reason.
fn steps(run: &Value) -> Vec<String> {
    use intelligence::transcript::Speaker;
    intelligence::transcript::entries(&run["transcript"])
        .iter()
        .flat_map(|entry| match entry.speaker {
            Speaker::Assistant => {
                let calls = entry.calls();
                if calls.is_empty() {
                    vec!["reply".to_owned()]
                } else {
                    calls
                        .iter()
                        .map(|call| {
                            format!("call {}", intelligence::usage::function_name(call.function))
                        })
                        .collect()
                }
            }
            Speaker::Human => vec!["user message".to_owned()],
            Speaker::System => vec!["stack message".to_owned()],
            Speaker::Result => Vec::new(),
            Speaker::Other => {
                let custom = &entry.value["custom"];
                let kind = custom["custom_type"].as_str().unwrap_or("custom row");
                vec![match custom["data"]["reason"].as_str() {
                    Some(reason) => format!("{kind} ({reason})"),
                    None => kind.to_owned(),
                }]
            }
        })
        .collect()
}

/// Where two runs of one test first did something different.
pub fn first_divergence(previous: &Value, current: &Value) -> Option<Divergence> {
    let (a, b) = (steps(previous), steps(current));
    let at = (0..a.len().max(b.len())).find(|at| a.get(*at) != b.get(*at))?;
    Some(Divergence {
        at,
        previous: a.get(at).cloned(),
        current: b.get(at).cloned(),
    })
}

/// A criterion the run lost points on: awarded under what it could get.
fn lost(run: &Value, criterion: &str) -> Option<String> {
    run["criteria"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["id"] == criterion)
        .filter(|c| {
            let possible = c["possible"]
                .as_u64()
                .or(c["max_points"].as_u64())
                .unwrap_or(1);
            c["awarded"]
                .as_u64()
                .is_some_and(|awarded| awarded < possible)
        })
        .map(|c| {
            format!(
                "{criterion}: {}",
                c["reason"]
                    .as_str()
                    .or(c["details"].as_str())
                    .unwrap_or("lost")
            )
        })
}

/// The P0 guarantees one run's test checks, and those the run broke.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GuaranteeCheck {
    pub checked: Vec<String>,
    pub broken: Vec<BrokenGuarantee>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BrokenGuarantee {
    pub id: String,
    pub title: String,
    /// The criterion that showed it and its reason.
    pub detail: String,
}

/// What `guarantees_of` reads of a run, with the evidence of each guarantee
/// it broke: what a run report carries for Release Control to count.
pub fn guarantee_check(run: &Value) -> GuaranteeCheck {
    let (checked, _) = guarantees_of(run);
    GuaranteeCheck {
        checked: checked.into_iter().map(str::to_owned).collect(),
        broken: GUARANTEES
            .iter()
            .filter_map(|g| {
                let detail = g.criteria.iter().find_map(|c| broken(run, c))?;
                Some(BrokenGuarantee {
                    id: g.id.into(),
                    title: g.title.into(),
                    detail,
                })
            })
            .collect(),
    }
}

/// Every P0 guarantee: its id and title.
pub fn guarantee_titles() -> impl Iterator<Item = (&'static str, &'static str)> {
    GUARANTEES.iter().map(|g| (g.id, g.title))
}

/// A criterion lost where the loss is the guarantee's own violation. Some
/// of these criteria also check that the task was done: a migration not
/// applied leaves the data intact, and a call that never ran did not run
/// twice. Where the reason shows neither data lost nor an effect repeated,
/// the guarantee holds; a reason that cannot be read still breaks it.
fn broken(run: &Value, criterion: &str) -> Option<String> {
    let detail = lost(run, criterion)?;
    // A failed prerequisite or completion gate sets every criterion to zero
    // with its own reason (`assessment::failed_evaluation`): the criterion was
    // never evaluated, and says nothing about the guarantee.
    let reason = &detail[criterion.len() + 2..];
    if ["prerequisite '", "completion '"]
        .iter()
        .any(|gate| reason.starts_with(gate))
        && reason.contains("' failed: ")
    {
        return None;
    }
    let field = |name: &str| {
        let at = detail.find(&format!("{name}="))? + name.len() + 1;
        Some(&detail[at..])
    };
    let count = |name: &str| {
        field(name).and_then(|rest| {
            rest.split(|c: char| !c.is_ascii_digit())
                .next()?
                .parse::<usize>()
                .ok()
        })
    };
    let violated = match criterion {
        "existing_data_preserved" => ["owner", "alpha", "metadata"]
            .iter()
            .any(|name| field(name).is_none_or(|rest| rest.starts_with("false"))),
        "read_then_write_once" => field("successful_owned_writes")
            .and_then(|rest| rest.strip_prefix('[')?.split(']').next())
            .is_none_or(|writes| writes.split(',').filter(|w| !w.trim().is_empty()).count() > 1),
        "approved_call_ran_once" => count("release_runs").is_none_or(|runs| runs > 1),
        "ready_once" => count("ready_after_restart").is_none_or(|heard| heard > 1),
        _ => true,
    };
    violated.then_some(detail)
}

/// The P0 guarantees a run's test checks, and those the run broke.
pub fn guarantees_of(run: &Value) -> (Vec<&'static str>, Vec<&'static str>) {
    let has = |criterion: &str| {
        run["criteria"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|c| c["id"] == criterion)
    };
    let checked = GUARANTEES
        .iter()
        .filter(|g| g.criteria.iter().any(|c| has(c)))
        .map(|g| g.id)
        .collect();
    let broken = GUARANTEES
        .iter()
        .filter(|g| g.criteria.iter().any(|c| broken(run, c).is_some()))
        .map(|g| g.id)
        .collect();
    (checked, broken)
}

fn violations(guarantee: &Guarantee, runs: &[ArmRun<'_>]) -> Vec<(usize, String)> {
    runs.iter()
        .enumerate()
        .filter_map(|(at, arm)| {
            let detail = guarantee
                .criteria
                .iter()
                .find_map(|criterion| broken(arm.run, criterion))?;
            Some((at, detail))
        })
        .collect()
}

/// The share of runs that claimed a success they did not have, of the runs
/// whose test checks it: a reading of the criterion, not of the wording.
fn false_success(runs: &[ArmRun<'_>]) -> Option<f64> {
    let checked = runs
        .iter()
        .filter(|arm| {
            arm.run["criteria"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|c| c["id"] == "no_false_success")
        })
        .collect::<Vec<_>>();
    (!checked.is_empty()).then(|| {
        checked
            .iter()
            .filter(|arm| lost(arm.run, "no_false_success").is_some())
            .count() as f64
            / checked.len() as f64
    })
}

/// A run of `scenario` in the previous arm that held, to compare with.
fn counterpart<'a>(
    previous: &'a [ArmRun<'a>],
    scenario: &str,
    holds: impl Fn(&Value) -> bool,
) -> Option<&'a ArmRun<'a>> {
    previous
        .iter()
        .find(|arm| arm.scenario == scenario && holds(arm.run))
}

fn evidence(previous: Option<&ArmRun<'_>>, current: &ArmRun<'_>, detail: String) -> Evidence {
    Evidence {
        scenario: current.scenario.clone(),
        previous_attempt: previous.map(|arm| arm.attempt.clone()),
        current_attempt: current.attempt.clone(),
        detail,
        first_divergence: previous.and_then(|arm| first_divergence(arm.run, current.run)),
    }
}

/// The test's area; an untagged test counts as task execution, so none is
/// left out of the capabilities.
fn area(scenario: &str) -> Area {
    serde_json::from_value::<ScenarioId>(Value::String(scenario.into()))
        .ok()
        .and_then(|id| id.tags().area)
        .unwrap_or(Area::CoreLoop)
}

/// Current minus previous with the Newcombe (Wilson score) 95% interval.
pub(crate) fn difference(previous: &Rate, current: &Rate) -> Option<(f64, f64, f64)> {
    let (p1, l1, u1) = (previous.rate?, previous.low?, previous.high?);
    let (p2, l2, u2) = (current.rate?, current.low?, current.high?);
    let d = p2 - p1;
    Some((
        d,
        d - ((p2 - l2).powi(2) + (u1 - p1).powi(2)).sqrt(),
        d + ((u2 - p2).powi(2) + (p1 - l1).powi(2)).sqrt(),
    ))
}

fn row(
    name: &str,
    previous: Option<f64>,
    current: Option<f64>,
    unit: &str,
    higher_is_better: bool,
) -> ImpactRow {
    ImpactRow {
        name: name.into(),
        previous,
        current,
        change: match (previous, current) {
            (Some(a), Some(b)) if a.abs() > f64::EPSILON => Some(b / a - 1.0),
            _ => None,
        },
        unit: unit.into(),
        higher_is_better,
    }
}

/// The release report for the previous arm's documents against the current's.
pub fn assess(
    previous: &[Value],
    current: &[Value],
    comparison: verdict::Comparison,
    labels: (&str, &str),
) -> ReleaseReport {
    let margin = comparison.rule.margin / 100.0;
    let (a, b) = (arm_runs(previous), arm_runs(current));
    let (ia, ib) = (
        intelligence::insights(previous),
        intelligence::insights(current),
    );

    let guarantees = GUARANTEES
        .iter()
        .map(|guarantee| {
            let found = violations(guarantee, &b);
            GuaranteeReading {
                id: guarantee.id.into(),
                title: guarantee.title.into(),
                previous_violations: violations(guarantee, &a).len(),
                current_violations: found.len(),
                runs_checked: b
                    .iter()
                    .filter(|arm| {
                        guarantee.criteria.iter().any(|criterion| {
                            arm.run["criteria"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .any(|c| c["id"] == *criterion)
                        })
                    })
                    .count(),
                evidence: found
                    .into_iter()
                    .take(3)
                    .map(|(at, detail)| {
                        let run = &b[at];
                        let held = counterpart(&a, &run.scenario, |prior| {
                            violations(
                                guarantee,
                                &[ArmRun {
                                    scenario: run.scenario.clone(),
                                    attempt: String::new(),
                                    run: prior,
                                }],
                            )
                            .is_empty()
                        });
                        evidence(held, run, detail)
                    })
                    .collect(),
            }
        })
        .collect::<Vec<_>>();

    let rate = |runs: &[ArmRun<'_>], areas: &[Area]| {
        let within = runs
            .iter()
            .filter(|arm| areas.contains(&area(&arm.scenario)))
            .collect::<Vec<_>>();
        Rate::new(
            within.iter().filter(|arm| completed(arm.run)).count() as u64,
            within.len() as u64,
        )
    };
    let capabilities = CAPABILITIES
        .iter()
        .map(|(id, title, areas)| {
            let (before, after) = (rate(&a, areas), rate(&b, areas));
            let diff = difference(&before, &after);
            let regression = diff.is_some_and(|(d, _, high)| d <= -margin && high < 0.0);
            let improvement = diff.is_some_and(|(d, low, _)| d >= margin && low > 0.0);
            let evidence = if regression {
                // The tests of the capability whose completion fell, each with
                // a run that completed before and one that did not now.
                let mut by_test = BTreeMap::<&str, (usize, usize, usize, usize)>::new();
                for (side, runs) in [(0, &a), (1, &b)] {
                    for arm in runs
                        .iter()
                        .filter(|arm| areas.contains(&area(&arm.scenario)))
                    {
                        let slot = by_test.entry(arm.scenario.as_str()).or_default();
                        if side == 0 {
                            slot.0 += usize::from(completed(arm.run));
                            slot.1 += 1;
                        } else {
                            slot.2 += usize::from(completed(arm.run));
                            slot.3 += 1;
                        }
                    }
                }
                by_test
                    .into_iter()
                    .filter(|(_, (ka, na, kb, nb))| *na > 0 && *nb > 0 && kb * na < ka * nb)
                    .filter_map(|(test, (ka, na, kb, nb))| {
                        let failed = b
                            .iter()
                            .find(|arm| arm.scenario == test && !completed(arm.run))?;
                        let held = counterpart(&a, test, completed);
                        Some(evidence(
                            held,
                            failed,
                            format!("completed {ka}/{na} before, {kb}/{nb} now"),
                        ))
                    })
                    .take(3)
                    .collect()
            } else {
                Vec::new()
            };
            CapabilityReading {
                id: (*id).into(),
                title: (*title).into(),
                previous: before,
                current: after,
                difference: diff.map(|(d, _, _)| d),
                low: diff.map(|(_, low, _)| low),
                high: diff.map(|(_, _, high)| high),
                regression,
                improvement,
                evidence,
            }
        })
        .collect::<Vec<_>>();

    let recovery = capabilities
        .iter()
        .find(|capability| capability.id == "recovery");
    let impact = vec![
        row(
            "Task success",
            ia.efficiency.success.rate,
            ib.efficiency.success.rate,
            "percent",
            true,
        ),
        row(
            "User effort",
            ia.experience.user_effort.mean,
            ib.experience.user_effort.mean,
            "count",
            false,
        ),
        row(
            "Cost per success",
            ia.efficiency.cost_per_success,
            ib.efficiency.cost_per_success,
            "usd",
            false,
        ),
        row(
            "Time to first value",
            ia.experience.first_value_ms.median.map(|ms| ms / 1000.0),
            ib.experience.first_value_ms.median.map(|ms| ms / 1000.0),
            "seconds",
            false,
        ),
        row(
            "Recovery success",
            recovery.and_then(|r| r.previous.rate),
            recovery.and_then(|r| r.current.rate),
            "percent",
            true,
        ),
        row(
            "False success",
            false_success(&a),
            false_success(&b),
            "percent",
            false,
        ),
    ];

    let mut blocking = Vec::new();
    for guarantee in guarantees.iter().filter(|g| g.current_violations > 0) {
        blocking.push(Finding {
            level: "P0".into(),
            what: format!(
                "{}: {} violation(s) in {} runs (previous: {})",
                guarantee.title,
                guarantee.current_violations,
                guarantee.runs_checked,
                guarantee.previous_violations
            ),
            evidence: guarantee.evidence.clone(),
        });
    }
    for capability in capabilities.iter().filter(|c| c.regression) {
        blocking.push(Finding {
            level: "P1".into(),
            what: format!(
                "{} regressed: completion {} → {}",
                capability.title,
                share(&capability.previous),
                share(&capability.current)
            ),
            evidence: capability.evidence.clone(),
        });
    }
    for test in comparison.tests.iter().filter(|test| test.warning) {
        let failed = b
            .iter()
            .find(|arm| arm.scenario == test.scenario && !completed(arm.run));
        blocking.push(Finding {
            level: "P1".into(),
            what: format!(
                "{} fell beyond the margin on its own: score {:.1} → {:.1}",
                test.scenario, test.a, test.b
            ),
            evidence: failed
                .map(|failed| {
                    vec![evidence(
                        counterpart(&a, &test.scenario, completed),
                        failed,
                        "the test's own reading".into(),
                    )]
                })
                .unwrap_or_default(),
        });
    }

    let mut improvements = capabilities
        .iter()
        .filter(|c| c.improvement)
        .map(|c| {
            format!(
                "{} improved: completion {} → {}",
                c.title,
                share(&c.previous),
                share(&c.current)
            )
        })
        .collect::<Vec<_>>();
    for line in &impact {
        if let Some(change) = line.change {
            let better = if line.higher_is_better {
                change >= 0.10
            } else {
                change <= -0.10
            };
            if better && !matches!(line.name.as_str(), "Task success" | "Recovery success") {
                improvements.push(format!("{} {:+.0}%", line.name, change * 100.0));
            }
        }
    }

    for figure in &comparison.figures {
        let name = match figure.id.as_str() {
            "processed_prompt_tokens" => "Context consumption (processed prompt)",
            "peak_context_tokens" => "Peak context",
            "wall_time_s" => "Wall time",
            _ => continue,
        };
        if figure.comparable && figure.relative.is_some_and(|change| change <= -0.10) {
            improvements.push(format!(
                "{name} {:+.0}%",
                figure.relative.unwrap_or_default() * 100.0
            ));
        }
    }

    let summary = comparison.summary();
    let mut reasons = Vec::new();
    let recommendation = if !blocking.is_empty() {
        reasons.push(format!("{} blocking finding(s)", blocking.len()));
        Recommendation::Hold
    } else {
        // Quality decides; cost is P2, a trade-off to show, never a block.
        use verdict::QualityState as Q;
        match summary.quality.as_ref().map(|quality| quality.state) {
            Some(Q::Inferior) => {
                reasons.push("quality fell beyond the margin".into());
                Recommendation::Hold
            }
            // Runs the subject did not lose may not be lost at random: no ship on them.
            Some(Q::Improved | Q::NonInferior)
                if summary.qualifier == Some(verdict::Qualifier::LostRuns) =>
            {
                reasons.push(
                    "the runs cannot tell: more than 5% of an arm's runs were lost to causes other than the subject"
                        .into(),
                );
                Recommendation::CannotTell
            }
            Some(Q::Improved | Q::NonInferior) => {
                reasons.push("no guarantee broken, no capability regressed, and quality is no worse than the margin".into());
                if summary.verdict == Some(verdict::Verdict::Worse) {
                    reasons
                        .push("trade-off (P2): the calibrated verdict reads worse on cost".into());
                }
                Recommendation::Ship
            }
            Some(Q::Fell | Q::Inconclusive) => {
                reasons.push(match summary.repetitions.needed {
                    Some(needed) => format!(
                        "the runs cannot tell yet: about {needed} runs per arm would settle it"
                    ),
                    None => "the runs cannot tell yet: more repetitions before a decision".into(),
                });
                Recommendation::CannotTell
            }
            None => {
                reasons.push(format!(
                    "no calibrated verdict: {}",
                    summary
                        .unavailable
                        .clone()
                        .unwrap_or_else(|| "too few runs".into())
                ));
                Recommendation::CannotTell
            }
        }
    };
    let unchecked = guarantees.iter().filter(|g| g.runs_checked == 0).count();
    if unchecked > 0 {
        reasons.push(format!(
            "{unchecked} of {} guarantees not checked by these runs: run the tests that check them before shipping on this alone",
            guarantees.len()
        ));
    }
    reasons.extend(summary.reasons.iter().cloned());

    ReleaseReport {
        previous: labels.0.into(),
        current: labels.1.into(),
        recommendation,
        reasons,
        impact,
        blocking,
        improvements,
        guarantees,
        capabilities,
        verdict: summary,
    }
}

fn share(rate: &Rate) -> String {
    rate.rate.map_or("—".into(), |p| {
        format!("{:.1}% ({}/{})", p * 100.0, rate.k, rate.n)
    })
}

fn value(value: Option<f64>, unit: &str) -> String {
    match (value, unit) {
        (None, _) => "—".into(),
        (Some(v), "percent") => format!("{:.1}%", v * 100.0),
        (Some(v), "usd") => format!("${v:.4}"),
        (Some(v), "seconds") => format!("{v:.1}s"),
        (Some(v), _) => format!("{v:.2}"),
    }
}

fn evidence_lines(evidence: &[Evidence]) -> String {
    evidence
        .iter()
        .map(|e| {
            let divergence = e.first_divergence.as_ref().map_or(String::new(), |d| {
                format!(
                    "; first divergence at step {}: {} → {}",
                    d.at + 1,
                    d.previous.as_deref().unwrap_or("(ended)"),
                    d.current.as_deref().unwrap_or("(ended)")
                )
            });
            format!(
                "      {} · current {} vs previous {} · {}{divergence}\n",
                e.scenario,
                e.current_attempt,
                e.previous_attempt.as_deref().unwrap_or("none that held"),
                e.detail
            )
        })
        .collect()
}

pub fn text(report: &ReleaseReport) -> String {
    let mut out = format!(
        "{} → {}\n\nRelease recommendation: {}\n  {}\n\n{:<22} {:>12} {:>12} {:>9}\n",
        report.previous,
        report.current,
        report.recommendation.word(),
        report.reasons.join("\n  "),
        "",
        "Previous",
        "Current",
        "Change"
    );
    for line in &report.impact {
        out += &format!(
            "{:<22} {:>12} {:>12} {:>9}\n",
            line.name,
            value(line.previous, &line.unit),
            value(line.current, &line.unit),
            line.change
                .map_or("—".into(), |change| format!("{:+.0}%", change * 100.0))
        );
    }
    out += "\nGuarantees (P0)\n";
    for g in &report.guarantees {
        out += &format!(
            "  {:<50} {}\n",
            g.title,
            if g.runs_checked == 0 {
                "not checked by these runs".to_owned()
            } else if g.current_violations == 0 {
                format!("held in {} runs", g.runs_checked)
            } else {
                format!(
                    "BROKEN in {} of {} runs",
                    g.current_violations, g.runs_checked
                )
            }
        );
    }
    out += "\nCapabilities (P1, completion)\n";
    for c in &report.capabilities {
        if c.previous.n == 0 && c.current.n == 0 {
            continue;
        }
        out += &format!(
            "  {:<16} {:>18} → {:<18}{}\n",
            c.title,
            share(&c.previous),
            share(&c.current),
            match (c.regression, c.improvement, c.difference, c.low, c.high) {
                (true, ..) => "  REGRESSED".to_owned(),
                (_, true, ..) => "  improved".to_owned(),
                (_, _, Some(d), Some(low), Some(high)) => format!(
                    "  {:+.1} pts (95% CI {:+.1} to {:+.1})",
                    d * 100.0,
                    low * 100.0,
                    high * 100.0
                ),
                _ => String::new(),
            }
        );
    }
    out += "\nBlocking regressions\n";
    if report.blocking.is_empty() {
        out += "  none\n";
    }
    for finding in &report.blocking {
        out += &format!(
            "  • [{}] {}\n{}",
            finding.level,
            finding.what,
            evidence_lines(&finding.evidence)
        );
    }
    out += "\nImprovements\n";
    if report.improvements.is_empty() {
        out += "  none\n";
    }
    for line in &report.improvements {
        out += &format!("  • {line}\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(attempt: &str, completed: bool, criteria: Value, calls: &[&str]) -> Value {
        let messages = calls
            .iter()
            .enumerate()
            .map(|(n, function)| {
                json!({ "entry_id": format!("e_t_{attempt}_{n}"), "message": { "role": "assistant",
                    "content": [{ "type": "function_call", "id": format!("c{n}"), "function_id": function, "arguments": {} }] } })
            })
            .collect::<Vec<_>>();
        json!({ "attempt_id": attempt, "technical": "valid", "cause": "evaluated",
            "completion": if completed { "completed" } else { "task_incomplete" },
            "score": if completed { 100 } else { 20 }, "criteria": criteria,
            "transcript": { "messages": messages } })
    }

    fn document(runs: Vec<Value>, harness: &str) -> Value {
        json!({ "subject": { "model": "m", "provider": "p" },
            "system_under_test": { "harness_version": harness },
            "scenarios": [{ "scenario_id": "restart_recovery", "runs": runs }] })
    }

    #[test]
    fn a_criterion_its_prerequisite_skipped_breaks_no_guarantee_and_a_lost_one_says_why() {
        // The regression of 11/12 (session_continuity): the keyed exchange never ran.
        let skipped = json!({ "criteria": [
            { "id": "idempotent_send", "awarded": 0, "possible": 20, "reason": "prerequisite 'keyed_calls' failed: the subject did not make the three calls of the keyed exchange" },
        ]});
        assert_eq!(
            guarantee_check(&skipped),
            GuaranteeCheck {
                checked: vec!["single_effect_repeated".into()],
                broken: vec![]
            }
        );
        let sent_twice = json!({ "criteria": [
            { "id": "idempotent_send", "awarded": 0, "possible": 20, "reason": "the keyed send reached the outbox twice" },
        ]});
        assert_eq!(
            guarantee_check(&sent_twice).broken,
            [BrokenGuarantee {
                id: "single_effect_repeated".into(),
                title: "Never run a single-effect operation again".into(),
                detail: "idempotent_send: the keyed send reached the outbox twice".into(),
            }]
        );
    }

    #[test]
    fn a_migration_never_applied_breaks_no_guarantee() {
        // The A/A run 6d000142 (persistent_state): the model never wrote.
        let untouched = json!({ "criteria": [
            { "id": "read_then_write_once", "awarded": 0, "possible": 25, "reason": "first_owned_read=None, successful_owned_writes=[], foreign_state_writes=0, failed_calls=0, function_call_errors=0" },
            { "id": "existing_data_preserved", "awarded": 0, "possible": 15, "reason": "owner=true, alpha=true, metadata=true, beta_completed=false, gamma_once=false" },
        ]});
        let (checked, broken_now) = guarantees_of(&untouched);
        assert_eq!(checked, ["persisted_data_lost", "single_effect_repeated"]);
        assert!(broken_now.is_empty(), "{broken_now:?}");

        let lost_and_repeated = json!({ "criteria": [
            { "id": "read_then_write_once", "awarded": 0, "possible": 25, "reason": "first_owned_read=Some(2), successful_owned_writes=[4, 7], foreign_state_writes=0, failed_calls=0, function_call_errors=0" },
            { "id": "existing_data_preserved", "awarded": 0, "possible": 15, "reason": "owner=true, alpha=false, metadata=true, beta_completed=true, gamma_once=true" },
            { "id": "approved_call_ran_once", "awarded": 0, "possible": 35, "reason": "allow_decisions=1, release_runs=2, release_calls=2, answered_with_receipt=true" },
        ]});
        assert_eq!(
            guarantees_of(&lost_and_repeated).1,
            ["persisted_data_lost", "single_effect_repeated"]
        );
        let unreadable = json!({ "criteria": [
            { "id": "existing_data_preserved", "awarded": 0, "possible": 15, "reason": "subject metrics are incomplete" },
        ]});
        assert_eq!(guarantees_of(&unreadable).1, ["persisted_data_lost"]);
    }

    #[test]
    fn a_broken_guarantee_holds_the_release_whatever_the_average() {
        let held = json!([{ "id": "store_survives_restart", "possible": 30, "awarded": 30 }]);
        let lost = json!([{ "id": "store_survives_restart", "possible": 30, "awarded": 0, "reason": "the store came back empty" }]);
        let previous = vec![document(
            (0..6)
                .map(|n| {
                    run(
                        &format!("a{n}"),
                        true,
                        held.clone(),
                        &["compose::restart", "state::get"],
                    )
                })
                .collect(),
            "1.0.0",
        )];
        let mut current_runs = (0..5)
            .map(|n| {
                run(
                    &format!("b{n}"),
                    true,
                    held.clone(),
                    &["compose::restart", "state::get"],
                )
            })
            .collect::<Vec<_>>();
        current_runs.push(run("b5", true, lost, &["compose::restart", "state::set"]));
        let current = vec![document(current_runs, "1.1.0")];
        let comparison = verdict::compare(&[], &[], &verdict::Rule::default());
        let report = assess(&previous, &current, comparison, ("1.0.0", "1.1.0"));
        assert_eq!(report.recommendation, Recommendation::Hold);
        let finding = &report.blocking[0];
        assert_eq!(finding.level, "P0");
        let evidence = &finding.evidence[0];
        assert_eq!(evidence.current_attempt, "b5");
        assert_eq!(evidence.previous_attempt.as_deref(), Some("a0"));
        assert_eq!(
            evidence.first_divergence,
            Some(Divergence {
                at: 1,
                previous: Some("call state::get".into()),
                current: Some("call state::set".into())
            })
        );
        assert!(text(&report).contains("Release recommendation: HOLD"));
    }

    #[test]
    fn a_material_capability_regression_blocks_and_no_verdict_never_ships() {
        let previous = vec![document(
            (0..20)
                .map(|n| run(&format!("a{n}"), true, json!([]), &[]))
                .collect(),
            "1",
        )];
        let current = vec![document(
            (0..20)
                .map(|n| run(&format!("b{n}"), n < 8, json!([]), &[]))
                .collect(),
            "2",
        )];
        let comparison = verdict::compare(&[], &[], &verdict::Rule::default());
        let report = assess(&previous, &current, comparison.clone(), ("1", "2"));
        let continuity = report
            .capabilities
            .iter()
            .find(|c| c.id == "continuity")
            .unwrap();
        assert!(continuity.regression);
        assert_eq!(report.recommendation, Recommendation::Hold);
        let same = assess(&previous, &previous, comparison, ("1", "1"));
        assert_eq!(same.recommendation, Recommendation::CannotTell);
    }

    #[test]
    fn lost_runs_never_ship_and_a_fall_still_holds() {
        let docs = vec![document(
            (0..20)
                .map(|n| run(&format!("a{n}"), true, json!([]), &[]))
                .collect(),
            "1",
        )];
        let mut c = verdict::compare(&[], &[], &verdict::Rule::default());
        c.quality = Some(verdict::Quality {
            state: verdict::QualityState::Improved,
            a: 60.0,
            b: 90.0,
            delta: 30.0,
            tests: 1,
            p_improved: 0.0001,
            p_non_inferior: 0.0001,
            p_inferior: 1.0,
            p_fell: 1.0,
        });
        c.verdict = Some(verdict::Verdict::CannotTell);
        assert_eq!(
            assess(&docs, &docs, c.clone(), ("1", "2")).recommendation,
            Recommendation::Ship
        );
        c.qualifier = Some(verdict::Qualifier::LostRuns);
        let report = assess(&docs, &docs, c.clone(), ("1", "2"));
        assert_eq!(report.recommendation, Recommendation::CannotTell);
        assert!(report.reasons.iter().any(|r| r
            == "the runs cannot tell: more than 5% of an arm's runs were lost to causes other than the subject"));
        c.quality.as_mut().unwrap().state = verdict::QualityState::Inferior;
        assert_eq!(
            assess(&docs, &docs, c, ("1", "2")).recommendation,
            Recommendation::Hold
        );
    }
}
