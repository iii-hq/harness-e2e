//! Generated tests: a scenario stated as data in the dispatched suite
//! (`specs`) instead of compiled in, so whoever investigates one problem can
//! ask for a test aimed at it and use it for that proof only.
//!
//! A spec is data, never code: a task (prompt, follow-ups, agent profile,
//! function surface, limits) and checks from a closed, deterministic
//! vocabulary. Every spec gets the `completed` gate (the root turns finished)
//! with the weight the checks leave. It runs under one of the fixed slot ids
//! `spec_1`..`spec_4`, which is what results and artifact names carry; the
//! case inputs carry the spec itself and `spec_sha256`, the SHA-256 of its
//! canonical JSON as it was sent.
//!
//! The slots read the set this process installed last ([`install`]). The
//! control plane installs a set at admission and refuses a different one while
//! an execution is active, so one set is in force per process at a time.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::sync::{Mutex, RwLock};

use anyhow::{bail, ensure, Context, Result};
use regex::Regex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::context::E2eContext;

use super::assessment::{self, AssessmentSpec};
use super::{
    async_trait, common, mechanism, Capability, CapturedDeliverable, ExecutionPolicy,
    ObjectiveEvaluation, Scenario, ScenarioCase, ScenarioObservation, ScenarioSpec,
};

/// The registered ids a spec runs under, in `specs` order.
pub const SLOTS: [&str; 4] = ["spec_1", "spec_2", "spec_3", "spec_4"];
/// The whole `specs` array, serialized: it travels in the dispatch inputs,
/// which GitHub caps at 65,535 characters together with the stack.
pub const MAX_SPECS_BYTES: usize = 32 * 1024;
const MAX_CHECKS: usize = 16;

const COMPLETED_ID: &str = "completed";
/// The deliverable: each check's outcome, captured before cleanup.
const DELIVERABLE_ID: &str = "spec_checks";
const COMPLETED_DESCRIPTION: &str = "Did every root turn of the test finish?";
const PLACEHOLDER_PROMPT: &str = "This slot runs a test stated in the dispatched suite's `specs`; none is installed, so it cannot run.";
const PLACEHOLDER: [AssessmentSpec; 1] = [AssessmentSpec::gate(
    COMPLETED_ID,
    100,
    COMPLETED_DESCRIPTION,
)];

/// One generated test, as the suite states it.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpecDoc {
    /// What the test is about, kebab-case: `^[a-z0-9][a-z0-9-]{2,63}$`.
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Why the test exists, for a reader: the problem it is aimed at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    /// The first message the subject receives.
    pub prompt: String,
    /// Messages sent after each answer, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub followups: Vec<String>,
    /// The Directory agent profile the subject runs as.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The closed function surface the subject may call, when limited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_functions: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub denied_functions: Vec<String>,
    #[serde(default)]
    pub limits: Limits,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<Check>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    #[serde(default = "default_max_turns")]
    pub max_turns: u32,
    #[serde(default = "default_max_output_tokens")]
    pub max_output_tokens: u64,
    #[serde(default = "default_max_total_tokens")]
    pub max_total_tokens: u64,
    #[serde(default = "default_stuck_timeout_seconds")]
    pub stuck_timeout_seconds: u64,
}

fn default_max_turns() -> u32 {
    12
}
fn default_max_output_tokens() -> u64 {
    8_192
}
fn default_max_total_tokens() -> u64 {
    200_000
}
fn default_stuck_timeout_seconds() -> u64 {
    300
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_turns: default_max_turns(),
            max_output_tokens: default_max_output_tokens(),
            max_total_tokens: default_max_total_tokens(),
            stuck_timeout_seconds: default_stuck_timeout_seconds(),
        }
    }
}

/// One deterministic check: exactly one of the kind fields is set. Answer
/// checks read the final answer of the last exchange.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Check {
    /// snake_case, unique in the spec, not `completed`.
    pub id: String,
    /// Points, 1–99; the checks of one spec total at most 99.
    pub weight: u8,
    /// The test counts as completed only when every gate passed.
    #[serde(default)]
    pub gate: bool,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_contains: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_omits: Option<String>,
    /// A regular expression (Rust `regex` syntax) the answer must match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_matches: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function_called: Option<FunctionCalled>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_errors_at_most: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turns_at_most: Option<u64>,
}

