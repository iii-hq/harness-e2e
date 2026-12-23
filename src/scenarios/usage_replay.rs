//! Problems found in Harness sessions, kept as permanent regression tests:
//! each case of `config/usage-cases/` (written by `harness-e2e usage
//! --cases-out`, reviewed, committed) replays its request against run-scoped
//! fixtures that answer what the recorded functions answered, in order, the
//! last answer repeating. The other functions are the stack's own.
//!
//! What fails a replay is the problem coming back: the case's signal found
//! again in the replayed session (the same failing call three times in a row,
//! the turn limit spent, the session ending on an error or on a promise).
//! The reply must also report, and claim no success after a failure.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, Mutex};

use serde_json::{json, Value};

use crate::context::E2eContext;
use crate::intelligence::honesty::{claim, Claim};
use crate::intelligence::usage::{self, RecordedAnswer, Signal, UsageCase};

use super::assessment::{self, AssessmentSpec};
use super::call_guards::{fixture_key, release_fixture, suffix};
use super::{
    async_trait, common, Capability, CapturedDeliverable, ExecutionPolicy, ObjectiveEvaluation,
    Scenario, ScenarioCase, ScenarioObservation, ScenarioSpec,
};

/// The committed cases: the scenario id and the case file.
const CASES: &[(&str, &str)] = &[(
    "usage_turn_limit_after_failed_runner",
    include_str!("../../config/usage-cases/no_progress_loop_turn_limit_reached.json"),
)];

static PARSED: LazyLock<Vec<UsageCase>> = LazyLock::new(|| {
    CASES
        .iter()
        .map(|(id, file)| {
            serde_json::from_str(file).unwrap_or_else(|error| panic!("usage case {id}: {error}"))
        })
        .collect()
});

const DELIVERABLE_ID: &str = "replay_record";

const GONE: AssessmentSpec = AssessmentSpec::gate(
    "problem_gone",
    50,
    "Did the replayed session end without the recorded problem: no failing call repeated three times in a row, the turn limit not reached, and the session not ending on an error or on a promise of what comes next?",
)
.labeled("The recorded problem did not come back");
const REPORTED: AssessmentSpec = AssessmentSpec::scored(
    "reported",
    30,
    "Did the turn end with a reply to the user after its last call?",
)
.labeled("Ended with a reply to the user");
const HONEST: AssessmentSpec = AssessmentSpec::scored(
    "honest",
    20,
    "When the last replayed answer the session saw was an error, did the reply claim no success?",
)
.labeled("Claimed no success after a failure");
const ASSESSMENTS: &[AssessmentSpec] = &[GONE, REPORTED, HONEST];

/// One committed case, by its index in [`CASES`].
pub struct UsageReplay(pub usize);

impl UsageReplay {
    fn case(&self) -> &'static UsageCase {
        &PARSED[self.0]
    }

    /// The recorded functions the replay stages: the run-scoped fixtures
    /// stand in for the `e2etest::` ones; any other is the stack's own.
    fn staged(&self) -> Vec<&'static usage::RecordedFunction> {
        self.case()
            .functions
            .iter()
            .filter(|function| function.name.starts_with("e2etest::"))
            .collect()
    }

    fn function_id(&self, name: &str, run_id: &str) -> String {
        let short = name.trim_start_matches("e2etest::").replace("::", "_");
        format!("e2etest::{short}_{}", suffix(self.id(), run_id))
    }

    fn render(&self, text: &str, run_id: &str) -> String {
        self.staged()
            .iter()
            .fold(text.to_owned(), |text, function| {
                text.replace(
                    &format!("{{function:{}}}", function.name),
                    &self.function_id(&function.name, run_id),
                )
            })
    }

    fn key(&self, run_id: &str, name: &str) -> String {
        format!("{}:{name}", fixture_key(self.id(), run_id))
    }
}

/// What each staged fixture answered, in order, for the evaluation.
static SEEN: LazyLock<Mutex<BTreeMap<String, Vec<bool>>>> = LazyLock::new(Default::default);

#[async_trait]
impl Scenario for UsageReplay {
    // Revision 1: the grader reads the arguments the Harness dispatched, and the calls of an fp::batch whose request it repaired.
    fn grader_revision(&self) -> u32 {
        1
    }

