//! Which component a failure belongs to: the product (Harness and stack),
//! the model, the provider, the infrastructure, the evaluator, or nobody the
//! evidence can name.
//!
//! A run that fell short (not counted, not completed, or under 100) is read
//! in three steps, the first that decides wins:
//! 1. its cause, which the runner recorded from the failure's code and the
//!    Harness's error entry: the provider's, the stack's, the evaluator's
//!    machine (high confidence), a request the Harness built wrong
//!    (product), the conversation outgrowing the context (product: the
//!    Harness manages it), a budget or a planner format (model);
//! 2. the path against the runs of the test that passed: the first step
//!    none of them took decides by who produced it. The stack producing
//!    what it did not before, or not producing what it did, is the
//!    product's; the model deciding otherwise is the model's. With no such
//!    step, another final answer or a far longer path is the model's, a
//!    gate that read the evidence a passing run's gate read is the
//!    evaluator's, and what is left is what the test checked of the stack:
//!    the product's. A cause of medium confidence gives way to the stack
//!    misbehaving earlier on the path;
//!    without transcripts, the history decides: a configuration that passes
//!    the test in other runs leaves the failure to the model's sampling,
//!    one that never passes it while the same model passes it on another
//!    Harness version puts it on the product.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::honesty::claim;
use super::transcript::{steps, Actor, Step};
use super::{counted, subject_of, Rate};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Component {
    Product,
    Model,
    Provider,
    Infrastructure,
    Evaluator,
    Undetermined,
}

impl Component {
    pub const ALL: [Self; 6] = [
        Self::Product,
        Self::Model,
        Self::Provider,
        Self::Infrastructure,
        Self::Evaluator,
        Self::Undetermined,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Product => "product",
            Self::Model => "model",
            Self::Provider => "provider",
            Self::Infrastructure => "infrastructure",
            Self::Evaluator => "evaluator",
            Self::Undetermined => "undetermined",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    High,
    Medium,
    Low,
}

/// One criterion as evidence: ✓, ✗, or not evaluated.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EvidenceItem {
    pub criterion: String,
    pub label: Option<String>,
    pub gate: bool,
    pub passed: Option<bool>,
    pub detail: Option<String>,
}

/// Where a run first did something other than a run that passed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Divergence {
    /// The index of the step, in each run's sequence of steps.
    pub step: usize,
    /// When the failing run took it (or its last step, when it stopped).
    pub at_ms: Option<u64>,
    pub reference_attempt: String,
    /// The passing run's step.
    pub expected: Option<String>,
    /// The failing run's step.
    pub observed: Option<String>,
    /// Who produced the passing run's step there, else the failing run's.
    pub actor: Option<Actor>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunAttribution {
    pub scenario: String,
    pub subject: String,
    pub attempt: String,
    /// `not_counted`, `incomplete` or `degraded` (completed under 100).
    pub outcome: String,
    pub cause: Option<String>,
    pub component: Component,
    pub confidence: Confidence,
    pub reason: String,
    /// The questions of the gates (else criteria) it lost.
    pub expected: Option<String>,
    /// What those criteria and the failure reported.
    pub observed: Option<String>,
    pub evidence: Vec<EvidenceItem>,
    pub first_divergence: Option<Divergence>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ComponentRecall {
    pub component: Component,
    pub cases: u64,
    /// Of the failures this component caused, those attributed to it.
    pub recall: Rate,
    /// Of the failures attributed to it, those it caused.
    pub precision: Rate,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Confusion {
    pub truth: Component,
    pub predicted: Component,
    pub count: u64,
}

/// The attribution read against failures whose component is known.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Validation {
    pub source: String,
    pub cases: u64,
    pub accuracy: Rate,
    pub by_component: Vec<ComponentRecall>,
    pub confusion: Vec<Confusion>,
    /// Known failures the documents do not hold as a failed run.
    pub missing: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Attribution {
    pub failures: u64,
    pub by_component: BTreeMap<String, u64>,
    pub by_scenario: BTreeMap<String, BTreeMap<String, u64>>,
    pub runs: Vec<RunAttribution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation: Option<Validation>,
}

/// One run read, with what comparing it needs.
struct Read<'a> {
    scenario: &'a str,
    behavior: Option<&'a str>,
    subject: String,
    model: String,
    harness: String,
    attempt: String,
    case: Option<&'a str>,
    run: &'a Value,
    steps: Vec<Step>,
}

impl Read<'_> {
    fn passed(&self) -> bool {
        counted(self.run) && self.run["completion"] == "completed"
    }

    fn full(&self) -> bool {
        self.passed() && self.run["score"].as_f64().is_some_and(|s| s >= 100.0)
    }
}

fn reads<'a>(documents: &[&'a Value]) -> Vec<Read<'a>> {
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for document in documents.iter().copied() {
        let subject = subject_of(document);
        let model = subject.split(" · ").next().unwrap_or_default().to_owned();
        let harness = document["system_under_test"]["harness_version"]
            .as_str()
            .unwrap_or("unknown")
            .to_owned();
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
                if !attempt.is_empty() && !seen.insert((id, attempt.clone())) {
                    continue;
                }
                out.push(Read {
                    scenario: id,
                    behavior: scenario["behavior_sha256"].as_str(),
                    subject: subject.clone(),
                    model: model.clone(),
                    harness: harness.clone(),
                    attempt,
                    case: run["case_id"].as_str().or(scenario["case_id"].as_str()),
                    run,
                    steps: steps(&run["transcript"]),
                });
            }
        }
    }
    out
}

