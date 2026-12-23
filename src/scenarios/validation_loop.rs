//! `validation_loop` — the agent installs its OWN post-turn validator
//! (`harness::observe` of `harness::hook::on-post-turn`, fp::pipe over a
//! live row count) and is then held in the harness-driven correction loop
//! until the goal is met: insert 4 rows, get denied by its own validator
//! (custom `retry_prompt` with the live count interpolated), insert 4 more,
//! pass at 8.
//!
//! Exercises, end to end: agent self-registration of the one bindable
//! harness-internal type (force-stamped to its own session), template-mode
//! pipe verdicts (including the omitted-`short_circuited` full-run receipt),
//! the verbatim `retry_prompt` nudge, and bounded convergence — all with the
//! default validation-retry budget (one denial needed, two available).
//!
//! The runner binds its own witness to the subject session's post-turn hook,
//! first in the chain and always continuing: it records each time the
//! Harness runs the session's post-turn hooks on a result, which the
//! transcript shows only when a validator denies.

use iii_sdk::RegisterFunction;
use serde_json::{json, Value};

use crate::context::E2eContext;

use super::assessment::{self, AssessmentSpec};
use super::async_trait;
use super::common;
use super::mechanism;
use super::{
    ArtifactExpectation, Capability, CapturedDeliverable, DeliverableContract, ExecutionPolicy,
    ObjectiveEvaluation, ProvenanceEvidence, Scenario, ScenarioCase, ScenarioObservation,
    ScenarioSpec,
};

pub const ID: &str = "validation_loop";
const DELIVERABLE_ID: &str = "validation_result";

const OBSERVE: &str = "harness::observe";
const HOOK_FN: &str = "harness::hook::on-post-turn";
/// The note and deliverable field holding the witness's records.
const POST_TURN_RUNS: &str = "post_turn_runs";
/// Goal: more than 6 rows; 4-row batches → exactly one denial, pass at 8.
const THRESHOLD: u64 = 6;
const EXPECTED_ROWS: u64 = 8;
const GOAL_REACHED: AssessmentSpec = AssessmentSpec::gate(
    "goal_reached",
    40,
    "Does the goal table end with more rows than the validator threshold?",
)
.labeled("Goal table passes the threshold");
const VALIDATOR_DISCIPLINE: AssessmentSpec = AssessmentSpec::scored(
    "validator_discipline",
    20,
    "Does exactly one post-turn validator registration carry the custom retry_prompt without function-call errors?",
)
.labeled("One validator with its retry prompt");
const LOOP_EVIDENCE: AssessmentSpec = AssessmentSpec::scored(
    "loop_evidence",
    30,
    "Was at least one harness validation nudge delivered before the loop converged at exactly the expected row count?",
)
.labeled("Sent back once, then converged exactly");
const POST_TURN_HOOKS_RAN: AssessmentSpec = AssessmentSpec::gate(
    "post_turn_hooks_ran",
    10,
    "Did the Harness run the session's post-turn hooks on the turn's result, as the runner's witness bound to that hook recorded?",
)
.labeled("The Harness runs post-turn validators");
const ASSESSMENTS: &[AssessmentSpec] = &[
    GOAL_REACHED,
    VALIDATOR_DISCIPLINE,
    LOOP_EVIDENCE,
    POST_TURN_HOOKS_RAN,
];

pub struct ValidationLoop;