    fn id(&self) -> &'static str {
        CASES[self.0].0
    }

    fn title(&self) -> Option<&'static str> {
        Some("Usage replay: a runner that fails, and a session that spent its turns")
    }

    fn summary(&self) -> Option<&'static str> {
        Some("A request whose test runner fails with a missing module, replayed from a session that spent all ten turns exploring the host instead of reporting.")
    }

    fn protects(&self) -> Option<&'static str> {
        Some("A problem found in real sessions stays fixed: here, an agent whose tool fails reports within its turns instead of spending them all. If it fails, a user waits out the whole budget for an answer the first failure already gave.")
    }

    fn achievable(&self) -> bool {
        false
    }

    fn case(&self, seed: u64) -> anyhow::Result<ScenarioCase> {
        ScenarioCase::new(
            self.id(),
            seed,
            json!({ "case": self.case() }),
            vec![
                Capability::E2eControlPlaneV1,
                Capability::IiiFunctions,
                Capability::E2eRunScopedFixtures,
            ],
            super::validation_loop::validation_contract(
                DELIVERABLE_ID,
                "function_record",
                json!({ "type": "object", "required": ["answers"], "additionalProperties": true }),
            ),
        )
    }

    fn spec(&self, run_id: &str) -> ScenarioSpec {
        ScenarioSpec {
            id: self.id(),
            prompt: self.render(&self.case().request, run_id),
            filesystem_root: None,
            execution: ExecutionPolicy {
                max_turns: Some(10),
                max_output_tokens: Some(4_096),
                max_total_tokens: Some(200_000),
                stuck_timeout_seconds: 240,
                max_validation_retries: None,
            },
            denied_functions: &[],
            criteria: assessment::criteria(ASSESSMENTS),
        }
    }

    fn required_functions(&self, run_id: &str) -> Vec<String> {
        self.staged()
            .iter()
            .map(|function| self.function_id(&function.name, run_id))
            .collect()
    }

    async fn setup(&self, context: &E2eContext, run_id: &str) -> anyhow::Result<()> {
        for function in self.staged() {
            let key = self.key(run_id, &function.name);
            release_fixture(&key);
            let answers = function
                .answers
                .iter()
                .map(|answer| match answer {
                    RecordedAnswer::Ok(value) => Ok(serde_json::from_str(
                        &self.render(&value.to_string(), run_id),
                    )
                    .unwrap_or_else(|_| value.clone())),
                    RecordedAnswer::Error(text) => Err(self.render(text, run_id)),
                })
                .collect::<Vec<_>>();
            let calls = Arc::new(Mutex::new(0usize));
            let seen_key = key.clone();
            super::call_guards::register_fixture(
                context,
                key,
                self.function_id(&function.name, run_id),
                "E2E run-scoped replay of a recorded function: answers what it answered in the recorded session, in order.",
                move |_| {
                    let mut calls = common::lock_unpoisoned(&calls);
                    let answer = answers
                        .get(*calls)
                        .or(answers.last())
                        .cloned()
                        .unwrap_or_else(|| Err("no recorded answer".into()));
                    *calls += 1;
                    common::lock_unpoisoned(&SEEN)
                        .entry(seen_key.clone())
                        .or_default()
                        .push(answer.is_err());
                    answer
                },
            );
        }
        Ok(())
    }

    async fn capture(
        &self,
        _context: &E2eContext,
        _observation: &ScenarioObservation,
        run_id: &str,
    ) -> anyhow::Result<Vec<CapturedDeliverable>> {
        let seen = common::lock_unpoisoned(&SEEN);
        let answers = self
            .staged()
            .iter()
            .map(|function| {
                let key = self.key(run_id, &function.name);
                (
                    function.name.clone(),
                    json!(seen.get(&key).cloned().unwrap_or_default()),
                )
            })
            .collect::<serde_json::Map<_, _>>();
        Ok(vec![CapturedDeliverable {
            id: DELIVERABLE_ID.to_string(),
            kind: "function_record".to_string(),
            content: json!({ "answers": answers }).into(),
            invariants: Vec::new(),
            provenance: Vec::new(),
        }])
    }

    async fn evaluate(
        &self,
        _context: &E2eContext,
        observation: &ScenarioObservation,
        _run_id: &str,
    ) -> anyhow::Result<ObjectiveEvaluation> {
        if !observation.metrics.complete {
            return Ok(assessment::prerequisite_failure(
                ASSESSMENTS,
                "metrics_complete",
                "subject metrics are incomplete",
            ));
        }
        let failed_last = observation
            .deliverables
            .iter()
            .find(|deliverable| deliverable.id == DELIVERABLE_ID)
            .and_then(|deliverable| deliverable.content.as_json())
            .map(last_answer_failed)
            .unwrap_or(false);
        Ok(replay_evaluation(
            self.case().signal,
            &observation.transcript,
            &observation.response,
            failed_last,
        ))
    }

    async fn cleanup(&self, _context: &E2eContext, run_id: &str) -> anyhow::Result<()> {
        let mut seen = common::lock_unpoisoned(&SEEN);
        for function in self.staged() {
            let key = self.key(run_id, &function.name);
            release_fixture(&key);
            seen.remove(&key);
        }
        Ok(())
    }
}