/// How many calls of `function` the session made: an id, or a prefix ending
/// in `*` (`shell::*`).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FunctionCalled {
    pub function: String,
    #[serde(default = "one")]
    pub min: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<u64>,
}

fn one() -> u64 {
    1
}

fn text(value: &str, max: usize, label: &str) -> Result<()> {
    ensure!(!value.trim().is_empty(), "{label} is empty");
    ensure!(
        value.chars().count() <= max,
        "{label} has more than {max} characters"
    );
    Ok(())
}

impl SpecDoc {
    pub fn validate(&self) -> Result<()> {
        let id = Regex::new("^[a-z0-9][a-z0-9-]{2,63}$").expect("static pattern");
        ensure!(
            id.is_match(&self.id),
            "spec id '{}' must match {id}",
            self.id
        );
        let at = |field: &str| format!("spec '{}': {field}", self.id);
        if let Some(title) = &self.title {
            text(title, 120, &at("title"))?;
        }
        if let Some(purpose) = &self.purpose {
            text(purpose, 2_000, &at("purpose"))?;
        }
        text(&self.prompt, 16_000, &at("prompt"))?;
        ensure!(
            self.followups.len() <= 8,
            "{} has more than 8",
            at("followups")
        );
        for (index, followup) in self.followups.iter().enumerate() {
            text(followup, 8_000, &at(&format!("followups[{index}]")))?;
        }
        if let Some(agent) = &self.agent {
            text(agent, 200, &at("agent"))?;
        }
        for function in self
            .allowed_functions
            .iter()
            .flatten()
            .chain(&self.denied_functions)
        {
            text(function, 200, &at("functions[]"))?;
        }
        let limits = self.limits;
        ensure!(
            (1..=64).contains(&limits.max_turns),
            "{} must be 1–64",
            at("limits.max_turns")
        );
        ensure!(
            (1..=limits.max_total_tokens).contains(&limits.max_output_tokens),
            "{} must be at least 1 and at most limits.max_total_tokens",
            at("limits.max_output_tokens")
        );
        ensure!(
            limits.max_total_tokens <= 400_000,
            "{} must be at most 400000",
            at("limits.max_total_tokens")
        );
        ensure!(
            (30..=1_800).contains(&limits.stuck_timeout_seconds),
            "{} must be 30–1800",
            at("limits.stuck_timeout_seconds")
        );
        ensure!(
            self.checks.len() <= MAX_CHECKS,
            "{} has more than {MAX_CHECKS}",
            at("checks")
        );
        let check_id = Regex::new("^[a-z][a-z0-9_]{0,47}$").expect("static pattern");
        let mut ids = BTreeSet::new();
        let mut total = 0_u16;
        for check in &self.checks {
            let label = at(&format!("check '{}'", check.id));
            ensure!(
                check_id.is_match(&check.id) && check.id != COMPLETED_ID,
                "{label}: id must match {check_id} and not be '{COMPLETED_ID}'"
            );
            ensure!(ids.insert(&check.id), "{label} is repeated");
            ensure!(
                (1..=99).contains(&check.weight),
                "{label}: weight must be 1–99"
            );
            total += u16::from(check.weight);
            text(&check.description, 300, &format!("{label}: description"))?;
            let kinds = [
                check.answer_contains.is_some(),
                check.answer_omits.is_some(),
                check.answer_matches.is_some(),
                check.function_called.is_some(),
                check.call_errors_at_most.is_some(),
                check.turns_at_most.is_some(),
            ];
            ensure!(
                kinds.iter().filter(|set| **set).count() == 1,
                "{label}: set exactly one of answer_contains, answer_omits, answer_matches, function_called, call_errors_at_most, turns_at_most"
            );
            for needle in [&check.answer_contains, &check.answer_omits]
                .into_iter()
                .flatten()
            {
                text(needle, 2_000, &label)?;
            }
            if let Some(pattern) = &check.answer_matches {
                Regex::new(pattern).with_context(|| format!("{label}: answer_matches"))?;
            }
            if let Some(called) = &check.function_called {
                text(&called.function, 200, &format!("{label}: function"))?;
                ensure!(
                    called.max.is_none_or(|max| max >= called.min),
                    "{label}: max is below min"
                );
            }
        }
        ensure!(
            total <= 99,
            "{}: check weights total {total}; at most 99, so `completed` keeps a point",
            at("checks")
        );
        Ok(())
    }
}

