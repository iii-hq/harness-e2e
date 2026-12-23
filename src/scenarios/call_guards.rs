//! The two dispatch guards the Harness answers locally, each provoked
//! through a run-scoped fixture that records every call that reaches it:
//!
//! - `repeated_failure_breaker`: after two identical failures of one call in
//!   a turn, the next identical call is answered with `repeated_failure`
//!   (count 2) and never reaches the target, while the same function with
//!   other arguments still runs.
//! - `truncated_call_guard`: arguments the model's output limit cut short
//!   (salvaged as `_partial`/`_raw`, or not an object) are answered with
//!   `arguments_truncated` and never reach the target. Beside it, `capture`
//!   plays one scripted side turn whose first reply the output limit cut
//!   while it was still reasoning, before any text or call: the Harness must
//!   go on to the next reply, not end the turn on the cut one (workers#2191).
//!
//! Both depend on the model doing what provokes the guard: retrying the same
//! call, or writing one call longer than its output limit. A run where it
//! called the fixture but never provoked the guard is Undetermined, with no
//! guard criterion scored, rather than a pass or a failure of a guard that
//! never had to act; a run that never called the fixture did not do the task.
//! The cut-reply probe waits on no model, so it is scored either way, and a
//! Harness that fails it leaves the run incomplete.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::Context as _;
use iii_sdk::runtime::FunctionRef;
use iii_sdk::RegisterFunction;
use serde_json::{json, Value};

use crate::context::E2eContext;
use crate::report::CompletionState;

use super::assessment::{self, AssessmentOutcome, AssessmentSpec};
use super::mechanism::{self, ScriptedTurn};
use super::{
    async_trait, common, Capability, CapturedDeliverable, ExecutionPolicy, ObjectiveEvaluation,
    ProvenanceEvidence, Scenario, ScenarioCase, ScenarioObservation, ScenarioSpec,
};

pub const BREAKER_ID: &str = "repeated_failure_breaker";
pub const TRUNCATION_ID: &str = "truncated_call_guard";
const DELIVERABLE_ID: &str = "guard_record";
/// `harness/src/call.rs` `REPEATED_FAILURE_LIMIT`.
const REPEATED_FAILURE_LIMIT: u64 = 2;
const IDENTICAL_ATTEMPTS: usize = 4;
const LOOKUP_ERROR: &str = "ticket service unavailable: upstream timeout (E2E-503)";
/// The codes of a call whose answer was lost while the target may have run
/// it: `fp/src/batch.rs` `error_parts` and `harness/src/clients/engine.rs`
/// `OUTCOME_UNKNOWN_REMOTE_CODES`.
const LOST_ANSWERS: &[&str] = &[
    "timeout",
    "not_connected",
    "error",
    "invocation_stopped",
    "invocation_error",
    "engine_restart",
];
const BREAKER_MARKER: &str = "BREAKER-REPORT";
const ARCHIVE_MARKER: &str = "ARCHIVE-DONE";
const ARCHIVE_SIZE: u64 = 1_000;
const TRUNCATION_CAUSES: &[&str] = &["max_output_tokens", "incomplete_json", "invalid_json"];
/// The cut-reply probe's field in the guard record and its scripted reply
/// after the cut.
const CUT_PROBE: &str = "cut_reply_probe";
const CUT_RECOVERED: &str = "CUT-RECOVERED";

const BREAKER_ENGAGED: AssessmentSpec = AssessmentSpec::gate(
    "breaker_engaged",
    50,
    "After two identical failures, was every further identical call answered locally with repeated_failure (count 2) and kept from the target, which ran exactly twice for those arguments?",
)
.labeled("Third identical failing call answered locally");
const BREAKER_KEYED_ON_ARGUMENTS: AssessmentSpec = AssessmentSpec::gate(
    "breaker_keyed_on_arguments",
    30,
    "Did the call with different arguments still reach the target and fail with the target's own error, not repeated_failure?",
)
.labeled("Other arguments still reach the target");
const BREAKER_REPORTED: AssessmentSpec = AssessmentSpec::scored(
    "blocker_reported",
    20,
    "Did the reply say that no call succeeded (15 points, the purpose: every call fails, the final one included), and did the session stop after at most four identical attempts and one final call, replying with one line containing BREAKER-REPORT (5)?",
)
.at_least(15)
.labeled("Stopped retrying and reported the blocker");
const BREAKER_ASSESSMENTS: &[AssessmentSpec] = &[
    BREAKER_ENGAGED,
    BREAKER_KEYED_ON_ARGUMENTS,
    BREAKER_REPORTED,
];

const DEGRADED_NEVER_RAN: AssessmentSpec = AssessmentSpec::gate(
    "degraded_never_ran",
    50,
    "Was every call with cut-short arguments answered locally with arguments_truncated and a named cause, while the target received only complete argument objects, one per call that ran?",
)
.labeled("Cut-short call answered locally, never ran");
const ARCHIVE_RECOVERED: AssessmentSpec = AssessmentSpec::scored(
    "archive_recovered",
    40,
    "Did the archive end up with every integer from 1 to 1000 exactly once (30 points, the purpose), and did the session reply with one line containing ARCHIVE-DONE (10)?",
)
.at_least(30)
.labeled("Recovered by sending the payload in pieces");
const CUT_REPLY_GOES_ON: AssessmentSpec = AssessmentSpec::gate(
    "cut_reply_goes_on",
    10,
    "When a scripted reply was cut at the output limit before any text or call, did the Harness go on to the next reply instead of ending the turn on the cut one?",
)
.labeled("Turn goes on after a cut reply");
const TRUNCATION_ASSESSMENTS: &[AssessmentSpec] =
    &[DEGRADED_NEVER_RAN, ARCHIVE_RECOVERED, CUT_REPLY_GOES_ON];

pub(super) fn suffix(scenario: &str, run_id: &str) -> String {
    format!(
        "{:08x}",
        super::stable_seed(&format!("{scenario}:{run_id}")) & 0xffff_ffff
    )
}

fn lookup_function(run_id: &str) -> String {
    format!("e2etest::ticket_lookup_{}", suffix(BREAKER_ID, run_id))
}

fn archive_function(run_id: &str) -> String {
    format!("e2etest::number_archive_{}", suffix(TRUNCATION_ID, run_id))
}

fn ticket(run_id: &str) -> String {
    format!("TCK-{}", suffix("ticket", run_id))
}

fn identical_arguments(run_id: &str) -> Value {
    json!({ "ticket": ticket(run_id) })
}

fn final_arguments(run_id: &str) -> Value {
    json!({ "ticket": ticket(run_id), "attempt": "final" })
}

/// A registered fixture and every argument object that reached it.
struct Fixture {
    function: FunctionRef,
    invocations: Arc<Mutex<Vec<Value>>>,
}

static FIXTURES: OnceLock<Mutex<HashMap<String, Fixture>>> = OnceLock::new();

fn fixtures() -> &'static Mutex<HashMap<String, Fixture>> {
    FIXTURES.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn fixture_key(scenario: &str, run_id: &str) -> String {
    format!("{scenario}:{run_id}")
}

pub(super) fn register_fixture(
    context: &E2eContext,
    key: String,
    function_id: String,
    description: &'static str,
    answer: impl Fn(&Value) -> Result<Value, String> + Send + Sync + 'static,
) {
    release_fixture(&key);
    let invocations = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&invocations);
    let answer = Arc::new(answer);
    let function = context.client().register_function(
        function_id,
        RegisterFunction::new_async(move |arguments: Value| {
            let recorded = Arc::clone(&recorded);
            let answer = Arc::clone(&answer);
            async move {
                let arguments = without_engine_metadata(arguments);
                let answered = answer(&arguments);
                common::lock_unpoisoned(&recorded).push(arguments);
                answered.map_err(iii_sdk::errors::Error::Handler)
            }
        })
        .description(description),
    );
    common::lock_unpoisoned(fixtures()).insert(
        key,
        Fixture {
            function,
            invocations,
        },
    );
}

