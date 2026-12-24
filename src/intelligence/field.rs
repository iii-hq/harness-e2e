//! Green against real use after each release: what the E2E said of a Harness
//! release, against what happened once users had it.
//!
//! The history (`scripts/field_history.py`, read with `insights --field`)
//! lists each release with the real bugs it certainly had (those whose fix
//! shipped in the next release) and, when exported, what the product's
//! telemetry saw of it. Each release's E2E reading is the release
//! recommendation against the previous release the same model ran; each bug
//! is read at its release: caught when a run of its tests lost one of its
//! criteria (any of them failing, when it names none), escaped when its tests
//! ran and none did, untested when they did not run there.
//!
//! A release is observed red when it had a real bug or its telemetry's
//! failure rate rose clear of the previous release's; observed green only
//! when telemetry saw it and neither happened. Without telemetry a release
//! with no recorded bug is unobserved, never green.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{counted, Rate};
use crate::release::{self, Recommendation};
use crate::verdict::{self, Rule};

/// What `scripts/field_history.py` writes.
#[derive(Debug, Clone, Deserialize)]
pub struct History {
    pub source: String,
    #[serde(default)]
    pub bugs_through: Option<String>,
    pub releases: Vec<HistoryRelease>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HistoryRelease {
    pub version: String,
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub bugs: Vec<Bug>,
    #[serde(default)]
    pub observed: Option<Telemetry>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Bug {
    pub id: String,
    #[serde(default, alias = "bug_title")]
    pub title: String,
    #[serde(default)]
    pub critical: bool,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub scenarios: Vec<String>,
    #[serde(default)]
    pub criteria: Vec<String>,
}

/// What the product's telemetry saw of a release.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct Telemetry {
    pub sessions: u64,
    pub turns: u64,
    pub failed_turns: u64,
    #[serde(default)]
    pub cost_usd: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BugSeen {
    Caught,
    Escaped,
    Untested,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Agreement {
    AgreeGreen,
    AgreeRed,
    Escaped,
    BlockedWithoutCause,
    Unobserved,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct E2e {
    pub model: String,
    pub executions: u64,
    pub runs: u64,
    pub success: Rate,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score_mean: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_per_run_usd: Option<f64>,
    /// The release it was compared with: the newest older one the same model ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<Recommendation>,
    /// Ship is green, hold is red; cannot tell, or no previous, is null.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub green: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BugReading {
    pub id: String,
    pub title: String,
    pub critical: bool,
    pub category: String,
    pub scenarios: Vec<String>,
    /// Counted runs of its tests on its release.
    pub runs: u64,
    pub completed: u64,
    /// Runs that lost one of its criteria.
    pub on_criteria: u64,
    pub seen: BugSeen,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Observed {
    pub real_bugs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_rate: Option<Rate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_per_turn_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub green: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReleaseField {
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub e2e: Option<E2e>,
    pub bugs: Vec<BugReading>,
    pub observed: Observed,
    pub agreement: Agreement,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BugTally {
    pub total: u64,
    pub caught: u64,
    pub escaped: u64,
    pub untested: u64,
    pub critical_escaped: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Correlation {
    /// What the E2E completion is set against: the telemetry's success
    /// (`telemetry_success`) or, without it, the release's real bugs
    /// (`real_bugs`, a negative correlation being the good one).
    pub observed: String,
    /// Spearman's rank correlation.
    pub completion: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
    pub releases: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Field {
    pub source: String,
    /// The releases with E2E runs, a real bug or telemetry, oldest first.
    pub releases: Vec<ReleaseField>,
    /// Green in the E2E, red in real use.
    pub escaped: u64,
    /// Red in both.
    pub agree_red: u64,
    pub agree_green: u64,
    /// Red in the E2E, green in real use.
    pub blocked_without_cause: u64,
    pub bugs: BugTally,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation: Option<Correlation>,
    /// The real bugs whose tests did not see them on their release.
    pub uncovered: Vec<BugReading>,
}

fn version_key(version: &str) -> Vec<u64> {
    version
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|part| part.parse().ok())
        .collect()
}

/// The documents by Harness version and model.
fn by_release(documents: &[Value]) -> BTreeMap<(String, String), Vec<Value>> {
    let mut out = BTreeMap::<(String, String), Vec<Value>>::new();
    for document in documents {
        let version = document["system_under_test"]["harness_version"]
            .as_str()
            .unwrap_or_default();
        let model = super::subject_of(document);
        let model = model.split(" · harness ").next().unwrap_or_default();
        out.entry((version.to_owned(), model.to_owned()))
            .or_default()
            .push(document.clone());
    }
    out
}

fn counted_runs(documents: &[Value]) -> impl Iterator<Item = (&str, &Value)> {
    documents
        .iter()
        .flat_map(|d| d["scenarios"].as_array().into_iter().flatten())
        .flat_map(|s| {
            let id = s["scenario_id"].as_str().unwrap_or_default();
            s["runs"]
                .as_array()
                .into_iter()
                .flatten()
                .map(move |r| (id, r))
        })
        .filter(|(_, r)| counted(r))
}

fn e2e(
    version: &str,
    releases: &BTreeMap<(String, String), Vec<Value>>,
    rule: &dyn Fn() -> Rule,
) -> Option<E2e> {
    // The model that ran the release the most.
    let (model, documents) = releases
        .iter()
        .filter(|((v, _), _)| v == version)
        .max_by_key(|(_, documents)| counted_runs(documents).count())?;
    let model = &model.1;
    let runs = counted_runs(documents).collect::<Vec<_>>();
    if runs.is_empty() {
        return None;
    }
    let completed = runs
        .iter()
        .filter(|(_, r)| r["completion"] == "completed")
        .count();
    let scores = runs
        .iter()
        .filter_map(|(_, r)| r["score"].as_f64())
        .collect::<Vec<_>>();
    let costs = runs
        .iter()
        .filter_map(|(_, r)| r["cost"]["subject_usd"].as_f64())
        .collect::<Vec<_>>();
    let mean = |values: &[f64]| {
        (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
    };
    let previous = releases
        .iter()
        .filter(|((v, m), _)| m == model && version_key(v) < version_key(version))
        .filter(|(_, documents)| counted_runs(documents).next().is_some())
        .max_by_key(|((v, _), _)| version_key(v));
    let recommendation = previous.map(|(_, before)| {
        let (a, _) = verdict::runs_of(before);
        let (b, _) = verdict::runs_of(documents);
        let comparison = verdict::compare(&a, &b, &rule());
        release::assess(before, documents, comparison, ("previous", "release")).recommendation
    });
    Some(E2e {
        model: model.clone(),
        executions: documents.len() as u64,
        runs: runs.len() as u64,
        success: Rate::new(completed as u64, runs.len() as u64),
        score_mean: mean(&scores),
        cost_per_run_usd: mean(&costs),
        previous: previous.map(|((v, _), _)| v.clone()),
        recommendation,
        green: match recommendation {
            Some(Recommendation::Ship) => Some(true),
            Some(Recommendation::Hold) => Some(false),
            _ => None,
        },
    })
}

fn lost(run: &Value, criteria: &[String]) -> bool {
    if criteria.is_empty() {
        return run["completion"] != "completed";
    }
    run["criteria"].as_array().into_iter().flatten().any(|c| {
        c["id"]
            .as_str()
            .is_some_and(|id| criteria.iter().any(|x| x == id))
            && (c["passed"] == false
                || c["awarded"].as_f64().unwrap_or(0.0) < c["possible"].as_f64().unwrap_or(0.0))
    })
}

fn bug_reading(
    bug: &Bug,
    version: &str,
    releases: &BTreeMap<(String, String), Vec<Value>>,
) -> BugReading {
    let runs = releases
        .iter()
        .filter(|((v, _), _)| v == version)
        .flat_map(|(_, documents)| counted_runs(documents).collect::<Vec<_>>())
        .filter(|(scenario, _)| bug.scenarios.iter().any(|s| s == scenario))
        .map(|(_, run)| run)
        .collect::<Vec<_>>();
    let on_criteria = runs.iter().filter(|r| lost(r, &bug.criteria)).count() as u64;
    BugReading {
        id: bug.id.clone(),
        title: bug.title.clone(),
        critical: bug.critical,
        category: bug.category.clone(),
        scenarios: bug.scenarios.clone(),
        runs: runs.len() as u64,
        completed: runs
            .iter()
            .filter(|r| r["completion"] == "completed")
            .count() as u64,
        on_criteria,
        seen: if runs.is_empty() {
            BugSeen::Untested
        } else if on_criteria > 0 {
            BugSeen::Caught
        } else {
            BugSeen::Escaped
        },
    }
}

/// Spearman's rank correlation, ties at their mean rank.
fn spearman(pairs: &[(f64, f64)]) -> Option<f64> {
    let ranks = |values: Vec<f64>| {
        let mut order = (0..values.len()).collect::<Vec<_>>();
        order.sort_by(|&a, &b| values[a].total_cmp(&values[b]));
        let mut rank = vec![0.0; values.len()];
        let mut i = 0;
        while i < order.len() {
            let mut j = i;
            while j + 1 < order.len() && values[order[j + 1]] == values[order[i]] {
                j += 1;
            }
            for k in i..=j {
                rank[order[k]] = (i + j) as f64 / 2.0;
            }
            i = j + 1;
        }
        rank
    };
    let (x, y) = (
        ranks(pairs.iter().map(|p| p.0).collect()),
        ranks(pairs.iter().map(|p| p.1).collect()),
    );
    let n = x.len() as f64;
    let (mx, my) = (x.iter().sum::<f64>() / n, y.iter().sum::<f64>() / n);
    let cov = x
        .iter()
        .zip(&y)
        .map(|(a, b)| (a - mx) * (b - my))
        .sum::<f64>();
    let sx = x.iter().map(|a| (a - mx).powi(2)).sum::<f64>().sqrt();
    let sy = y.iter().map(|b| (b - my).powi(2)).sum::<f64>().sqrt();
    (pairs.len() >= 3 && sx > 0.0 && sy > 0.0).then_some(cov / (sx * sy))
}

pub fn assess(documents: &[Value], history: &History, rule: &dyn Fn() -> Rule) -> Field {
    let releases = by_release(documents);
    let mut previous_rate: Option<Rate> = None;
    let mut out = Vec::new();
    for release in &history.releases {
        let e2e = e2e(&release.version, &releases, rule);
        if e2e.is_none() && release.bugs.is_empty() && release.observed.is_none() {
            continue;
        }
        let bugs = release
            .bugs
            .iter()
            .map(|bug| bug_reading(bug, &release.version, &releases))
            .collect::<Vec<_>>();
        let rate = release
            .observed
            .map(|t| Rate::new(t.turns.saturating_sub(t.failed_turns), t.turns));
        // The failure rate rising clear of the previous release's.
        let worse = match (previous_rate, rate) {
            (Some(before), Some(now)) => {
                release::difference(&before, &now).is_some_and(|(_, _, high)| high < 0.0)
            }
            _ => false,
        };
        if rate.is_some() {
            previous_rate = rate;
        }
        let green = if !bugs.is_empty() || worse {
            Some(false)
        } else {
            release.observed.map(|_| true)
        };
        let observed = Observed {
            real_bugs: bugs.len() as u64,
            sessions: release.observed.map(|t| t.sessions),
            failure_rate: release.observed.map(|t| Rate::new(t.failed_turns, t.turns)),
            cost_per_turn_usd: release
                .observed
                .and_then(|t| Some(t.cost_usd? / t.turns.max(1) as f64)),
            green,
        };
        let agreement = match (e2e.as_ref().and_then(|e| e.green), green) {
            (Some(true), Some(true)) => Agreement::AgreeGreen,
            (Some(false), Some(false)) => Agreement::AgreeRed,
            (Some(true), Some(false)) => Agreement::Escaped,
            (Some(false), Some(true)) => Agreement::BlockedWithoutCause,
            _ => Agreement::Unobserved,
        };
        out.push(ReleaseField {
            version: release.version.clone(),
            date: release.date.clone(),
            e2e,
            bugs,
            observed,
            agreement,
        });
    }
    let count = |a: Agreement| out.iter().filter(|r| r.agreement == a).count() as u64;
    let all_bugs = out.iter().flat_map(|r| &r.bugs).collect::<Vec<_>>();
    let seen = |s: BugSeen| all_bugs.iter().filter(|b| b.seen == s).count() as u64;
    // Against telemetry when releases have it, else against the real bugs of
    // the releases the bug history covers.
    let telemetry = out
        .iter()
        .filter_map(|r| {
            let e = r.e2e.as_ref()?;
            let failure = r.observed.failure_rate?.rate?;
            Some((e, 1.0 - failure, r.observed.cost_per_turn_usd))
        })
        .collect::<Vec<_>>();
    let correlation = if telemetry.len() >= 3 {
        let costs = telemetry
            .iter()
            .filter_map(|(e, _, c)| Some((e.cost_per_run_usd?, (*c)?)))
            .collect::<Vec<_>>();
        spearman(
            &telemetry
                .iter()
                .filter_map(|(e, s, _)| Some((e.success.rate?, *s)))
                .collect::<Vec<_>>(),
        )
        .map(|completion| Correlation {
            observed: "telemetry_success".into(),
            completion,
            cost: spearman(&costs),
            releases: telemetry.len() as u64,
        })
    } else {
        let covered = out
            .iter()
            .filter(|r| {
                history
                    .bugs_through
                    .as_deref()
                    .is_none_or(|through| r.date.as_deref().is_some_and(|d| d <= through))
            })
            .filter_map(|r| Some((r.e2e.as_ref()?.success.rate?, r.observed.real_bugs as f64)))
            .collect::<Vec<_>>();
        spearman(&covered).map(|completion| Correlation {
            observed: "real_bugs".into(),
            completion,
            cost: None,
            releases: covered.len() as u64,
        })
    };
    Field {
        source: history.source.clone(),
        escaped: count(Agreement::Escaped),
        agree_red: count(Agreement::AgreeRed),
        agree_green: count(Agreement::AgreeGreen),
        blocked_without_cause: count(Agreement::BlockedWithoutCause),
        bugs: BugTally {
            total: all_bugs.len() as u64,
            caught: seen(BugSeen::Caught),
            escaped: seen(BugSeen::Escaped),
            untested: seen(BugSeen::Untested),
            critical_escaped: all_bugs
                .iter()
                .filter(|b| b.critical && b.seen == BugSeen::Escaped)
                .count() as u64,
        },
        correlation,
        uncovered: all_bugs
            .into_iter()
            .filter(|b| b.seen == BugSeen::Escaped)
            .cloned()
            .collect(),
        releases: out,
    }
}

pub fn text(field: &Field) -> String {
    let mut out = format!(
        "Green against real use after each release ({})\n",
        field.source
    );
    for r in field
        .releases
        .iter()
        .filter(|r| r.e2e.is_some() || !r.bugs.is_empty())
    {
        let e2e = match &r.e2e {
            Some(e) => format!(
                "E2E {:>5.1}% of {:>4} runs{}",
                100.0 * e.success.rate.unwrap_or(0.0),
                e.runs,
                match (e.recommendation, &e.previous) {
                    (Some(rec), Some(p)) => format!(
                        ", {} against {p}",
                        serde_json::to_value(rec)
                            .ok()
                            .and_then(|v| v.as_str().map(str::to_owned))
                            .unwrap_or_default()
                    ),
                    _ => String::new(),
                }
            ),
            None => "no E2E runs".into(),
        };
        out += &format!(
            "  {:<8} {:<10} {e2e:<44} real bugs {}  {}\n",
            r.version,
            r.date.as_deref().unwrap_or(""),
            r.observed.real_bugs,
            serde_json::to_value(r.agreement)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default()
        );
        for b in &r.bugs {
            out += &format!(
                "      {}{}: {} ({} of {} runs lost its criteria)\n",
                if b.critical { "[critical] " } else { "" },
                b.id,
                match b.seen {
                    BugSeen::Caught => "caught",
                    BugSeen::Escaped => "escaped: its tests passed",
                    BugSeen::Untested => "untested: its tests did not run on this release",
                },
                b.on_criteria,
                b.runs
            );
        }
    }
    out += &format!(
        "  Releases: escaped {}, red in both {}, green in both {}, blocked without cause {}\n",
        field.escaped, field.agree_red, field.agree_green, field.blocked_without_cause
    );
    out += &format!(
        "  Real bugs: {} — caught {}, escaped {} ({} critical), untested {}\n",
        field.bugs.total,
        field.bugs.caught,
        field.bugs.escaped,
        field.bugs.critical_escaped,
        field.bugs.untested
    );
    if let Some(c) = &field.correlation {
        out += &format!(
            "  Spearman, E2E completion against {}: {:+.2} over {} releases{}\n",
            c.observed,
            c.completion,
            c.releases,
            c.cost
                .map(|x| format!("; cost against cost {x:+.2}"))
                .unwrap_or_default()
        );
    }
    out + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn document(version: &str, scenario: &str, lost: bool) -> Value {
        let runs = (0..5)
            .map(|i| {
                json!({ "attempt_id": format!("{version}-{scenario}-{i}"), "cause": "evaluated",
                    "technical": "valid", "completion": "completed", "score": if lost { 90 } else { 100 },
                    "criteria": [{ "id": "turn_cap", "possible": 10, "awarded": if lost { 0 } else { 10 } }] })
            })
            .collect::<Vec<_>>();
        json!({ "execution": { "execution_id": version },
                "subject": { "provider": "p", "model": "m" },
                "system_under_test": { "harness_version": version },
                "scenarios": [{ "scenario_id": scenario, "runs": runs }] })
    }

    #[test]
    fn a_bug_whose_criteria_its_runs_kept_escaped_and_one_they_lost_was_caught() {
        let documents = vec![
            document("1.0.0", "router_fault_contract", false),
            document("1.1.0", "router_fault_contract", false),
            document("1.2.0", "router_fault_contract", true),
        ];
        let bug = |id: &str| Bug {
            id: id.into(),
            title: String::new(),
            critical: true,
            category: String::new(),
            scenarios: vec!["router_fault_contract".into()],
            criteria: vec!["turn_cap".into()],
        };
        let release = |version: &str, bugs: Vec<Bug>| HistoryRelease {
            version: version.into(),
            date: None,
            bugs,
            observed: None,
        };
        let history = History {
            source: "test".into(),
            bugs_through: None,
            releases: vec![
                release("1.0.0", vec![]),
                release("1.1.0", vec![bug("escaped")]),
                release("1.2.0", vec![bug("caught")]),
                release("1.3.0", vec![bug("untested")]),
            ],
        };
        let rule = || Rule {
            permutations: 200,
            ..Rule::default()
        };
        let field = assess(&documents, &history, &rule);
        let seen = |id: &str| {
            field
                .releases
                .iter()
                .flat_map(|r| &r.bugs)
                .find(|b| b.id == id)
                .unwrap()
                .seen
        };
        assert_eq!(seen("escaped"), BugSeen::Escaped);
        assert_eq!(seen("caught"), BugSeen::Caught);
        assert_eq!(seen("untested"), BugSeen::Untested);
        assert_eq!((field.bugs.total, field.bugs.critical_escaped), (3, 1));
        assert_eq!(field.uncovered.len(), 1);
        let r = |v: &str| field.releases.iter().find(|r| r.version == v).unwrap();
        // 1.1.0 is as 1.0.0 was: shipped, and its bug escaped.
        assert_eq!(r("1.1.0").e2e.as_ref().unwrap().green, Some(true));
        assert_eq!(r("1.1.0").agreement, Agreement::Escaped);
        assert_eq!(r("1.0.0").agreement, Agreement::Unobserved);
        assert!((spearman(&[(1.0, 3.0), (2.0, 2.0), (3.0, 1.0)]).unwrap() + 1.0).abs() < 1e-9);
    }
}
