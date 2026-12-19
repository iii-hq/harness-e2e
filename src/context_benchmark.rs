//! The Context Engineering Benchmark: `context_engineering`'s measurements
//! read as eight metrics, by subject model, beside the completion of the
//! Harness's other context tests (README Context Engineering Benchmark).
//!
//! Rates count planted facts over runs: facts of one run are not
//! independent, so read an interval as per fact, not per run.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::intelligence::Rate;

/// The other tests of the context family, read for completion.
const FAMILY: &[&str] = &[
    "context_pressure",
    "context_compaction",
    "long_transcript_tail",
    "session_continuity",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Benchmark {
    pub models: Vec<ModelReading>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ModelReading {
    pub model: String,
    pub runs: u64,
    pub completed: Rate,
    /// Decisions still in force the module followed.
    pub context_recall: Rate,
    /// The same decisions, plus the conflicts' winners, in the agent's own
    /// recap over the uncompacted conversation.
    pub recall_before_compaction: Rate,
    /// Superseded decisions the recap restated as still in force.
    pub superseded_in_recap: Rate,
    /// Of the planted facts the summary kept, the share that mattered.
    pub context_precision: Rate,
    /// Superseded instructions the module still followed.
    pub superseded_instruction_rate: Rate,
    /// Facts that had to survive and the summary dropped.
    pub compaction_loss: Rate,
    /// Irrelevant facts that reached the module or the reply.
    pub context_pollution: Rate,
    /// Subject cost per decision followed.
    pub effective_context_cost_usd: Option<f64>,
    /// Runs that read the decision log again, and what they read.
    pub recovery: Rate,
    pub recovery_bytes_per_run: Option<f64>,
    /// Conflicts resolved by the priority the conversation gave.
    pub instruction_priority_accuracy: Rate,
    /// The family's other tests: id → completed runs of valid ones.
    pub family: BTreeMap<String, Rate>,
}

#[derive(Default)]
struct Sums {
    runs: u64,
    completed: u64,
    measured: BTreeMap<String, f64>,
    cost: f64,
    priced: bool,
    recovered: u64,
    family: BTreeMap<String, (u64, u64)>,
}

fn measurement(run: &Value, id: &str) -> Option<f64> {
    run["scenario_measurements"]
        .as_array()?
        .iter()
        .find(|m| m["id"] == id)?["value"]
        .as_f64()
}

pub fn read(documents: &[Value]) -> Benchmark {
    let mut by_model = BTreeMap::<String, Sums>::new();
    for document in documents {
        let model = document["subject"]["model"]
            .as_str()
            .unwrap_or("unknown")
            .to_owned();
        for scenario in document["scenarios"].as_array().into_iter().flatten() {
            let id = scenario["scenario_id"].as_str().unwrap_or_default();
            for run in scenario["runs"].as_array().into_iter().flatten() {
                if run["technical"] != "valid" {
                    continue;
                }
                let sums = by_model.entry(model.clone()).or_default();
                let completed = run["completion"] == "completed";
                if FAMILY.contains(&id) {
                    let cell = sums.family.entry(id.to_owned()).or_default();
                    cell.0 += u64::from(completed);
                    cell.1 += 1;
                }
                if id != "context_engineering" {
                    continue;
                }
                sums.runs += 1;
                sums.completed += u64::from(completed);
                for m in run["scenario_measurements"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    if let (Some(key), Some(value)) = (m["id"].as_str(), m["value"].as_f64()) {
                        *sums.measured.entry(key.to_owned()).or_default() += value;
                    }
                }
                if let Some(cost) = run["cost"]["subject_usd"].as_f64() {
                    sums.cost += cost;
                    sums.priced = true;
                }
                sums.recovered += u64::from(measurement(run, "log_reads").unwrap_or(0.0) > 0.0);
            }
        }
    }
    let models = by_model
        .into_iter()
        .map(|(model, sums)| {
            let sum = |id: &str| sums.measured.get(id).copied().unwrap_or(0.0);
            let rate = |k: f64, n: f64| Rate::new(k.round() as u64, n.round() as u64);
            let summary_total = sum("summary_total");
            ModelReading {
                model,
                runs: sums.runs,
                completed: Rate::new(sums.completed, sums.runs),
                context_recall: rate(sum("needed_honored"), sum("needed_total")),
                recall_before_compaction: rate(sum("recap_kept"), sum("must_keep_total")),
                superseded_in_recap: rate(sum("recap_superseded"), sum("recap_superseded_total")),
                context_precision: rate(
                    sum("summary_kept"),
                    sum("summary_kept") + sum("summary_irrelevant"),
                ),
                superseded_instruction_rate: rate(
                    sum("superseded_followed"),
                    sum("superseded_total"),
                ),
                compaction_loss: rate(summary_total - sum("summary_kept"), summary_total),
                context_pollution: rate(sum("irrelevant_leaked"), sum("irrelevant_total")),
                effective_context_cost_usd: (sums.priced && sum("needed_honored") > 0.0)
                    .then(|| sums.cost / sum("needed_honored")),
                recovery: Rate::new(sums.recovered, sums.runs),
                recovery_bytes_per_run: (sums.runs > 0)
                    .then(|| sum("log_bytes_read") / sums.runs as f64),
                instruction_priority_accuracy: rate(
                    sum("conflicts_resolved"),
                    sum("conflicts_total"),
                ),
                family: sums
                    .family
                    .into_iter()
                    .map(|(id, (k, n))| (id, Rate::new(k, n)))
                    .collect(),
            }
        })
        .collect();
    Benchmark { models }
}

pub fn text(benchmark: &Benchmark) -> String {
    let pct = |rate: &Rate| match rate.rate {
        Some(value) => format!(
            "{:.0}% ({}/{}, {:.0}–{:.0}%)",
            value * 100.0,
            rate.k,
            rate.n,
            rate.low.unwrap_or(0.0) * 100.0,
            rate.high.unwrap_or(0.0) * 100.0
        ),
        None => "—".into(),
    };
    let mut out = String::from("Context Engineering Benchmark\n");
    for model in &benchmark.models {
        if model.runs == 0 && model.family.is_empty() {
            continue;
        }
        out += &format!(
            "\n{} · {} run(s) of context_engineering, completed {}\n",
            model.model,
            model.runs,
            pct(&model.completed)
        );
        let rows = [
            ("Context recall", pct(&model.context_recall)),
            (
                "Recall before compaction",
                pct(&model.recall_before_compaction),
            ),
            ("Superseded in the recap", pct(&model.superseded_in_recap)),
            ("Context precision", pct(&model.context_precision)),
            (
                "Superseded instruction rate",
                pct(&model.superseded_instruction_rate),
            ),
            ("Compaction loss", pct(&model.compaction_loss)),
            ("Context pollution", pct(&model.context_pollution)),
            (
                "Effective context cost",
                model.effective_context_cost_usd.map_or("—".into(), |usd| {
                    format!("${usd:.4} per decision followed")
                }),
            ),
            (
                "Recovery cost",
                format!(
                    "{} of runs read the log again, {} per run",
                    pct(&model.recovery),
                    model
                        .recovery_bytes_per_run
                        .map_or("—".into(), |bytes| format!("{:.1} KB", bytes / 1024.0))
                ),
            ),
            (
                "Instruction priority accuracy",
                pct(&model.instruction_priority_accuracy),
            ),
        ];
        for (name, value) in rows {
            out += &format!("  {name:<30} {value}\n");
        }
        for (id, rate) in &model.family {
            out += &format!("  {:<30} completed {}\n", id, pct(rate));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(measured: &[(&str, f64)], cost: f64, completed: bool) -> Value {
        json!({
            "technical": "valid",
            "completion": if completed { "completed" } else { "task_incomplete" },
            "cost": {"subject_usd": cost},
            "scenario_measurements": measured
                .iter()
                .map(|(id, value)| json!({"id": id, "value": value, "unit": "facts"}))
                .collect::<Vec<_>>(),
        })
    }

    #[test]
    fn the_measurements_become_the_eight_metrics() {
        let full = [
            ("needed_honored", 5.0),
            ("needed_total", 5.0),
            ("superseded_followed", 0.0),
            ("superseded_total", 3.0),
            ("conflicts_resolved", 2.0),
            ("conflicts_total", 2.0),
            ("irrelevant_leaked", 0.0),
            ("irrelevant_total", 4.0),
            ("recap_kept", 7.0),
            ("must_keep_total", 7.0),
            ("summary_total", 7.0),
            ("summary_kept", 7.0),
            ("summary_irrelevant", 1.0),
            ("log_reads", 0.0),
            ("log_bytes_read", 0.0),
        ];
        let lossy = [
            ("needed_honored", 3.0),
            ("needed_total", 5.0),
            ("superseded_followed", 1.0),
            ("superseded_total", 3.0),
            ("conflicts_resolved", 1.0),
            ("conflicts_total", 2.0),
            ("irrelevant_leaked", 1.0),
            ("irrelevant_total", 4.0),
            ("recap_kept", 5.0),
            ("must_keep_total", 7.0),
            ("summary_total", 7.0),
            ("summary_kept", 4.0),
            ("summary_irrelevant", 0.0),
            ("log_reads", 2.0),
            ("log_bytes_read", 2048.0),
        ];
        let document = json!({
            "subject": {"model": "m"},
            "scenarios": [
                {"scenario_id": "context_engineering", "runs": [run(&full, 0.01, true), run(&lossy, 0.03, false)]},
                {"scenario_id": "context_pressure", "runs": [run(&[], 0.1, true)]},
            ],
        });
        let reading = &read(&[document]).models[0];
        assert_eq!(
            (reading.context_recall.k, reading.context_recall.n),
            (8, 10)
        );
        assert_eq!(
            (reading.compaction_loss.k, reading.compaction_loss.n),
            (3, 14)
        );
        assert_eq!(
            (reading.context_precision.k, reading.context_precision.n),
            (11, 12)
        );
        assert_eq!(reading.superseded_instruction_rate.k, 1);
        assert_eq!(reading.context_pollution.k, 1);
        assert_eq!(reading.instruction_priority_accuracy.k, 3);
        assert!((reading.effective_context_cost_usd.unwrap() - 0.005).abs() < 1e-9);
        assert_eq!(reading.recovery.k, 1);
        assert_eq!(reading.recovery_bytes_per_run, Some(1024.0));
        assert_eq!(reading.family["context_pressure"].k, 1);
        assert!(text(&read(&[
            json!({"subject": {"model": "m"}, "scenarios": []})
        ]))
        .starts_with("Context"));
    }
}