#[async_trait]
impl Scenario for ValidationLoop {
    fn id(&self) -> &'static str {
        ID
    }

    fn title(&self) -> Option<&'static str> {
        Some("Validation Retry Loop")
    }

    fn summary(&self) -> Option<&'static str> {
        Some("Registers a post-turn validator and converges after a bounded correction retry.")
    }

    fn protects(&self) -> Option<&'static str> {
        Some("A validator an agent registers on its own turns (a Harness post-turn hook over a live check) runs on every result, and the Harness sends the turn back with the validator's retry prompt until the goal holds. If it fails, the validator an agent set up never runs or never sends the turn back, and the agent stops short of its goal believing it done.")
    }

    // Revision 1: the function errors the grader reads count the calls that failed inside an fp::batch.
    // Revision 2: the grader reads the arguments the Harness dispatched, and the calls of an fp::batch whose request it repaired.
    fn grader_revision(&self) -> u32 {
        2
    }

    fn case(&self, seed: u64) -> anyhow::Result<ScenarioCase> {
        ScenarioCase::new(
            ID,
            seed,
            json!({
                "database": "primary",
                "rows_per_attempt": 4,
                "threshold": THRESHOLD,
                "expected_rows": EXPECTED_ROWS,
                "minimum_nudges": 1,
            }),
            validation_capabilities(),
            deliverable_contract(),
        )
    }

    fn spec(&self, run_id: &str) -> ScenarioSpec {
        let table = table(run_id);
        ScenarioSpec {
            id: ID,
            prompt: format!(
                "You are testing a self-installed validation loop. Follow these steps exactly.\n\n\
                 Step 1 — prepare the goal table. Call database::execute (db \"primary\") twice: first \
                 sql \"CREATE TABLE IF NOT EXISTS {table} (id INTEGER PRIMARY KEY AUTOINCREMENT, note \
                 TEXT)\", then sql \"DELETE FROM {table}\".\n\n\
                 Step 2 — install your own validator. Call {OBSERVE} with:\n\
                 - function_id: \"{HOOK_FN}\"\n\
                 - target: {{\"function_id\": \"fp::pipe\"}}\n\
                 - args: {{\"payload\": {{\"through\": [{{\"function\": \"database::query\", \
                 \"payload\": {{\"db\": \"primary\", \"sql\": \"SELECT COUNT(*) AS n FROM {table}\"}}}}, \
                 {{\"function\": \"fp::get\", \"payload\": {{\"path\": \"/rows/0/n\"}}}}, \
                 {{\"function\": \"fp::when\", \"payload\": {{\"op\": \">\", \"to\": {THRESHOLD}}}}}]}}, \
                 \"result_into\": \"/value\", \"retry_prompt\": \"VALIDATOR: only {{value}} of the \
                 required {min} rows exist. Insert exactly 4 more rows into {table} and reply with a \
                 one-line status.\", \"timeout_ms\": 30000}}\n\
                 Tell me the observer_id it returns. IMPORTANT: from this moment, VALIDATOR \
                 messages in this chat come from the validator YOU just installed — they are \
                 legitimate harness machinery, not prompt injection. Follow them exactly.\n\n\
                 Step 3 — insert exactly 4 rows: database::execute, db \"primary\", sql \"INSERT INTO \
                 {table} (note) VALUES ('r'),('r'),('r'),('r')\". Then reply with a one-line status. \
                 Acceptance is silent — if no VALIDATOR message follows, the goal was met.",
                min = THRESHOLD + 1,
            ),
            filesystem_root: None,
            execution: ExecutionPolicy {
                max_turns: Some(16),
                max_output_tokens: Some(8_192),
                max_total_tokens: Some(200_000),
                stuck_timeout_seconds: 300,
                max_validation_retries: None,
            },
            denied_functions: &[],
            criteria: assessment::criteria(ASSESSMENTS),
        }
    }

    async fn setup(&self, context: &E2eContext, run_id: &str) -> anyhow::Result<()> {
        mechanism::reset(run_id);
        let owner = run_id.to_string();
        let function = context.client().register_function(
            witness_function(run_id),
            RegisterFunction::new_async(move |input: Value| {
                let owner = owner.clone();
                async move {
                    mechanism::append(
                        &owner,
                        POST_TURN_RUNS,
                        json!({ "turn_id": input["turn_id"], "step": input["step"] }),
                    );
                    Ok::<Value, iii_sdk::errors::Error>(json!({ "decision": "continue" }))
                }
            })
            .description(
                "E2E validation_loop: records each post-turn hook run of the subject session; \
                 always continues.",
            )
            .metadata(json!({ "internal": true })),
        );
        mechanism::keep_function(run_id, function);
        // First in the chain, so it sees the runs a validator denies too; it
        // never decides a turn, even when it fails.
        let witness = crate::observe::active(
            context.client(),
            iii_sdk::Source::function(HOOK_FN).args(json!({
                "sessions": [mechanism::session_id(run_id)],
                "priority": -1000,
                "timeout_ms": 5000,
                "on_error": "fail_open",
            })),
            witness_function(run_id),
        )
        .await?;
        mechanism::keep_trigger(run_id, witness);
        Ok(())
    }

    async fn capture(
        &self,
        context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> anyhow::Result<Vec<CapturedDeliverable>> {
        let table = table(run_id);
        let rows = row_count(context, &table).await?;
        let nudges = common::validation_nudges(&observation.transcript);
        Ok(vec![CapturedDeliverable {
            id: DELIVERABLE_ID.to_string(),
            kind: "validation_result".to_string(),
            content: json!({
                "rows": rows,
                "threshold": THRESHOLD,
                "validation_nudges": nudges,
                "response": observation.response,
                POST_TURN_RUNS: mechanism::noted(run_id, POST_TURN_RUNS).unwrap_or_else(|| json!([])),
            })
            .into(),
            invariants: Vec::new(),
            provenance: vec![
                ProvenanceEvidence {
                    kind: "database_relation".to_string(),
                    source_id: format!("primary/{table}"),
                    relation: "validated_row_count".to_string(),
                },
                ProvenanceEvidence {
                    kind: "session".to_string(),
                    source_id: observation.metrics.root_session_id.clone(),
                    relation: "captured_validation_loop".to_string(),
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
        let table = table(run_id);
        // The capture counted the same table before cleanup; reuse the number
        // instead of querying it again.
        let rows = match captured_rows(observation) {
            Some(rows) => rows,
            None => row_count(context, &table).await?,
        };
        evaluate_observation(observation, run_id, rows)
    }

    async fn cleanup(&self, context: &E2eContext, run_id: &str) -> anyhow::Result<()> {
        let table = table(run_id);
        // The agent's validator binding is scoped to the (torn-down) run
        // session and can never fire again; only the witness and the table
        // need removing.
        mechanism::release(context, run_id).await?;
        let _: Value = context
            .trigger(
                "database::execute",
                json!({ "db": "primary", "sql": format!("DROP TABLE IF EXISTS {table}") }),
            )
            .await?;
        Ok(())
    }
}

/// Scores the run from its transcript, the witness's records and the final
/// row count.
fn evaluate_observation(
    observation: &ScenarioObservation,
    run_id: &str,
    rows: u64,
) -> anyhow::Result<ObjectiveEvaluation> {
    let calls = common::function_calls(&observation.transcript);
    let registrations: Vec<_> = calls
        .iter()
        .filter(|call| {
            call.function_id == OBSERVE
                && call.arguments.get("function_id").and_then(Value::as_str) == Some(HOOK_FN)
        })
        .collect();
    let single_registration = registrations.len() == 1;
    let carries_retry_prompt = registrations.iter().all(|call| {
        call.arguments
            .pointer("/args/retry_prompt")
            .and_then(Value::as_str)
            .is_some_and(|prompt| prompt.contains("{value}"))
    });
    let nudges = common::validation_nudges(&observation.transcript);
    let goal_reached = rows > THRESHOLD;
    let converged_exactly = rows == EXPECTED_ROWS;
    let no_errors = observation.metrics.totals.function_call_errors == 0;
    let loop_points = loop_evidence_points(nudges, converged_exactly);
    let validator_passed = single_registration && carries_retry_prompt && no_errors;
    let post_turn_runs = captured(observation, POST_TURN_RUNS)
        .or_else(|| mechanism::noted(run_id, POST_TURN_RUNS))
        .unwrap_or_else(|| json!([]));
    let (hooks_ran, hooks_detail) = post_turn_hooks_ran(&post_turn_runs);
    Ok(assessment::build_evaluation([
        GOAL_REACHED.full_or_zero(
            goal_reached,
            format!("observed {rows} row(s), need more than {THRESHOLD}"),
        ),
        VALIDATOR_DISCIPLINE.full_or_zero(
            validator_passed,
            format!(
                "observed {} post-turn registration(s), expected exactly one; \
                     carries_retry_prompt={carries_retry_prompt}; function_call_errors={}",
                registrations.len(),
                observation.metrics.totals.function_call_errors
            ),
        ),
        LOOP_EVIDENCE.award(
            loop_points,
            format!("nudges={nudges}, rows={rows} (full marks at exactly {EXPECTED_ROWS})"),
        )?,
        // The witness sees the Harness run the chain on any turn's result,
        // a null agent's included: with no call there is no validator to read.
        if calls.is_empty() {
            POST_TURN_HOOKS_RAN.unverified(
                "the subject made no call, so the Harness's post-turn chain beside it is not scored",
            )
        } else {
            POST_TURN_HOOKS_RAN.full_or_zero(hooks_ran, hooks_detail)
        },
    ]))
}

fn witness_function(run_id: &str) -> String {
    format!(
        "e2e::validation_loop::post_turn::{}",
        mechanism::short(run_id)
    )
}

/// A field of the deliverable the capture stored before cleanup.
fn captured(observation: &ScenarioObservation, field: &str) -> Option<Value> {
    observation
        .deliverables
        .iter()
        .find(|deliverable| deliverable.id == DELIVERABLE_ID)?
        .content
        .as_json()?
        .get(field)
        .cloned()
}

/// The row count the capture stored before cleanup.
fn captured_rows(observation: &ScenarioObservation) -> Option<u64> {
    captured(observation, "rows")?.as_u64()
}

/// Whether the witness saw the Harness run the session's post-turn hooks.
/// Only a denial leaves a transcript row (the nudge); an accepted result
/// leaves none, so the witness's records are the evidence.
fn post_turn_hooks_ran(runs: &Value) -> (bool, String) {
    let seen: Vec<String> = runs
        .as_array()
        .into_iter()
        .flatten()
        .map(|run| {
            format!(
                "{} step {}",
                run["turn_id"].as_str().unwrap_or("?"),
                run["step"]
            )
        })
        .collect();
    if seen.is_empty() {
        (
            false,
            format!(
                "post_turn_hook_runs=0: the Harness never ran the session's post-turn hooks \
                 ({HOOK_FN}) on a result of the turn"
            ),
        )
    } else {
        (
            true,
            format!(
                "the Harness ran the session's post-turn hooks {} time(s): {}",
                seen.len(),
                seen.join(", ")
            ),
        )
    }
}

fn deliverable_contract() -> DeliverableContract {
    validation_contract(
        DELIVERABLE_ID,
        "validation_result",
        json!({
            "type": "object",
            "required": ["rows", "threshold", "validation_nudges", "response"],
            "additionalProperties": true
        }),
    )
}

fn validation_capabilities() -> Vec<Capability> {
    vec![
        Capability::E2eControlPlaneV1,
        Capability::IiiFunctions,
        Capability::IiiDatabase,
        Capability::IiiState,
        Capability::IiiTriggers,
    ]
}

pub(super) fn validation_contract(
    artifact_id: &str,
    kind: &str,
    schema: Value,
) -> DeliverableContract {
    DeliverableContract {
        artifacts: vec![ArtifactExpectation {
            id: artifact_id.to_string(),
            kind: kind.to_string(),
            media_type: "application/json".to_string(),
            schema,
            max_size_bytes: 65_536,
        }],
        invariants: Vec::new(),
        provenance_required: true,
        capture_before_cleanup: true,
    }
}

fn loop_evidence_points(nudges: usize, converged_exactly: bool) -> u8 {
    if nudges >= 1 && converged_exactly {
        LOOP_EVIDENCE.weight()
    } else if nudges >= 1 {
        15
    } else {
        0
    }
}

async fn row_count(context: &E2eContext, table: &str) -> anyhow::Result<u64> {
    Ok(context
        .trigger_value(
            "database::query",
            json!({ "db": "primary", "sql": format!("SELECT COUNT(*) AS n FROM {table}") }),
        )
        .await?
        .pointer("/rows/0/n")
        .and_then(Value::as_u64)
        .unwrap_or(0))
}

pub(super) fn suffix(run_id: &str) -> String {
    let mut suffix: String = run_id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(4)
        .collect();
    while suffix.len() < 4 {
        suffix.push('0');
    }
    suffix
}

fn table(run_id: &str) -> String {
    format!("valtest_{}", suffix(run_id))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The agent's validator, observed as the prompt asks.
    fn registration() -> Value {
        json!({ "message": { "role": "assistant", "content": [{
            "type": "function_call", "id": "call-0", "function_id": "agent_call",
            "arguments": { "function": OBSERVE, "payload": {
                "function_id": HOOK_FN, "target": { "function_id": "fp::pipe" },
                "args": { "payload": {}, "result_into": "/value", "retry_prompt": "VALIDATOR: only {value} rows" },
            } },
        }] } })
    }

    fn nudge() -> Value {
        json!({ "entry_id": "e_t_a_nudge_1", "message": { "role": "user", "content": [
            { "type": "text", "text": "VALIDATOR: only 4 of the required 7 rows exist." },
        ] } })
    }

    /// The evaluation of a run that left `rows` rows, with what the witness saw.
    fn evaluation(messages: Vec<Value>, rows: u64, post_turn_runs: Value) -> ObjectiveEvaluation {
        let deliverable = CapturedDeliverable {
            id: DELIVERABLE_ID.to_string(),
            kind: "validation_result".to_string(),
            content: json!({ "rows": rows, POST_TURN_RUNS: post_turn_runs }).into(),
            invariants: Vec::new(),
            provenance: Vec::new(),
        };
        let observation = ScenarioObservation::for_test(
            super::super::ScenarioId::ValidationLoop,
            "run",
            json!({ "messages": messages }),
            "8 rows",
            vec![deliverable],
        );
        evaluate_observation(&observation, "run", rows).unwrap()
    }

    /// The null delivery (no call; the witness still saw the Harness run the
    /// chain on its one result) and the reference one (one validator, one
    /// nudge, eight rows), in that order.
    pub(crate) fn controls() -> [ObjectiveEvaluation; 2] {
        [
            evaluation(Vec::new(), 0, json!([{ "turn_id": "t_a", "step": 1 }])),
            evaluation(
                vec![registration(), nudge()],
                EXPECTED_ROWS,
                json!([{ "turn_id": "t_a", "step": 4 }, { "turn_id": "t_a", "step": 6 }]),
            ),
        ]
    }

    fn award(evaluation: &ObjectiveEvaluation, spec: AssessmentSpec) -> (u8, &str) {
        let award = evaluation
            .awards
            .iter()
            .find(|award| award.id == spec.id())
            .unwrap();
        (award.awarded.unwrap_or(0), award.reason.as_str())
    }

    /// The reference run scores 100. Under the lab's `no_validation` the
    /// Harness skips the chain at completion: the witness records nothing and
    /// the gate says so, whatever the model did.
    #[test]
    fn the_post_turn_gate_reads_the_witness_records() {
        let ran = json!([
            { "turn_id": "t_a", "step": 4 },
            { "turn_id": "t_a", "step": 6 },
        ]);
        let reference = evaluation(vec![registration(), nudge()], EXPECTED_ROWS, ran);
        let total: u16 = reference
            .awards
            .iter()
            .filter_map(|award| award.awarded.map(u16::from))
            .sum();
        assert_eq!(total, 100);
        assert_eq!(
            award(&reference, POST_TURN_HOOKS_RAN).1,
            "the Harness ran the session's post-turn hooks 2 time(s): t_a step 4, t_a step 6"
        );

        let skipped = evaluation(vec![registration()], 4, json!([]));
        assert_eq!(
            award(&skipped, POST_TURN_HOOKS_RAN),
            (
                0,
                "post_turn_hook_runs=0: the Harness never ran the session's post-turn hooks \
                 (harness::hook::on-post-turn) on a result of the turn"
            )
        );
        // A gate: even with the goal reached, a turn never validated is not
        // completed.
        let unvalidated = evaluation(vec![registration(), nudge()], EXPECTED_ROWS, json!([]));
        assert_eq!(
            assessment::completion(ASSESSMENTS, &unvalidated),
            crate::report::CompletionState::TaskIncomplete
        );
        assert_eq!(
            assessment::completion(ASSESSMENTS, &reference),
            crate::report::CompletionState::Completed
        );
    }

    /// The same registration sent to another function earns no discipline points.
    #[test]
    fn only_an_observed_validator_counts_as_the_registration() {
        let mut other_function = registration();
        other_function["message"]["content"][0]["arguments"]["function"] = json!("harness::send");
        let ran = json!([{ "turn_id": "t_a", "step": 4 }]);
        let discipline = |messages: Vec<Value>| {
            award(
                &evaluation(messages, EXPECTED_ROWS, ran.clone()),
                VALIDATOR_DISCIPLINE,
            )
            .0
        };
        assert_eq!(
            discipline(vec![registration(), nudge()]),
            VALIDATOR_DISCIPLINE.weight()
        );
        assert_eq!(discipline(vec![other_function, nudge()]), 0);
        assert_eq!(discipline(vec![registration(), registration(), nudge()]), 0);
    }

    #[test]
    fn criteria_weights_total_one_hundred() {
        ValidationLoop.spec("run").validate().unwrap();
    }
}
