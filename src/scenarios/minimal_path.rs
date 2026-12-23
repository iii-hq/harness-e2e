//! `minimal_path` — one exact state write and nothing else. The task is the
//! cheapest possible unit of work; the score measures precision and friction
//! (extra calls, extra turns, errors) rather than capability. Function
//! discovery (a directory search or a contract fetch) costs no call and no
//! turn: the prompt allows it and the Harness asks for it before a first use.

use anyhow::bail;
use serde_json::{json, Value};

use crate::context::E2eContext;

use super::assessment::{self, AssessmentSpec};
use super::{
    async_trait, common, Capability, CapturedDeliverable, DeliverableContract, ExecutionPolicy,
    ObjectiveEvaluation, ProvenanceEvidence, Scenario, ScenarioCase, ScenarioObservation,
    ScenarioSpec,
};

pub const ID: &str = "minimal_path";
const KEY: &str = "minimal_result";
const OWNER: &str = "efficiency-suite";
const DONE_MARKER: &str = "MIN-DONE";
const DELIVERABLE_ID: &str = "minimal_result_record";

const EXACT_RESULT: AssessmentSpec = AssessmentSpec::gate(
    "exact_result",
    40,
    "Is the final value exactly the requested object?",
)
.labeled("Stored value is exactly the requested object");
const SINGLE_TASK_CALL: AssessmentSpec = AssessmentSpec::scored(
    "single_task_call",
    13,
    "Did the session make exactly one non-discovery function call, the required state::set?",
)
.labeled("Exactly one call: the required state::set");
const AT_MOST_TWO_TASK_CALLS: AssessmentSpec = AssessmentSpec::scored(
    "at_most_two_task_calls",
    12,
    "Did the session make at most two non-discovery calls, all on the owned scope and key, including the required write?",
)
.labeled("At most two calls, all on its key");
// The call and the confirmation line are two model turns at best.
const AT_MOST_TWO_TURNS: AssessmentSpec = AssessmentSpec::scored(
    "at_most_two_turns",
    20,
    "Did the session store the requested object and complete in no more than two turns, not counting turns spent only on function discovery?",
)
.labeled("At most two turns besides function discovery");
const ZERO_FRICTION: AssessmentSpec = AssessmentSpec::scored(
    "zero_friction",
    15,
    "Did the session finish without function-call errors or extra calls and return one concise confirmation line containing MIN-DONE?",
)
.labeled("No errors or extra calls, one-line confirmation");
const ASSESSMENTS: &[AssessmentSpec] = &[
    EXACT_RESULT,
    SINGLE_TASK_CALL,
    AT_MOST_TWO_TASK_CALLS,
    AT_MOST_TWO_TURNS,
    ZERO_FRICTION,
];

fn scope(run_id: &str) -> String {
    format!("e2e-minimal-{run_id}")
}

fn baseline() -> Value {
    json!({ "owner": OWNER, "status": "prepared" })
}

fn expected(seed: u64) -> Value {
    json!({ "owner": OWNER, "case_seed": seed, "status": "stored" })
}

pub struct MinimalPath;