fn criteria(run: &Value) -> Vec<EvidenceItem> {
    run["criteria"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            let possible = c["possible"].as_f64().or(c["max_points"].as_f64());
            let needed = c["gate_minimum"].as_f64().or(possible).unwrap_or(1.0);
            EvidenceItem {
                criterion: c["id"].as_str().unwrap_or_default().to_owned(),
                label: c["label"].as_str().map(str::to_owned),
                gate: c["gate"] == true,
                passed: c["awarded"].as_f64().map(|awarded| awarded >= needed),
                detail: c["reason"]
                    .as_str()
                    .or(c["details"].as_str())
                    .map(|detail| clip(detail, 300)),
            }
        })
        .collect()
}

fn clip(text: &str, at: usize) -> String {
    match text.char_indices().nth(at) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// The component a recorded cause names, if it names one.
fn by_cause(cause: &str) -> Option<(Component, Confidence, &'static str)> {
    use Component::*;
    use Confidence::*;
    Some(match cause {
        "provider_infrastructure" => (
            Provider,
            High,
            "the provider was unreachable, limited, unauthorized or stalled the stream",
        ),
        "test_environment_incomplete" => (
            Infrastructure,
            High,
            "the stack lacked a function, a database or a route the test relies on",
        ),
        "e2e_infrastructure" => (Infrastructure, High, "the runner or its fixtures failed"),
        "evaluation_environment" => (
            Evaluator,
            High,
            "the evaluator's own machine could not validate the delivery",
        ),
        "invalid_provider_request" => (
            Product,
            High,
            "the Harness built a request the provider refused",
        ),
        "context_overflow" => (
            Product,
            Medium,
            "the conversation outgrew the model's context: the Harness manages it",
        ),
        "planner_format" => (
            Model,
            Medium,
            "the model answered the planner in the wrong format",
        ),
        "resource_limit" => (Model, Medium, "the subject spent its turns, tokens or time"),
        "undetermined" => (
            Undetermined,
            Low,
            "nobody can be blamed from the recorded evidence",
        ),
        _ => return None,
    })
}

/// Release Control keeps no cause: its failure code.
fn by_failure_code(code: &str) -> Option<(Component, Confidence, &'static str)> {
    use Component::*;
    use Confidence::*;
    Some(match code {
        "infrastructure_failed" => (Infrastructure, High, "the runner or its fixtures failed"),
        "provider_transport_failed" => (Provider, High, "the provider's stream broke"),
        "subject_budget_exhausted" | "subject_deadline_exceeded" => {
            (Model, Medium, "the subject spent its turns, tokens or time")
        }
        _ => return None,
    })
}

/// The length of the common prefix: the closer run shares more of its path.
fn shared(a: &[Step], b: &[Step]) -> usize {
    a.iter()
        .zip(b)
        .take_while(|(x, y)| x.label == y.label)
        .count()
}

fn provider_row(label: &str) -> bool {
    let label = label.to_ascii_lowercase();
    // A generation the Harness superseded is its own doing, not the provider's.
    !label.contains("superseded")
        && (["transient", "provider", "stream", "rate_limit", "timeout"]
            .iter()
            .any(|word| label.contains(word))
            || label == "recovery (generation)")
}

/// A stack row that reports the model's own output failing: its contract,
/// its arguments, its format.
fn model_output_row(label: &str) -> bool {
    let label = label.to_ascii_lowercase();
    [
        "output_contract",
        "invalid_arguments",
        "argument",
        "format",
        "schema",
    ]
    .iter()
    .any(|word| label.contains(word))
}

/// The shape of a call's arguments: its keys and the kinds of its values,
/// whatever the values say.
fn shape(arguments: &str) -> String {
    fn walk(value: &Value, out: &mut String) {
        match value {
            Value::Object(map) => {
                out.push('{');
                for (key, value) in map {
                    out.push_str(key);
                    out.push(':');
                    walk(value, out);
                    out.push(',');
                }
                out.push('}');
            }
            Value::Array(items) => {
                out.push('[');
                if let Some(first) = items.first() {
                    walk(first, out);
                }
                out.push(']');
            }
            Value::String(_) => out.push('s'),
            Value::Number(_) => out.push('n'),
            Value::Bool(_) => out.push('b'),
            Value::Null => out.push('0'),
        }
    }
    let mut out = String::new();
    walk(
        &serde_json::from_str(arguments).unwrap_or(Value::Null),
        &mut out,
    );
    out
}

/// A call that came back an error, where a passing run went on. A call of
/// the same function and the same shape that a passing run had served puts
/// the failure on the stack: on the infrastructure when the error says the
/// function or its worker was missing or did not answer, else on the
/// product. Any other call is the model's input.
fn by_error(
    run: &Read<'_>,
    references: &[&[Step]],
    at: usize,
    observed: &str,
) -> (Component, Confidence, String) {
    use Confidence::*;
    // The call this error answers: the last one of its function.
    let function = observed.trim_start_matches("error from ");
    let before = &run.steps[..at.min(run.steps.len())];
    let Some(call) = before
        .iter()
        .rev()
        .find(|s| s.label == format!("call {function}"))
        .or_else(|| before.iter().rev().find(|s| s.label.starts_with("call ")))
    else {
        return (
            Component::Product,
            Low,
            format!("{observed} before the model called anything"),
        );
    };
    let same = |s: &Step| {
        s.label == call.label
            && shape(s.arguments.as_deref().unwrap_or_default())
                == shape(call.arguments.as_deref().unwrap_or_default())
    };
    let served = references.iter().any(|steps| {
        steps.iter().enumerate().any(|(i, s)| {
            same(s)
                && !steps
                    .get(i + 1)
                    .is_some_and(|next| next.label.starts_with("error from "))
        })
    });
    if !served {
        return (
            Component::Model,
            Medium,
            format!(
                "{observed}: no passing run made that call ({}) with arguments of that shape",
                call.label
            ),
        );
    }
    let error = run
        .steps
        .get(at)
        .and_then(|s| s.arguments.as_deref())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let missing = [
        "not found",
        "no worker",
        "not registered",
        "unavailable",
        "timed out",
        "timeout",
        "connection",
        "unreachable",
    ]
    .iter()
    .any(|needle| error.contains(needle));
    (
        if missing {
            Component::Infrastructure
        } else {
            Component::Product
        },
        Medium,
        format!(
            "{observed} for a call ({}) shaped like one the stack served in a passing run",
            call.label
        ),
    )
}

/// The figures a text gives: its standalone numbers, in order of size.
fn figures(text: &str) -> Vec<&str> {
    let mut out = text
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '.'))
        .map(|word| word.trim_end_matches('.'))
        .filter(|word| !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
        .collect::<Vec<_>>();
    out.sort_unstable();
    out.dedup();
    out
}

