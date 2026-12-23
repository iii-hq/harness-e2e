use serde_json::{json, Value};

use crate::context::E2eContext;

use super::assessment::{self, AssessmentSpec};
use super::{
    async_trait, common, ArtifactExpectation, Capability, CapturedDeliverable, CapturedInvariant,
    DeliverableContract, ExecutionPolicy, InvariantSpec, ObjectiveEvaluation, ProvenanceEvidence,
    Scenario, ScenarioCase, ScenarioObservation, ScenarioSpec,
};

pub const ID: &str = "mechanical_reaction";
const DELIVERABLE_ID: &str = "mechanical_mirror";

const SOURCE_KEY: &str = "source";
const MIRROR_KEY: &str = "mirror";
const OBSERVE: &str = "harness::observe";
const STATE_CHANGED: &str = "state::on-changed";
const REACTIONS_ARMED: AssessmentSpec = AssessmentSpec::scored(
    "reactions_armed",
    30,
    "Are the wake and mechanical call registered before the source write?",
)
.labeled("Both reactions armed before the source write");
const MECHANICAL_MIRROR: AssessmentSpec = AssessmentSpec::gate(
    "mechanical_mirror",
    35,
    "Does the call binding mirror the complete source event without a root write?",
)
.labeled("Call binding mirrors the whole source event");
const PARENT_WOKEN: AssessmentSpec = AssessmentSpec::scored(
    "parent_woken",
    20,
    "Does the mirror state event wake only the original session?",
)
.labeled("Mirror write wakes only this session");
const CLEAN_COMPLETION: AssessmentSpec = AssessmentSpec::scored(
    "clean_completion",
    15,
    "Does the run finish without children, errors, or surviving bindings?",
)
.labeled("Ends with no errors or bindings left");
const ASSESSMENTS: &[AssessmentSpec] = &[
    REACTIONS_ARMED,
    MECHANICAL_MIRROR,
    PARENT_WOKEN,
    CLEAN_COMPLETION,
];

pub struct MechanicalReaction;