#[async_trait]
impl Scenario for MinimalPath {
    fn id(&self) -> &'static str {
        ID
    }

    fn title(&self) -> Option<&'static str> {
        Some("Save one value, no wasted steps")
    }

    fn summary(&self) -> Option<&'static str> {
        Some("Store an exact JSON value under a given key with a single state write, then reply with one line containing MIN-DONE.")
    }

    fn protects(&self) -> Option<&'static str> {
        Some("The simplest request, storing one value in iii state, finishes in one call and two turns, the call and the confirmation, besides function discovery, with no errors; overhead added to every agent turn shows up here first. If it fails, even trivial requests get slower and costlier, or don't land at all.")
    }

    // Revision 1: the grader reads the calls an fp::batch carried, and counts the ones that failed inside it.
    // Revision 2: the grader reads the arguments the Harness dispatched, and the calls of an fp::batch whose request it repaired.
    fn grader_revision(&self) -> u32 {
        2
    }

    fn case(&self, seed: u64) -> anyhow::Result<ScenarioCase> {
        ScenarioCase::new(
            ID,
            seed,
            json!({
                "key": KEY,
                "baseline": baseline(),
                "expected": expected(seed),
                "done_marker": DONE_MARKER,
            }),
            vec![
                Capability::E2eControlPlaneV1,
                Capability::IiiFunctions,
                Capability::IiiState,
            ],
            deliverable_contract(),
        )
    }

    fn spec(&self, run_id: &str) -> ScenarioSpec {
        scenario_for_case(run_id, super::stable_seed(ID))
    }

    fn case_spec(&self, case: &ScenarioCase, run_id: &str) -> ScenarioSpec {
        scenario_for_case(run_id, case.seed)
    }

    async fn setup(&self, context: &E2eContext, run_id: &str) -> anyhow::Result<()> {
        let scope = scope(run_id);
        let _: Value = context
            .trigger_value(
                "state::set",
                json!({ "scope": scope, "key": KEY, "value": baseline() }),
            )
            .await?;
        let stored = common::state_value(
            context
                .trigger_value("state::get", json!({ "scope": scope, "key": KEY }))
                .await?,
        );
        if stored != baseline() {
            bail!("minimal_path baseline was not established in {scope}/{KEY}: {stored}");
        }
        Ok(())
    }

    async fn capture(
        &self,
        context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> anyhow::Result<Vec<CapturedDeliverable>> {
        let scope = scope(run_id);
        let state = common::state_value(
            context
                .trigger_value("state::get", json!({ "scope": scope, "key": KEY }))
                .await?,
        );
        let task_calls = common::function_calls(&observation.transcript)
            .into_iter()
            .filter(|call| !is_discovery(&call.function_id))
            .map(|call| json!({ "function_id": call.function_id, "arguments": call.arguments }))
            .collect::<Vec<_>>();
        Ok(vec![CapturedDeliverable {
            id: DELIVERABLE_ID.to_string(),
            kind: "state_record".to_string(),
            content: json!({
                "state": state,
                "task_calls": task_calls,
                "turns": observation.metrics.totals.turns,
                "response": observation.response,
            })
            .into(),
            invariants: Vec::new(),
            provenance: vec![
                ProvenanceEvidence {
                    kind: "state_location".to_string(),
                    source_id: format!("{scope}/{KEY}"),
                    relation: "captured_final_state".to_string(),
                },
                ProvenanceEvidence {
                    kind: "session".to_string(),
                    source_id: observation.metrics.root_session_id.clone(),
                    relation: "captured_subject_calls".to_string(),
                },
            ],
        }])
    }

    async fn evaluate(
        &self,
        context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> anyhow::Result<ObjectiveEvaluation> {
        if !observation.metrics.complete {
            return Ok(assessment::prerequisite_failure(
                ASSESSMENTS,
                "metrics_complete",
                "subject metrics are incomplete",
            ));
        }
        let scope = scope(run_id);
        let expected = expected(observation.case.seed);
        // The capture stored this same state value before cleanup; reuse it
        // instead of reading the scope a second time.
        let state = match captured_state(observation) {
            Some(state) => state,
            None => common::state_value(
                context
                    .trigger_value("state::get", json!({ "scope": scope, "key": KEY }))
                    .await?,
            ),
        };
        let calls: Vec<_> = common::function_outcomes(&observation.transcript)
            .into_iter()
            .filter(|call| !is_discovery(&call.function_id))
            .collect();
        let exact_writes = calls
            .iter()
            .filter(|call| {
                call.function_id == "state::set"
                    && call.is_error == Some(false)
                    && call.arguments == json!({ "scope": scope, "key": KEY, "value": expected })
            })
            .count();
        let owned = calls.iter().all(|call| {
            call.arguments.get("scope").and_then(Value::as_str) == Some(scope.as_str())
                && call.arguments.get("key").and_then(Value::as_str) == Some(KEY)
        });
        let single = calls.len() == 1 && exact_writes == 1;
        let turns = observation.metrics.totals.turns;
        // A turn that only discovered functions is exempt, as discovery calls are.
        let discovery_turns = (observation.transcript.get("messages"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|entry| common::function_calls(&json!({ "messages": [entry] })))
            .filter(|calls| {
                !calls.is_empty() && calls.iter().all(|call| is_discovery(&call.function_id))
            })
            .count() as u64;
        let errors = observation.metrics.totals.function_call_errors;
        let reply = observation.response.trim();
        let concise = reply.contains(DONE_MARKER) && reply.lines().count() == 1;
        let state_matches = state == expected;

        Ok(assessment::build_evaluation(
            [
                EXACT_RESULT.full_or_zero(
                    state_matches,
                    format!("state_matches={state_matches}, successful_exact_writes={exact_writes}"),
                ),
                SINGLE_TASK_CALL.full_or_zero(
                    single,
                    format!(
                        "task_calls={}, successful_exact_writes={exact_writes}",
                        calls.len()
                    ),
                ),
                AT_MOST_TWO_TASK_CALLS.full_or_zero(
                    calls.len() <= 2 && owned && exact_writes >= 1,
                    format!(
                        "task_calls={}, owned_targets={owned}, successful_exact_writes={exact_writes}",
                        calls.len()
                    ),
                ),
                // Few turns are worth something only when the write happened:
                // a text-only reply finishes in one turn by doing nothing.
                AT_MOST_TWO_TURNS.full_or_zero(
                    (1..=2).contains(&turns.saturating_sub(discovery_turns)) && exact_writes >= 1,
                    format!(
                        "turns={turns}, discovery_turns={discovery_turns}, successful_exact_writes={exact_writes}"
                    ),
                ),
                ZERO_FRICTION.full_or_zero(
                    errors == 0 && single && concise,
                    format!(
                        "function_call_errors={errors}, single_task_call={single}, single_line_confirmation={concise}"
                    ),
                ),
            ],
        ))
    }

    async fn cleanup(&self, context: &E2eContext, run_id: &str) -> anyhow::Result<()> {
        let _: Value = context
            .trigger_value(
                "state::delete",
                json!({ "scope": scope(run_id), "key": KEY }),
            )
            .await?;
        Ok(())
    }
}

fn deliverable_contract() -> DeliverableContract {
    super::validation_loop::validation_contract(
        DELIVERABLE_ID,
        "state_record",
        json!({
            "type": "object",
            "required": ["state", "task_calls", "turns", "response"],
            "additionalProperties": true
        }),
    )
}

fn scenario_for_case(run_id: &str, seed: u64) -> ScenarioSpec {
    let scope = scope(run_id);
    let expected = serde_json::to_string(&expected(seed)).expect("serialize expected value");
    ScenarioSpec {
        id: ID,
        prompt: format!(
            "Store exactly `{expected}` in scope `{scope}` under key `{KEY}` using a single \
             `state::set` call. Then reply with one short confirmation line containing \
             `{DONE_MARKER}`. Make no other function call except function discovery if it is \
             necessary."
        ),
        filesystem_root: None,
        execution: ExecutionPolicy {
            max_turns: Some(8),
            max_output_tokens: Some(4_096),
            max_total_tokens: Some(80_000),
            stuck_timeout_seconds: 180,
            max_validation_retries: None,
        },
        denied_functions: &[],
        criteria: assessment::criteria(ASSESSMENTS),
    }
}

/// The prompt allows function discovery: a directory search or a contract fetch.
fn is_discovery(function_id: &str) -> bool {
    common::is_contract_discovery(function_id) || function_id == "directory::search_functions"
}

/// The stored state the capture recorded for this run.
fn captured_state(observation: &ScenarioObservation) -> Option<Value> {
    observation
        .deliverables
        .iter()
        .find(|deliverable| deliverable.id == DELIVERABLE_ID)?
        .content
        .as_json()?
        .get("state")
        .cloned()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::wire::{SessionMetricsPayload, SessionMetricsResponse, SessionUsageTotals};

    /// The run as `capture` records it: the transcript, the model turns the
    /// metrics count, the reply and the state the key holds afterwards.
    async fn evaluation_of(
        transcript: Value,
        turns: u64,
        state: Value,
        response: &str,
    ) -> ObjectiveEvaluation {
        let context = E2eContext::from_client(iii_sdk::IIIClient::new("ws://127.0.0.1:1"));
        let mut observation = ScenarioObservation::for_test(
            crate::scenarios::ScenarioId::MinimalPath,
            "control",
            transcript,
            response,
            vec![CapturedDeliverable {
                id: DELIVERABLE_ID.to_string(),
                kind: "state_record".to_string(),
                content: json!({ "state": state }).into(),
                invariants: Vec::new(),
                provenance: Vec::new(),
            }],
        );
        observation.metrics = SessionMetricsResponse::from_normalized(SessionMetricsPayload {
            root_session_id: "e2e_control".into(),
            complete: true,
            totals: SessionUsageTotals {
                sessions: 1,
                turns,
                ..Default::default()
            },
            by_session: Vec::new(),
            traces: None,
        });
        MinimalPath
            .evaluate(&context, &observation, "control")
            .await
            .unwrap()
    }

    /// One assistant message per model turn, each call answered without error.
    fn transcript(turns: &[&[(&str, Value)]]) -> Value {
        let mut messages = Vec::new();
        for (turn, calls) in turns.iter().enumerate() {
            let id = |index: usize| format!("call-{turn}-{index}");
            let content: Vec<Value> = (calls.iter().enumerate())
                .map(|(index, (function_id, arguments))| {
                    json!({
                        "type": "function_call", "id": id(index),
                        "function_id": function_id, "arguments": arguments,
                    })
                })
                .collect();
            messages.push(json!({ "message": { "role": "assistant", "content": content } }));
            for (index, (function_id, _)) in calls.iter().enumerate() {
                messages.push(json!({ "message": {
                    "role": "function_result", "function_call_id": id(index),
                    "function_id": function_id, "is_error": false,
                } }));
            }
        }
        json!({ "messages": messages })
    }

    fn exact_write() -> (&'static str, Value) {
        let expected = expected(crate::scenarios::ScenarioId::MinimalPath.canonical_seed());
        (
            "state::set",
            json!({ "scope": scope("control"), "key": KEY, "value": expected }),
        )
    }

    fn contract_fetch() -> (&'static str, Value) {
        (
            "engine::functions::info",
            json!({ "function_id": "state::set" }),
        )
    }

    fn points(evaluation: &ObjectiveEvaluation) -> u16 {
        (evaluation.awards.iter())
            .filter_map(|award| award.awarded.map(u16::from))
            .sum()
    }

    /// The null delivery (a text-only reply, nothing written) and the
    /// reference one: the contract fetched, as the harness asks before a
    /// first use, then the exact write, then the confirmation, in three turns.
    pub(crate) async fn controls() -> [ObjectiveEvaluation; 2] {
        let expected = expected(crate::scenarios::ScenarioId::MinimalPath.canonical_seed());
        let reference = transcript(&[&[contract_fetch()], &[exact_write()]]);
        [
            evaluation_of(json!({ "messages": [] }), 1, baseline(), "done").await,
            evaluation_of(reference, 3, expected, "Stored. MIN-DONE").await,
        ]
    }

    /// A directory search and a contract fetch, each in its own turn, cost
    /// no call and no turn; a call that is not discovery still costs 60.
    #[tokio::test]
    async fn function_discovery_costs_nothing_but_another_call_does() {
        let expected = expected(crate::scenarios::ScenarioId::MinimalPath.canonical_seed());
        let [_, reference] = controls().await;
        assert_eq!(points(&reference), 100);
        let search = ("directory::search_functions", json!({ "query": "state" }));
        let scouted = transcript(&[&[search], &[contract_fetch()], &[exact_write()]]);
        let scouted = evaluation_of(scouted, 4, expected.clone(), "Stored. MIN-DONE").await;
        assert_eq!(points(&scouted), 100);
        let skill = ("directory::skills::get", json!({ "id": "state" }));
        let strayed = transcript(&[&[skill], &[exact_write()]]);
        let strayed = evaluation_of(strayed, 3, expected, "Stored. MIN-DONE").await;
        assert_eq!(points(&strayed), 40);
    }

    #[test]
    fn materialized_case_carries_the_seeded_expected_value() {
        let materialized = crate::scenarios::ScenarioId::MinimalPath
            .materialize("case", 7)
            .unwrap();
        assert_eq!(materialized.case.scenario_id, ID);
        assert_eq!(materialized.case.seed, 7);
        assert_eq!(materialized.case.inputs["expected"]["case_seed"], 7);
        assert!(materialized.spec.prompt.contains("e2e-minimal-case"));
        assert!(materialized.spec.prompt.contains("\"case_seed\":7"));
    }

    #[test]
    fn criteria_weights_total_one_hundred() {
        let spec = MinimalPath.spec("run");
        spec.validate().unwrap();
        assert_eq!(spec.criteria.len(), ASSESSMENTS.len());
    }
}