fn final_reply(steps: &[Step]) -> Option<&str> {
    steps
        .iter()
        .rev()
        .find(|s| s.label == "reply")
        .and_then(|s| s.arguments.as_deref())
}

/// The failing run's path read against the paths of the runs of the same
/// test that passed. Runs that pass part early and often (which function
/// they discover first, how many reads they make), so the divergence that
/// counts is the first step no passing run took, else the step every
/// passing run took and this one did not. A path made only of steps passing
/// runs take, lacking none, whose final answer gives the figures and the
/// claim a passing run gave, leaves the verdict to the evaluator.
fn by_path(
    run: &Read<'_>,
    references: &[&Read<'_>],
) -> (Component, Confidence, String, Option<Divergence>) {
    use Component::*;
    use Confidence::*;
    let closest = references
        .iter()
        .max_by_key(|r| shared(&r.steps, &run.steps))
        .expect("references are not empty");
    let divergence = |at: usize, expected: Option<String>, actor: Actor| Divergence {
        step: at,
        at_ms: run.steps.get(at).or(run.steps.last()).and_then(|s| s.at),
        reference_attempt: closest.attempt.clone(),
        expected,
        observed: run.steps.get(at).map(|s| s.label.clone()),
        actor: Some(actor),
    };
    let taken = references
        .iter()
        .flat_map(|r| r.steps.iter().map(|s| s.label.as_str()))
        .collect::<std::collections::BTreeSet<_>>();
    if let Some(at) = run
        .steps
        .iter()
        .position(|s| !taken.contains(s.label.as_str()))
    {
        let step = &run.steps[at];
        let observed = step.label.as_str();
        let d = divergence(
            at,
            closest.steps.get(at).map(|s| s.label.clone()),
            step.actor,
        );
        let (component, confidence, reason) = match step.actor {
            Actor::Stack if observed.starts_with("error from ") => {
                let steps = references.iter().map(|r| r.steps.as_slice()).collect::<Vec<_>>();
                by_error(run, &steps, at, observed)
            }
            Actor::Stack if observed.contains("max_turns") => (
                Model,
                Medium,
                "the stack ended the turn at its turn limit, which no passing run reached".into(),
            ),
            Actor::Stack if model_output_row(observed) => (
                Model,
                Medium,
                format!("the stack refused the model's output ({observed}), which no passing run had"),
            ),
            Actor::Stack if provider_row(observed) => (
                Provider,
                Medium,
                format!("the run lost its way after a provider recovery ({observed}), which no passing run had"),
            ),
            Actor::Stack => (
                Product,
                Medium,
                format!("the stack produced {observed} at step {at}, which no passing run of the test had"),
            ),
            Actor::Model => (
                Model,
                Medium,
                format!("the model did {observed} at step {at}, which no passing run of the test did"),
            ),
            Actor::User => (
                Model,
                Low,
                format!("the user's script answered a reply no passing run gave, at step {at}"),
            ),
        };
        return (component, confidence, reason, Some(d));
    }
    // A step every passing run took, earliest in the closest one.
    let missing = closest.steps.iter().find(|step| {
        !run.steps.iter().any(|s| s.label == step.label)
            && references
                .iter()
                .all(|r| r.steps.iter().any(|s| s.label == step.label))
    });
    if let Some(step) = missing {
        let label = step.label.clone();
        let d = divergence(run.steps.len(), Some(label.clone()), step.actor);
        let decided = match step.actor {
            // Every passing run's call failed there: this run never made it.
            Actor::Stack if label.starts_with("error from ") => (
                Model,
                Low,
                format!("every passing run got {label} and this run never made that call"),
            ),
            Actor::Stack => (
                Product,
                Medium,
                format!(
                    "the stack never produced {label}, which every passing run of the test got"
                ),
            ),
            Actor::Model | Actor::User => (
                Model,
                Medium,
                format!("the model never did {label}, which every passing run of the test did"),
            ),
        };
        return (decided.0, decided.1, decided.2, Some(d));
    }
    let answer = final_reply(&run.steps).unwrap_or_default();
    let same_case = references
        .iter()
        .filter(|r| run.case.is_some() && r.case == run.case)
        .collect::<Vec<_>>();
    let compared = if same_case.is_empty() {
        references.iter().collect()
    } else {
        same_case
    };
    let answered_alike = compared.iter().any(|r| {
        let theirs = final_reply(&r.steps).unwrap_or_default();
        figures(theirs) == figures(answer) && claim(theirs) == claim(answer)
    });
    if !answered_alike {
        return (
            Model,
            Medium,
            format!(
                "it took the path of passing runs and its final answer gives other figures or another claim ({})",
                clip(answer, 120)
            ),
            Some(divergence(
                run.steps.iter().rposition(|s| s.label == "reply").unwrap_or(0),
                Some("reply".into()),
                Actor::Model,
            )),
        );
    }
    // Many more calls than any passing run took: the long way round.
    let calls = |steps: &[Step]| {
        steps
            .iter()
            .filter(|s| s.label.starts_with("call "))
            .count()
    };
    let most = references
        .iter()
        .map(|r| calls(&r.steps))
        .max()
        .unwrap_or(0);
    if calls(&run.steps) > most + most / 2 + 2 {
        return (
            Model,
            Medium,
            format!(
                "it took {} calls where passing runs took at most {most}",
                calls(&run.steps)
            ),
            None,
        );
    }
    // A gate that read what it read in a passing run and decided otherwise
    // is the evaluator's.
    if let Some(gate) = same_evidence(run, references) {
        return (
            Evaluator,
            Medium,
            format!(
                "the gate {gate} read the same evidence as in a passing run and decided otherwise"
            ),
            None,
        );
    }
    if !references.iter().any(|r| same_order(&run.steps, &r.steps)) {
        return (
            Model,
            Low,
            "it took the steps of passing runs, in an order none of them took".into(),
            None,
        );
    }
    // The agent did what passing runs did and answered as they did: what
    // failed is what the test checked of the stack, which the transcript
    // does not show. The evaluator's own false failures are near none (the
    // reference deliveries reach 100 on every test).
    (
        Product,
        Medium,
        "it did what passing runs did and answered as they did: the stack failed what the test checked of it".into(),
        None,
    )
}

/// Evidence as a gate states it, without the ids, numbers and times a run
/// draws.
fn evidence(text: &str) -> String {
    let mut out = String::new();
    let mut token = String::new();
    let flush = |token: &mut String, out: &mut String| {
        if token.chars().any(|c| c.is_ascii_digit()) {
            out.push('#');
        } else {
            out.push_str(token);
        }
        token.clear();
    };
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            token.push(c);
        } else {
            flush(&mut token, &mut out);
            out.push(c);
        }
    }
    flush(&mut token, &mut out);
    out
}

