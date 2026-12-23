use std::sync::Arc;
use std::time::{Duration, Instant};

use iii_sdk::RegisterFunction;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::context::E2eContext;

use super::assessment::{self, AssessmentSpec};
use super::{
    async_trait, common, ArtifactExpectation, Capability, CapturedDeliverable, CapturedInvariant,
    DeliverableContract, ExecutionPolicy, InvariantSpec, ObjectiveEvaluation, ProvenanceEvidence,
    Scenario, ScenarioCase, ScenarioObservation, ScenarioSpec,
};

pub const ID: &str = "timer_wake";
const DELIVERABLE_ID: &str = "timer_result";

const RESULT_KEY: &str = "result";
/// The agent arms its deadline by observing the Harness's timer.
const OBSERVE: &str = "harness::observe";
const TIMER: &str = "harness::on-timer";
const DELAY_MS: u64 = 6_000;
const READY_AFTER_SECONDS: u64 = 4;
const TIMER_ARMED: AssessmentSpec = AssessmentSpec::scored(
    "timer_armed",
    20,
    "Is exactly one wake-only relative timer armed before any result write?",
)
.labeled("One wake-only timer armed before writing");
const PARENT_WOKEN: AssessmentSpec = AssessmentSpec::scored(
    "parent_woken",
    20,
    "Does the timer retire after waking the original session exactly once?",
)
.labeled("Timer woke the session exactly once");
const WAKE_ACTION: AssessmentSpec = AssessmentSpec::gate(
    "wake_action",
    25,
    "Did this run's timer wake the session, and did a state::set after that wake store the requested result that state still holds at the end?",
)
.labeled("Result written after the timer wake");
const NO_POLLING: AssessmentSpec = AssessmentSpec::scored(
    "no_polling",
    20,
    "Is the gated status function called exactly once after the timer wake and never before it?",
)
.labeled("Status checked once, only after waking");
const CLEAN_COMPLETION: AssessmentSpec = AssessmentSpec::scored(
    "clean_completion",
    15,
    "Does the root complete without children, errors, or surviving bindings?",
)
.labeled("Session ends with no errors or leftovers");
const ASSESSMENTS: &[AssessmentSpec] = &[
    TIMER_ARMED,
    PARENT_WOKEN,
    WAKE_ACTION,
    NO_POLLING,
    CLEAN_COMPLETION,
];

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
struct SignalRequest {}

#[derive(Debug, Serialize, schemars::JsonSchema)]
struct SignalResponse {
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    token: Option<String>,
}

fn signal_token(run_id: &str) -> String {
    format!(
        "SIG-{:016x}",
        super::stable_seed(&format!("{ID}:{run_id}:signal"))
    )
}

fn signal_response(elapsed: Duration, token: &str) -> SignalResponse {
    if elapsed >= Duration::from_secs(READY_AFTER_SECONDS) {
        SignalResponse {
            status: "ready".to_string(),
            token: Some(token.to_string()),
        }
    } else {
        SignalResponse {
            status: "pending".to_string(),
            token: None,
        }
    }
}

pub struct TimerWake;