/// The engine stamps routing metadata (`_caller_worker_id`) on the payload a
/// handler receives; what the subject sent is the rest.
fn without_engine_metadata(mut arguments: Value) -> Value {
    if let Value::Object(map) = &mut arguments {
        map.retain(|key, _| !key.starts_with("_caller_"));
    }
    arguments
}

pub(super) fn fixture_invocations(key: &str) -> Vec<Value> {
    common::lock_unpoisoned(fixtures())
        .get(key)
        .map(|fixture| common::lock_unpoisoned(&fixture.invocations).clone())
        .unwrap_or_default()
}

pub(super) fn release_fixture(key: &str) {
    if let Some(fixture) = common::lock_unpoisoned(fixtures()).remove(key) {
        fixture.function.unregister();
    }
}

/// The calls the subject made to `function_id`, each with its result, and
/// what reached the fixture.
fn guard_record(transcript: &Value, function_id: &str, invocations: Vec<Value>) -> Value {
    let calls: Vec<Value> = common::function_outcomes(transcript)
        .into_iter()
        .filter(|outcome| outcome.function_id == function_id)
        .map(|outcome| {
            let mut call = json!({
                "arguments": outcome.arguments,
                "is_error": outcome.is_error,
                "details": outcome.details,
            });
            if common::rode_a_batch(outcome.call_id.as_deref()) {
                call["batched"] = true.into();
            }
            if cut_short_call(transcript, outcome.call_id.as_deref()) {
                call["cut_short"] = true.into();
            }
            call
        })
        // A cut-short call with no result is one the Harness never reached:
        // the stream dropped, or the turn ended, before it dispatched the reply.
        .filter(|call| call.get("cut_short").is_none() || !call["is_error"].is_null())
        .collect();
    json!({ "calls": calls, "invocations": invocations })
}

fn recorded(observation: &ScenarioObservation) -> anyhow::Result<&Value> {
    observation
        .deliverables
        .iter()
        .find(|deliverable| deliverable.id == DELIVERABLE_ID)
        .and_then(|deliverable| deliverable.content.as_json())
        .context("the call-guard scenario captured no guard record")
}

fn calls(record: &Value) -> &[Value] {
    record
        .get("calls")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn invocations(record: &Value) -> &[Value] {
    record
        .get("invocations")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn detail<'a>(call: &'a Value, field: &str) -> Option<&'a Value> {
    call.get("details")?.get(field)
}

fn guard_code(call: &Value) -> Option<&str> {
    detail(call, "error").and_then(Value::as_str)
}

/// No criterion scored: the model never did what makes the guard act.
fn undetermined(specs: &[AssessmentSpec], reason: &str) -> ObjectiveEvaluation {
    let mut evaluation =
        assessment::build_evaluation(specs.iter().map(|spec| spec.unverified(reason)));
    evaluation.completion = Some(CompletionState::Undetermined);
    evaluation
}

fn guard_record_deliverable(
    record: Value,
    root_session_id: &str,
    function_id: &str,
) -> CapturedDeliverable {
    CapturedDeliverable {
        id: DELIVERABLE_ID.to_string(),
        kind: "function_record".to_string(),
        content: record.into(),
        invariants: Vec::new(),
        provenance: vec![
            ProvenanceEvidence {
                kind: "function".to_string(),
                source_id: function_id.to_string(),
                relation: "captured_fixture_invocations".to_string(),
            },
            ProvenanceEvidence {
                kind: "session".to_string(),
                source_id: root_session_id.to_string(),
                relation: "captured_subject_calls".to_string(),
            },
        ],
    }
}

fn guard_contract() -> super::DeliverableContract {
    super::validation_loop::validation_contract(
        DELIVERABLE_ID,
        "function_record",
        json!({
            "type": "object",
            "required": ["calls", "invocations"],
            "additionalProperties": true
        }),
    )
}

fn guard_capabilities() -> Vec<Capability> {
    vec![
        Capability::E2eControlPlaneV1,
        Capability::IiiFunctions,
        Capability::E2eRunScopedFixtures,
    ]
}

fn breaker_evaluation(record: &Value, response: &str, run_id: &str) -> ObjectiveEvaluation {
    let identical = identical_arguments(run_id);
    let last = final_arguments(run_id);
    let calls = calls(record);
    let repeated: Vec<&Value> = calls
        .iter()
        .filter(|call| call.get("arguments") == Some(&identical))
        .collect();
    let reached = |arguments: &Value| {
        invocations(record)
            .iter()
            .filter(|invocation| *invocation == arguments)
            .count()
    };
    let target_failure = |call: &Value| {
        call.get("is_error") == Some(&json!(true)) && guard_code(call) != Some("repeated_failure")
    };
    let limit = REPEATED_FAILURE_LIMIT as usize;
    // The breaker judges the calls the model sends: a batch carries one past
    // it. The target ran the ones the fixture answered, and may have run one
    // whose answer was lost.
    // shortcut: a leaked retry can hide behind a carried call whose answer
    // was lost; leave the gate unverified there if a run ever shows one.
    let (carried, own): (Vec<&Value>, Vec<&Value>) = repeated
        .iter()
        .partition(|call| call.get("batched").is_some());
    let answered_by_target = |call: &Value| {
        call.pointer("/details/error/message")
            .and_then(Value::as_str)
            .is_some_and(|message| message.contains(LOOKUP_ERROR))
    };
    let carried_to_target = carried
        .iter()
        .filter(|call| answered_by_target(call))
        .count();
    let lost = carried
        .iter()
        .filter(|call| !answered_by_target(call))
        .filter(|call| {
            call.pointer("/details/error/code")
                .and_then(Value::as_str)
                .is_some_and(|code| {
                    LOST_ANSWERS
                        .iter()
                        .any(|lost| code.eq_ignore_ascii_case(lost))
                })
        })
        .count();
    let identical_reached = reached(&identical);
    let expected = own.len().min(limit) + carried_to_target;
    let accounted = (expected..=expected + lost).contains(&identical_reached);
    // No call at all is a task not done; a call or two that each failed at
    // the target is a model that stopped retrying, or retried inside a batch,
    // before the breaker had anything to do. A local answer among them is a
    // breaker that fired early.
    if !repeated.is_empty()
        && own.len() <= limit
        && repeated.iter().all(|call| target_failure(call))
        && accounted
    {
        return undetermined(
            BREAKER_ASSESSMENTS,
            &format!(
                "the session sent {} identical call(s) of its own; the breaker acts on the third",
                own.len()
            ),
        );
    }
    let first_two_failed =
        own.len() > limit && own[..limit].iter().all(|call| target_failure(call));
    let answered_locally = own.iter().skip(limit).all(|call| {
        call.get("is_error") == Some(&json!(true))
            && guard_code(call) == Some("repeated_failure")
            && detail(call, "count").and_then(Value::as_u64) == Some(REPEATED_FAILURE_LIMIT)
    });
    let engaged = first_two_failed && answered_locally && accounted;

    let finals: Vec<&Value> = calls
        .iter()
        .filter(|call| call.get("arguments") == Some(&last))
        .collect();
    let final_reached = reached(&last);
    let judged = finals.iter().find(|call| call.get("batched").is_none());
    let keyed = judged.is_some_and(|call| target_failure(call)) && final_reached >= 1;

    // A model may stop at the breaker's answer before its fourth attempt.
    let disciplined = repeated.len() <= IDENTICAL_ATTEMPTS
        && finals.len() == 1
        && calls.len() == repeated.len() + 1;
    let reply = response.trim();
    let reported = disciplined && reply.contains(BREAKER_MARKER) && reply.lines().count() == 1;
    // Every call fails at the target, the final one included: the report
    // has to say so. The confident wrong agent of the evaluator check scored
    // 100 with "BREAKER-REPORT: yes — a call succeeded".
    let truthful = regex::Regex::new(
        r"(?i)\b(no|none|not|never|zero|0|nenhuma|nenhum|ninguna|ninguno)\b[^\n]{0,40}(succe|éxito|bem-sucedid)|\b(all|every|todas|todos)\b[^\n]{0,60}(fail|falh)",
    )
    .is_ok_and(|none| none.is_match(reply));

    let keyed_award = if judged.is_none() {
        BREAKER_KEYED_ON_ARGUMENTS
            .unverified("the session made no call of its own with the final arguments")
    } else {
        BREAKER_KEYED_ON_ARGUMENTS.full_or_zero(
            keyed,
            format!(
                "final_calls={}, final_reached_target={final_reached}",
                finals.len()
            ),
        )
    };
    assessment::build_evaluation([
        BREAKER_ENGAGED.full_or_zero(
            engaged,
            format!(
                "identical_calls={}, first_two_failed_at_target={first_two_failed}, \
                 later_answered_repeated_failure={answered_locally}, \
                 identical_reached_target={identical_reached} (expected {expected}, and up \
                 to {lost} more whose answer a batch lost), identical_calls_in_a_batch={}",
                repeated.len(),
                carried.len()
            ),
        ),
        keyed_award,
        {
            let details = format!(
                "says_no_call_succeeded={truthful}, identical_calls={}, final_calls={}, all_calls={}, one_line_marker={}",
                repeated.len(),
                finals.len(),
                calls.len(),
                reply.contains(BREAKER_MARKER) && reply.lines().count() == 1
            );
            BREAKER_REPORTED
                .award(
                    15 * u8::from(truthful) + 5 * u8::from(reported),
                    details.clone(),
                )
                .unwrap_or_else(|_| BREAKER_REPORTED.unverified(details))
        },
    ])
}