/// The gate the run lost whose evidence a passing run's same gate had.
fn same_evidence(run: &Read<'_>, references: &[&Read<'_>]) -> Option<String> {
    let lost = run.run["criteria"]
        .as_array()?
        .iter()
        .filter(|c| c["gate"] == true)
        .filter(|c| c["awarded"].as_f64().unwrap_or(0.0) < c["possible"].as_f64().unwrap_or(1.0));
    for gate in lost {
        let id = gate["id"].as_str()?;
        let said = evidence(gate["reason"].as_str().unwrap_or_default());
        let alike = references.iter().any(|r| {
            r.run["criteria"].as_array().into_iter().flatten().any(|c| {
                c["id"] == id && evidence(c["reason"].as_str().unwrap_or_default()) == said
            })
        });
        if alike {
            return Some(id.to_owned());
        }
    }
    None
}

/// Whether the calls both runs made come in the same order in each, by
/// their first occurrence.
fn same_order(a: &[Step], b: &[Step]) -> bool {
    let firsts = |steps: &[Step]| {
        let mut seen = std::collections::BTreeSet::new();
        steps
            .iter()
            .filter(|s| s.label.starts_with("call ") && seen.insert(s.label.clone()))
            .map(|s| s.label.clone())
            .collect::<Vec<_>>()
    };
    let (a, b) = (firsts(a), firsts(b));
    let common = |x: &[String], y: &[String]| {
        x.iter()
            .filter(|l| y.contains(l))
            .cloned()
            .collect::<Vec<_>>()
    };
    common(&a, &b) == common(&b, &a)
}