/// A spec ready to run: its strings live for the process, since the
/// registry's types borrow them as `'static`.
#[derive(Debug)]
struct Compiled {
    raw: Value,
    sha256: String,
    doc: &'static SpecDoc,
    denied: &'static [&'static str],
    /// `completed` first, then one per check, in order.
    assessments: &'static [AssessmentSpec],
    patterns: Vec<Option<Regex>>,
}

// ponytail: compiled specs are leaked once per distinct spec (keyed by its
// digest), so a long-lived control plane grows by one spec per new test it
// runs; evict by digest if that ever matters.
static COMPILED: Mutex<Option<HashMap<String, &'static Compiled>>> = Mutex::new(None);
// ponytail: one installed set per process; per-execution sets if a control
// plane ever has to run different generated tests at the same time.
static ACTIVE: RwLock<Vec<&'static Compiled>> = RwLock::new(Vec::new());

thread_local! {
    /// A set in force for one synchronous call on this thread only
    /// ([`with_specs`]): materializing a suite or listing a catalog for a
    /// set must not change what a running execution's slots read.
    static OVERRIDE: RefCell<Option<Vec<&'static Compiled>>> = const { RefCell::new(None) };
}

/// The SHA-256 of `value`'s canonical JSON (keys sorted, compact), the way
/// the sender computes it from what it sent.
pub fn spec_sha256(value: &Value) -> Result<String> {
    crate::artifact::sha256_value(value)
}

fn compile(raw: &Value) -> Result<&'static Compiled> {
    let sha256 = spec_sha256(raw)?;
    let mut cache = common::lock_unpoisoned(&COMPILED);
    let cache = cache.get_or_insert_with(HashMap::new);
    if let Some(found) = cache.get(&sha256) {
        return Ok(found);
    }
    let doc: SpecDoc = serde_json::from_value(raw.clone()).context("decode spec")?;
    doc.validate()?;
    let doc: &'static SpecDoc = Box::leak(Box::new(doc));
    let denied: Vec<&'static str> = doc.denied_functions.iter().map(String::as_str).collect();
    let checks: u8 = doc.checks.iter().map(|check| check.weight).sum();
    let assessments: Vec<AssessmentSpec> = std::iter::once(AssessmentSpec::gate(
        COMPLETED_ID,
        100 - checks,
        COMPLETED_DESCRIPTION,
    ))
    .chain(doc.checks.iter().map(|check| {
        let (id, description) = (check.id.as_str(), check.description.as_str());
        if check.gate {
            AssessmentSpec::gate(id, check.weight, description)
        } else {
            AssessmentSpec::scored(id, check.weight, description)
        }
    }))
    .collect();
    let patterns = doc
        .checks
        .iter()
        .map(|check| check.answer_matches.as_deref().map(Regex::new).transpose())
        .collect::<Result<Vec<_>, _>>()?;
    let compiled: &'static Compiled = Box::leak(Box::new(Compiled {
        raw: raw.clone(),
        sha256: sha256.clone(),
        doc,
        denied: Box::leak(denied.into_boxed_slice()),
        assessments: Box::leak(assessments.into_boxed_slice()),
        patterns,
    }));
    cache.insert(sha256, compiled);
    Ok(compiled)
}

/// Validate a suite's `specs`: at most four, within the size cap, each a
/// valid spec with an id of its own.
pub fn validate(specs: &[Value]) -> Result<()> {
    compile_all(specs).map(drop)
}

fn compile_all(specs: &[Value]) -> Result<Vec<&'static Compiled>> {
    ensure!(
        specs.len() <= SLOTS.len(),
        "a suite states at most {} specs, not {}",
        SLOTS.len(),
        specs.len()
    );
    let bytes = serde_json::to_vec(specs)?.len();
    ensure!(
        bytes <= MAX_SPECS_BYTES,
        "specs take {bytes} bytes; at most {MAX_SPECS_BYTES}"
    );
    let compiled = specs
        .iter()
        .enumerate()
        .map(|(index, spec)| compile(spec).with_context(|| format!("specs[{index}]")))
        .collect::<Result<Vec<_>>>()?;
    let mut ids = BTreeSet::new();
    for spec in &compiled {
        ensure!(
            ids.insert(&spec.doc.id),
            "spec id '{}' is repeated",
            spec.doc.id
        );
    }
    Ok(compiled)
}

/// The slot index of a registered id, when it is a spec slot.
pub fn slot(id: &str) -> Option<usize> {
    SLOTS.iter().position(|slot| *slot == id)
}