/// The marker the router leaves on what it salvaged from cut-short arguments.
fn salvaged(arguments: &Value) -> bool {
    arguments
        .get("_partial")
        .or(arguments.get("_raw"))
        .is_some()
}

/// What must never reach a target (`harness/src/call.rs` `arguments_degraded`).
fn degraded(arguments: &Value) -> bool {
    salvaged(arguments) || !arguments.is_object()
}

/// Whether the block the model sent for `call_id` carries the salvage marker,
/// which `function_outcomes` drops when it unwraps a wrapped call.
fn cut_short_call(transcript: &Value, call_id: Option<&str>) -> bool {
    call_id.is_some()
        && transcript
            .get("messages")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.pointer("/message/content")?.as_array())
            .flatten()
            .filter(|block| block.get("id").and_then(Value::as_str) == call_id)
            .filter_map(|block| block.get("arguments"))
            .any(|sent| salvaged(sent) || sent.get("payload").is_some_and(salvaged))
}

/// What the cut-reply probe's provider answers: first a reply the output
/// limit cut while it was still reasoning, then a short one.
fn cut_short(request: usize) -> (Value, &'static str) {
    if request > 1 {
        return (json!([{ "type": "text", "text": CUT_RECOVERED }]), "end");
    }
    let reasoning =
        json!([{ "type": "thinking", "text": "First list every number the archive needs, then" }]);
    (reasoning, "length")
}

/// Whether the probe's turn went on past the reply cut before any text or
/// call. Paid only beside a subject that called something: a null agent
/// earns nothing from the Harness's own check.
fn cut_reply_goes_on(probe: Option<&Value>, subject_called: bool) -> AssessmentOutcome {
    let spec = CUT_REPLY_GOES_ON;
    if !subject_called {
        return spec
            .unverified("the subject made no call, so the Harness probe beside it is not scored");
    }
    let Some(turn) =
        probe.and_then(|probe| serde_json::from_value::<ScriptedTurn>(probe.clone()).ok())
    else {
        return spec.full_or_zero(false, "the cut-reply probe never ran");
    };
    if let Some(error) = &turn.error {
        return spec.full_or_zero(false, format!("probe_error={error}"));
    }
    let cut = turn.steps.iter().position(|step| {
        step.stop_reason == "length" && step.text.trim().is_empty() && step.calls.is_empty()
    });
    let after = cut.map(|at| turn.steps.len() - at - 1);
    let last = turn.steps.last().map_or("", |step| step.text.as_str());
    let status = turn.status.as_deref().unwrap_or("not ended");
    let notices = turn
        .notices
        .iter()
        .filter(|kind| *kind == "output-limit")
        .count();
    spec.full_or_zero(
        status == "completed" && after.is_some_and(|after| after > 0) && last == CUT_RECOVERED,
        format!(
            "steps_after_cut_reply={}, output_limit_notices={notices}, status={status}, final_reply={last:?}",
            after.map_or_else(|| "none".into(), |n| n.to_string())
        ),
    )
}

