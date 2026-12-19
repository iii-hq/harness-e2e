//! The Autonomy Horizon: how long a task, in a human's minutes, the agent
//! finishes with 50, 80 and 95% chance.
//!
//! Each test carries an estimate of the minutes a competent professional
//! needs to do it by hand (`config/human-minutes.json`; the scenarios that
//! declare `characterization.human_horizon` keep their own). Per subject, a
//! logistic regression of each counted run's completion on log2 of those
//! minutes (each test weighing the same, whatever its runs) gives the length
//! at which the chance falls to 50, 80 and 95%; resampling the tests gives
//! the interval. A horizon outside the lengths the subject was tested on is
//! marked extrapolated.

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{counted, subject_of, Rate};

const SOURCE: &str = include_str!("../../config/human-minutes.json");
const RESAMPLES: usize = 1000;

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Minutes {
    pub min: f64,
    pub max: f64,
    pub why: String,
}

impl Minutes {
    /// The estimate's middle, on the log scale the fit reads.
    pub fn point(&self) -> f64 {
        (self.min * self.max).sqrt()
    }
}

#[derive(Deserialize)]
struct Source {
    scenarios: BTreeMap<String, Minutes>,
}

pub fn minutes() -> BTreeMap<String, Minutes> {
    serde_json::from_str::<Source>(SOURCE)
        .expect("config/human-minutes.json parses")
        .scenarios
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HorizonPoint {
    /// Minutes of human work at which the chance falls to this level; null
    /// when completion does not fall clearly with length (fewer than 97.5%
    /// of the resamples of the tests show a fall).
    pub minutes: Option<f64>,
    /// The interval's low end; without a clear fall, the longest length
    /// tested when completion there still reaches the level (the horizon is
    /// at least that), else null.
    pub low: Option<f64>,
    pub high: Option<f64>,
    pub extrapolated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Bucket {
    pub from_minutes: f64,
    pub to_minutes: Option<f64>,
    pub tasks: u64,
    pub runs: u64,
    pub success: Rate,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SubjectHorizon {
    pub runs: u64,
    pub tasks: u64,
    /// The shortest and longest tests, in human minutes.
    pub shortest_minutes: f64,
    pub longest_minutes: f64,
    /// Log-odds of completion per doubling of the task's length.
    pub slope: Option<f64>,
    pub intercept: Option<f64>,
    pub h50: HorizonPoint,
    pub h80: HorizonPoint,
    pub h95: HorizonPoint,
    pub buckets: Vec<Bucket>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Horizon {
    pub source: String,
    pub subjects: BTreeMap<String, SubjectHorizon>,
    /// Tests in the documents without an estimate.
    pub missing: Vec<String>,
}

/// One test of a subject: its length and its counted runs' completions.
struct Task {
    log2_minutes: f64,
    successes: f64,
    runs: f64,
}

/// Weighted logistic regression of completion on log2 minutes, each task
/// weighing one, by Newton's method with a light ridge that keeps a
/// separable sample finite.
fn fit(tasks: &[&Task]) -> Option<(f64, f64)> {
    let (mut a, mut b) = (0.0f64, 0.0f64);
    let ridge = 0.01;
    for _ in 0..100 {
        let (mut ga, mut gb, mut haa, mut hab, mut hbb) = (0.0, 0.0, ridge, 0.0, ridge);
        ga -= ridge * a;
        gb -= ridge * b;
        for task in tasks {
            let x = task.log2_minutes;
            let p = 1.0 / (1.0 + (-(a + b * x)).exp());
            let y = task.successes / task.runs;
            ga += y - p;
            gb += (y - p) * x;
            let w = p * (1.0 - p);
            haa += w;
            hab += w * x;
            hbb += w * x * x;
        }
        let det = haa * hbb - hab * hab;
        if det.abs() < 1e-12 {
            return None;
        }
        let (da, db) = ((hbb * ga - hab * gb) / det, (haa * gb - hab * ga) / det);
        a += da;
        b += db;
        if da.abs() + db.abs() < 1e-9 {
            break;
        }
    }
    (a.is_finite() && b.is_finite()).then_some((a, b))
}

/// The minutes at which the fitted chance is `p`, if it falls with length.
fn at(fit: (f64, f64), p: f64) -> Option<f64> {
    let (a, b) = fit;
    (b < 0.0).then(|| 2f64.powf(((p / (1.0 - p)).ln() - a) / b))
}

/// A fixed-seed generator: the same documents give the same interval.
struct Xorshift(u64);

impl Xorshift {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

fn percentile(sorted: &[f64], q: f64) -> f64 {
    let at = q * (sorted.len() - 1) as f64;
    let (low, high) = (at.floor() as usize, at.ceil() as usize);
    sorted[low] + (sorted[high] - sorted[low]) * (at - low as f64)
}

fn subject(tasks: &[Task]) -> SubjectHorizon {
    let all = tasks.iter().collect::<Vec<_>>();
    let fitted = fit(&all);
    let shortest = tasks
        .iter()
        .map(|t| t.log2_minutes)
        .fold(f64::INFINITY, f64::min);
    let longest = tasks
        .iter()
        .map(|t| t.log2_minutes)
        .fold(f64::NEG_INFINITY, f64::max);
    let mut random = Xorshift(0x9e37_79b9_7f4a_7c15);
    let resampled = (0..RESAMPLES)
        .filter_map(|_| {
            let sample = (0..tasks.len())
                .map(|_| &tasks[random.below(tasks.len())])
                .collect::<Vec<_>>();
            fit(&sample)
        })
        .collect::<Vec<_>>();
    let edges = [0.0, 2.0, 8.0, 30.0, 120.0, 480.0];
    let buckets = edges
        .iter()
        .enumerate()
        .filter_map(|(i, &from)| {
            let to = edges.get(i + 1).copied();
            let inside = tasks
                .iter()
                .filter(|t| {
                    let m = 2f64.powf(t.log2_minutes);
                    m >= from && to.is_none_or(|to| m < to)
                })
                .collect::<Vec<_>>();
            (!inside.is_empty()).then(|| Bucket {
                from_minutes: from,
                to_minutes: to,
                tasks: inside.len() as u64,
                runs: inside.iter().map(|t| t.runs as u64).sum(),
                success: Rate::new(
                    inside.iter().map(|t| t.successes as u64).sum(),
                    inside.iter().map(|t| t.runs as u64).sum(),
                ),
            })
        })
        .collect();
    // Completion on the longest tests, each weighing one.
    let longest_tests = tasks
        .iter()
        .filter(|t| t.log2_minutes >= longest)
        .collect::<Vec<_>>();
    let at_longest = longest_tests
        .iter()
        .map(|t| t.successes / t.runs)
        .sum::<f64>()
        / longest_tests.len().max(1) as f64;
    let point = |p: f64| {
        let mut draws = resampled
            .iter()
            .filter_map(|f| at(*f, p))
            .map(f64::log2)
            .collect::<Vec<_>>();
        draws.sort_by(f64::total_cmp);
        let falls = draws.len() as f64 / RESAMPLES as f64;
        match fitted.and_then(|f| at(f, p)) {
            // A clear fall: nearly every resample of the tests shows it. A
            // resample without one counts as a horizon past every length.
            Some(minutes) if falls >= 0.975 => HorizonPoint {
                minutes: Some(minutes),
                low: Some(2f64.powf(percentile(&draws, 0.025 / falls))),
                high: Some(2f64.powf(percentile(&draws, (0.975 / falls).min(1.0)))),
                extrapolated: minutes.log2() < shortest || minutes.log2() > longest,
            },
            // No clear fall: the horizon is at least the longest length
            // tested when completion there still reaches the level.
            _ => HorizonPoint {
                minutes: None,
                low: (at_longest >= p).then(|| 2f64.powf(longest)),
                high: None,
                extrapolated: false,
            },
        }
    };
    SubjectHorizon {
        runs: tasks.iter().map(|t| t.runs as u64).sum(),
        tasks: tasks.len() as u64,
        shortest_minutes: 2f64.powf(shortest),
        longest_minutes: 2f64.powf(longest),
        slope: fitted.map(|f| f.1),
        intercept: fitted.map(|f| f.0),
        h50: point(0.5),
        h80: point(0.8),
        h95: point(0.95),
        buckets,
    }
}

/// The horizon of every subject with tests of at least two lengths.
pub fn assess<'a>(documents: impl IntoIterator<Item = &'a Value>) -> Horizon {
    let estimates = minutes();
    let mut by_subject = BTreeMap::<String, BTreeMap<String, (f64, f64)>>::new();
    let mut missing = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for document in documents {
        let subject = subject_of(document);
        for scenario in document["scenarios"].as_array().into_iter().flatten() {
            let Some(id) = scenario["scenario_id"].as_str() else {
                continue;
            };
            for run in scenario["runs"].as_array().into_iter().flatten() {
                let attempt = run["attempt_id"].as_str().unwrap_or_default();
                if !counted(run) || !seen.insert((id, attempt.to_owned())) {
                    continue;
                }
                if !estimates.contains_key(id) {
                    missing.insert(id.to_owned());
                    continue;
                }
                let slot = by_subject
                    .entry(subject.clone())
                    .or_default()
                    .entry(id.to_owned())
                    .or_default();
                slot.0 += f64::from(u8::from(run["completion"] == "completed"));
                slot.1 += 1.0;
            }
        }
    }
    Horizon {
        source: "config/human-minutes.json".into(),
        subjects: by_subject
            .into_iter()
            .filter_map(|(subject, tests)| {
                let tasks = tests
                    .iter()
                    .map(|(id, (successes, runs))| Task {
                        log2_minutes: estimates[id].point().log2(),
                        successes: *successes,
                        runs: *runs,
                    })
                    .collect::<Vec<_>>();
                let lengths = tasks
                    .iter()
                    .map(|t| t.log2_minutes.to_bits())
                    .collect::<BTreeSet<_>>();
                (lengths.len() >= 2).then(|| (subject, self::subject(&tasks)))
            })
            .collect(),
        missing: missing.into_iter().collect(),
    }
}

fn minutes_text(point: &HorizonPoint) -> String {
    let show = |m: f64| {
        if m >= 120.0 {
            format!("{:.1} h", m / 60.0)
        } else {
            format!("{m:.0} min")
        }
    };
    match (point.minutes, point.low) {
        (None, Some(low)) => format!("at least {} (no clear fall with length)", show(low)),
        (None, None) => "below the level at the longest tests, without a clear fall".into(),
        (Some(m), _) => format!(
            "{} ({}–{}){}",
            show(m),
            point.low.map_or("?".into(), show),
            point.high.map_or("?".into(), show),
            if point.extrapolated {
                ", extrapolated"
            } else {
                ""
            }
        ),
    }
}

pub fn text(horizon: &Horizon) -> String {
    if horizon.subjects.is_empty() {
        return String::new();
    }
    let mut out = "Autonomy Horizon (human minutes at which completion falls to 50/80/95%; 95% CI over tests)\n".to_string();
    for (subject, h) in &horizon.subjects {
        out += &format!(
            "  {subject}: {} tests from {:.0} to {:.0} min, {} runs\n    H50 {}\n    H80 {}\n    H95 {}\n",
            h.tasks,
            h.shortest_minutes,
            h.longest_minutes,
            h.runs,
            minutes_text(&h.h50),
            minutes_text(&h.h80),
            minutes_text(&h.h95)
        );
    }
    if !horizon.missing.is_empty() {
        out += &format!(
            "  Tests without an estimate: {}\n",
            horizon.missing.join(", ")
        );
    }
    out + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_horizon_falls_where_completion_does() {
        // Tests of 1 to 256 minutes; completion falls from all to none.
        let lengths = [1.0f64, 2.0, 4.0, 8.0, 16.0, 32.0, 64.0, 128.0, 256.0];
        let done = [10, 10, 10, 9, 7, 4, 2, 0, 0];
        let tasks = lengths
            .iter()
            .zip(done)
            .map(|(m, k)| Task {
                log2_minutes: m.log2(),
                successes: f64::from(k),
                runs: 10.0,
            })
            .collect::<Vec<_>>();
        let h = subject(&tasks);
        let h50 = h.h50.minutes.unwrap();
        assert!((20.0..50.0).contains(&h50), "{h50}");
        assert!(h.h80.minutes.unwrap() < h50 && h.h95.minutes.unwrap() < h.h80.minutes.unwrap());
        assert!(h.h50.low.unwrap() < h50 && h50 < h.h50.high.unwrap());
        assert!(!h.h50.extrapolated);
        // 1 | 2, 4 | 8, 16 | 32, 64 | 128, 256: nothing at 480 or more.
        assert_eq!(h.buckets.len(), 5);
    }

    #[test]
    fn every_scenario_s_own_estimate_is_the_config_s() {
        let estimates = minutes();
        let catalog = crate::control::scenarios_list(crate::control::ScenariosListRequest {
            seed: None,
            specs: Vec::new(),
        })
        .unwrap();
        let catalog = serde_json::to_value(catalog).unwrap();
        for scenario in catalog["scenarios"].as_array().unwrap() {
            let own = &scenario["characterization"]["human_horizon"];
            if let (Some(min), Some(max)) =
                (own["min_minutes"].as_f64(), own["max_minutes"].as_f64())
            {
                let id = scenario["scenario_id"].as_str().unwrap();
                let config = &estimates[id];
                assert_eq!((config.min, config.max), (min, max), "{id}");
            }
        }
        // Every estimate names a test the registry has, and is a range.
        let ids = crate::scenarios::ScenarioId::ALL
            .into_iter()
            .map(crate::scenarios::ScenarioId::as_str)
            .collect::<BTreeSet<_>>();
        for (id, m) in &estimates {
            assert!(ids.contains(id.as_str()), "{id} is no scenario");
            assert!(m.min > 0.0 && m.min <= m.max && !m.why.is_empty(), "{id}");
        }
    }
}