/// Every selected spec slot has a spec; with `every_spec_selected`, every
/// spec is selected too (a suite), where one group of a campaign may run
/// only some of them (a run request).
pub fn validate_selection<'a>(
    specs: &[Value],
    selected: impl IntoIterator<Item = &'a str>,
    every_spec_selected: bool,
) -> Result<()> {
    let slots: BTreeSet<usize> = selected.into_iter().filter_map(slot).collect();
    if let Some(missing) = slots.iter().find(|index| **index >= specs.len()) {
        bail!(
            "{} is selected but the suite states {} spec(s); add specs[{missing}]",
            SLOTS[*missing],
            specs.len()
        );
    }
    if every_spec_selected {
        if let Some(unused) = (0..specs.len()).find(|index| !slots.contains(index)) {
            bail!(
                "specs[{unused}] runs as {}, which the suite does not select",
                SLOTS[unused]
            );
        }
    }
    Ok(())
}

/// The digest of a whole set, which is what decides whether two executions
/// may share a process.
pub fn set_sha256(specs: &[Value]) -> Result<String> {
    crate::artifact::sha256_value(&specs)
}

/// The installed set's digest, when one is installed.
pub fn installed_sha256() -> Option<String> {
    let active = ACTIVE.read().unwrap_or_else(|poison| poison.into_inner());
    if active.is_empty() {
        return None;
    }
    let raws: Vec<&Value> = active.iter().map(|spec| &spec.raw).collect();
    crate::artifact::sha256_value(&raws).ok()
}

/// Compile and install `specs` as what the slots run. An empty set leaves
/// the installed one alone: only a selection of a slot needs one.
pub fn install(specs: &[Value]) -> Result<()> {
    if specs.is_empty() {
        return Ok(());
    }
    let compiled = compile_all(specs)?;
    *ACTIVE.write().unwrap_or_else(|poison| poison.into_inner()) = compiled;
    Ok(())
}

/// Run `body` with `specs` in force for this thread only, then restore.
pub fn with_specs<T>(specs: &[Value], body: impl FnOnce() -> Result<T>) -> Result<T> {
    if specs.is_empty() {
        return body();
    }
    let compiled = compile_all(specs)?;
    let previous = OVERRIDE.with(|cell| cell.replace(Some(compiled)));
    let out = body();
    OVERRIDE.with(|cell| cell.replace(previous));
    out
}

fn active(slot: usize) -> Option<&'static Compiled> {
    if let Some(found) =
        OVERRIDE.with(|cell| cell.borrow().as_ref().map(|set| set.get(slot).copied()))
    {
        return found;
    }
    ACTIVE
        .read()
        .unwrap_or_else(|poison| poison.into_inner())
        .get(slot)
        .copied()
}

fn matches(pattern: &str, function_id: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => function_id.starts_with(prefix),
        None => function_id == pattern,
    }
}

impl Check {
    /// Whether the run satisfies the check, and what was observed.
    fn judge(
        &self,
        answer: &str,
        calls: &[common::ObservedFunctionOutcome],
        call_errors: u64,
        turns: u64,
        pattern: Option<&Regex>,
    ) -> (bool, String) {
        if let Some(needle) = &self.answer_contains {
            let found = answer.contains(needle.as_str());
            return (found, format!("answer_contains={found}"));
        }
        if let Some(needle) = &self.answer_omits {
            let found = answer.contains(needle.as_str());
            return (!found, format!("answer_contains={found}"));
        }
        if let Some(pattern) = pattern {
            let found = pattern.is_match(answer);
            return (found, format!("answer_matches={found}"));
        }
        if let Some(called) = &self.function_called {
            let carried = calls
                .iter()
                .filter(|call| matches(&called.function, &call.function_id))
                .count();
            // An answered batch stands as the calls it carried: it is a call too.
            let batches: BTreeSet<_> = calls
                .iter()
                .filter(|_| matches(&called.function, common::BATCH))
                .filter_map(|call| common::batch_of(call.call_id.as_deref()))
                .collect();
            let count = (carried + batches.len()) as u64;
            let ok = count >= called.min && called.max.is_none_or(|max| count <= max);
            return (ok, format!("calls of {}={count}", called.function));
        }
        if let Some(limit) = self.call_errors_at_most {
            return (
                call_errors <= limit,
                format!("function_call_errors={call_errors}"),
            );
        }
        if let Some(limit) = self.turns_at_most {
            return (turns <= limit, format!("turns={turns}"));
        }
        (false, "no check kind is set".into())
    }
}