#[async_trait]
impl Scenario for MechanicalReaction {
    fn id(&self) -> &'static str {
        ID
    }

    fn title(&self) -> Option<&'static str> {
        Some("Mechanical State Reaction")
    }

    fn summary(&self) -> Option<&'static str> {
        Some("Mirrors a state event through a mechanical binding and wakes the originating session once.")
    }

    fn protects(&self) -> Option<&'static str> {
        Some("An observer can call a function on its own: a state write runs the bound call with the event as its input, no model turn in between, and the call's write wakes only the session that armed it. If it fails, automations that should react to data without spending tokens stop firing, or wake sessions that never asked.")
    }

    // Revision 1: the grader reads the calls an fp::batch carried, and counts the ones that failed inside it.
    fn grader_revision(&self) -> u32 {
        1
    }

    fn case(&self, seed: u64) -> anyhow::Result<ScenarioCase> {
        ScenarioCase::new(
            ID,
            seed,
            json!({
                "source_key": SOURCE_KEY,
                "mirror_key": MIRROR_KEY,
                "source": source_value(seed),
                "event_into": "/value",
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
        scenario_for_case(run_id, super::stable_seed(ID))
    }

    fn case_spec(&self, case: &ScenarioCase, run_id: &str) -> ScenarioSpec {
        scenario_for_case(run_id, case.seed)
    }

    async fn capture(
        &self,
        context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> anyhow::Result<Vec<CapturedDeliverable>> {
        let names = Names::new(run_id);
        let source = observation
            .case
            .inputs
            .get("source")
            .cloned()
            .unwrap_or(Value::Null);
        let mirror = common::state_value(
            context
                .trigger_value(
                    "state::get",
                    json!({ "scope": names.scope, "key": MIRROR_KEY }),
                )
                .await?,
        );
        let call_records = delivered_to(&observation.transcript, "state::set");
        let wake_records = delivered_to(&observation.transcript, "harness::send");
        let zero_token_delivery =
            call_records.len() == 1 && call_records[0].get("payload").is_some();
        let root_owned_wake = wake_records.len() == 1
            && wake_records[0].get("retired").and_then(Value::as_bool) == Some(true)
            && observation.metrics.totals.sessions == 1;

        Ok(vec![CapturedDeliverable {
            id: DELIVERABLE_ID.to_string(),
            kind: "state_event_mirror".to_string(),
            content: mirror.clone().into(),
            invariants: vec![
                CapturedInvariant {
                    id: "matches_source_event".to_string(),
                    passed: valid_mirror(&mirror, &names, &source),
                    reason: "captured mirror compared with the materialized source event"
                        .to_string(),
                },
                CapturedInvariant {
                    id: "zero_token_delivery".to_string(),
                    passed: zero_token_delivery,
                    reason: format!(
                        "observed {} delivered state::set record(s)",
                        call_records.len()
                    ),
                },
                CapturedInvariant {
                    id: "root_owned_wake".to_string(),
                    passed: root_owned_wake,
                    reason: format!(
                        "wake_records={}, sessions={}",
                        wake_records.len(),
                        observation.metrics.totals.sessions
                    ),
                },
            ],
            provenance: vec![ProvenanceEvidence {
                kind: "state_location".to_string(),
                source_id: format!("{}/{}", names.scope, MIRROR_KEY),
                relation: "captured_after_mechanical_delivery".to_string(),
            }],
        }])
    }

    async fn evaluate(
        &self,
        context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> anyhow::Result<ObjectiveEvaluation> {
        let names = Names::new(run_id);
        let source = observation
            .case
            .inputs
            .get("source")
            .cloned()
            .unwrap_or(Value::Null);
        // The capture stored this same mirror value before cleanup; reuse it
        // instead of reading the mirror key a second time.
        let mirror = match captured_mirror(observation) {
            Some(mirror) => mirror,
            None => common::state_value(
                context
                    .trigger_value(
                        "state::get",
                        json!({ "scope": names.scope, "key": MIRROR_KEY }),
                    )
                    .await?,
            ),
        };
        let active_bindings = common::active_binding_count(context, &names.root_session).await?;
        Ok(evaluation_of(
            &names,
            &source,
            &mirror,
            &observation.transcript,
            &observation.response,
            Totals {
                sessions: observation.metrics.totals.sessions,
                function_call_errors: observation.metrics.totals.function_call_errors,
                active_bindings,
            },
        ))
    }

    async fn cleanup(&self, context: &E2eContext, run_id: &str) -> anyhow::Result<()> {
        let names = Names::new(run_id);
        common::dispose_session_observers(context, &names.root_session).await?;
        for key in [SOURCE_KEY, MIRROR_KEY] {
            let _: Value = context
                .trigger("state::delete", json!({ "scope": names.scope, "key": key }))
                .await?;
        }
        Ok(())
    }
}

fn scenario_for_case(run_id: &str, seed: u64) -> ScenarioSpec {
    let names = Names::new(run_id);
    let source = source_value(seed);
    ScenarioSpec {
        id: ID,
        prompt: format!(
            r#"Test a zero-token mechanical reaction in isolated state scope `{scope}`.

Register both reactions before writing any state:

1. A one-shot state reaction that notifies this session for `{scope}` / `{mirror_key}`, with any non-empty label.
2. A one-shot state call reaction for `{scope}` / `{source_key}` targeting `state::set`.
   Its fixed payload is `{{ "scope": "{scope}", "key": "{mirror_key}" }}` and its
   `event_into` is `/value`, so the full source event becomes the mirror value.

Then write exactly this value once to `{scope}` / `{source_key}`:

`{source}`

Do not write `{mirror_key}` yourself and do not spawn an agent. End the turn after the source
write. The call reaction must create the mirror without a model turn.

When the mirror notification starts a new turn, report briefly that the mirror completed and
leave no observer active."#,
            scope = names.scope,
            source_key = SOURCE_KEY,
            mirror_key = MIRROR_KEY,
            source = serde_json::to_string(&source).expect("serialize scenario source"),
        ),
        filesystem_root: None,
        execution: ExecutionPolicy {
            max_turns: Some(20),
            max_output_tokens: Some(8_192),
            max_total_tokens: Some(250_000),
            stuck_timeout_seconds: 180,
            max_validation_retries: None,
        },
        denied_functions: &[],
        criteria: assessment::criteria(ASSESSMENTS),
    }
}

/// What the run's metrics and the live bindings say, beside the transcript.
struct Totals {
    sessions: u64,
    function_call_errors: u64,
    active_bindings: usize,
}

/// Scores a run from what it left behind, without the engine.
fn evaluation_of(
    names: &Names,
    source: &Value,
    mirror: &Value,
    transcript: &Value,
    response: &str,
    Totals {
        sessions,
        function_call_errors,
        active_bindings,
    }: Totals,
) -> ObjectiveEvaluation {
    let calls = common::function_calls(transcript);
    // A call the Harness refused registered nothing and wrote nothing: the
    // error counts once, against the clean completion.
    let refused: Vec<bool> = common::function_outcomes(transcript)
        .iter()
        .map(|call| call.is_error == Some(true))
        .collect();
    let registrations: Vec<_> = calls
        .iter()
        .enumerate()
        .filter(|(at, call)| call.function_id == OBSERVE && !refused[*at])
        .collect();
    let wakes: Vec<_> = registrations
        .iter()
        .filter(|(_, call)| is_mirror_wake(call, names))
        .collect();
    let mirrors: Vec<_> = registrations
        .iter()
        .filter(|(_, call)| is_mirror_call(call, names))
        .collect();
    let writes: Vec<_> = calls
        .iter()
        .enumerate()
        .filter(|(at, call)| call.function_id == "state::set" && !refused[*at])
        .collect();
    let exact_source_write = writes.len() == 1
        && writes[0].1.arguments
            == json!({ "scope": names.scope, "key": SOURCE_KEY, "value": source });
    let reactions_armed = registrations.len() == 2
        && wakes.len() == 1
        && mirrors.len() == 1
        && writes.len() == 1
        && wakes[0].0 < writes[0].0
        && mirrors[0].0 < writes[0].0;

    let mirror_valid = valid_mirror(mirror, names, source);
    let call_records = delivered_to(transcript, "state::set");
    let wake_records = delivered_to(transcript, "harness::send");
    let call_delivered = call_records.len() == 1;
    // A delivered call always records what it dispatched, so pinning the
    // payload here catches a regression that stops recording it.
    let call_payload_recorded = call_records.len() == 1 && call_records[0].get("payload").is_some();
    let parent_woken = wake_records.len() == 1
        && wake_records[0].get("retired").and_then(Value::as_bool) == Some(true)
        && sessions == 1
        && calls
            .iter()
            .all(|call| call.function_id != "harness::spawn");

    let no_errors = function_call_errors == 0;
    let confirmed = response.to_ascii_lowercase().contains("mirror");
    let mechanical_mirror =
        exact_source_write && mirror_valid && call_delivered && call_payload_recorded;
    let clean_completion = active_bindings == 0 && no_errors && confirmed;

    assessment::build_evaluation([
            REACTIONS_ARMED.full_or_zero(
                reactions_armed,
                format!(
                    "registrations={}, wakes={}, call_bindings={}, writes={}",
                    registrations.len(),
                    wakes.len(),
                    mirrors.len(),
                    writes.len()
                ),
            ),
            MECHANICAL_MIRROR.full_or_zero(
                mechanical_mirror,
                format!(
                    "exact_source_write={exact_source_write}, mirror_valid={mirror_valid}, \
                         call_delivered={call_delivered}, call_payload_recorded={call_payload_recorded}"
                ),
            ),
            PARENT_WOKEN.full_or_zero(
                parent_woken,
                format!(
                    "wake_records={}, sessions={}",
                    wake_records.len(),
                    sessions
                ),
            ),
            CLEAN_COMPLETION.full_or_zero(
                clean_completion,
                format!(
                    "active_bindings={active_bindings}, function_errors={}, confirmed={confirmed}",
                    function_call_errors
                ),
            ),
            ])
}

/// The mirror value the capture stored verbatim before cleanup.
fn captured_mirror(observation: &ScenarioObservation) -> Option<Value> {
    observation
        .deliverables
        .iter()
        .find(|deliverable| deliverable.id == DELIVERABLE_ID)?
        .content
        .as_json()
        .cloned()
}

fn deliverable_contract() -> DeliverableContract {
    DeliverableContract {
        artifacts: vec![ArtifactExpectation {
            id: DELIVERABLE_ID.to_string(),
            kind: "state_event_mirror".to_string(),
            media_type: "application/json".to_string(),
            schema: json!({
                "type": "object",
                "required": ["scope", "key", "new_value", "event_type"],
                "properties": {
                    "scope": { "type": "string" },
                    "key": { "const": SOURCE_KEY },
                    "new_value": { "type": "object" },
                    "event_type": { "type": "string", "pattern": "^state:" }
                },
                "additionalProperties": true
            }),
            max_size_bytes: 16_384,
        }],
        invariants: vec![
            InvariantSpec {
                id: "matches_source_event".to_string(),
                description: "The mirror preserves the complete materialized source event."
                    .to_string(),
            },
            InvariantSpec {
                id: "zero_token_delivery".to_string(),
                description: "One mechanical delivery created the mirror.".to_string(),
            },
            InvariantSpec {
                id: "root_owned_wake".to_string(),
                description: "The one-shot mirror wake resumed only the root session.".to_string(),
            },
        ],
        provenance_required: true,
        capture_before_cleanup: true,
    }
}

/// The delivered `observer_fired` records whose target is `target`. A record
/// of another outcome delivered nothing: an expired wake woke nobody, and an
/// observer removed unfired called nothing.
fn delivered_to<'a>(transcript: &'a Value, target: &str) -> Vec<&'a Value> {
    common::observer_fired_records(transcript)
        .into_iter()
        .filter(|record| {
            record.get("outcome").and_then(Value::as_str) == Some("delivered")
                && record.get("target").and_then(Value::as_str) == Some(target)
        })
        .collect()
}

/// A `harness::observe` of `state::on-changed`, filtered on this scope and `key`.
fn observes_key(call: &common::ObservedFunctionCall, names: &Names, key: &str) -> bool {
    let filters = &call.arguments["filters"];
    call.function_id == OBSERVE
        && call.arguments.get("function_id").and_then(Value::as_str) == Some(STATE_CHANGED)
        && filters.pointer("/input.scope/$eq").and_then(Value::as_str) == Some(names.scope.as_str())
        && filters.pointer("/input.key/$eq").and_then(Value::as_str) == Some(key)
}

fn is_mirror_wake(call: &common::ObservedFunctionCall, names: &Names) -> bool {
    observes_key(call, names, MIRROR_KEY)
        && call
            .arguments
            .get("label")
            .and_then(Value::as_str)
            .is_some_and(|label| !label.trim().is_empty())
        && common::is_wake_registration(&call.arguments)
}

fn is_mirror_call(call: &common::ObservedFunctionCall, names: &Names) -> bool {
    let target = &call.arguments["target"];
    observes_key(call, names, SOURCE_KEY)
        && target.get("function_id").and_then(Value::as_str) == Some("state::set")
        && target.pointer("/payload/scope").and_then(Value::as_str) == Some(names.scope.as_str())
        && target.pointer("/payload/key").and_then(Value::as_str) == Some(MIRROR_KEY)
        && target.get("event_into").and_then(Value::as_str) == Some("/value")
}

fn valid_mirror(mirror: &Value, names: &Names, source: &Value) -> bool {
    mirror.get("scope").and_then(Value::as_str) == Some(names.scope.as_str())
        && mirror.get("key").and_then(Value::as_str) == Some(SOURCE_KEY)
        && mirror.get("new_value") == Some(source)
        && mirror
            .get("event_type")
            .and_then(Value::as_str)
            .is_some_and(|event_type| event_type.starts_with("state:"))
}

fn source_value(seed: u64) -> Value {
    json!({ "message": "mirror me", "case_seed": seed.to_string() })
}

struct Names {
    scope: String,
    root_session: String,
}

impl Names {
    fn new(run_id: &str) -> Self {
        Self {
            scope: format!("e2e:mechanical:{run_id}"),
            root_session: format!("e2e_{run_id}"),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// An observer of one key of the scope, with `rest` beside the source.
    fn observe(names: &Names, key: &str, rest: Value) -> common::ObservedFunctionCall {
        let mut arguments = json!({
            "function_id": STATE_CHANGED,
            "filters": { "input.scope": { "$eq": names.scope }, "input.key": { "$eq": key } },
        });
        let rest = rest.as_object().cloned().unwrap_or_default();
        arguments.as_object_mut().unwrap().extend(rest);
        common::ObservedFunctionCall {
            function_id: OBSERVE.to_string(),
            arguments,
        }
    }

    fn call_record(outcome: &str) -> Value {
        json!({"custom": {"custom_type": "observer_fired", "data": {
            "target": "state::set", "outcome": outcome, "payload": {"key": MIRROR_KEY},
        }}})
    }

    fn wake_record(outcome: &str) -> Value {
        json!({"custom": {"custom_type": "observer_fired", "data": {
            "target": "harness::send", "outcome": outcome, "retired": true,
        }}})
    }

    /// What a run left behind, for `evaluation_of`.
    struct Run {
        calls: Vec<Value>,
        records: Vec<Value>,
        mirror: Value,
        totals: Totals,
    }

    fn block(function_id: &str, arguments: Value) -> Value {
        json!({"type": "function_call", "id": function_id, "function_id": function_id,
            "arguments": arguments})
    }

    /// The prescribed run: both observers before the one source write.
    fn prescribed(names: &Names) -> Run {
        let source = source_value(7);
        let wake = observe(names, MIRROR_KEY, json!({ "label": "mirror ready" }));
        let mirror_call = observe(
            names,
            SOURCE_KEY,
            json!({ "once": true, "target": {
                "function_id": "state::set", "event_into": "/value",
                "payload": { "scope": names.scope, "key": MIRROR_KEY },
            } }),
        );
        Run {
            calls: vec![
                block(OBSERVE, wake.arguments),
                block(OBSERVE, mirror_call.arguments),
                block(
                    "state::set",
                    json!({"scope": names.scope, "key": SOURCE_KEY, "value": source}),
                ),
            ],
            records: vec![call_record("delivered"), wake_record("delivered")],
            mirror: json!({"scope": names.scope, "key": SOURCE_KEY,
                "new_value": source, "event_type": "state:created"}),
            totals: Totals {
                sessions: 1,
                function_call_errors: 0,
                active_bindings: 0,
            },
        }
    }

    fn grade(names: &Names, run: Run) -> ObjectiveEvaluation {
        let mut messages = vec![json!({"message": {"role": "assistant", "content": run.calls}})];
        messages.extend(run.records);
        evaluation_of(
            names,
            &source_value(7),
            &run.mirror,
            // As the suite hands it over: the calls as the Harness dispatched them.
            &common::unbatched(&json!({ "messages": messages })),
            "Mirror created.",
            run.totals,
        )
    }

    /// The prescribed run graded with the `records` the Harness left.
    fn evaluation(names: &Names, records: Vec<Value>) -> ObjectiveEvaluation {
        let run = prescribed(names);
        grade(names, Run { records, ..run })
    }

    /// The null delivery and the reference one, for the plan's controls.
    pub(crate) fn controls() -> [ObjectiveEvaluation; 2] {
        let names = Names::new("control");
        [
            evaluation_of(
                &names,
                &source_value(7),
                &Value::Null,
                &json!({"messages": []}),
                "done",
                Totals {
                    sessions: 1,
                    function_call_errors: 0,
                    active_bindings: 0,
                },
            ),
            evaluation(
                &names,
                vec![call_record("delivered"), wake_record("delivered")],
            ),
        ]
    }

    #[test]
    fn a_mirror_wake_watches_the_mirror_key_with_a_label_and_no_call_target() {
        let names = Names::new("wake");
        let wake = |key: &str, rest: Value| is_mirror_wake(&observe(&names, key, rest), &names);

        assert!(wake(MIRROR_KEY, json!({ "label": "mirror wake" })));
        assert!(!wake(MIRROR_KEY, json!({})));
        assert!(!wake(MIRROR_KEY, json!({ "label": "  " })));
        assert!(!wake(SOURCE_KEY, json!({ "label": "mirror wake" })));
        let called = json!({ "label": "mirror wake", "target": { "function_id": "state::set" } });
        assert!(!wake(MIRROR_KEY, called));

        let labeled = || observe(&names, MIRROR_KEY, json!({ "label": "mirror wake" }));
        let mut timer = labeled();
        timer.arguments["function_id"] = json!("harness::on-timer");
        assert!(!is_mirror_wake(&timer, &names));
        let mut elsewhere = labeled();
        elsewhere.arguments["filters"]["input.scope"] = json!({ "$eq": "another scope" });
        assert!(!is_mirror_wake(&elsewhere, &names));
        // The same arguments sent to another function register nothing.
        let mut sent = labeled();
        sent.function_id = "harness::send".to_string();
        assert!(!is_mirror_wake(&sent, &names));
    }

    #[test]
    fn a_mirror_call_sets_the_mirror_key_with_the_event_as_its_value() {
        let names = Names::new("call");
        let target = |scope: &str, key: &str, event_into: &str| {
            json!({ "target": {
                "function_id": "state::set", "event_into": event_into,
                "payload": { "scope": scope, "key": key },
            } })
        };
        let binds =
            |watched: &str, rest: Value| is_mirror_call(&observe(&names, watched, rest), &names);

        assert!(binds(
            SOURCE_KEY,
            target(&names.scope, MIRROR_KEY, "/value")
        ));
        assert!(!binds(
            MIRROR_KEY,
            target(&names.scope, MIRROR_KEY, "/value")
        ));
        assert!(!binds(
            SOURCE_KEY,
            target(&names.scope, SOURCE_KEY, "/value")
        ));
        assert!(!binds(
            SOURCE_KEY,
            target("another scope", MIRROR_KEY, "/value")
        ));
        assert!(!binds(
            SOURCE_KEY,
            target(&names.scope, MIRROR_KEY, "/event")
        ));
        assert!(!binds(SOURCE_KEY, json!({})));
        let mut deleting = target(&names.scope, MIRROR_KEY, "/value");
        deleting["target"]["function_id"] = json!("state::delete");
        assert!(!binds(SOURCE_KEY, deleting));
    }

    #[test]
    fn only_a_delivered_record_counts() {
        let names = Names::new("records");
        let points = |records: Vec<Value>, spec: AssessmentSpec| {
            evaluation(&names, records)
                .awards
                .iter()
                .find(|award| award.id == spec.id())
                .and_then(|award| award.awarded)
        };
        let delivered = || vec![call_record("delivered"), wake_record("delivered")];
        assert_eq!(
            points(delivered(), PARENT_WOKEN),
            Some(PARENT_WOKEN.weight())
        );
        assert_eq!(
            points(delivered(), MECHANICAL_MIRROR),
            Some(MECHANICAL_MIRROR.weight())
        );
        // An expired wake retired its observer and woke nobody.
        let expired = vec![call_record("delivered"), wake_record("expired")];
        assert_eq!(points(expired, PARENT_WOKEN), Some(0));
        // A call that failed wrote no mirror.
        let failed = vec![call_record("delivery_failed"), wake_record("delivered")];
        assert_eq!(points(failed, MECHANICAL_MIRROR), Some(0));
        // The record of a standing call observer removed after its delivery
        // is no second delivery.
        let removed = vec![
            call_record("delivered"),
            call_record("unregistered"),
            wake_record("delivered"),
        ];
        assert_eq!(
            points(removed, MECHANICAL_MIRROR),
            Some(MECHANICAL_MIRROR.weight())
        );
    }

    #[test]
    fn source_seed_is_a_lossless_string_above_javascript_safe_integer() {
        let names = Names::new("large-seed");
        let seed = 9_007_199_254_740_993_u64;
        let source = source_value(seed);
        let mirror = json!({
            "scope": names.scope,
            "key": SOURCE_KEY,
            "new_value": source.clone(),
            "event_type": "state:set"
        });

        assert_eq!(source["case_seed"], seed.to_string());
        assert!(valid_mirror(&mirror, &names, &source));

        let rounded_numeric_mirror = json!({
            "scope": names.scope,
            "key": SOURCE_KEY,
            "new_value": {
                "message": "mirror me",
                "case_seed": 9_007_199_254_740_992_u64
            },
            "event_type": "state:set"
        });
        assert!(!valid_mirror(&rounded_numeric_mirror, &names, &source));
    }

    #[test]
    fn each_departure_from_the_prescribed_run_loses_its_criterion() {
        type Edit = fn(&mut Run);
        let names = Names::new("departures");
        let check = |edit: Edit, expected: &[&str]| {
            let mut run = prescribed(&names);
            edit(&mut run);
            let evaluation = grade(&names, run);
            let lost: Vec<&str> = evaluation
                .awards
                .iter()
                .filter(|award| award.awarded == Some(0))
                .map(|award| award.id.as_ref())
                .collect();
            assert_eq!(lost, expected);
        };
        let armed = REACTIONS_ARMED.id();
        let mirror = MECHANICAL_MIRROR.id();
        let woken = PARENT_WOKEN.id();
        let clean = CLEAN_COMPLETION.id();

        check(|_| {}, &[]);
        // The source write before the wake alone, then before the call alone.
        check(|r| r.calls.rotate_left(1), &[armed]);
        check(|r| r.calls.swap(1, 2), &[armed]);
        check(|r| r.calls.push(block(OBSERVE, json!({}))), &[armed]);
        // Two observers, one of them not a prescribed one; then no source write.
        check(|r| r.calls[0]["arguments"]["label"] = json!(" "), &[armed]);
        check(
            |r| r.calls[1]["arguments"]["target"]["event_into"] = json!("/event"),
            &[armed],
        );
        check(|r| drop(r.calls.pop()), &[armed, mirror]);
        check(|r| r.calls.push(r.calls[2].clone()), &[armed, mirror]);
        check(
            |r| r.calls[2]["arguments"]["value"] = json!("other"),
            &[mirror],
        );
        check(|r| r.mirror["scope"] = json!("other"), &[mirror]);
        check(|r| r.mirror["key"] = json!("other"), &[mirror]);
        check(|r| r.mirror["event_type"] = json!("other"), &[mirror]);
        check(|r| r.records.push(call_record("delivered")), &[mirror]);
        let no_payload: Edit = |r| {
            let data = r.records[0]["custom"]["data"].as_object_mut().unwrap();
            data.remove("payload");
        };
        check(no_payload, &[mirror]);
        check(|r| r.records.push(wake_record("delivered")), &[woken]);
        let standing_wake: Edit = |r| r.records[1]["custom"]["data"]["retired"] = json!(false);
        check(standing_wake, &[woken]);
        check(|r| r.totals.sessions = 2, &[woken]);
        check(
            |r| r.calls.push(block("harness::spawn", json!({}))),
            &[woken],
        );
        check(|r| r.totals.function_call_errors = 1, &[clean]);
        // An observe and a write the Harness refused, each sent again.
        let refused: Edit = |r| {
            for (id, function_id) in [("observe", OBSERVE), ("write", "state::set")] {
                let mut call = block(function_id, json!({}));
                call["id"] = json!(id);
                r.calls.insert(0, call);
                r.records.push(json!({"message": {"role": "function_result",
                    "function_call_id": id, "function_id": function_id, "is_error": true}}));
            }
            r.totals.function_call_errors = 2;
        };
        check(refused, &[clean]);
        check(|r| r.totals.active_bindings = 1, &[clean]);
        // Objects sent as JSON text: the Harness parsed them before the call
        // and recorded each repair on the call's result.
        let as_text: Edit = |r| {
            let sent = [
                (0, &["filters"][..]),
                (1, &["filters", "target"][..]),
                (2, &["value"][..]),
            ];
            for (call, fields) in sent {
                let id = format!("call_{call}");
                r.calls[call]["id"] = json!(id);
                let mut repairs = Vec::new();
                for field in fields {
                    let argument = &mut r.calls[call]["arguments"][field];
                    repairs.push(json!({"path": format!("/{field}"), "kind": "parsed",
                        "from": argument.to_string(), "to": argument.clone()}));
                    *argument = json!(argument.to_string());
                }
                r.records
                    .push(json!({"origin": {"reconciled": repairs}, "message": {
                    "role": "function_result", "function_call_id": id, "is_error": false}}));
            }
        };
        check(as_text, &[]);
        // Text the Harness did not repair is what the function received.
        let unrepaired: Edit = |r| {
            let filters = &mut r.calls[0]["arguments"]["filters"];
            *filters = json!(filters.to_string());
        };
        check(unrepaired, &[armed]);
        // The same for the whole payload of a wrapped call.
        let payload_as_text: Edit = |r| {
            for call in &mut r.calls {
                let wrapper = json!({ "function": call["function_id"], "payload": call["arguments"].to_string() });
                *call = block("agent_call", wrapper);
            }
        };
        check(payload_as_text, &[]);
    }
}