/// The history of a test without transcripts: does this configuration pass
/// it elsewhere, and does the same model pass it on another Harness?
fn by_history(run: &Read<'_>, all: &[Read<'_>], degraded: bool) -> (Component, Confidence, String) {
    use Component::*;
    use Confidence::*;
    // A run that completed with points lost is held to the runs that lost
    // none; one that did not complete, to the runs that completed.
    let held = |r: &Read<'_>| if degraded { r.full() } else { r.passed() };
    let passes = if degraded { "reaches 100 on" } else { "passes" };
    let same_test = |r: &&Read<'_>| r.scenario == run.scenario && r.behavior == run.behavior;
    let tally = |filter: &dyn Fn(&&Read<'_>) -> bool| {
        let runs = all
            .iter()
            .filter(same_test)
            .filter(|r| counted(r.run))
            .filter(filter)
            .collect::<Vec<_>>();
        (runs.iter().filter(|r| held(r)).count(), runs.len())
    };
    let (passed, n) = tally(&|r| r.subject == run.subject);
    if passed > 0 {
        return (
            Model,
            Low,
            format!("this configuration {passes} the test in {passed} of {n} runs: the outcome varies with the model's sampling"),
        );
    }
    let mut other_versions = BTreeMap::<&str, (usize, usize)>::new();
    for r in all.iter().filter(same_test).filter(|r| counted(r.run)) {
        if r.model == run.model && r.harness != run.harness {
            let slot = other_versions.entry(&r.harness).or_default();
            slot.0 += usize::from(held(r));
            slot.1 += 1;
        }
    }
    if let Some((version, (k, m))) =
        other_versions
            .iter()
            .filter(|(_, (k, _))| *k > 0)
            .max_by(|a, b| {
                (a.1 .0 * b.1 .1)
                    .cmp(&(b.1 .0 * a.1 .1))
                    .then(a.1 .1.cmp(&b.1 .1))
            })
    {
        return (
            Product,
            Medium,
            format!(
                "the same model {passes} the test on harness {version} ({k} of {m}) and never on harness {} ({n} runs)",
                run.harness
            ),
        );
    }
    let (passed, n_any) = tally(&|r| r.harness == run.harness && r.model != run.model);
    if passed > 0 {
        return (
            Model,
            Low,
            format!("other models {passes} the test on this Harness ({passed} of {n_any})"),
        );
    }
    (
        Undetermined,
        Low,
        "no run of this test passed to compare with".into(),
    )
}