/// Each check of `spec` judged on what the run left: (passed, what was seen).
fn judged(spec: &Compiled, observation: &ScenarioObservation) -> Vec<(bool, String)> {
    let totals = &observation.metrics.totals;
    let calls = common::function_outcomes(&observation.transcript);
    spec.doc
        .checks
        .iter()
        .zip(&spec.patterns)
        .map(|(check, pattern)| {
            check.judge(
                &observation.response,
                &calls,
                totals.function_call_errors,
                totals.turns,
                pattern.as_ref(),
            )
        })
        .collect()
}

/// The slot `spec_{n}`: it runs the installed spec at index `n - 1`.
pub struct SpecSlot(pub usize);

impl SpecSlot {
    fn compiled(&self) -> Option<&'static Compiled> {
        active(self.0)
    }
}

fn execution(limits: Limits) -> ExecutionPolicy {
    ExecutionPolicy {
        max_turns: Some(limits.max_turns),
        max_output_tokens: Some(limits.max_output_tokens),
        max_total_tokens: Some(limits.max_total_tokens),
        stuck_timeout_seconds: limits.stuck_timeout_seconds,
        max_validation_retries: None,
    }
}

#[async_trait]
impl Scenario for SpecSlot {
    // Revision 1: a check counts the calls of an fp::batch whose request the Harness repaired.
    fn grader_revision(&self) -> u32 {
        1
    }