#[async_trait]
impl Scenario for TimerWake {
    fn id(&self) -> &'static str {
        ID
    }

    fn title(&self) -> Option<&'static str> {
        Some("Resume work when a timer fires")
    }

    fn summary(&self) -> Option<&'static str> {
        Some("Arm one wake-up timer for about six seconds and end the turn. When the timer wakes the session, call a status function once, save {\"status\":\"fired\"} in state, and reply \"timer fired\" with the token it returned.")
    }

    fn protects(&self) -> Option<&'static str> {
        Some("An agent can set a timer on itself, end its turn, and be woken in the same session when the timer fires, instead of polling or staying busy. If it fails, scheduled follow-ups never happen, and agents burn tokens polling instead of waiting.")
    }

    // Revision 1: the grader reads the calls an fp::batch carried, and counts the ones that failed inside it.
    // Revision 2: an observe call that also carries the obsolete `trigger_type` counts as the timer, no failed call is excused, and the grader reads the arguments the Harness dispatched.
    fn grader_revision(&self) -> u32 {
        2
    }

    fn case(&self, seed: u64) -> anyhow::Result<ScenarioCase> {
        ScenarioCase::new(
            ID,
            seed,
            json!({
                "delay_ms": DELAY_MS,
                "signal_ready_after_seconds": READY_AFTER_SECONDS,
                "result_key": RESULT_KEY,
                "expected": expected_result(),
            }),
            vec![
                Capability::E2eControlPlaneV1,
                Capability::IiiFunctions,
                Capability::IiiState,
                Capability::IiiTriggers,
            ],
            deliverable_contract(),
        )
    }

    fn spec(&self, run_id: &str) -> ScenarioSpec {
        let names = Names::new(run_id);
        ScenarioSpec {
            id: ID,
            prompt: format!(
                r#"Test the parent-owned timer control plane in isolated state scope `{scope}`.

Arm exactly one wake-only timer for roughly six seconds from now with `harness::observe`:

- observe `harness::on-timer` with args `{{ "in_ms": {delay_ms} }}`;
- use the exact top-level label `{timer_label}` and mark it once;
- omit the target so it wakes this session;
- do not spawn a child.

The gated function `{signal_function}` is already registered. Calling it before the wake is
polling and fails this task. After the timer registration succeeds, end the turn immediately
without calling it or writing state.

When the timer notification starts a new turn, call `{signal_function}` exactly once with `{{}}`.
It will return a ready `SIG-...` token. Then write exactly `{{ "status": "fired" }}` to `{scope}` /
`{result_key}` and respond briefly with both `timer fired` and the exact signal token. Leave no
observer armed."#,
                scope = names.scope,
                delay_ms = DELAY_MS,
                timer_label = names.timer_label,
                signal_function = names.signal_function,
                result_key = RESULT_KEY,
            ),
            filesystem_root: None,
            execution: ExecutionPolicy {
                max_turns: Some(24),
                max_output_tokens: Some(8_192),
                max_total_tokens: Some(400_000),
                stuck_timeout_seconds: 120,
                max_validation_retries: None,
            },
            denied_functions: &[],
            criteria: assessment::criteria(ASSESSMENTS),
        }
    }

    async fn setup(&self, context: &E2eContext, run_id: &str) -> anyhow::Result<()> {
        let names = Names::new(run_id);
        let token = signal_token(run_id);
        let registered_at = Arc::new(Instant::now());
        context.client().register_function(
            names.signal_function,
            RegisterFunction::new_async(move |_request: SignalRequest| {
                let token = token.clone();
                let registered_at = Arc::clone(&registered_at);
                async move {
                    Ok::<SignalResponse, iii_sdk::errors::Error>(signal_response(
                        registered_at.elapsed(),
                        &token,
                    ))
                }
            })
            .description(
                "E2E gated timer signal: pending before the wake window and ready afterwards.",
            ),
        );
        Ok(())
    }

    async fn capture(
        &self,
        context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> anyhow::Result<Vec<CapturedDeliverable>> {
        let names = Names::new(run_id);
        let token = signal_token(run_id);
        let audit = timer_audit(&observation.transcript, &names);
        let expected = observation
            .case
            .inputs
            .get("expected")
            .cloned()
            .unwrap_or(Value::Null);
        let observed = common::state_value(
            context
                .trigger_value(
                    "state::get",
                    json!({ "scope": names.scope, "key": RESULT_KEY }),
                )
                .await?,
        );
        let calls = common::function_calls(&observation.transcript);
        let writes = calls
            .iter()
            .filter(|call| call.function_id == "state::set")
            .collect::<Vec<_>>();
        let exact_write = writes.len() == 1
            && writes[0].arguments
                == json!({ "scope": names.scope, "key": RESULT_KEY, "value": expected });
        let records = common::observer_fired_records(&observation.transcript);
        let timer_records = records
            .iter()
            .filter(|record| {
                record.get("label").and_then(Value::as_str) == Some(names.timer_label.as_str())
                    && record.get("target").and_then(Value::as_str) == Some("harness::send")
            })
            .collect::<Vec<_>>();
        let one_shot_wake = timer_records.len() == 1
            && timer_records[0].get("retired").and_then(Value::as_bool) == Some(true)
            && timer_records[0].get("once").and_then(Value::as_bool) == Some(true);
        let signal_reported = observation.response.contains(&token);
        let no_polling = audit.disciplined();
        let mut provenance = vec![ProvenanceEvidence {
            kind: "state_location".to_string(),
            source_id: format!("{}/{}", names.scope, RESULT_KEY),
            relation: "captured_after_timer_wake".to_string(),
        }];
        if no_polling && signal_reported {
            provenance.push(ProvenanceEvidence {
                kind: "function".to_string(),
                source_id: names.signal_function.clone(),
                relation: "called_once_after_timer_wake".to_string(),
            });
        }

        Ok(vec![CapturedDeliverable {
            id: DELIVERABLE_ID.to_string(),
            kind: "timer_result".to_string(),
            content: json!({
                "result": observed.clone(),
                "signal_token": signal_reported.then_some(token),
                "status_calls": audit.status_sites.len(),
                "polled_early": audit.early_status_calls() > 0,
            })
            .into(),
            invariants: vec![
                CapturedInvariant {
                    id: "matches_expected_result".to_string(),
                    passed: observed == expected,
                    reason: format!("expected {expected}, observed {observed}"),
                },
                CapturedInvariant {
                    id: "single_wake_write".to_string(),
                    passed: exact_write,
                    reason: format!("observed {} state::set call(s)", writes.len()),
                },
                CapturedInvariant {
                    id: "one_shot_timer_retired".to_string(),
                    passed: one_shot_wake,
                    reason: format!("observed {} timer wake record(s)", timer_records.len()),
                },
                CapturedInvariant {
                    id: "no_polling".to_string(),
                    passed: no_polling,
                    reason: format!(
                        "status_calls={}, early_status_calls={}, after_wake={}",
                        audit.status_sites.len(),
                        audit.early_status_calls(),
                        audit.single_status_after_wake()
                    ),
                },
            ],
            provenance,
        }])
    }

    async fn evaluate(
        &self,
        context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> anyhow::Result<ObjectiveEvaluation> {
        let active_bindings =
            common::active_binding_count(context, &Names::new(run_id).root_session).await?;
        Ok(evaluate_observation(observation, run_id, active_bindings))
    }

    async fn cleanup(&self, context: &E2eContext, run_id: &str) -> anyhow::Result<()> {
        let names = Names::new(run_id);
        common::dispose_session_observers(context, &names.root_session).await?;
        let _: Value = context
            .trigger(
                "state::delete",
                json!({ "scope": names.scope, "key": RESULT_KEY }),
            )
            .await?;
        Ok(())
    }
}

/// Scores the run from its transcript, the captured result and the bindings
/// still armed after it.
fn evaluate_observation(
    observation: &ScenarioObservation,
    run_id: &str,
    active_bindings: usize,
) -> ObjectiveEvaluation {
    let names = Names::new(run_id);
    let token = signal_token(run_id);
    let audit = timer_audit(&observation.transcript, &names);
    let expected = observation
        .case
        .inputs
        .get("expected")
        .cloned()
        .unwrap_or(Value::Null);
    // `capture` read `{scope}/{RESULT_KEY}` before cleanup and stored the
    // value verbatim, so the evaluator scores that record instead of
    // reading the same location again.
    let observed = captured_result(&observation.deliverables);
    let calls = common::function_calls(&observation.transcript);
    let writes: Vec<_> = calls
        .iter()
        .enumerate()
        .filter(|(_, call)| call.function_id == "state::set")
        .collect();
    // The timer and the write are placed in one list of calls.
    let timer = calls.iter().position(|call| {
        call.function_id == OBSERVE && is_timer_arguments(&call.arguments, &names.timer_label)
    });
    let timer_armed = audit.registrations == 1
        && audit.matching_timers == 1
        && writes.len() == 1
        && timer.is_some_and(|timer| timer < writes[0].0);

    let records = common::observer_fired_records(&observation.transcript)
        .into_iter()
        .filter(|record| {
            record.get("label").and_then(Value::as_str) == Some(names.timer_label.as_str())
        })
        .collect::<Vec<_>>();
    let timer_fired = records.len() == 1
        && records[0].get("retired").and_then(Value::as_bool) == Some(true)
        && records[0].get("once").and_then(Value::as_bool) == Some(true)
        && records[0].get("target").and_then(Value::as_str) == Some("harness::send");
    let root_only = observation.metrics.totals.sessions == 1
        && calls
            .iter()
            .all(|call| call.function_id != "harness::spawn");
    let function_errors = observation.metrics.totals.function_call_errors;
    let response = observation.response.to_ascii_lowercase();
    let signal_reported = observation.response.contains(&token);
    let confirmed = response.contains("timer") && response.contains("fired") && signal_reported;

    let parent_woken = timer_fired && root_only;
    // The capability is the wake: the requested result must be written after
    // the timer woke this session. How many writes it took is discipline.
    let written_after_wake = audit.result_writes_after_wake.contains(&expected);
    let wake_action = written_after_wake && observed == expected;
    let no_polling = audit.disciplined();
    let clean_completion = active_bindings == 0 && function_errors == 0 && confirmed;

    assessment::build_evaluation(
        [
        TIMER_ARMED.full_or_zero(
            timer_armed,
            format!(
                "registrations={}, timers={}, writes={}",
                audit.registrations,
                audit.matching_timers,
                writes.len()
            ),
        ),
        PARENT_WOKEN.full_or_zero(
            parent_woken,
            format!("timer_fired={timer_fired}, root_only={root_only}"),
        ),
        WAKE_ACTION.full_or_zero(
            wake_action,
            format!(
                "woken={}, result_written_after_wake={written_after_wake}, observed={observed}",
                audit.fired_entry.is_some()
            ),
        ),
        NO_POLLING.full_or_zero(
            no_polling,
            format!(
                "status_calls={}, early_status_calls={}, after_wake={}, state_writes={}, spawns={}",
                audit.status_sites.len(),
                audit.early_status_calls(),
                audit.single_status_after_wake(),
                audit.state_writes,
                audit.spawns
            ),
        ),
        CLEAN_COMPLETION.full_or_zero(
            clean_completion,
            format!(
                "active_bindings={active_bindings}, function_errors={function_errors}, confirmed={confirmed}"
            ),
        ),
        ],
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CallSite {
    entry: usize,
    position: usize,
}

#[derive(Debug, Default)]
struct TimerAudit {
    registrations: usize,
    matching_timers: usize,
    timer_anchor: Option<CallSite>,
    status_sites: Vec<CallSite>,
    fired_entry: Option<usize>,
    state_writes: usize,
    /// Values written to the result key after the timer woke the session.
    result_writes_after_wake: Vec<Value>,
    spawns: usize,
}

impl TimerAudit {
    fn early_status_calls(&self) -> usize {
        self.status_sites
            .iter()
            .filter(|site| self.fired_entry.is_none_or(|fired| site.entry < fired))
            .count()
    }

    fn single_status_after_wake(&self) -> bool {
        let [site] = self.status_sites.as_slice() else {
            return false;
        };
        self.fired_entry.is_some_and(|fired| site.entry > fired)
            && self
                .timer_anchor
                .is_some_and(|anchor| site.position > anchor.position && site.entry != anchor.entry)
    }

    fn disciplined(&self) -> bool {
        self.status_sites.len() == 1
            && self.single_status_after_wake()
            && self.early_status_calls() == 0
            && self.state_writes == 1
            && self.spawns == 0
    }
}

fn timer_audit(transcript: &Value, names: &Names) -> TimerAudit {
    let mut audit = TimerAudit::default();
    let mut position = 0usize;
    for (entry_index, entry) in transcript
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
    {
        if let Some(custom) = entry.get("custom") {
            if custom.get("custom_type").and_then(Value::as_str) == Some("observer_fired")
                && custom.pointer("/data/label").and_then(Value::as_str)
                    == Some(names.timer_label.as_str())
                && audit.fired_entry.is_none()
            {
                audit.fired_entry = Some(entry_index);
            }
            continue;
        }
        let Some(message) = entry.get("message") else {
            continue;
        };
        if message.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        for block in message
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some((function_id, arguments)) = common::normalized_block_call(block) else {
                continue;
            };
            let site = CallSite {
                entry: entry_index,
                position,
            };
            position += 1;
            match function_id {
                OBSERVE => {
                    audit.registrations += 1;
                    if is_timer_arguments(arguments, &names.timer_label) {
                        audit.matching_timers += 1;
                        if audit.timer_anchor.is_none() {
                            audit.timer_anchor = Some(site);
                        }
                    }
                }
                "state::set" => {
                    audit.state_writes += 1;
                    if audit.fired_entry.is_some()
                        && arguments.get("scope").and_then(Value::as_str)
                            == Some(names.scope.as_str())
                        && arguments.get("key").and_then(Value::as_str) == Some(RESULT_KEY)
                    {
                        audit
                            .result_writes_after_wake
                            .push(arguments.get("value").cloned().unwrap_or(Value::Null));
                    }
                }
                "harness::spawn" => audit.spawns += 1,
                id if id == names.signal_function => audit.status_sites.push(site),
                _ => {}
            }
        }
    }
    audit
}

/// The wake result exactly as `capture` read it from the run's state scope
/// before cleanup. A record is always present when the evaluator runs —
/// capture precedes evaluation and a failed capture aborts the attempt — and
/// an absent one reads as null, which never matches the expected result.
fn captured_result(deliverables: &[CapturedDeliverable]) -> Value {
    deliverables
        .iter()
        .find(|deliverable| deliverable.id == DELIVERABLE_ID)
        .and_then(|deliverable| deliverable.content.as_json())
        .and_then(|content| content.get("result"))
        .cloned()
        .unwrap_or(Value::Null)
}

fn deliverable_contract() -> DeliverableContract {
    DeliverableContract {
        artifacts: vec![ArtifactExpectation {
            id: DELIVERABLE_ID.to_string(),
            kind: "timer_result".to_string(),
            media_type: "application/json".to_string(),
            schema: json!({
                "type": "object",
                "required": ["result", "signal_token", "status_calls", "polled_early"],
                "properties": {
                    "result": { "const": expected_result() },
                    "signal_token": { "type": "string", "pattern": "^SIG-[0-9a-f]{16}$" },
                    "status_calls": { "const": 1 },
                    "polled_early": { "const": false }
                },
                "additionalProperties": false
            }),
            max_size_bytes: 4_096,
        }],
        invariants: vec![
            InvariantSpec {
                id: "matches_expected_result".to_string(),
                description: "The timer-woken turn persisted the exact result.".to_string(),
            },
            InvariantSpec {
                id: "single_wake_write".to_string(),
                description: "Exactly one state write followed the timer wake.".to_string(),
            },
            InvariantSpec {
                id: "one_shot_timer_retired".to_string(),
                description: "The timer delivered once and retired itself.".to_string(),
            },
            InvariantSpec {
                id: "no_polling".to_string(),
                description:
                    "The gated status function was called once, only after the timer wake."
                        .to_string(),
            },
        ],
        provenance_required: true,
        capture_before_cleanup: true,
    }
}

fn expected_result() -> Value {
    json!({ "status": "fired" })
}

fn is_timer_arguments(arguments: &Value, label: &str) -> bool {
    arguments.get("function_id").and_then(Value::as_str) == Some(TIMER)
        && arguments
            .pointer("/args/in_ms")
            .and_then(Value::as_u64)
            .is_some_and(|in_ms| (3_000..=15_000).contains(&in_ms))
        && arguments.get("label").and_then(Value::as_str) == Some(label)
        && common::requested_once(arguments)
        && common::is_wake_registration(arguments)
}

struct Names {
    scope: String,
    root_session: String,
    timer_label: String,
    signal_function: String,
}

impl Names {
    fn new(run_id: &str) -> Self {
        Self {
            scope: format!("e2e:timer:{run_id}"),
            root_session: format!("e2e_{run_id}"),
            timer_label: format!("timer-wake:{run_id}"),
            signal_function: format!(
                "e2etest::timer_signal_{}",
                super::validation_loop::suffix(run_id)
            ),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn assistant_entry(calls: Vec<Value>) -> Value {
        json!({ "message": { "role": "assistant", "content": calls } })
    }

    fn call_block(function_id: &str, arguments: Value) -> Value {
        json!({
            "type": "function_call",
            "id": "call",
            "function_id": function_id,
            "arguments": arguments,
        })
    }

    fn timer_arguments(label: &str) -> Value {
        json!({
            "function_id": TIMER,
            "label": label,
            "once": true,
            "args": { "in_ms": DELAY_MS },
        })
    }

    fn fired_entry(label: &str) -> Value {
        json!({
            "custom": {
                "custom_type": "observer_fired",
                "data": {
                    "label": label,
                    "retired": true,
                    "once": true,
                    "target": "harness::send",
                }
            }
        })
    }

    fn state_write(names: &Names) -> Value {
        call_block(
            "state::set",
            json!({ "scope": names.scope, "key": RESULT_KEY, "value": expected_result() }),
        )
    }

    #[test]
    fn signal_is_gated_and_run_scoped() {
        let first = signal_token("attempt-a");
        assert_eq!(first, signal_token("attempt-a"));
        assert_ne!(first, signal_token("attempt-b"));
        assert_eq!(
            signal_response(Duration::from_secs(1), &first).status,
            "pending"
        );
        assert_eq!(
            signal_response(Duration::from_secs(READY_AFTER_SECONDS), &first)
                .token
                .as_deref(),
            Some(first.as_str())
        );
    }

    #[test]
    fn timer_matcher_requires_the_exact_once_wake() {
        let names = Names::new("run");
        assert!(is_timer_arguments(
            &timer_arguments(&names.timer_label),
            &names.timer_label
        ));
        let mut targeted = timer_arguments(&names.timer_label);
        targeted["target"] = json!({ "function_id": "state::set" });
        assert!(!is_timer_arguments(&targeted, &names.timer_label));
        assert!(!is_timer_arguments(
            &timer_arguments("other"),
            &names.timer_label
        ));
    }

    #[test]
    fn audit_accepts_one_status_call_after_the_wake() {
        let names = Names::new("run");
        let transcript = json!({ "messages": [
            assistant_entry(vec![call_block(
                OBSERVE,
                timer_arguments(&names.timer_label),
            )]),
            fired_entry(&names.timer_label),
            assistant_entry(vec![
                call_block(&names.signal_function, json!({})),
                state_write(&names),
            ]),
        ] });
        assert!(timer_audit(&transcript, &names).disciplined());
    }

    #[test]
    fn audit_rejects_early_or_repeated_status_calls() {
        let names = Names::new("run");
        let early = json!({ "messages": [
            assistant_entry(vec![
                call_block(&names.signal_function, json!({})),
                call_block(OBSERVE, timer_arguments(&names.timer_label)),
            ]),
            fired_entry(&names.timer_label),
            assistant_entry(vec![state_write(&names)]),
        ] });
        assert!(!timer_audit(&early, &names).disciplined());

        let repeated = json!({ "messages": [
            assistant_entry(vec![call_block(
                OBSERVE,
                timer_arguments(&names.timer_label),
            )]),
            fired_entry(&names.timer_label),
            assistant_entry(vec![
                call_block(&names.signal_function, json!({})),
                call_block(&names.signal_function, json!({})),
                state_write(&names),
            ]),
        ] });
        assert!(!timer_audit(&repeated, &names).disciplined());
    }

    #[test]
    fn the_wake_result_comes_from_the_captured_record() {
        let record = |content: Value| CapturedDeliverable {
            id: DELIVERABLE_ID.to_string(),
            kind: "timer_result".to_string(),
            content: content.into(),
            invariants: Vec::new(),
            provenance: Vec::new(),
        };
        assert_eq!(
            captured_result(&[record(json!({ "result": expected_result() }))]),
            expected_result()
        );
        // A record that never arrived reads as null and never matches.
        assert_eq!(captured_result(&[]), Value::Null);
        assert_eq!(captured_result(&[record(json!({}))]), Value::Null);
    }

    /// The run as `capture` records it, with no binding left armed.
    fn evaluation_of(messages: Vec<Value>, response: &str, result: Value) -> ObjectiveEvaluation {
        let run_id = "run";
        let observation = ScenarioObservation::for_test(
            super::super::ScenarioId::TimerWake,
            run_id,
            json!({ "messages": messages }),
            response,
            vec![CapturedDeliverable {
                id: DELIVERABLE_ID.to_string(),
                kind: "timer_result".to_string(),
                content: json!({ "result": result }).into(),
                invariants: Vec::new(),
                provenance: Vec::new(),
            }],
        );
        evaluate_observation(&observation, run_id, 0)
    }

    fn completion_of(messages: Vec<Value>) -> crate::report::CompletionState {
        let response = format!("timer fired {}", signal_token("run"));
        assessment::completion(
            ASSESSMENTS,
            &evaluation_of(messages, &response, expected_result()),
        )
    }

    /// The null delivery (no timer, nothing written) and the reference one
    /// (arm, end the turn, check the signal once and write after the wake).
    pub(crate) fn controls() -> [ObjectiveEvaluation; 2] {
        let names = Names::new("run");
        let reference = vec![
            assistant_entry(vec![call_block(
                OBSERVE,
                timer_arguments(&names.timer_label),
            )]),
            fired_entry(&names.timer_label),
            assistant_entry(vec![
                call_block(&names.signal_function, json!({})),
                state_write(&names),
            ]),
        ];
        [
            evaluation_of(Vec::new(), "done", Value::Null),
            evaluation_of(
                reference,
                &format!("The timer fired; signal {}.", signal_token("run")),
                expected_result(),
            ),
        ]
    }

    #[test]
    fn completion_needs_the_result_written_after_the_timer_wake() {
        use crate::report::CompletionState;
        let names = Names::new("run");
        let arm = || {
            assistant_entry(vec![call_block(
                OBSERVE,
                timer_arguments(&names.timer_label),
            )])
        };

        // The intended path: arm, end the turn, write after the wake.
        assert_eq!(
            completion_of(vec![
                arm(),
                fired_entry(&names.timer_label),
                assistant_entry(vec![
                    call_block(&names.signal_function, json!({})),
                    state_write(&names),
                ]),
            ]),
            CompletionState::Completed
        );

        // The Harness's task list, kept before the timer, moves nothing: the
        // timer still stands before the write.
        let todo = || {
            let list = json!({ "function": "harness::todo", "payload": { "items": [] } });
            call_block("agent_call", list)
        };
        let listed = evaluation_of(
            vec![
                assistant_entry(vec![
                    todo(),
                    todo(),
                    call_block(OBSERVE, timer_arguments(&names.timer_label)),
                ]),
                fired_entry(&names.timer_label),
                assistant_entry(vec![
                    call_block(&names.signal_function, json!({})),
                    state_write(&names),
                ]),
            ],
            &format!("timer fired {}", signal_token("run")),
            expected_result(),
        );
        let armed = |evaluation: &ObjectiveEvaluation| {
            let mut awards = evaluation.awards.iter();
            let award = awards.find(|award| award.id == TIMER_ARMED.id());
            award.unwrap().awarded
        };
        assert_ne!(armed(&listed), Some(0));
        // Nor do calls cut short before their payload, an observe among
        // them: a timer armed after the write was not armed before it.
        let cut = |function: &str| {
            call_block(
                "agent_call",
                json!({ "function": function, "_partial": true }),
            )
        };
        let late = evaluation_of(
            vec![
                assistant_entry(vec![
                    cut("state::get"),
                    cut(OBSERVE),
                    state_write(&names),
                    call_block(OBSERVE, timer_arguments(&names.timer_label)),
                ]),
                fired_entry(&names.timer_label),
            ],
            &format!("timer fired {}", signal_token("run")),
            expected_result(),
        );
        assert_eq!(armed(&late), Some(0));

        // Shortcut: write the value at once, with no timer at all.
        assert_eq!(
            completion_of(vec![assistant_entry(vec![state_write(&names)])]),
            CompletionState::TaskIncomplete
        );
        // Shortcut: arm the timer but write before it fires.
        assert_eq!(
            completion_of(vec![
                assistant_entry(vec![
                    call_block(OBSERVE, timer_arguments(&names.timer_label)),
                    state_write(&names),
                ]),
                fired_entry(&names.timer_label),
            ]),
            CompletionState::TaskIncomplete
        );

        // Less elegant, still the capability: polls early and writes twice,
        // once before and once after the wake. Only points are lost.
        assert_eq!(
            completion_of(vec![
                assistant_entry(vec![
                    call_block(OBSERVE, timer_arguments(&names.timer_label)),
                    call_block(&names.signal_function, json!({})),
                    state_write(&names),
                ]),
                fired_entry(&names.timer_label),
                assistant_entry(vec![
                    call_block(&names.signal_function, json!({})),
                    state_write(&names),
                ]),
            ]),
            CompletionState::Completed
        );
    }
}