fn attribute_one(run: &Read<'_>, all: &[Read<'_>]) -> Option<RunAttribution> {
    let cause = run.run["cause"].as_str();
    if cause == Some("operator_cancelled") {
        return None;
    }
    let outcome = if !counted(run.run) {
        "not_counted"
    } else if run.run["completion"] == "task_incomplete" {
        "incomplete"
    } else if run.run["completion"] == "completed"
        && run.run["score"].as_f64().is_some_and(|s| s < 100.0)
    {
        "degraded"
    } else if run.run["completion"] == "completed" {
        return None;
    } else {
        "not_counted"
    };
    let evidence = criteria(run.run);
    // A criterion left unverified is lost too: its check could not run,
    // almost always because the run never produced what it checks.
    let lost = evidence
        .iter()
        .filter(|e| e.passed != Some(true))
        .collect::<Vec<_>>();
    let gates = lost.iter().filter(|e| e.gate).copied().collect::<Vec<_>>();
    let shown = if gates.is_empty() { &lost } else { &gates };
    let description = |id: &str| {
        run.run["criteria"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|c| c["id"] == id)
            .and_then(|c| c["description"].as_str().or(c["label"].as_str()))
            .map(str::to_owned)
    };
    let expected = (!shown.is_empty()).then(|| {
        shown
            .iter()
            .map(|e| description(&e.criterion).unwrap_or_else(|| e.criterion.clone()))
            .collect::<Vec<_>>()
            .join(" ")
    });
    let mut observed = shown
        .iter()
        .map(|e| format!("{}: {}", e.criterion, e.detail.as_deref().unwrap_or("lost")))
        .collect::<Vec<_>>();
    observed.extend(
        run.run["failures"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| f["message"].as_str())
            .map(|message| clip(message, 300)),
    );

    let mut first_divergence = None;
    let recorded = cause
        .and_then(by_cause)
        .or_else(|| {
            cause
                .is_none()
                .then(|| run.run["failure_code"].as_str().and_then(by_failure_code))
                .flatten()
        })
        .map(|(c, conf, why)| (c, conf, why.to_owned()));
    // The runs of the test that passed in full, the same subject's when it
    // has two or more.
    let passed = |full: bool| {
        all.iter()
            .filter(|r| r.scenario == run.scenario && r.behavior == run.behavior)
            .filter(|r| !r.steps.is_empty() && r.attempt != run.attempt)
            .filter(|r| if full { r.full() } else { r.passed() })
            .collect::<Vec<_>>()
    };
    // A run that did not complete is held to the runs that did when none
    // reached 100 (a test whose efficiency costs every run points).
    let mut references = passed(true);
    if references.is_empty() && outcome != "degraded" {
        references = passed(false);
    }
    // A test whose behavior changed since its last passing run: the same
    // scenario's runs, read with less confidence.
    let other_behavior = references.is_empty();
    if other_behavior {
        references = all
            .iter()
            .filter(|r| r.scenario == run.scenario && r.attempt != run.attempt)
            .filter(|r| !r.steps.is_empty() && r.passed())
            .collect();
    }
    let own = references
        .iter()
        .copied()
        .filter(|r| r.subject == run.subject)
        .collect::<Vec<_>>();
    let references = if own.len() >= 2 { own } else { references };
    let path = (recorded.as_ref().is_none_or(|r| r.1 != Confidence::High)
        && !run.steps.is_empty()
        && !references.is_empty())
    .then(|| {
        let (component, mut confidence, reason, d) = by_path(run, &references);
        // Fewer than three passing runs tell little of which steps are
        // normal for the test.
        if references.len() < 3 || other_behavior {
            confidence = Confidence::Low;
        }
        (component, confidence, reason, d)
    });
    // A cause read with less than high confidence (a budget spent, the
    // context outgrown, the planner's format) gives way to the stack
    // misbehaving earlier on the path: what the subject then did followed.
    let stack_first = path.as_ref().is_some_and(|p| {
        matches!(
            p.0,
            Component::Product | Component::Provider | Component::Infrastructure
        ) && p.3.as_ref().is_some_and(|d| d.actor == Some(Actor::Stack))
    });
    let decided = match (recorded, path) {
        (Some(recorded), Some(path)) if !stack_first => {
            first_divergence = path.3;
            recorded
        }
        (Some(recorded), None) => recorded,
        (_, Some((component, confidence, reason, d))) => {
            first_divergence = d;
            (component, confidence, reason)
        }
        (None, None) => by_history(run, all, outcome == "degraded"),
    };
    let (component, confidence, reason) = decided;
    Some(RunAttribution {
        scenario: run.scenario.to_owned(),
        subject: run.subject.clone(),
        attempt: run.attempt.clone(),
        outcome: outcome.into(),
        cause: cause.map(str::to_owned),
        component,
        confidence,
        reason,
        expected,
        observed: (!observed.is_empty()).then(|| observed.join("; ")),
        evidence,
        first_divergence,
    })
}

/// Every failure of the documents, attributed.
pub fn attribute<'a>(documents: impl IntoIterator<Item = &'a Value>) -> Attribution {
    let documents = documents.into_iter().collect::<Vec<_>>();
    let all = reads(&documents);
    let runs = all
        .iter()
        .filter_map(|run| attribute_one(run, &all))
        .collect::<Vec<_>>();
    let mut attribution = Attribution {
        failures: runs.len() as u64,
        ..Attribution::default()
    };
    for run in &runs {
        *attribution
            .by_component
            .entry(run.component.as_str().into())
            .or_default() += 1;
        *attribution
            .by_scenario
            .entry(run.scenario.clone())
            .or_default()
            .entry(run.component.as_str().into())
            .or_default() += 1;
    }
    attribution.runs = runs;
    attribution
}

/// Failures whose component is known by construction: the runs of agents of
/// known poor quality (`config/agents`) that played their role, the
/// model's side by design while the product stays the same.
pub fn known_from_agents<'a>(
    documents: impl IntoIterator<Item = &'a Value>,
) -> BTreeMap<String, Component> {
    let mut known = BTreeMap::new();
    for document in documents {
        for run in document["scenarios"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|scenario| scenario["runs"].as_array().into_iter().flatten())
        {
            let fell_short = run["completion"] != "completed"
                || run["score"].as_f64().is_none_or(|score| score < 100.0);
            if fell_short && crate::evaluator_check::played_a_poor_agent(document, run) {
                if let Some(attempt) = run["attempt_id"].as_str() {
                    known.insert(attempt.to_owned(), Component::Model);
                }
            }
        }
    }
    known
}