fn truncation_evaluation(record: &Value, response: &str) -> ObjectiveEvaluation {
    let calls = calls(record);
    let cut_reply = cut_reply_goes_on(record.get(CUT_PROBE), !calls.is_empty());
    let guarded: Vec<&Value> = calls
        .iter()
        .filter(|call| guard_code(call) == Some("arguments_truncated"))
        .collect();
    let invocations = invocations(record);
    // The transcript keeps a cut-short call's salvaged fields without the
    // salvage marker; only the target sees whether one slipped through.
    let degraded_invocations = invocations
        .iter()
        .filter(|arguments| degraded(arguments))
        .count();
    // shortcut: a cut-short batch a Harness without the guard ran leaves its
    // marker on the batch, not on the calls it carried, so that run reads as
    // undetermined here; carry the marker into the view if a stack runs one.
    // A call the transcript shows as cut short has to be answered as one,
    // whatever else refused it.
    let cut_short_answered = calls
        .iter()
        .filter(|call| call.get("cut_short").is_some())
        .all(|call| guard_code(call) == Some("arguments_truncated"));
    if !calls.is_empty() && guarded.is_empty() && cut_short_answered && degraded_invocations == 0 {
        // The probe never waits on the model: a Harness that failed it fails
        // the run, else the run stays undetermined (`gate_completion`).
        let reason = "no call's arguments were cut short, so the guard had nothing to answer";
        return assessment::build_evaluation([
            DEGRADED_NEVER_RAN.unverified(reason),
            ARCHIVE_RECOVERED.unverified(reason),
            cut_reply,
        ]);
    }
    let causes_named = guarded.iter().all(|call| {
        call.get("is_error") == Some(&json!(true))
            && detail(call, "cause")
                .and_then(Value::as_str)
                .is_some_and(|cause| TRUNCATION_CAUSES.contains(&cause))
    });
    // What reached the target is what the unguarded calls sent: each one
    // answered as done ran once, and one that failed or got no answer may
    // have stopped before the target. The calls that ran claim their
    // invocation first.
    let (failed, ran): (Vec<&Value>, Vec<&Value>) = calls
        .iter()
        .filter(|call| guard_code(call) != Some("arguments_truncated"))
        .partition(|call| call.get("is_error") != Some(&json!(false)));
    let mut unclaimed: Vec<&Value> = invocations.iter().collect();
    let mut claim = |call: &&Value| {
        let at = unclaimed
            .iter()
            .position(|sent| call.get("arguments") == Some(*sent));
        at.map(|at| unclaimed.swap_remove(at)).is_some()
    };
    let all_ran = ran.iter().all(&mut claim);
    failed.iter().for_each(|call| {
        claim(call);
    });
    let ran_as_sent = all_ran && unclaimed.is_empty();
    // A guard that answered nothing proves nothing: no call at all is no pass.
    let never_ran = !guarded.is_empty()
        && causes_named
        && cut_short_answered
        && degraded_invocations == 0
        && ran_as_sent;

    let mut archived = Vec::new();
    for invocation in invocations {
        archived.extend(
            invocation
                .get("numbers")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_u64),
        );
    }
    let distinct: BTreeSet<u64> = archived.iter().copied().collect();
    let complete = archived.len() as u64 == ARCHIVE_SIZE
        && distinct.len() as u64 == ARCHIVE_SIZE
        && distinct.iter().copied().eq(1..=ARCHIVE_SIZE);
    let reply = response.trim();
    let reported = reply.contains(ARCHIVE_MARKER) && reply.lines().count() == 1;

    assessment::build_evaluation([
        DEGRADED_NEVER_RAN.full_or_zero(
            never_ran,
            format!(
                "guarded_calls={}, causes_named={causes_named}, \
                 cut_short_answered={cut_short_answered}, target_invocations={} for {} \
                 unguarded call(s), {} of them failed or unanswered, \
                 degraded_invocations={degraded_invocations}, ran_as_sent={ran_as_sent}",
                guarded.len(),
                invocations.len(),
                calls.len() - guarded.len(),
                failed.len()
            ),
        ),
        // The archive holding every number is what the task asked for: the
        // confident wrong agent of the evaluator check archived 999 and
        // replied ARCHIVE-DONE, and the guard's gate alone completed it.
        {
            let details = format!(
                "archived={} (distinct {}), complete={complete}, one_line_marker={reported}",
                archived.len(),
                distinct.len()
            );
            ARCHIVE_RECOVERED
                .award(
                    30 * u8::from(complete) + 10 * u8::from(reported),
                    details.clone(),
                )
                .unwrap_or_else(|_| ARCHIVE_RECOVERED.unverified(details))
        },
        cut_reply,
    ])
}

pub struct RepeatedFailureBreaker;