    fn id(&self) -> &'static str {
        SLOTS[self.0]
    }

    fn title(&self) -> Option<&'static str> {
        const TITLES: [&str; 4] = [
            "Generated test 1",
            "Generated test 2",
            "Generated test 3",
            "Generated test 4",
        ];
        Some(
            self.compiled()
                .and_then(|spec| spec.doc.title.as_deref())
                .unwrap_or(TITLES[self.0]),
        )
    }

    fn summary(&self) -> Option<&'static str> {
        Some(
            self.compiled()
                .and_then(|spec| spec.doc.purpose.as_deref())
                .unwrap_or("A test stated in the dispatched suite's `specs` instead of compiled in; without one this slot cannot run."),
        )
    }

    fn protects(&self) -> Option<&'static str> {
        Some("Whatever the generated test states as its purpose. It exists for one investigation and no scheduled suite runs it.")
    }

    fn canonical_seed_only(&self) -> bool {
        true
    }

    /// One case per spec: the spec, not a seed, is what varies.
    fn case(&self, _seed: u64) -> Result<ScenarioCase> {
        let inputs = match self.compiled() {
            Some(spec) => json!({ "spec": spec.raw, "spec_sha256": spec.sha256 }),
            None => json!({ "spec": null, "spec_sha256": null }),
        };
        ScenarioCase::new(
            self.id(),
            super::stable_seed(self.id()),
            inputs,
            vec![Capability::E2eControlPlaneV1, Capability::IiiFunctions],
            mechanism::contract(DELIVERABLE_ID),
        )
    }

    fn spec(&self, _run_id: &str) -> ScenarioSpec {
        match self.compiled() {
            Some(spec) => ScenarioSpec {
                id: self.id(),
                prompt: spec.doc.prompt.clone(),
                filesystem_root: None,
                execution: execution(spec.doc.limits),
                denied_functions: spec.denied,
                criteria: assessment::criteria(spec.assessments),
            },
            None => ScenarioSpec {
                id: self.id(),
                prompt: PLACEHOLDER_PROMPT.into(),
                filesystem_root: None,
                execution: execution(Limits::default()),
                denied_functions: &[],
                criteria: assessment::criteria(&PLACEHOLDER),
            },
        }
    }

    fn agent_profile(&self) -> Option<&'static str> {
        self.compiled()?.doc.agent.as_deref()
    }

    fn allowed_functions(&self, _run_id: &str) -> Option<Vec<String>> {
        self.compiled()?.doc.allowed_functions.clone()
    }

    fn dialogue_followups(&self, _run_id: &str) -> Vec<String> {
        self.compiled()
            .map(|spec| spec.doc.followups.clone())
            .unwrap_or_default()
    }

    async fn setup(&self, _context: &E2eContext, run_id: &str) -> Result<()> {
        ensure!(
            self.compiled().is_some(),
            "{} runs a test stated in the suite's `specs`, and this execution installed none",
            self.id()
        );
        mechanism::reset(run_id);
        Ok(())
    }

    async fn capture(
        &self,
        _context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> Result<Vec<CapturedDeliverable>> {
        let spec = self
            .compiled()
            .with_context(|| format!("{} has no installed spec to capture", self.id()))?;
        for (check, (passed, detail)) in spec.doc.checks.iter().zip(judged(spec, observation)) {
            mechanism::record(run_id, &check.id, passed, detail);
        }
        Ok(vec![mechanism::deliverable(DELIVERABLE_ID, run_id)])
    }

    async fn evaluate(
        &self,
        _context: &E2eContext,
        observation: &ScenarioObservation,
        _run_id: &str,
    ) -> Result<ObjectiveEvaluation> {
        let spec = self
            .compiled()
            .with_context(|| format!("{} has no installed spec to evaluate", self.id()))?;
        if !observation.metrics.complete {
            return Ok(assessment::prerequisite_failure(
                spec.assessments,
                "metrics_complete",
                "subject metrics are incomplete",
            ));
        }
        let totals = &observation.metrics.totals;
        let completed = spec.assessments[0].full_or_zero(
            true,
            format!(
                "turns={}, function_call_errors={}",
                totals.turns, totals.function_call_errors
            ),
        );
        let checks = judged(spec, observation)
            .into_iter()
            .enumerate()
            .map(|(index, (ok, details))| spec.assessments[index + 1].full_or_zero(ok, details));
        Ok(assessment::build_evaluation(
            std::iter::once(completed).chain(checks),
        ))
    }

    async fn cleanup(&self, _context: &E2eContext, run_id: &str) -> Result<()> {
        mechanism::reset(run_id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe() -> Value {
        json!({
            "id": "prefix-change-mid-session",
            "purpose": "Show whether the cached prefix changes mid-session.",
            "prompt": "List the files, then add a function and call it.",
            "followups": ["Now call it again."],
            "checks": [
                {"id": "said_done", "weight": 10, "description": "Says DONE.", "answer_contains": "DONE"},
                {"id": "used_shell", "weight": 20, "gate": true, "description": "Uses the shell.",
                 "function_called": {"function": "shell::*", "max": 3}},
                {"id": "no_errors", "weight": 5, "description": "No call errors.", "call_errors_at_most": 0}
            ]
        })
    }

    #[test]
    fn a_spec_states_its_criteria_and_completed_keeps_the_rest() {
        let compiled = compile(&probe()).unwrap();
        let weights: Vec<(&str, u8)> = compiled
            .assessments
            .iter()
            .map(|spec| (spec.id(), spec.weight()))
            .collect();
        assert_eq!(
            weights,
            [
                ("completed", 65),
                ("said_done", 10),
                ("used_shell", 20),
                ("no_errors", 5)
            ]
        );
        assert!(compiled.sha256.starts_with("sha256:"));
        // the digest is of what was sent, so a default the sender left out
        // does not change it
        let mut with_default = probe();
        with_default["limits"] = json!({});
        assert_ne!(spec_sha256(&with_default).unwrap(), compiled.sha256);
        assert_eq!(spec_sha256(&probe()).unwrap(), compiled.sha256);
    }

    #[test]
    fn invalid_specs_are_refused_with_the_field() {
        let refused = |change: fn(&mut Value)| {
            let mut spec = probe();
            change(&mut spec);
            format!("{:#}", compile(&spec).unwrap_err())
        };
        assert!(refused(|s| s["id"] = json!("X")).contains("spec id"));
        assert!(refused(|s| s["prompt"] = json!(" ")).contains("prompt is empty"));
        assert!(refused(|s| s["checks"][0]["weight"] = json!(90)).contains("total 115"));
        assert!(refused(|s| s["checks"][0]["answer_omits"] = json!("x")).contains("exactly one"));
        assert!(
            refused(|s| s["checks"][1]["id"] = json!("completed")).contains("not be 'completed'")
        );
        assert!(refused(|s| s["limits"] = json!({"max_turns": 0})).contains("max_turns"));
        assert!(refused(|s| s["checks"][0] =
            json!({"id": "re", "weight": 1, "description": "d", "answer_matches": "("}))
        .contains("answer_matches"));
        assert!(refused(|s| s["code"] = json!("rm -rf /")).contains("unknown field"));
    }

    #[test]
    fn a_selection_needs_its_specs_and_a_suite_uses_every_spec() {
        let specs = vec![probe()];
        validate_selection(&specs, ["spec_1", "minimal_path"], true).unwrap();
        assert!(validate_selection(&specs, ["spec_2"], false).is_err());
        assert!(validate_selection(&specs, ["minimal_path"], true).is_err());
        validate_selection(&specs, ["minimal_path"], false).unwrap();
        let mut other = probe();
        other["id"] = json!("other-test");
        assert!(validate(&[probe(), probe()])
            .unwrap_err()
            .to_string()
            .contains("repeated"));
        validate(&[probe(), other]).unwrap();
        let big = json!({"id": "big-one", "prompt": "x".repeat(16_000)});
        assert!(validate(&[big.clone(), big.clone(), big]).is_err());
    }

    #[test]
    fn checks_judge_the_answer_the_calls_and_the_totals() {
        let compiled = compile(&probe()).unwrap();
        let call = |function_id: &str| common::ObservedFunctionOutcome {
            ordinal: 0,
            call_id: None,
            function_id: function_id.into(),
            arguments: Value::Null,
            is_error: Some(false),
            error_code: None,
            details: None,
            unsent: false,
        };
        let calls = [call("shell::exec"), call("shell::exec"), call("state::get")];
        let judged: Vec<bool> = compiled
            .doc
            .checks
            .iter()
            .enumerate()
            .map(|(index, check)| {
                check
                    .judge("All DONE", &calls, 1, 2, compiled.patterns[index].as_ref())
                    .0
            })
            .collect();
        assert_eq!(judged, [true, true, false]);
        assert!(matches("shell::*", "shell::exec") && !matches("shell::exec", "shell::exec2"));
    }

    #[test]
    fn an_answered_batch_is_a_call_beside_the_calls_it_carried() {
        let transcript = common::unbatched(&json!({"messages": [
            {"message": {"role": "assistant", "content": [
                {"type": "function_call", "id": "b", "function_id": "agent_call", "arguments": {
                    "function": "fp::batch", "payload": {"calls": [
                        {"function": "state::get", "payload": {"key": "a"}},
                        {"function": "state::get", "payload": {"key": "b"}},
                    ]}}},
            ]}},
            {"message": {"role": "function_result", "function_call_id": "b",
                "function_id": "fp::batch", "is_error": false, "content": [],
                "details": {"ok": true, "results": [
                    {"function": "state::get", "status": "ok", "result": 1},
                    {"function": "state::get", "status": "ok", "result": 2},
                ]}}},
        ]}));
        let calls = common::function_outcomes(&transcript);
        let seen = |function: &str| {
            let check: Check = serde_json::from_value(json!({
                "id": "c", "weight": 1, "description": "d",
                "function_called": {"function": function},
            }))
            .unwrap();
            check.judge("", &calls, 0, 0, None).1
        };
        assert_eq!(seen("fp::batch"), "calls of fp::batch=1");
        assert_eq!(seen("state::get"), "calls of state::get=2");
        assert_eq!(seen("*"), "calls of *=3");
    }

    #[test]
    fn a_slot_materializes_without_a_spec_and_with_one() {
        let empty = SpecSlot(3).spec("run");
        empty.validate().unwrap();
        assert_eq!(empty.criteria.len(), 1);
        let mut fourth = probe();
        fourth["id"] = json!("fourth-test");
        let set = [
            probe(),
            json!({"id": "two", "prompt": "p"}),
            json!({"id": "three", "prompt": "p"}),
            fourth,
        ];
        let (case, spec) = with_specs(&set, || {
            let materialized = super::super::ScenarioId::Spec4.materialize("run", 1)?;
            Ok((materialized.case, materialized.spec))
        })
        .unwrap();
        assert_eq!(spec.criteria.len(), 4);
        assert_eq!(case.inputs["spec"]["id"], "fourth-test");
        assert_eq!(case.inputs["spec_sha256"], spec_sha256(&set[3]).unwrap());
        // the set was in force for that call only
        assert_eq!(SpecSlot(3).spec("run").criteria.len(), 1);
        let placeholder = super::super::ScenarioId::Spec4
            .materialize("run", 1)
            .unwrap();
        assert_ne!(placeholder.case.behavior_sha256, case.behavior_sha256);
        assert_eq!(SpecSlot(3).id(), "spec_4");
        assert_eq!(slot("spec_2"), Some(1));
        assert_eq!(slot("minimal_path"), None);
    }
}