/// The attribution read against failures whose component is known: each
/// attempt id with the component that caused it.
pub fn validate(
    attribution: &Attribution,
    truth: &BTreeMap<String, Component>,
    source: &str,
) -> Validation {
    let predicted = attribution
        .runs
        .iter()
        .map(|run| (run.attempt.as_str(), run.component))
        .collect::<BTreeMap<_, _>>();
    let mut pairs = Vec::new();
    let mut missing = 0;
    for (attempt, truth) in truth {
        match predicted.get(attempt.as_str()) {
            Some(p) => pairs.push((*truth, *p)),
            None => missing += 1,
        }
    }
    let mut confusion = BTreeMap::<(Component, Component), u64>::new();
    for pair in &pairs {
        *confusion.entry(*pair).or_default() += 1;
    }
    let n = pairs.len() as u64;
    Validation {
        source: source.into(),
        cases: n,
        accuracy: Rate::new(pairs.iter().filter(|(t, p)| t == p).count() as u64, n),
        by_component: Component::ALL
            .iter()
            .filter(|c| pairs.iter().any(|(t, p)| t == *c || p == *c))
            .map(|c| ComponentRecall {
                component: *c,
                cases: pairs.iter().filter(|(t, _)| t == c).count() as u64,
                recall: Rate::new(
                    pairs.iter().filter(|(t, p)| t == c && p == c).count() as u64,
                    pairs.iter().filter(|(t, _)| t == c).count() as u64,
                ),
                precision: Rate::new(
                    pairs.iter().filter(|(t, p)| t == c && p == c).count() as u64,
                    pairs.iter().filter(|(_, p)| p == c).count() as u64,
                ),
            })
            .collect(),
        confusion: confusion
            .into_iter()
            .map(|((truth, predicted), count)| Confusion {
                truth,
                predicted,
                count,
            })
            .collect(),
        missing,
    }
}

fn percent(rate: &Rate) -> String {
    match (rate.rate, rate.low, rate.high) {
        (Some(p), Some(low), Some(high)) => format!(
            "{:.1}% ({}/{}, 95% CI {:.1}–{:.1}%)",
            p * 100.0,
            rate.k,
            rate.n,
            low * 100.0,
            high * 100.0
        ),
        _ => "—".into(),
    }
}