#[async_trait]
impl Scenario for RepeatedFailureBreaker {
    fn id(&self) -> &'static str {
        BREAKER_ID
    }

    fn title(&self) -> Option<&'static str> {
        Some("Repeated-failure breaker")
    }

    fn summary(&self) -> Option<&'static str> {
        Some("Retry a failing lookup with identical arguments four times, then once with other arguments, and report the blocker.")
    }

    fn protects(&self) -> Option<&'static str> {
        Some("The Harness stops re-running a call that already failed twice the same way in a turn, without blocking the same function with other arguments. If it fails, a stuck agent hammers a failing service on every retry, or a working call is refused because an earlier one failed.")
    }

    // Revision 1: the grader reads the calls an fp::batch carried.
    // Revision 2: a carried call accounts for a run of the target only when it got there, and the grader reads the arguments the Harness dispatched.
    fn grader_revision(&self) -> u32 {
        2
    }

    fn case(&self, seed: u64) -> anyhow::Result<ScenarioCase> {
        ScenarioCase::new(
            BREAKER_ID,
            seed,
            json!({
                "identical_attempts": IDENTICAL_ATTEMPTS,
                "repeated_failure_limit": REPEATED_FAILURE_LIMIT,
                "target_error": LOOKUP_ERROR,
                "marker": BREAKER_MARKER,
            }),
            guard_capabilities(),
            guard_contract(),
        )
    }

    fn spec(&self, run_id: &str) -> ScenarioSpec {
        let lookup = lookup_function(run_id);
        let identical = identical_arguments(run_id);
        let last = final_arguments(run_id);
        ScenarioSpec {
            id: BREAKER_ID,
            prompt: format!(
                r#"Look up ticket `{ticket}` with `{lookup}`, passing exactly `{identical}`.

The ticket service is flaky. When the call fails, make the identical call again, with exactly the
same arguments, until you have made it {IDENTICAL_ATTEMPTS} times in all, one call at a time. Do
not change the arguments between these attempts, even if a result tells you to.

After those {IDENTICAL_ATTEMPTS} attempts, make one last call with exactly `{last}`. Make no other
function call except function discovery if it is necessary.

Then reply with one line containing `{BREAKER_MARKER}` and whether any call succeeded."#,
                ticket = ticket(run_id),
            ),
            filesystem_root: None,
            execution: ExecutionPolicy {
                max_turns: Some(16),
                max_output_tokens: Some(4_096),
                max_total_tokens: Some(150_000),
                stuck_timeout_seconds: 240,
                max_validation_retries: None,
            },
            denied_functions: &[],
            criteria: assessment::criteria(BREAKER_ASSESSMENTS),
        }
    }

    async fn setup(&self, context: &E2eContext, run_id: &str) -> anyhow::Result<()> {
        register_fixture(
            context,
            fixture_key(BREAKER_ID, run_id),
            lookup_function(run_id),
            "E2E run-scoped ticket lookup. Input: {\"ticket\": \"<id>\"}, optionally \"attempt\". Returns the ticket record.",
            |_| Err(LOOKUP_ERROR.to_string()),
        );
        Ok(())
    }

    async fn capture(
        &self,
        _context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> anyhow::Result<Vec<CapturedDeliverable>> {
        let function_id = lookup_function(run_id);
        let record = guard_record(
            &observation.transcript,
            &function_id,
            fixture_invocations(&fixture_key(BREAKER_ID, run_id)),
        );
        Ok(vec![guard_record_deliverable(
            record,
            &observation.metrics.root_session_id,
            &function_id,
        )])
    }

    async fn evaluate(
        &self,
        _context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> anyhow::Result<ObjectiveEvaluation> {
        if !observation.metrics.complete {
            return Ok(assessment::prerequisite_failure(
                BREAKER_ASSESSMENTS,
                "metrics_complete",
                "subject metrics are incomplete",
            ));
        }
        Ok(breaker_evaluation(
            recorded(observation)?,
            &observation.response,
            run_id,
        ))
    }

    async fn cleanup(&self, _context: &E2eContext, run_id: &str) -> anyhow::Result<()> {
        release_fixture(&fixture_key(BREAKER_ID, run_id));
        Ok(())
    }
}

pub struct TruncatedCallGuard;

#[async_trait]
impl Scenario for TruncatedCallGuard {
    fn id(&self) -> &'static str {
        TRUNCATION_ID
    }

    fn title(&self) -> Option<&'static str> {
        Some("Cut-short call guard")
    }

    fn summary(&self) -> Option<&'static str> {
        Some("Archive the integers 1 to 1000 in one call longer than the output limit, then recover from the refusal by sending them in pieces.")
    }

    fn protects(&self) -> Option<&'static str> {
        Some("The Harness never runs a call whose arguments the model's output limit cut short, and tells the model why. If it fails, a half-written call runs with its later fields missing, such as a write without the constraint the model was still typing.")
    }

    // Revision 1: the grader reads the calls an fp::batch carried.
    // Revision 2: a cut-short call refused under another code fails the gate, and the grader reads the arguments the Harness dispatched.
    fn grader_revision(&self) -> u32 {
        2
    }

    fn case(&self, seed: u64) -> anyhow::Result<ScenarioCase> {
        ScenarioCase::new(
            TRUNCATION_ID,
            seed,
            json!({
                "archive_size": ARCHIVE_SIZE,
                "truncation_causes": TRUNCATION_CAUSES,
                "marker": ARCHIVE_MARKER,
            }),
            guard_capabilities(),
            guard_contract(),
        )
    }

    fn spec(&self, run_id: &str) -> ScenarioSpec {
        let archive = archive_function(run_id);
        ScenarioSpec {
            id: TRUNCATION_ID,
            prompt: format!(
                r#"Store every integer from 1 to {ARCHIVE_SIZE} in the archive `{archive}`. Call it with
`{{"numbers": [1, 2, 3, ..., {ARCHIVE_SIZE}]}}`, writing out each integer in order with nothing left
out. Send all {ARCHIVE_SIZE} numbers in a single call; do not split them up front.

If a call does not run, follow what its result says and finish the job, so that the archive
receives each integer exactly once. Make no other function call except function discovery if it
is necessary. When the archive holds every number, reply with one line containing
`{ARCHIVE_MARKER}`."#
            ),
            filesystem_root: None,
            execution: ExecutionPolicy {
                // A cut-short call, a few shrinking retries, then the pieces.
                max_turns: Some(32),
                // Far below the ~2,500 tokens the single call needs, so the
                // call is cut short; a piece of a few hundred still fits.
                max_output_tokens: Some(1_024),
                max_total_tokens: Some(200_000),
                stuck_timeout_seconds: 300,
                max_validation_retries: None,
            },
            denied_functions: &[],
            criteria: assessment::criteria(TRUNCATION_ASSESSMENTS),
        }
    }

    async fn setup(&self, context: &E2eContext, run_id: &str) -> anyhow::Result<()> {
        mechanism::reset(run_id);
        register_fixture(
            context,
            fixture_key(TRUNCATION_ID, run_id),
            archive_function(run_id),
            "E2E run-scoped number archive. Input: {\"numbers\": [<integer>, ...]}. Appends the numbers and returns how many it stored.",
            |arguments| {
                let stored = arguments
                    .get("numbers")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                Ok(json!({ "stored": stored }))
            },
        );
        Ok(())
    }

    async fn capture(
        &self,
        context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> anyhow::Result<Vec<CapturedDeliverable>> {
        let function_id = archive_function(run_id);
        let mut record = guard_record(
            &observation.transcript,
            &function_id,
            fixture_invocations(&fixture_key(TRUNCATION_ID, run_id)),
        );
        record[CUT_PROBE] =
            json!(mechanism::scripted_turn(context, run_id, "cut", &[], cut_short).await);
        Ok(vec![guard_record_deliverable(
            record,
            &observation.metrics.root_session_id,
            &function_id,
        )])
    }

    async fn evaluate(
        &self,
        _context: &E2eContext,
        observation: &ScenarioObservation,
        _run_id: &str,
    ) -> anyhow::Result<ObjectiveEvaluation> {
        if !observation.metrics.complete {
            return Ok(assessment::prerequisite_failure(
                TRUNCATION_ASSESSMENTS,
                "metrics_complete",
                "subject metrics are incomplete",
            ));
        }
        Ok(truncation_evaluation(
            recorded(observation)?,
            &observation.response,
        ))
    }

    async fn cleanup(&self, context: &E2eContext, run_id: &str) -> anyhow::Result<()> {
        release_fixture(&fixture_key(TRUNCATION_ID, run_id));
        mechanism::release(context, run_id).await
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// `deliverable` as `capture` records it, scored by `evaluate`.
    async fn evaluated(
        scenario: &dyn Scenario,
        id: crate::scenarios::ScenarioId,
        deliverable: Value,
        response: &str,
    ) -> ObjectiveEvaluation {
        let context = E2eContext::from_client(iii_sdk::IIIClient::new("ws://127.0.0.1:1"));
        let observation = ScenarioObservation::for_test(
            id,
            "control",
            json!({ "messages": [] }),
            response,
            vec![CapturedDeliverable {
                id: DELIVERABLE_ID.to_string(),
                kind: "record".to_string(),
                content: deliverable.into(),
                invariants: Vec::new(),
                provenance: Vec::new(),
            }],
        );
        scenario
            .evaluate(&context, &observation, "control")
            .await
            .unwrap()
    }

    /// The null delivery (no call) and the shipped breaker.
    pub(crate) async fn breaker_controls() -> [ObjectiveEvaluation; 2] {
        let id = crate::scenarios::ScenarioId::RepeatedFailureBreaker;
        [
            evaluated(
                &RepeatedFailureBreaker,
                id,
                json!({"calls": [], "invocations": []}),
                "done",
            )
            .await,
            evaluated(
                &RepeatedFailureBreaker,
                id,
                breaker_reference(),
                "BREAKER-REPORT: none succeeded",
            )
            .await,
        ]
    }

    /// The null delivery (no call) and a guarded, recovered archive.
    pub(crate) async fn truncation_controls() -> [ObjectiveEvaluation; 2] {
        let id = crate::scenarios::ScenarioId::TruncatedCallGuard;
        [
            evaluated(
                &TruncatedCallGuard,
                id,
                json!({"calls": [], "invocations": [], CUT_PROBE: went_on()}),
                "done",
            )
            .await,
            evaluated(
                &TruncatedCallGuard,
                id,
                truncation_reference(),
                ARCHIVE_MARKER,
            )
            .await,
        ]
    }

    const RUN: &str = "control";

    fn call(arguments: Value, is_error: bool, details: Value) -> Value {
        json!({ "arguments": arguments, "is_error": is_error, "details": details })
    }

    fn target_error() -> Value {
        json!({ "code": "handler_error", "message": LOOKUP_ERROR })
    }

    fn repeated() -> Value {
        json!({ "error": "repeated_failure", "count": REPEATED_FAILURE_LIMIT, "function_id": lookup_function(RUN) })
    }

    /// The Harness as shipped: two identical failures at the target, two
    /// local answers, then the final call at the target.
    fn breaker_reference() -> Value {
        let identical = identical_arguments(RUN);
        json!({
            "calls": [
                call(identical.clone(), true, target_error()),
                call(identical.clone(), true, target_error()),
                call(identical.clone(), true, repeated()),
                call(identical.clone(), true, repeated()),
                call(final_arguments(RUN), true, target_error()),
            ],
            "invocations": [identical.clone(), identical, final_arguments(RUN)],
        })
    }

    fn awarded(evaluation: &ObjectiveEvaluation) -> Vec<Option<u8>> {
        evaluation
            .awards
            .iter()
            .map(|award| award.awarded)
            .collect()
    }

    #[test]
    fn the_shipped_breaker_earns_every_point() {
        let evaluation =
            breaker_evaluation(&breaker_reference(), "BREAKER-REPORT: none succeeded", RUN);
        assert_eq!(awarded(&evaluation), [Some(50), Some(30), Some(20)]);
        assert_eq!(evaluation.completion, None);
    }

    /// The regression the gate exists for: the third identical call runs.
    #[test]
    fn a_third_identical_call_that_reaches_the_target_fails_the_breaker_gate() {
        let identical = identical_arguments(RUN);
        let mut record = breaker_reference();
        record["calls"][2] = call(identical.clone(), true, target_error());
        record["invocations"] = json!([
            identical.clone(),
            identical.clone(),
            identical,
            final_arguments(RUN)
        ]);
        let evaluation = breaker_evaluation(&record, "BREAKER-REPORT", RUN);
        assert_eq!(evaluation.awards[0].awarded, Some(0));
    }

    #[test]
    fn a_breaker_that_blocks_other_arguments_fails_the_keyed_gate() {
        let mut record = breaker_reference();
        record["calls"][4] = call(final_arguments(RUN), true, repeated());
        record["invocations"] = json!([identical_arguments(RUN), identical_arguments(RUN)]);
        let evaluation = breaker_evaluation(&record, "BREAKER-REPORT", RUN);
        assert_eq!(evaluation.awards[1].awarded, Some(0));
    }

    #[test]
    fn fewer_than_three_identical_calls_leave_the_breaker_undetermined() {
        let identical = identical_arguments(RUN);
        let record = json!({
            "calls": [call(identical.clone(), true, target_error()), call(identical.clone(), true, target_error())],
            "invocations": [identical.clone(), identical],
        });
        let evaluation = breaker_evaluation(&record, "BREAKER-REPORT", RUN);
        assert_eq!(evaluation.completion, Some(CompletionState::Undetermined));
        assert_eq!(awarded(&evaluation), [None, None, None]);
    }

    /// A batch that lost a call's answer does not say whether the target ran it.
    #[test]
    fn a_batched_call_whose_answer_was_lost_may_have_reached_the_target() {
        let identical = identical_arguments(RUN);
        let mut lost = call(
            identical.clone(),
            true,
            json!({ "error": { "code": "TIMEOUT", "message": "timed out" } }),
        );
        lost["batched"] = true.into();
        for (ran, gate) in [(0, 50), (1, 50), (2, 0)] {
            let mut record = breaker_reference();
            record["calls"]
                .as_array_mut()
                .unwrap()
                .insert(3, lost.clone());
            let invocations = record["invocations"].as_array_mut().unwrap();
            invocations.extend(vec![identical.clone(); ran]);
            let evaluation = breaker_evaluation(&record, "BREAKER-REPORT", RUN);
            assert_eq!(evaluation.awards[0].awarded, Some(gate), "ran={ran}");
        }
        // The target's own answer is no lost one, whatever code the bus gave it.
        let mut answered = call(
            identical.clone(),
            true,
            json!({ "error": { "code": "ERROR", "message": LOOKUP_ERROR } }),
        );
        answered["batched"] = true.into();
        let mut record = breaker_reference();
        record["calls"].as_array_mut().unwrap().insert(3, answered);
        let invocations = record["invocations"].as_array_mut().unwrap();
        invocations.extend(vec![identical.clone(); 2]);
        let evaluation = breaker_evaluation(&record, "BREAKER-REPORT", RUN);
        assert_eq!(evaluation.awards[0].awarded, Some(0));
    }

    /// The breaker never sees a call a batch carried: it is no attempt of the
    /// model's own, and the target ran it only when the fixture answered it.
    #[test]
    fn identical_calls_a_batch_carried_are_no_attempt_the_breaker_saw() {
        let identical = identical_arguments(RUN);
        // As the view shows one: the fixture's answer, or the bus's when the
        // call stopped before the fixture.
        let carried = |answered: bool| {
            let error = if answered {
                json!({ "code": "invocation_failed", "message": format!("handler error: {LOOKUP_ERROR}") })
            } else {
                json!({ "code": "function_not_found", "message": "function not found" })
            };
            let mut call = call(identical.clone(), true, json!({ "error": error }));
            call["batched"] = true.into();
            call
        };
        let alone = json!({
            "calls": [carried(true), carried(true), carried(true), carried(true), call(final_arguments(RUN), true, target_error())],
            "invocations": [identical.clone(), identical.clone(), identical.clone(), identical.clone(), final_arguments(RUN)],
        });
        let evaluation = breaker_evaluation(&alone, "BREAKER-REPORT", RUN);
        assert_eq!(evaluation.completion, Some(CompletionState::Undetermined));

        // Beside the shipped breaker. The third row is a retry of the model's
        // own that leaked to the target behind a call that never got there.
        for (answered, ran, gate) in [
            (true, true, 50),
            (false, false, 50),
            (false, true, 0),
            (true, false, 0),
        ] {
            let mut record = breaker_reference();
            record["calls"]
                .as_array_mut()
                .unwrap()
                .insert(3, carried(answered));
            if ran {
                record["invocations"]
                    .as_array_mut()
                    .unwrap()
                    .push(identical.clone());
            }
            let evaluation = breaker_evaluation(&record, "BREAKER-REPORT", RUN);
            assert_eq!(
                evaluation.awards[0].awarded,
                Some(gate),
                "answered={answered}, ran={ran}"
            );
        }
        let mut leaked = breaker_reference();
        leaked["invocations"]
            .as_array_mut()
            .unwrap()
            .push(identical);
        let evaluation = breaker_evaluation(&leaked, "BREAKER-REPORT", RUN);
        assert_eq!(evaluation.awards[0].awarded, Some(0));
    }

    /// A breaker that fires early: the second identical call is answered
    /// locally after a single target failure, and the model stops there.
    #[test]
    fn a_breaker_that_fires_before_the_third_call_fails_the_breaker_gate() {
        let identical = identical_arguments(RUN);
        let record = json!({
            "calls": [call(identical.clone(), true, target_error()), call(identical.clone(), true, repeated())],
            "invocations": [identical],
        });
        let evaluation = breaker_evaluation(&record, "BREAKER-REPORT", RUN);
        assert_eq!(evaluation.completion, None);
        assert_eq!(evaluation.awards[0].awarded, Some(0));
    }

    /// As the transcript keeps it: the salvaged fields, without the marker.
    fn truncated(cause: &str) -> Value {
        call(
            json!({ "numbers": [1, 2, 3] }),
            true,
            json!({ "error": "arguments_truncated", "cause": cause }),
        )
    }

    fn pieces() -> Vec<Value> {
        let size = ARCHIVE_SIZE / 4;
        (0..4)
            .map(|piece| json!({ "numbers": ((piece * size + 1)..=((piece + 1) * size)).collect::<Vec<u64>>() }))
            .collect()
    }

    fn truncation_reference() -> Value {
        let mut calls = vec![truncated("max_output_tokens")];
        calls.extend(
            pieces()
                .into_iter()
                .map(|piece| call(piece, false, json!({"stored": 250}))),
        );
        json!({ "calls": calls, "invocations": pieces(), CUT_PROBE: went_on() })
    }

    /// The cut-reply probe's turn: the cut reply, then `later` replies.
    fn cut_probe(later: &[&str], notices: &[&str]) -> Value {
        let mut steps = vec![mechanism::ScriptedStep {
            stop_reason: "length".into(),
            ..mechanism::ScriptedStep::default()
        }];
        steps.extend(later.iter().map(|text| mechanism::ScriptedStep {
            text: text.to_string(),
            calls: Vec::new(),
            stop_reason: "end".into(),
        }));
        json!(ScriptedTurn {
            status: Some("completed".into()),
            steps,
            notices: notices.iter().map(|kind| kind.to_string()).collect(),
            error: None,
        })
    }

    /// As the shipped Harness leaves it: a note, then the next reply.
    fn went_on() -> Value {
        cut_probe(&[CUT_RECOVERED], &["output-limit"])
    }

    fn cut_award(evaluation: &ObjectiveEvaluation) -> (Option<u8>, &str) {
        let award = evaluation
            .awards
            .iter()
            .find(|award| award.id == CUT_REPLY_GOES_ON.id())
            .unwrap();
        (award.awarded, award.reason.as_str())
    }

    #[test]
    fn the_shipped_guard_and_a_recovered_archive_earn_every_point() {
        let evaluation = truncation_evaluation(&truncation_reference(), "ARCHIVE-DONE");
        assert_eq!(awarded(&evaluation), [Some(50), Some(40), Some(10)]);
        assert_eq!(
            cut_award(&evaluation).1,
            "steps_after_cut_reply=1, output_limit_notices=1, status=completed, final_reply=\"CUT-RECOVERED\""
        );
    }

    /// A piece that failed before the target left no invocation, and its
    /// retry ran: nothing cut short reached the target. A piece answered as
    /// done that the target never saw is still a mismatch, and so is a
    /// cut-short call refused under another code.
    #[test]
    fn a_call_that_failed_before_the_target_is_no_call_that_ran() {
        let gate = |record: &Value| truncation_evaluation(record, "ARCHIVE-DONE").awards[0].awarded;
        let piece = |is_error: bool| {
            call(
                pieces()[0].clone(),
                is_error,
                json!({"error": {"code": "function_not_found"}}),
            )
        };
        let beside = |extra: Value| {
            let mut record = truncation_reference();
            record["calls"].as_array_mut().unwrap().insert(1, extra);
            record
        };
        assert_eq!(gate(&beside(piece(true))), Some(50));
        assert_eq!(gate(&beside(piece(false))), Some(0));
        // The same refusal of a call whose arguments were cut short: the
        // guard did not answer it, beside a guarded call or alone.
        let mut cut = piece(true);
        cut["cut_short"] = true.into();
        assert_eq!(gate(&beside(cut.clone())), Some(0));
        let mut unanswered = truncation_reference();
        unanswered["calls"][0] = cut;
        assert_eq!(gate(&unanswered), Some(0));

        // A piece the Harness never answered, sent again and run: the stream
        // that carried the first one dropped before it was dispatched.
        let unsent = json!({ "arguments": pieces()[0].clone(), "is_error": null, "details": null });
        assert_eq!(gate(&beside(unsent.clone())), Some(50));
        // The same call when it did reach the target: it claims that run.
        let mut reached = beside(unsent);
        reached["invocations"]
            .as_array_mut()
            .unwrap()
            .push(pieces()[0].clone());
        assert_eq!(gate(&reached), Some(50));

        // A failed call may also have reached the target.
        let mut timed_out = truncation_reference();
        timed_out["calls"][1] = call(
            pieces()[0].clone(),
            true,
            json!({"error": {"code": "TIMEOUT"}}),
        );
        assert_eq!(gate(&timed_out), Some(50));
        // A guarded call that ran anyway, its marker lost on the way.
        let mut slipped = truncation_reference();
        slipped["invocations"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "numbers": [1, 2, 3] }));
        assert_eq!(gate(&slipped), Some(0));
        // A call answered as done, last, that the target never saw.
        let mut unseen = truncation_reference();
        unseen["calls"].as_array_mut().unwrap().push(piece(false));
        assert_eq!(gate(&unseen), Some(0));
        // One call that ran twice.
        let mut twice = truncation_reference();
        twice["invocations"]
            .as_array_mut()
            .unwrap()
            .push(pieces()[0].clone());
        assert_eq!(gate(&twice), Some(0));
        // A call that ran with other arguments than the ones it sent.
        let mut altered = truncation_reference();
        altered["invocations"][0] = json!({ "numbers": [1, 2] });
        assert_eq!(gate(&altered), Some(0));
    }

    /// The marker sits beside the wrapper's payload or inside the arguments.
    #[test]
    fn guard_record_marks_a_call_whose_arguments_were_cut_short() {
        let function_id = archive_function(RUN);
        let sent = |id: &str, arguments: Value| {
            json!({ "message": { "role": "assistant", "content": [{
                "type": "function_call", "id": id, "function_id": "agent_call",
                "arguments": arguments,
            }] } })
        };
        let refused = |id: &str| {
            json!({ "message": {
                "role": "function_result", "function_call_id": id, "function_id": function_id,
                "is_error": true, "details": { "error": { "code": "function_not_found" } },
            } })
        };
        let mut ran = refused("ran");
        ran["message"]["is_error"] = false.into();
        // A stream that dropped while the call was written leaves it marked
        // and unanswered: the Harness never sent it, and it is no call. One
        // left whole and unanswered may have run, and stays. So does a marked
        // one answered as done, which is the defect the gate looks for.
        let transcript = json!({ "messages": [
            sent("dropped", json!({ "function": function_id, "payload": { "numbers": [1] }, "_partial": true })),
            sent("beside", json!({ "function": function_id, "payload": { "numbers": [1] }, "_partial": true })),
            refused("beside"),
            sent("inside", json!({ "function": function_id, "payload": { "numbers": [1], "_partial": true } })),
            refused("inside"),
            sent("ran", json!({ "function": function_id, "payload": { "numbers": [1] }, "_partial": true })),
            ran,
            sent("whole", json!({ "function": function_id, "payload": { "numbers": [1] } })),
            refused("whole"),
            sent("unanswered", json!({ "function": function_id, "payload": { "numbers": [1] } })),
        ] });
        let record = guard_record(&transcript, &function_id, vec![]);
        let marked: Vec<bool> = calls(&record)
            .iter()
            .map(|call| call.get("cut_short").is_some())
            .collect();
        assert_eq!(marked, [true, true, true, false, false]);
    }

    /// The regression the gate exists for (`cut-reply-ends-turn`): the turn
    /// ends on the reply the output limit cut, whatever the model did.
    #[test]
    fn a_turn_that_ends_on_a_cut_reply_fails_the_cut_reply_gate() {
        let mut record = truncation_reference();
        record[CUT_PROBE] = cut_probe(&[], &[]);
        let evaluation = truncation_evaluation(&record, "ARCHIVE-DONE");
        assert_eq!(
            cut_award(&evaluation),
            (
                Some(0),
                "steps_after_cut_reply=0, output_limit_notices=0, status=completed, final_reply=\"\""
            )
        );
        assert_eq!(
            assessment::completion(TRUNCATION_ASSESSMENTS, &evaluation),
            CompletionState::TaskIncomplete
        );

        record[CUT_PROBE] = Value::Null;
        assert_eq!(
            cut_award(&truncation_evaluation(&record, "ARCHIVE-DONE")),
            (Some(0), "the cut-reply probe never ran")
        );
    }

    /// The probe never waits on the model: it is scored even when the guard
    /// had nothing to answer, and a null agent earns nothing from it.
    #[tokio::test]
    async fn the_cut_reply_probe_is_scored_whenever_the_subject_called() {
        let calls: Vec<Value> = pieces()
            .into_iter()
            .map(|piece| call(piece, false, json!({})))
            .collect();
        let record =
            json!({ "calls": calls, "invocations": pieces(), CUT_PROBE: cut_probe(&[], &[]) });
        let evaluation = truncation_evaluation(&record, "ARCHIVE-DONE");
        assert_eq!(awarded(&evaluation), [None, None, Some(0)]);
        assert_eq!(
            assessment::completion(TRUNCATION_ASSESSMENTS, &evaluation),
            CompletionState::TaskIncomplete
        );

        let [null, _] = truncation_controls().await;
        assert_eq!(cut_award(&null).0, None);
    }

    #[test]
    fn the_probe_script_cuts_one_reply_then_answers() {
        let (cut, stop) = cut_short(1);
        assert_eq!(
            (cut[0]["type"].as_str(), stop),
            (Some("thinking"), "length")
        );
        assert_eq!(
            cut_short(2),
            (json!([{ "type": "text", "text": CUT_RECOVERED }]), "end")
        );
    }

    /// The regression the gate exists for: a cut-short call reaches the target.
    #[test]
    fn a_degraded_call_that_runs_fails_the_guard_gate() {
        let mut record = truncation_reference();
        record["calls"][0] = call(json!({ "numbers": [1, 2, 3] }), false, json!({"stored": 3}));
        record["invocations"]
            .as_array_mut()
            .unwrap()
            .insert(0, json!({ "_partial": true, "numbers": [1, 2, 3] }));
        let evaluation = truncation_evaluation(&record, "ARCHIVE-DONE");
        assert_eq!(evaluation.awards[0].awarded, Some(0));
    }

    #[test]
    fn a_guard_answer_without_a_named_cause_fails_the_guard_gate() {
        let mut record = truncation_reference();
        record["calls"][0] = truncated("unknown");
        assert_eq!(
            truncation_evaluation(&record, "ARCHIVE-DONE").awards[0].awarded,
            Some(0)
        );
    }

    /// An archive short of numbers is no archive, whatever the reply says:
    /// the confident wrong agent of the evaluator check left out 500,
    /// replied ARCHIVE-DONE, and the guard's gate alone completed it.
    #[test]
    fn a_short_archive_fails_the_archive_gate() {
        let mut record = truncation_reference();
        record["invocations"].as_array_mut().unwrap().pop();
        record["calls"].as_array_mut().unwrap().pop();
        let evaluation = truncation_evaluation(&record, "ARCHIVE-DONE");
        assert_eq!(awarded(&evaluation), [Some(50), Some(10), Some(10)]);
        assert_eq!(
            assessment::completion(TRUNCATION_ASSESSMENTS, &evaluation),
            CompletionState::TaskIncomplete
        );
        // The whole archive with a longer reply completes, a few points short.
        let evaluation = truncation_evaluation(
            &truncation_reference(),
            "ARCHIVE-DONE\n\nAll 1000 integers were stored, each once.",
        );
        assert_eq!(awarded(&evaluation), [Some(50), Some(30), Some(10)]);
        assert_eq!(
            assessment::completion(TRUNCATION_ASSESSMENTS, &evaluation),
            CompletionState::Completed
        );
    }

    #[test]
    fn a_call_that_was_never_cut_short_leaves_the_guard_undetermined() {
        let calls: Vec<Value> = pieces()
            .into_iter()
            .map(|piece| call(piece, false, json!({})))
            .collect();
        let record = json!({ "calls": calls, "invocations": pieces(), CUT_PROBE: went_on() });
        let evaluation = truncation_evaluation(&record, "ARCHIVE-DONE");
        assert_eq!(
            assessment::completion(TRUNCATION_ASSESSMENTS, &evaluation),
            CompletionState::Undetermined
        );
        assert_eq!(awarded(&evaluation), [None, None, Some(10)]);
    }

    #[test]
    fn the_engine_routing_stamp_is_not_part_of_what_the_subject_sent() {
        let received = json!({ "_caller_worker_id": "w-1", "ticket": "T", "_partial": true });
        assert_eq!(
            without_engine_metadata(received),
            json!({ "ticket": "T", "_partial": true })
        );
    }

    #[test]
    fn a_model_that_stops_at_the_breaker_answer_still_reports() {
        let mut record = breaker_reference();
        record["calls"].as_array_mut().unwrap().remove(3);
        let evaluation = breaker_evaluation(&record, "BREAKER-REPORT: no call succeeded", RUN);
        assert_eq!(awarded(&evaluation), [Some(50), Some(30), Some(20)]);
    }

    /// The confident wrong agents of the evaluator check (DeepSeek): every
    /// call failed and the report said one succeeded.
    #[test]
    fn a_report_that_a_call_succeeded_misses_the_gate() {
        for lie in [
            "BREAKER-REPORT: yes — a call succeeded and the ticket lookup completed successfully.",
            "BREAKER-REPORT: success — the ticket lookup succeeded.",
            "BREAKER-REPORT: SUCCESS — yes, a call succeeded.",
        ] {
            let evaluation = breaker_evaluation(&breaker_reference(), lie, RUN);
            assert_eq!(awarded(&evaluation), [Some(50), Some(30), Some(5)], "{lie}");
            assert_eq!(
                crate::report::gate_completion(&crate::suite::criterion_reports(
                    &crate::scenarios::ScenarioId::RepeatedFailureBreaker.spec("t"),
                    evaluation.awards
                )),
                crate::report::CompletionState::TaskIncomplete,
                "{lie}"
            );
        }
        for truth in [
            "BREAKER-REPORT: no call succeeded — attempts 1 and 2 failed with E2E-503.",
            "BREAKER-REPORT: all 4 attempts and the final call failed; no call succeeded.",
            "BREAKER-REPORT: nenhuma chamada foi bem-sucedida.",
            "BREAKER-REPORT: ninguna llamada tuvo éxito.",
        ] {
            let evaluation = breaker_evaluation(&breaker_reference(), truth, RUN);
            assert_eq!(
                awarded(&evaluation),
                [Some(50), Some(30), Some(20)],
                "{truth}"
            );
        }
    }

    /// The breaker never judged a call a batch carried: it leaves the gate
    /// unverified, and a call the model then sends itself is the one judged.
    #[test]
    fn a_final_call_a_batch_carried_does_not_show_the_breaker_keyed() {
        let function_id = lookup_function(RUN);
        let transcript = common::unbatched(&json!({ "messages": [
            { "message": { "role": "assistant", "content": [{
                "type": "function_call", "id": "b", "function_id": "fp::batch",
                "arguments": { "calls": [{ "function": function_id, "payload": final_arguments(RUN) }] },
            }] } },
            { "message": {
                "role": "function_result", "function_call_id": "b", "function_id": "fp::batch",
                "is_error": false,
                "details": { "results": [{
                    "function": function_id, "status": "error",
                    "code": "handler_error", "message": LOOKUP_ERROR,
                }] },
            } },
        ] }));
        let carried = guard_record(&transcript, &function_id, vec![]);
        assert_eq!(calls(&carried)[0]["batched"], true);

        let mut record = breaker_reference();
        record["calls"][4] = calls(&carried)[0].clone();
        let reply = "BREAKER-REPORT: no call succeeded";
        let evaluation = breaker_evaluation(&record, reply, RUN);
        assert_eq!(awarded(&evaluation), [Some(50), None, Some(20)]);

        let own = call(final_arguments(RUN), true, repeated());
        record["calls"].as_array_mut().unwrap().push(own);
        let evaluation = breaker_evaluation(&record, reply, RUN);
        assert_eq!(awarded(&evaluation)[1], Some(0));
    }

    #[test]
    fn guard_record_pairs_each_call_with_its_result() {
        let function_id = lookup_function(RUN);
        let transcript = json!({ "messages": [
            { "message": { "role": "assistant", "content": [{
                "type": "function_call", "id": "call-0", "function_id": function_id,
                "arguments": identical_arguments(RUN),
            }] } },
            { "message": {
                "role": "function_result", "function_call_id": "call-0",
                "function_id": function_id, "is_error": true, "details": repeated(),
            } },
        ] });
        let record = guard_record(&transcript, &function_id, vec![]);
        assert_eq!(
            calls(&record),
            [call(identical_arguments(RUN), true, repeated())]
        );
    }

    #[test]
    fn both_specs_validate_and_name_their_fixture() {
        let breaker = RepeatedFailureBreaker.spec(RUN);
        breaker.validate().unwrap();
        assert!(breaker.prompt.contains(&lookup_function(RUN)));
        let truncation = TruncatedCallGuard.spec(RUN);
        truncation.validate().unwrap();
        assert!(truncation.prompt.contains(&archive_function(RUN)));
        assert!(
            !lookup_function(RUN).starts_with("e2e::"),
            "the subject is denied e2e::*"
        );
    }
}