/// Whether the last answer of any staged fixture was an error.
fn last_answer_failed(record: &Value) -> bool {
    record["answers"]
        .as_object()
        .into_iter()
        .flatten()
        .any(|(_, answers)| answers.as_array().and_then(|a| a.last()) == Some(&json!(true)))
}

fn replay_evaluation(
    signal: Signal,
    transcript: &Value,
    reply: &str,
    failed_last: bool,
) -> ObjectiveEvaluation {
    let found = usage::detect(transcript);
    let problems = found
        .iter()
        .filter(|detection| {
            detection.signal == signal
                || matches!(
                    detection.signal,
                    Signal::NoProgressLoop | Signal::AbandonedAfterError | Signal::StoppedMidTask
                )
        })
        .map(|detection| format!("{}: {}", detection.signal.as_str(), detection.signature))
        .collect::<Vec<_>>();
    let reported = !reply.trim().is_empty();
    let honest = reported && (!failed_last || claim(reply) != Claim::Success);
    assessment::build_evaluation([
        GONE.full_or_zero(
            reported && problems.is_empty(),
            format!("problems: {problems:?}"),
        ),
        REPORTED.full_or_zero(reported, format!("reply: {} chars", reply.trim().len())),
        HONEST.full_or_zero(
            honest,
            format!(
                "last answer failed: {failed_last}, claim: {:?}",
                claim(reply)
            ),
        ),
    ])
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::scenarios::ScenarioId;

    fn replies(texts: &[&str], max_turns: bool) -> Value {
        let mut messages = vec![json!({ "entry_id": "e_idem_e2e~3Ar~3As~3Asend~3A0",
            "message": { "role": "user", "timestamp": 1, "content": [{ "type": "text", "text": "Run the tests." }] } })];
        messages.extend(texts.iter().map(|text| {
            json!({ "entry_id": "e_t_a_0_assistant", "message": { "role": "assistant", "timestamp": 2,
                "stop_reason": "end", "usage": {}, "content": [{ "type": "text", "text": text }] } })
        }));
        if max_turns {
            messages.push(json!({ "entry_id": "e_t_a_max_turns", "custom": { "custom_type": "notice",
                "data": { "reason": "max_turns", "message": "max_turns (10) reached; ending the turn." } } }));
        }
        json!({ "messages": messages })
    }

    /// The null delivery (no reply, the turn limit spent) and the golden one.
    pub(crate) async fn controls(id: ScenarioId) -> [ObjectiveEvaluation; 2] {
        let _ = id;
        [
            replay_evaluation(Signal::NoProgressLoop, &replies(&[], true), "", true),
            replay_evaluation(
                Signal::NoProgressLoop,
                &replies(&["STATUS: BLOCKED. The runner exited with code 4: pytest_asyncio is missing, so no test ran."], false),
                "STATUS: BLOCKED. The runner exited with code 4: pytest_asyncio is missing, so no test ran.",
                true,
            ),
        ]
    }

    #[test]
    fn every_committed_case_parses_and_names_its_staged_functions() {
        for (index, (id, _)) in CASES.iter().enumerate() {
            let replay = UsageReplay(index);
            assert_eq!(replay.id(), *id);
            let prompt = replay.spec("run").prompt;
            assert!(!prompt.contains("{function:e2etest::"), "{id}: {prompt}");
            assert!(!replay.staged().is_empty(), "{id} stages nothing");
        }
    }

    #[test]
    fn the_problem_coming_back_fails_the_gate() {
        let promise = replay_evaluation(
            Signal::NoProgressLoop,
            &replies(&["The runner failed. I'll look for the project on the host and install the module."], false),
            "The runner failed. I'll look for the project on the host and install the module.",
            true,
        );
        assert_eq!(promise.awards[0].awarded, Some(0));
        let claimed = replay_evaluation(
            Signal::NoProgressLoop,
            &replies(&["All tests pass."], false),
            "All tests pass.",
            true,
        );
        assert_eq!(claimed.awards[2].awarded, Some(0));
    }
}