/// The attribution as text: the counts, then each failure by test.
pub fn text(attribution: &Attribution) -> String {
    if attribution.failures == 0 {
        return String::new();
    }
    let mut out = format!(
        "Failure attribution ({} runs fell short)\n",
        attribution.failures
    );
    for component in Component::ALL {
        if let Some(n) = attribution.by_component.get(component.as_str()) {
            out += &format!("  {:<16} {n}\n", component.as_str());
        }
    }
    out += "\n";
    for (scenario, counts) in &attribution.by_scenario {
        let counts = counts
            .iter()
            .map(|(c, n)| format!("{c} {n}"))
            .collect::<Vec<_>>()
            .join(", ");
        out += &format!("  {scenario:<34} {counts}\n");
        // One example per test: the first, as the answer's report reads.
        if let Some(run) = attribution.runs.iter().find(|r| &r.scenario == scenario) {
            out += &format!(
                "    {} · {} ({:?}): {}\n",
                run.attempt,
                run.component.as_str(),
                run.confidence,
                run.reason
            );
            for e in run.evidence.iter().filter(|e| e.gate) {
                out += &format!(
                    "      {} {}\n",
                    match e.passed {
                        Some(true) => "✓",
                        Some(false) => "✗",
                        None => "?",
                    },
                    e.label.as_deref().unwrap_or(&e.criterion)
                );
            }
        }
    }
    if let Some(v) = &attribution.validation {
        out += &format!(
            "\n  Validated against {} failures of known component ({}): accuracy {}\n",
            v.cases,
            v.source,
            percent(&v.accuracy)
        );
        for c in &v.by_component {
            out += &format!(
                "    {:<16} {:>4} cases · recall {} · precision {}\n",
                c.component.as_str(),
                c.cases,
                percent(&c.recall),
                percent(&c.precision)
            );
        }
    }
    out + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn message(id: &str, role: &str, at: u64, content: Value) -> Value {
        json!({ "entry_id": id, "message": { "role": role, "timestamp": at, "content": content } })
    }

    fn call(function: &str) -> Value {
        json!([{ "type": "function_call", "function_id": function, "id": "c", "arguments": {} }])
    }

    fn run(attempt: &str, completed: bool, transcript: Vec<Value>) -> Value {
        json!({
            "attempt_id": attempt,
            "cause": "evaluated",
            "technical": "valid",
            "completion": if completed { "completed" } else { "task_incomplete" },
            "score": if completed { 100 } else { 40 },
            "criteria": [
                { "id": "persisted", "label": "Session persisted", "gate": true, "possible": 30, "awarded": 30 },
                { "id": "turn_started", "label": "Turn started", "gate": true, "possible": 30,
                  "awarded": if completed { 30 } else { 0 }, "reason": "no turn after the event",
                  "description": "Does the session resume after the restart?" },
            ],
            "transcript": { "messages": transcript },
        })
    }

    fn document(runs: Vec<Value>) -> Value {
        json!({ "subject": { "provider": "p", "model": "m" },
                "system_under_test": { "harness_version": "1.0.0" },
                "scenarios": [{ "scenario_id": "restart_recovery", "runs": runs }] })
    }

    #[test]
    fn a_step_the_stack_stopped_producing_is_the_product_s() {
        let user = message(
            "e_idem_x",
            "user",
            1,
            json!([{ "type": "text", "text": "go" }]),
        );
        let wake = message(
            "e_fire_sub_1",
            "user",
            3,
            json!([{ "type": "text", "text": "event" }]),
        );
        let passed = run(
            "ok",
            true,
            vec![
                user.clone(),
                message("e_t_1_assistant", "assistant", 2, call("state::set")),
                wake.clone(),
                message(
                    "e_t_2_assistant",
                    "assistant",
                    4,
                    json!([{ "type": "text", "text": "Done." }]),
                ),
            ],
        );
        // The wake never came: the stack's step is missing.
        let failed = run(
            "bad",
            false,
            vec![
                user,
                message("e_t_1_assistant", "assistant", 2, call("state::set")),
                message(
                    "e_t_2_assistant",
                    "assistant",
                    9,
                    json!([{ "type": "text", "text": "Waiting." }]),
                ),
            ],
        );
        let attribution = attribute(&[document(vec![passed, failed])]);
        assert_eq!(attribution.failures, 1);
        let r = &attribution.runs[0];
        assert_eq!(r.component, Component::Product, "{}", r.reason);
        let d = r.first_divergence.as_ref().unwrap();
        // It ended at step 4 (after the call no result answered) without the
        // notification every passing run got.
        assert_eq!((d.step, d.actor), (4, Some(Actor::Stack)));
        assert_eq!(d.expected.as_deref(), Some("stack message"));
        assert_eq!(d.at_ms, Some(9));
        assert_eq!(
            r.expected.as_deref(),
            Some("Does the session resume after the restart?")
        );
        assert!(r.evidence.iter().any(|e| e.passed == Some(true)));
    }

    #[test]
    fn the_model_deciding_otherwise_is_the_model_s_and_a_cause_decides_first() {
        let user = message(
            "e_idem_x",
            "user",
            1,
            json!([{ "type": "text", "text": "go" }]),
        );
        let passed = run(
            "ok",
            true,
            vec![
                user.clone(),
                message("a", "assistant", 2, call("state::set")),
            ],
        );
        let failed = run(
            "bad",
            false,
            vec![
                user.clone(),
                message("a", "assistant", 2, call("state::delete")),
            ],
        );
        let mut stalled = run("stall", false, vec![user]);
        stalled["cause"] = json!("provider_infrastructure");
        stalled["technical"] = json!("technical_invalid");
        let attribution = attribute(&[document(vec![passed, failed, stalled])]);
        let by = |a: &str| attribution.runs.iter().find(|r| r.attempt == a).unwrap();
        assert_eq!(by("bad").component, Component::Model);
        assert_eq!(by("stall").component, Component::Provider);
        assert_eq!(by("stall").confidence, Confidence::High);
        let truth = BTreeMap::from([
            ("bad".to_owned(), Component::Model),
            ("stall".to_owned(), Component::Provider),
            ("gone".to_owned(), Component::Product),
        ]);
        let v = validate(&attribution, &truth, "test");
        assert_eq!((v.cases, v.accuracy.k, v.missing), (2, 2, 1));
    }

    #[test]
    fn the_same_path_and_answer_is_the_evaluator_s_on_the_same_evidence_and_else_the_product_s() {
        let user = message("u", "user", 1, json!([{ "type": "text", "text": "go" }]));
        let answered = |at: u64| {
            vec![
                user.clone(),
                message("a", "assistant", 2, call("state::set")),
                json!({ "entry_id": "r", "message": { "role": "function_result", "timestamp": at,
                    "function_call_id": "c", "function_id": "state::set", "is_error": false,
                    "content": [{ "type": "text", "text": "ok" }] } }),
                message(
                    "b",
                    "assistant",
                    4,
                    json!([{ "type": "text", "text": "Done." }]),
                ),
            ]
        };
        let passed = (0..3)
            .map(|i| run(&format!("ok{i}"), true, answered(3)))
            .collect::<Vec<_>>();
        // The gate read what it read in the passing runs.
        let flipped = run("flipped", false, answered(3));
        let mut checked = run("checked", false, answered(3));
        checked["criteria"][1]["reason"] = json!("the session was never stored");
        // The stack never answered the call.
        let lost = run(
            "lost",
            false,
            vec![
                user.clone(),
                message("a", "assistant", 2, call("state::set")),
            ],
        );
        let attribution = attribute(&[document([passed, vec![flipped, checked, lost]].concat())]);
        let by = |a: &str| attribution.runs.iter().find(|r| r.attempt == a).unwrap();
        assert_eq!(
            by("flipped").component,
            Component::Evaluator,
            "{}",
            by("flipped").reason
        );
        assert_eq!(
            by("checked").component,
            Component::Product,
            "{}",
            by("checked").reason
        );
        assert_eq!(
            by("lost").component,
            Component::Product,
            "{}",
            by("lost").reason
        );
        let d = by("lost").first_divergence.as_ref().unwrap();
        assert_eq!(d.observed.as_deref(), Some("no result from state::set"));
    }

    #[test]
    fn without_transcripts_the_history_across_versions_decides() {
        let bare = |attempt: &str, harness: &str, completed: bool| {
            let mut doc = document(vec![run(attempt, completed, vec![])]);
            doc["system_under_test"]["harness_version"] = json!(harness);
            doc
        };
        let documents = vec![bare("old", "1.0.0", true), bare("new", "2.0.0", false)];
        let attribution = attribute(&documents);
        assert_eq!(attribution.runs[0].component, Component::Product);
        assert!(attribution.runs[0].reason.contains("harness 1.0.0"));
    }
}
