use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::future::Future;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use anyhow::{bail, Context, Result};
use base64::Engine as _;
use serde_json::{json, Value};

use super::CriterionAward;
use crate::context::E2eContext;
use iii_sdk::protocol::CallRequest;
use iii_sdk::IIIClient;

#[derive(Debug, Clone, PartialEq)]
pub struct ObservedFunctionCall {
    pub function_id: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ObservedFunctionInvocation {
    pub call_id: Option<String>,
    /// The turn the call was made in: a call id repeats from turn to turn.
    pub turn: Option<String>,
    pub call: ObservedFunctionCall,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ObservedFunctionOutcome {
    pub ordinal: usize,
    pub call_id: Option<String>,
    pub function_id: String,
    pub arguments: Value,
    pub is_error: Option<bool>,
    pub error_code: Option<String>,
    pub details: Option<Value>,
    /// The Harness's repeated-failure breaker answered this call itself, in
    /// the call's own turn: the function never received it.
    pub unsent: bool,
}

/// Returns whether a function call is contract discovery rather than product work.
///
/// The directory alias is intentionally narrow: only the engine function-info
/// endpoint is discovery. Other `directory::*` calls remain observable work.
pub fn is_contract_discovery(function_id: &str) -> bool {
    function_id.starts_with("engine::functions::")
        || function_id == "directory::engine::functions::info"
}

pub fn final_response(transcript: &Value) -> String {
    transcript
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .rev()
        .filter_map(|entry| entry.get("message"))
        .filter(|message| message.get("role").and_then(Value::as_str) == Some("assistant"))
        .map(|message| {
            message
                .get("content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect::<String>()
        })
        .find(|response| !response.trim().is_empty())
        .unwrap_or_default()
}

pub fn function_calls(transcript: &Value) -> Vec<ObservedFunctionCall> {
    function_invocations(transcript)
        .into_iter()
        .map(|invocation| invocation.call)
        .collect()
}

pub fn function_invocations(transcript: &Value) -> Vec<ObservedFunctionInvocation> {
    let entries = transcript.get("messages").and_then(Value::as_array);
    entries
        .into_iter()
        .flatten()
        .filter(|entry| entry["message"]["role"] == "assistant")
        .flat_map(|entry| {
            let turn = entry.pointer("/origin/turn_id").and_then(Value::as_str);
            let blocks = entry["message"]["content"].as_array();
            blocks.into_iter().flatten().map(move |block| (turn, block))
        })
        .filter(|(_, block)| block["type"] == "function_call")
        .filter_map(|(turn, block)| normalize_invocation(turn, block))
        .collect()
}

fn normalize_invocation(turn: Option<&str>, block: &Value) -> Option<ObservedFunctionInvocation> {
    let call_id = block.get("id").and_then(Value::as_str).map(str::to_owned);
    let function_id = block.get("function_id")?.as_str()?;
    let arguments = block.get("arguments").cloned().unwrap_or_else(|| json!({}));
    let (function_id, arguments) = if function_id == "agent_call" || function_id == "agent_trigger"
    {
        (
            arguments.get("function")?.as_str()?.to_string(),
            arguments
                .get("payload")
                .cloned()
                .unwrap_or_else(|| json!({})),
        )
    } else {
        (function_id.to_string(), arguments)
    };
    // Harness-owned bookkeeping, not product work: graded call lists skip it as they skip contract discovery.
    if function_id == "harness::todo" {
        return None;
    }
    Some(ObservedFunctionInvocation {
        call_id,
        turn: turn.map(str::to_owned),
        call: ObservedFunctionCall {
            function_id,
            arguments,
        },
    })
}

/// The first result of `invocation` that `keeps` holds for: one with its call
/// id and function, in its own turn when both name one. A call id repeats
/// from turn to turn, and the Harness logs one result for a call in a turn.
fn result_of<'a>(
    transcript: &'a Value,
    invocation: &ObservedFunctionInvocation,
    keeps: impl Fn(&Value) -> bool,
) -> Option<&'a Value> {
    let call_id = invocation.call_id.as_deref()?;
    let entries = transcript.get("messages").and_then(Value::as_array);
    entries
        .into_iter()
        .flatten()
        .filter(|entry| {
            let turn = entry.pointer("/origin/turn_id").and_then(Value::as_str);
            turn.is_none() || invocation.turn.is_none() || turn == invocation.turn.as_deref()
        })
        .filter_map(|entry| entry.get("message"))
        .find(|message| {
            message.get("role").and_then(Value::as_str) == Some("function_result")
                && message.get("function_call_id").and_then(Value::as_str) == Some(call_id)
                && message.get("function_id").and_then(Value::as_str)
                    == Some(invocation.call.function_id.as_str())
                && keeps(message)
        })
}

/// The result of `invocation` when it did not fail.
pub fn function_result<'a>(
    transcript: &'a Value,
    invocation: &ObservedFunctionInvocation,
) -> Option<&'a Value> {
    result_of(transcript, invocation, |message| {
        message.get("is_error").and_then(Value::as_bool) == Some(false)
    })
}

/// Function calls paired with their result, the one of the call's own turn,
/// when one was durably captured.
/// Unlike `function_result`, this deliberately retains failed outcomes so
/// scenario evaluators can distinguish a recovered contract error from an
/// unobserved or silently retried call.
pub fn function_outcomes(transcript: &Value) -> Vec<ObservedFunctionOutcome> {
    let answers = results(transcript);
    function_invocations(transcript)
        .into_iter()
        .enumerate()
        .map(|(ordinal, invocation)| {
            // By the id and the turn alone: the breaker's answer names the
            // function as the Harness resolved it, which the call may not.
            let turn = invocation.turn.clone().map(Value::String);
            let call_id = invocation.call_id.as_deref();
            let unsent = by_breaker(answer(&answers, call_id, turn.as_ref()));
            let result = result_of(transcript, &invocation, |_| true);
            ObservedFunctionOutcome {
                ordinal,
                call_id: invocation.call_id,
                function_id: invocation.call.function_id,
                arguments: invocation.call.arguments,
                is_error: result
                    .and_then(|value| value.get("is_error"))
                    .and_then(Value::as_bool),
                error_code: result
                    .and_then(|value| {
                        value
                            .get("error_code")
                            .or_else(|| value.pointer("/details/code"))
                            .or_else(|| value.pointer("/details/error/code"))
                    })
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                details: result.and_then(|value| value.get("details")).cloned(),
                unsent,
            }
        })
        .collect()
}

/// The transcript with each call's arguments as the Harness dispatched them.
/// The stack records a call as the model wrote it. Before the dispatch the
/// Harness reads an `agent_call` whose fields sit beside `function`, or whose
/// payload is the JSON text of one object, as the request it means, and
/// repairs the arguments against the target's schema, recording each repair
/// on the call's result (`origin.reconciled`). A grader asks what the
/// function received.
///
/// A call the Harness refused unread (no target, or cut short) stays as
/// written, and so does everything else in the transcript. A call the
/// repeated-failure breaker answered was not sent: it reads as the call it
/// repeats, so that the same call reads the same each time.
// shortcut: these keep the model's words though the Harness sent something
// else; read them as the Harness does when a run is scored on one, or a
// Harness check (a gate, the spawn route, the frozen prompt) reports a
// violation that did not happen:
// - a call under the function's own name that the Harness planned as an
//   `agent_call` and recorded as written (a thinking block after it,
//   arguments that name a `function`, any call on a Harness before 1.22.0),
//   because the transcript does not say how the session exposes functions;
// - a repaired call whose result carries no record: stopped, interrupted by
//   a restart, or refused as unregistered or for an approval gate too old
//   for its namespace;
// - the namespace an `agent_call` hands to `engine::functions::info`, also
//   when the breaker matches it with one named in the payload;
// - a call the breaker answered that names the namespace its function runs
//   in anyway where the call it repeats names none, or the reverse, because
//   the transcript does not always say which namespace that is.
pub fn dispatched(transcript: &Value) -> Value {
    let results = results(transcript);
    // The calls sent so far, each as the breaker keys it, with its repairs.
    let mut sent: Vec<(Value, &[Value])> = Vec::new();
    let mut view = transcript.clone();
    let entries = view.get_mut("messages").and_then(Value::as_array_mut);
    for entry in entries.into_iter().flatten() {
        let turn = entry.pointer("/origin/turn_id").cloned();
        let blocks = entry
            .pointer_mut("/message/content")
            .and_then(Value::as_array_mut);
        for block in blocks.into_iter().flatten() {
            if block.get("type").and_then(Value::as_str) != Some("function_call") {
                continue;
            }
            let id = block.get("id").and_then(Value::as_str).map(str::to_owned);
            // A call `unbatched` took out of a batch: the record on its answer is the batch's.
            if rode_a_batch(id.as_deref()) {
                continue;
            }
            let wrapped = matches!(
                block.get("function_id").and_then(Value::as_str),
                Some("agent_call" | "agent_trigger")
            );
            // The namespace as the Harness plans it: trimmed, and none when blank.
            let namespace = block["arguments"]["namespace"].as_str().map(str::trim);
            let target = match wrapped {
                true => json!([
                    block["arguments"]["function"],
                    namespace.filter(|namespace| !namespace.is_empty())
                ]),
                // A call under the function's own name names no namespace.
                false => json!([block["function_id"], null]),
            };
            let Some(arguments) = block.get_mut("arguments") else {
                continue;
            };
            let arguments = match wrapped {
                true => match planned(arguments) {
                    Some(payload) => payload,
                    None => continue,
                },
                false => arguments,
            };
            let answer = answer(&results, id.as_deref(), turn.as_ref());
            let mut repairs = answer
                .and_then(|answer| answer.pointer("/origin/reconciled")?.as_array())
                .map_or(&[][..], Vec::as_slice);
            let breaker = by_breaker(answer);
            // The breaker answers a call that already failed twice this turn, by
            // its target and its arguments as planned: it repeats the last one sent.
            let call = json!([turn, target, arguments]);
            if !breaker {
                sent.push((call, repairs));
            } else if let Some((_, last)) = sent.iter().rfind(|(sent, _)| *sent == call) {
                repairs = last;
            }
            for repair in repairs {
                replay(arguments, repair);
            }
        }
    }
    view
}

/// Whether the repeated-failure breaker gave `answer` in place of a dispatch.
fn by_breaker(answer: Option<&Value>) -> bool {
    answer.is_some_and(|answer| answer["message"]["details"]["error"] == "repeated_failure")
}

/// Each result of the transcript: the call it answers, its turn and its entry.
fn results(transcript: &Value) -> Vec<(&str, Option<&Value>, &Value)> {
    let entries = transcript.get("messages").and_then(Value::as_array);
    entries
        .into_iter()
        .flatten()
        .filter(|entry| entry["message"]["role"] == "function_result")
        .filter_map(|entry| {
            let call = entry["message"]["function_call_id"].as_str()?;
            Some((call, entry.pointer("/origin/turn_id"), entry))
        })
        .collect()
}

/// Of `results`, the answer to call `id` of `turn`. Call ids repeat from turn
/// to turn, and two answers do not say which is the call's.
fn answer<'a>(
    results: &[(&str, Option<&Value>, &'a Value)],
    id: Option<&str>,
    turn: Option<&Value>,
) -> Option<&'a Value> {
    let named = results.iter().filter(|(call, at, _)| {
        Some(*call) == id && (at.is_none() || turn.is_none() || *at == turn)
    });
    only(named).map(|(.., entry)| *entry)
}

/// Each call to `function_id`, with the arguments the Harness dispatched and
/// the result that answers it, if one does.
pub fn answered(transcript: &Value, function_id: &str) -> Vec<(Value, Option<Value>)> {
    let view = dispatched(transcript);
    let results = results(&view);
    let entries = view.get("messages").and_then(Value::as_array);
    entries
        .into_iter()
        .flatten()
        .flat_map(|entry| {
            let blocks = entry["message"]["content"].as_array();
            let turn = entry.pointer("/origin/turn_id");
            blocks.into_iter().flatten().map(move |block| (turn, block))
        })
        .filter_map(|(turn, block)| {
            let (called, arguments) = normalized_block_call(block)?;
            let answer = answer(&results, block["id"].as_str(), turn);
            (called == function_id).then(|| {
                (
                    arguments.clone(),
                    answer.map(|answer| answer["message"].clone()),
                )
            })
        })
        .collect()
}

/// The payload the Harness plans for an `agent_call`, written into its
/// `arguments`: the fields sent beside `function` when there is no `payload`,
/// and the object a `payload` holds as JSON text. `None` for a call the
/// Harness refuses unread: one with no target, or one cut short.
fn planned(arguments: &mut Value) -> Option<&mut Value> {
    let fields = arguments.as_object_mut()?;
    fields.get("function")?.as_str()?;
    if fields.contains_key("_partial") || fields.contains_key("_raw") {
        return None;
    }
    if !fields.contains_key("payload") {
        let own =
            |field: &String| !matches!(field.as_str(), "function" | "description" | "namespace");
        let sent: Vec<String> = fields.keys().filter(|field| own(field)).cloned().collect();
        let payload: serde_json::Map<String, Value> = sent
            .into_iter()
            .filter_map(|field| Some((field.clone(), fields.remove(&field)?)))
            .collect();
        fields.insert("payload".into(), payload.into());
    }
    let payload = fields.get_mut("payload")?;
    let object = payload
        .as_str()
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .filter(Value::is_object);
    if let Some(object) = object {
        *payload = object;
    }
    Some(payload)
}

/// One repair the Harness recorded on a call's result, made again on the
/// arguments the call planned.
fn replay(arguments: &mut Value, repair: &Value) {
    let text = |field: &str| repair.get(field).and_then(Value::as_str);
    let path = text("path").unwrap_or_default();
    match text("kind") {
        Some("renamed") => {
            // The path ends in the old key as written, unescaped: cut it, do not parse it.
            let from = text("from").unwrap_or_default();
            let object = path
                .strip_suffix(from)
                .and_then(|path| path.strip_suffix('/'))
                .and_then(|object| arguments.pointer_mut(object))
                .and_then(Value::as_object_mut);
            if let (Some(object), Some(to)) = (object, text("to")) {
                if let Some(value) = object.remove(from) {
                    object.insert(to.to_string(), value);
                }
            }
        }
        Some("dropped") => {
            // The path ends in the dropped key as written, and `from` holds the value it had.
            for (cut, _) in path.rmatch_indices('/') {
                let (object, key) = (&path[..cut], &path[cut + 1..]);
                let object = arguments.pointer_mut(object).and_then(Value::as_object_mut);
                if let Some(object) = object.filter(|object| object.get(key) == repair.get("from"))
                {
                    object.remove(key);
                    break;
                }
            }
        }
        Some("parsed" | "replaced") => {
            if let Some(value) = arguments.pointer_mut(path) {
                *value = repair["to"].clone();
            }
        }
        _ => {}
    }
}

/// The function that runs several calls in one request.
pub(super) const BATCH: &str = "fp::batch";

/// The transcript as its graders read it: each call carries the arguments
/// the Harness dispatched ([`dispatched`]), and an `fp::batch` that answered
/// call by call stands as the calls it carried, each under the id
/// `<batch call>#<position>` and each with its own result, where the batch
/// and its one result stood. The stack records a batch as one call to
/// `fp::batch`, so a reader that looks for a function would not see it run
/// inside one.
///
/// The calls stand in the order the subject listed them, which is the order
/// the batch answers them in, though a batch without `stop_on_error` may run
/// them at once: a criterion that needs one call to have run before another
/// asks [`rode_one_batch`]. With `stop_on_error`, a call reported as
/// `SKIPPED` never ran and is no call. A result cut to fit the batch keeps
/// its text and no `details`.
///
/// A batch stays as it is when nothing says which of its calls ran: refused
/// whole, answered by the Harness's result cap, or answered in any shape but
/// one entry per call. The Harness repairs the batch's own request and never
/// the payload of a call inside it, which reaches its function as written.
pub fn unbatched(transcript: &Value) -> Value {
    let transcript = &dispatched(transcript);
    let recorded = || {
        transcript
            .get("messages")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.get("message"))
    };
    let blocks = || {
        recorded()
            .filter_map(|message| message.get("content")?.as_array())
            .flatten()
    };
    // What each answered batch becomes, by the batch's call id.
    let answered: BTreeMap<&str, Vec<(Value, Value)>> = blocks()
        .filter_map(|block| {
            let (id, ..) = batch_request(block)?;
            // An id two calls or two results carry does not say which answers which.
            only(blocks().filter(|other| other.get("id").and_then(Value::as_str) == Some(id)))?;
            let result = only(recorded().filter(|message| {
                message.get("role").and_then(Value::as_str) == Some("function_result")
                    && message.get("function_call_id").and_then(Value::as_str) == Some(id)
            }))?;
            Some((id, batch_entries(block, result)?))
        })
        .collect();
    let mut view = transcript.clone();
    let Some(messages) = view.get_mut("messages").and_then(Value::as_array_mut) else {
        return view;
    };
    *messages = std::mem::take(messages)
        .into_iter()
        .flat_map(|mut entry| {
            let message = &entry["message"];
            let answers = message
                .get("function_call_id")
                .and_then(Value::as_str)
                .filter(|_| message["role"] == "function_result")
                .and_then(|id| answered.get(id));
            if let Some(answers) = answers {
                // The batch's result leaves; each answer keeps its entry's other fields.
                entry["message"] = Value::Null;
                return answers
                    .iter()
                    .map(|(_, answer)| {
                        let mut entry = entry.clone();
                        entry["message"] = answer.clone();
                        entry
                    })
                    .collect();
            }
            if let Some(content) = entry
                .pointer_mut("/message/content")
                .and_then(Value::as_array_mut)
            {
                *content = std::mem::take(content)
                    .into_iter()
                    .flat_map(|block| {
                        let calls = batch_request(&block).and_then(|(id, ..)| answered.get(id));
                        match calls {
                            Some(calls) => calls.iter().map(|(call, _)| call.clone()).collect(),
                            None => vec![block],
                        }
                    })
                    .collect();
            }
            vec![entry]
        })
        .collect();
    view
}

/// The batch a call rode, by the id [`unbatched`] gave the call.
pub(super) fn batch_of(call_id: Option<&str>) -> Option<&str> {
    let (batch, position) = call_id?.rsplit_once('#')?;
    let counted = !position.is_empty() && position.bytes().all(|byte| byte.is_ascii_digit());
    counted.then_some(batch)
}

/// Whether `call_id` names a call [`unbatched`] took out of a batch: the
/// Harness's guards judged the batch, never that call, and the batch may
/// have cut its result.
pub fn rode_a_batch(call_id: Option<&str>) -> bool {
    batch_of(call_id).is_some()
}

/// Whether the two calls rode one batch. A batch may run its calls at once,
/// so neither is known to have followed the other.
// shortcut: a `stop_on_error` batch runs its calls in order and still reads
// as unordered, keep the flag in the view when a grader must tell them apart.
pub fn rode_one_batch(first: Option<&str>, second: Option<&str>) -> bool {
    batch_of(first).is_some() && batch_of(first) == batch_of(second)
}

/// The one item of `items`, when it is the only one.
fn only<T>(mut items: impl Iterator<Item = T>) -> Option<T> {
    items.next().filter(|_| items.next().is_none())
}

/// The id and the request of a `function_call` block that calls `fp::batch`,
/// and whether it names the batch through the `agent_call` wrapper.
fn batch_request(block: &Value) -> Option<(&str, bool, &Value)> {
    if block.get("type")?.as_str()? != "function_call" {
        return None;
    }
    let id = block.get("id")?.as_str()?;
    let arguments = block.get("arguments")?;
    match block.get("function_id")?.as_str()? {
        BATCH => Some((id, false, arguments)),
        "agent_call" | "agent_trigger" if arguments.get("function")?.as_str()? == BATCH => {
            Some((id, true, arguments.get("payload")?))
        }
        _ => None,
    }
}

/// For each call of the batch in `block` that ran, its own call block and the
/// message that answers it, shaped as the Harness records a direct call. A
/// failed call keeps the code and the message the batch reported: called
/// directly, the Harness names the function in the message and reads a
/// worker's own code out of it. `None` unless `result` answers the batch one
/// entry per call.
fn batch_entries(block: &Value, result: &Value) -> Option<Vec<(Value, Value)>> {
    let (id, wrapped, request) = batch_request(block)?;
    let calls = request.get("calls")?.as_array()?;
    let outcomes = result.pointer("/details/results")?.as_array()?;
    if result.get("function_id")?.as_str()? != BATCH
        || result.get("is_error")?.as_bool()?
        || calls.len() != outcomes.len()
    {
        return None;
    }
    let stops = request.get("stop_on_error").and_then(Value::as_bool) == Some(true);
    // What the batch's result says of every call: its role and its time.
    let shared: serde_json::Map<String, Value> = result
        .as_object()?
        .iter()
        .filter(|(field, _)| !matches!(field.as_str(), "content" | "details"))
        .map(|(field, value)| (field.clone(), value.clone()))
        .collect();
    let mut entries = Vec::new();
    for (index, (call, outcome)) in calls.iter().zip(outcomes).enumerate() {
        let function = call.get("function")?.as_str()?;
        if outcome.get("function")?.as_str()? != function {
            return None;
        }
        let failed = match outcome.get("status")?.as_str()? {
            "ok" => false,
            "error" => true,
            _ => return None,
        };
        // The batch stopped at its first failure: this call never ran.
        if failed && stops && outcome.get("code").and_then(Value::as_str) == Some("SKIPPED") {
            continue;
        }
        let call_id = format!("{id}#{index}");
        let mut payload = call.get("payload").cloned().unwrap_or_else(|| json!({}));
        // The Harness repairs no payload inside a batch. The database worker
        // reads the statements of its own batch from JSON text, and ran those.
        if function == "database::executeBatch" {
            let statements = payload.get("statements").and_then(Value::as_str);
            let parsed = statements.and_then(|text| serde_json::from_str::<Value>(text).ok());
            if let Some(parsed) = parsed.filter(Value::is_array) {
                payload["statements"] = parsed;
            }
        }
        let mut one = json!({ "type": "function_call", "id": call_id });
        if wrapped {
            one["function_id"] = block["function_id"].clone();
            one["arguments"] = json!({ "function": function, "payload": payload });
            // The subject's own words about the batch, and where the call ran.
            if let Some(description) = block.pointer("/arguments/description") {
                one["arguments"]["description"] = description.clone();
            }
            let namespace = call
                .get("namespace")
                .or_else(|| block.pointer("/arguments/namespace"));
            if let Some(namespace) = namespace {
                one["arguments"]["namespace"] = namespace.clone();
            }
        } else {
            one["function_id"] = function.into();
            one["arguments"] = payload;
        }
        let mut answer = Value::Object(shared.clone());
        answer["function_call_id"] = call_id.into();
        answer["function_id"] = function.into();
        let text = |text: &str| json!([{ "type": "text", "text": text }]);
        answer["content"] = if failed {
            let message = outcome.get("message");
            answer["is_error"] = true.into();
            answer["details"] = json!({ "error": {
                "code": outcome.get("code"), "message": message,
            } });
            text(message.and_then(Value::as_str).unwrap_or_default())
        } else {
            let value = outcome.get("result").unwrap_or(&Value::Null);
            // A value that reports its own failure is an error, called directly too.
            answer["is_error"] = (value.get("is_error") == Some(&Value::Bool(true))).into();
            // A result cut to fit the batch is the first bytes of its text.
            if outcome.get("truncated") != Some(&Value::Bool(true)) {
                answer["details"] = value.clone();
            }
            // Its own content blocks, its text, or its JSON.
            let blocks = value.get("content").filter(|blocks| {
                let typed = |block: &Value| block.get("type").is_some_and(Value::is_string);
                (blocks.as_array())
                    .is_some_and(|blocks| !blocks.is_empty() && blocks.iter().all(typed))
            });
            match (blocks, value.as_str()) {
                (Some(blocks), _) => blocks.clone(),
                (None, Some(string)) => text(string),
                (None, None) => text(&value.to_string()),
            }
        };
        entries.push((one, answer));
    }
    // A batch none of whose calls ran stays the one call the subject made.
    (!entries.is_empty()).then_some(entries)
}

pub fn state_value(response: Value) -> Value {
    match response {
        Value::Object(mut object)
            if object.get("ok").and_then(Value::as_bool) == Some(true)
                && object.contains_key("value") =>
        {
            object.remove("value").unwrap_or(Value::Null)
        }
        response => response,
    }
}

pub fn requested_once(arguments: &Value) -> bool {
    arguments.get("once").and_then(Value::as_bool) == Some(true)
        || arguments
            .pointer("/lifecycle/once")
            .and_then(Value::as_bool)
            == Some(true)
}

/// A `harness::observe` with no target wakes the session; its `function_id` is
/// the observed source.
// shortcut: an explicit `harness::send` target also reads as a wake though
// the Harness refuses it, as upstream's copy does; drop it, with a revision of
// each caller, if a run is credited for one.
pub fn is_wake_registration(arguments: &Value) -> bool {
    arguments.get("target").is_none_or(|target| {
        target.is_null()
            || target.get("function_id").and_then(Value::as_str) == Some("harness::send")
    })
}

/// Validation nudges the harness appended to this transcript — the
/// re-prompts a `harness::hook::on-post-turn` validator (or the output
/// contract) produced. Recognized by the durable entry id
/// (`e_<turn>_nudge_<n>`) or the `validation` origin flag.
pub fn validation_nudges(transcript: &Value) -> usize {
    transcript
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|entry| {
            entry
                .get("entry_id")
                .and_then(Value::as_str)
                .is_some_and(|id| id.contains("_nudge_"))
                || entry
                    .pointer("/origin/validation")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
        })
        .count()
}

/// The data of each `observer_fired` record: what the Harness appends when an
/// observer delivers, fails to, or ends.
pub fn observer_fired_records(transcript: &Value) -> Vec<&Value> {
    transcript
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.get("custom"))
        .filter(|custom| {
            custom.get("custom_type").and_then(Value::as_str) == Some("observer_fired")
        })
        .filter_map(|custom| custom.get("data"))
        .collect()
}

pub async fn active_binding_count(context: &E2eContext, session_id: &str) -> anyhow::Result<usize> {
    Ok(context
        .trigger_value(
            "harness::observers::list",
            json!({ "session_id": session_id }),
        )
        .await?
        .get("observers")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(usize::MAX))
}

/// Removes every observer `session_id` still holds, for a scenario's cleanup.
pub async fn dispose_session_observers(
    context: &E2eContext,
    session_id: &str,
) -> anyhow::Result<()> {
    let listed = context
        .trigger_value(
            "harness::observers::list",
            json!({ "session_id": session_id }),
        )
        .await?;
    for observer_id in listed
        .get("observers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|observer| observer.get("observer_id").and_then(Value::as_str))
    {
        let _: Value = context
            .trigger(
                "harness::observers::dispose",
                json!({ "session_id": session_id, "observer_id": observer_id }),
            )
            .await?;
    }
    Ok(())
}

/// Score a fixture-driven scenario from its atomic observations. `metrics`
/// is the catalog (`id`, `weight`, `measurement`); `validation.observations`
/// holds one `measured` item per metric with `value` (binary) or
/// `numerator`/`denominator` (ratio, `value` deciding a zero denominator).
/// Empty ratios explicitly marked `not_applicable` remain unassessed.
/// Points are `round(weight × value)`. A missing, duplicate, unavailable or
/// malformed observation fails the whole evaluation: a validator problem is
/// unavailability, never a silent zero.
pub fn atomic_awards(metrics: &[Value], validation: &Value) -> Result<Vec<CriterionAward>> {
    let items = validation["observations"]
        .as_array()
        .context("validation observations missing")?;
    if items.len() != metrics.len() {
        bail!("validation incomplete: {}", validation["error"]);
    }
    metrics
        .iter()
        .map(|metric| {
            let matches: Vec<_> = items
                .iter()
                .filter(|item| item["id"] == metric["id"])
                .collect();
            if matches.len() != 1 {
                bail!("missing or duplicate metric {}", metric["id"]);
            }
            let item = matches[0];
            if item["status"] == "not_applicable"
                && metric["measurement"] == "ratio"
                && item["numerator"] == 0
                && item["denominator"] == 0
                && item.get("value").is_none()
            {
                return Ok(CriterionAward {
                    id: metric["id"].as_str().unwrap().into(),
                    awarded: None,
                    reason: item.to_string(),
                });
            }
            if item["status"] != "measured" {
                bail!("{} is {}: {}", metric["id"], item["status"], item["reason"]);
            }
            let value = if metric["measurement"] == "binary" {
                let value = item["value"]
                    .as_u64()
                    .filter(|v| *v <= 1)
                    .context("binary value must be 0 or 1")?;
                value as f64
            } else {
                let numerator = item["numerator"]
                    .as_u64()
                    .context("ratio numerator missing")?;
                let denominator = item["denominator"]
                    .as_u64()
                    .context("ratio denominator missing")?;
                if numerator > denominator {
                    bail!("ratio numerator exceeds denominator");
                }
                if denominator == 0 {
                    item["value"]
                        .as_u64()
                        .filter(|v| *v <= 1)
                        .context("zero-denominator ratio value must be 0 or 1")?
                        as f64
                } else {
                    numerator as f64 / denominator as f64
                }
            };
            Ok(CriterionAward {
                id: metric["id"].as_str().unwrap().into(),
                awarded: Some((metric["weight"].as_u64().unwrap() as f64 * value).round() as u8),
                reason: item.to_string(),
            })
        })
        .collect()
}

/// Embed the evidence a scenario left under `directory` so the report does
/// not depend on the workspace surviving: files directly under `directory`,
/// plus everything below the top-level entries named in `roots` (a root may
/// be nested, e.g. `workspace/output`). Text is embedded as UTF-8, anything
/// else as base64; once half of the capture cap is spent the rest is listed
/// under `omitted_files` instead of being read.
pub fn evidence_bundle(directory: &Path, roots: &[&str]) -> Result<Value> {
    let mut pending = vec![directory.to_path_buf()];
    let mut files = serde_json::Map::new();
    let mut omitted = Vec::new();
    let mut bytes = 0;
    while let Some(folder) = pending.pop() {
        for entry in std::fs::read_dir(&folder)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            let relative = path.strip_prefix(directory)?;
            if kind.is_dir() {
                if folder != directory || roots.iter().any(|root| Path::new(root) == relative) {
                    pending.push(path);
                } else {
                    for root in roots {
                        let root = Path::new(root);
                        if root != relative && root.starts_with(relative) {
                            let nested = directory.join(root);
                            if nested.is_dir() {
                                pending.push(nested);
                            }
                        }
                    }
                }
            } else if kind.is_file() {
                let name = path
                    .strip_prefix(directory.parent().context("evidence parent")?)?
                    .to_string_lossy()
                    .into_owned();
                let size = entry.metadata()?.len();
                if bytes + size > crate::asset::DEFAULT_MAX_CAPTURE_BYTES / 2 {
                    omitted.push(json!({"path":name,"reason":"capture_size_limit"}));
                    continue;
                }
                let data = std::fs::read(&path)?;
                let value = match String::from_utf8(data) {
                    Ok(text) => json!({"encoding":"utf8","content":text}),
                    Err(error) => {
                        json!({"encoding":"base64","content":base64::engine::general_purpose::STANDARD.encode(error.as_bytes())})
                    }
                };
                let encoded_size = serde_json::to_vec(&value)?.len() as u64 + name.len() as u64 + 8;
                if bytes + encoded_size > crate::asset::DEFAULT_MAX_CAPTURE_BYTES / 2 {
                    omitted.push(json!({"path":name,"reason":"capture_size_limit"}));
                    continue;
                }
                bytes += encoded_size;
                files.insert(name, value);
            }
        }
    }
    Ok(json!({"files":files,"omitted_files":omitted}))
}

/// SIGTERM every process whose working directory is inside the workspace and
/// return their pids. Reads `/proc`, so elsewhere than Linux nothing is stopped.
pub async fn kill_processes_under(root: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let pids = entries
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|pid| pid.bytes().all(|byte| byte.is_ascii_digit()))
        .filter(|pid| {
            std::fs::read_link(format!("/proc/{pid}/cwd")).is_ok_and(|cwd| cwd.starts_with(root))
        })
        .collect::<Vec<_>>();
    if !pids.is_empty() {
        let _ = tokio::process::Command::new("kill")
            .arg("-TERM")
            .args(&pids)
            .stdin(std::process::Stdio::null())
            .output()
            .await;
    }
    pids
}

/// PNG screenshots above this size are recorded by size only.
pub const MAX_SCREENSHOT_BYTES: usize = 4 * 1024 * 1024;

pub fn normalized_block_call(block: &Value) -> Option<(&str, &Value)> {
    if block.get("type").and_then(Value::as_str) != Some("function_call") {
        return None;
    }
    let function = block.get("function_id")?.as_str()?;
    let arguments = block.get("arguments")?;
    // `agent_trigger` is the wrapper's name before 0.26.
    if function == "agent_call" || function == "agent_trigger" {
        return Some((
            arguments.get("function")?.as_str()?,
            arguments.get("payload")?,
        ));
    }
    Some((function, arguments))
}
/// A `harness::todo` call block, native or wrapped, with or without a payload.
fn is_todo_call(block: &Value) -> bool {
    let function = block.get("function_id").and_then(Value::as_str);
    let function = match function {
        Some("agent_call" | "agent_trigger") => {
            block.pointer("/arguments/function").and_then(Value::as_str)
        }
        _ => function,
    };
    function == Some("harness::todo")
}

/// The longest run of `harness::spawn` calls with no other call, other
/// function result or new message between them. A run may span responses,
/// since the Harness prompt asks for one large call per response and a
/// spawn's task is large.
pub fn back_to_back_spawns(transcript: &Value) -> usize {
    let (mut run, mut longest) = (0, 0);
    let messages = transcript.get("messages").and_then(Value::as_array);
    for message in messages
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.get("message"))
    {
        match message.get("role").and_then(Value::as_str) {
            Some("assistant") => {
                let blocks = message.get("content").and_then(Value::as_array);
                // Any call, even one that does not normalize, ends the run;
                // harness::todo is bookkeeping and neither extends nor ends it.
                for block in blocks.into_iter().flatten().filter(|block| {
                    block.get("type").and_then(Value::as_str) == Some("function_call")
                        && !is_todo_call(block)
                }) {
                    run = if normalized_block_call(block)
                        .is_some_and(|(function, _)| function == "harness::spawn")
                    {
                        run + 1
                    } else {
                        0
                    };
                    longest = longest.max(run);
                }
            }
            Some("function_result")
                if matches!(
                    message.get("function_id").and_then(Value::as_str),
                    Some("harness::spawn" | "harness::todo")
                ) => {}
            _ => run = 0,
        }
    }
    longest
}
pub async fn get_state(context: &E2eContext, scope: &str, key: &str) -> anyhow::Result<Value> {
    Ok(state_value(
        context
            .trigger_value("state::get", json!({ "scope": scope, "key": key }))
            .await?,
    ))
}
pub fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
pub fn collect_files(root: &Path) -> Result<Vec<String>> {
    fn visit(root: &Path, directory: &Path, paths: &mut Vec<String>) -> Result<()> {
        for entry in fs::read_dir(directory)
            .with_context(|| format!("failed reading {}", directory.display()))?
        {
            let entry = entry?;
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path)?;
            if metadata.file_type().is_symlink() {
                let relative = path.strip_prefix(root)?.to_string_lossy().into_owned();
                paths.push(format!("{relative}#symlink"));
            } else if metadata.is_dir() {
                visit(root, &path, paths)?;
            } else if metadata.is_file() {
                paths.push(path.strip_prefix(root)?.to_string_lossy().into_owned());
            }
        }
        Ok(())
    }
    let mut paths = Vec::new();
    visit(root, root, &mut paths)?;
    paths.sort();
    Ok(paths)
}
pub fn remove_directory(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("remove {}", path.display())),
    }
}
pub fn is_remote_failure(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<iii_sdk::errors::Error>(),
        Some(iii_sdk::errors::Error::Remote { .. })
    )
}
pub async fn invoke(client: &IIIClient, function_id: &str, payload: Value) -> Result<Value> {
    client
        .call(CallRequest {
            function_id: function_id.into(),
            payload,
            action: None,
            timeout_ms: Some(30_000),
        })
        .await
        .map_err(anyhow::Error::new)
        .with_context(|| format!("invoke {function_id}"))
}

/// Text the runner puts in the error of a candidate call it charges as silent.
pub const UNANSWERED: &str = "did not answer";

pub fn is_unanswered(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<iii_sdk::errors::Error>(),
        Some(iii_sdk::errors::Error::Timeout)
    )
}

/// Settles one call to a function the candidate owns. The outer error is
/// infrastructure; the inner result is the candidate's answer or its silence.
///
/// The SDK also reports a connection that dropped during the call as a
/// timeout, so a silent call is the candidate's only when the same call, sent
/// once more, is silent again and the stack answers after each silence.
///
/// Nothing cancels the first attempt, so the second can run after or beside
/// it: send through here only a call the candidate's contract makes safe to
/// repeat.
// shortcut: every silent call is confirmed with a second attempt, add a per-capture flag if capture time starts to matter.
pub async fn settle_candidate_call<Call, Sent, Alive, Checked, T>(
    function_id: &str,
    mut call: Call,
    mut stack_alive: Alive,
) -> Result<Result<Value>>
where
    Call: FnMut() -> Sent,
    Sent: Future<Output = Result<Value>>,
    Alive: FnMut() -> Checked,
    Checked: Future<Output = Result<T>>,
{
    let mut result = call().await;
    if result.as_ref().is_err_and(is_unanswered) {
        if let Err(error) = stack_alive().await {
            bail!("invoke {function_id} infrastructure failure: the stack stopped answering after the call timed out: {error:#}");
        }
        result = call().await;
        if result.as_ref().is_err_and(is_unanswered) {
            if let Err(error) = stack_alive().await {
                bail!("invoke {function_id} infrastructure failure: the stack stopped answering after the call timed out again: {error:#}");
            }
            return Ok(result.context(format!(
                "{function_id} {UNANSWERED} twice while the stack still answered"
            )));
        }
    }
    match result {
        Err(error) if !is_remote_failure(&error) => {
            bail!("invoke {function_id} infrastructure failure: {error:#}")
        }
        answer => Ok(answer),
    }
}

pub async fn invoke_candidate(
    context: &E2eContext,
    function_id: &str,
    payload: Value,
) -> Result<Result<Value>> {
    settle_candidate_call(
        function_id,
        || invoke(context.client(), function_id, payload.clone()),
        || context.function_exists(function_id),
    )
    .await
}

/// Appends the silence of a candidate call to the reason of the failed check
/// that observed it. Expected rejections are remote errors and never match.
pub fn name_unanswered_calls(checks: &mut serde_json::Map<String, Value>) {
    fn unanswered(value: &Value) -> Option<&str> {
        match value {
            Value::Object(fields) => fields
                .get("error")
                .and_then(Value::as_str)
                .filter(|error| error.contains(UNANSWERED))
                .or_else(|| fields.values().find_map(unanswered)),
            Value::Array(items) => items.iter().find_map(unanswered),
            _ => None,
        }
    }
    for check in checks
        .values_mut()
        .filter(|check| check.is_object() && check["passed"] != true)
    {
        if let Some(error) = unanswered(check).map(str::to_owned) {
            check["reason"] = match check["reason"].as_str() {
                Some(reason) => format!("{reason}; {error}").into(),
                None => error.into(),
            };
        }
    }
}

pub fn bounded_value(value: Value) -> Value {
    let encoded = value.to_string();
    if encoded.len() <= 16 * 1024 {
        value
    } else {
        json!({"omitted":"response exceeded 16 KiB","sha256":crate::artifact::sha256_bytes(encoded.as_bytes()),"size_bytes":encoded.len()})
    }
}
pub async fn screenshot_png(context: &E2eContext, session: &str) -> Result<Value> {
    let value = context
        .trigger_value(
            "browser::screenshot",
            json!({"session_id":session,"full_page":true,"format":"png"}),
        )
        .await?;
    if value["details"]["session_id"] != session {
        bail!("browser screenshot session identity mismatch");
    }
    let block = value["content"]
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|item| item["type"] == "image" && item["mime"] == "image/png")
        })
        .context("browser screenshot omitted PNG")?;
    let data = block["data"].as_str().context("browser PNG data missing")?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(data)?;
    if bytes.len() > MAX_SCREENSHOT_BYTES {
        return Ok(
            json!({"oversized":true,"size_bytes":bytes.len(),"maximum_bytes":MAX_SCREENSHOT_BYTES,"details":value["details"]}),
        );
    }
    Ok(
        json!({"data":data,"sha256":crate::artifact::sha256_bytes(&bytes),"details":value["details"]}),
    )
}

/// The failed browser check for a step the loaded candidate page rejected.
/// It carries no `status`, so it scores as failed, not blocked.
pub fn page_step_failure(error: &anyhow::Error, url: &str) -> Option<Value> {
    let Some(iii_sdk::errors::Error::Remote { message, .. }) = error.downcast_ref() else {
        return None;
    };
    // shortcut: a hung page gets the browser's answer for a crashed or frozen renderer (its CDP "Request timed out", or none: an SDK timeout), so it stays infrastructure; charge it once the browser reports whether the renderer still answers.
    // Only at the end: a page can echo that text inside its own error, never after the browser's suffix.
    if message.ends_with("Request timed out.") {
        return None;
    }
    let text = format!("{error:#}");
    Some(
        json!({"passed":false,"reason":format!("the candidate page failed a browser step while the browser passed its own check: {text}"),"captures":[],"url":url}),
    )
}

/// Settles the page phase of a browser capture: a failed page step is the
/// candidate's only when the browser still held the session and then passes
/// its own check.
pub async fn settle_page_capture(
    result: Result<Value>,
    session_was_running: bool,
    url: &str,
    browser_healthy: impl Future<Output = Result<()>>,
) -> Result<Value> {
    let error = match result {
        Ok(captured) => return Ok(captured),
        Err(error) => error,
    };
    // A session the browser closed under the step (its Chromium died or the tab's deadline passed) fails that step whatever page was in it.
    let Some(failure) = page_step_failure(&error, url).filter(|_| session_was_running) else {
        return Err(error);
    };
    match browser_healthy.await {
        Ok(()) => Ok(failure),
        Err(unhealthy) => Err(error.context(format!(
            "the browser failed its own check after a page step failed: {unhealthy:#}"
        ))),
    }
}

/// Runs the browser's own command paths in a fresh session. The session stays
/// on its blank page, so no candidate code runs in it. `page_commands` are the
/// further commands the caller's page phase sends; each gets the session's id.
pub async fn browser_answers(context: &E2eContext, page_commands: &[(&str, Value)]) -> Result<()> {
    let started = context
        .trigger_value(
            "browser::sessions::start",
            json!({"incognito":true,"ttl_ms":60000}),
        )
        .await?;
    let session = started["session_id"]
        .as_str()
        .context("browser session omitted session_id")?;
    let checked = async {
        context
            .trigger_value(
                "browser::resize",
                json!({"session_id":session,"width":1280,"height":900}),
            )
            .await?;
        let answer = context
            .trigger_value(
                "browser::execute",
                json!({"session_id":session,"code":"return 1"}),
            )
            .await?;
        if answer["result"] != 1 {
            bail!("browser check script answered {answer}");
        }
        for (function, payload) in page_commands {
            let mut payload = payload.clone();
            payload["session_id"] = session.into();
            context.trigger_value(function, payload).await?;
        }
        screenshot_png(context, session).await?;
        Ok(())
    }
    .await;
    context
        .trigger_value("browser::sessions::stop", json!({"session_id":session}))
        .await
        .context("stop browser check session")?;
    checked
}
pub fn sql_statements(arguments: &Value) -> Vec<&str> {
    arguments
        .get("sql")
        .and_then(Value::as_str)
        .into_iter()
        .chain(
            arguments
                .get("statements")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|statement| {
                    statement
                        .as_str()
                        .or_else(|| statement.get("sql").and_then(Value::as_str))
                }),
        )
        .collect()
}
pub async fn available_databases(context: &E2eContext) -> anyhow::Result<BTreeSet<String>> {
    Ok(context
        .trigger_value("database::listDatabases", json!({}))
        .await?
        .get("databases")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|database| {
            database
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect())
}
pub fn sql_safe_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
}
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stops_processes_inside_the_workspace() {
        let temporary = tempfile::tempdir().unwrap();
        let mut child = tokio::process::Command::new("sleep")
            .arg("60")
            .current_dir(temporary.path())
            .spawn()
            .unwrap();
        let stopped = kill_processes_under(temporary.path()).await;
        assert_eq!(stopped, [child.id().unwrap().to_string()]);
        let status = tokio::time::timeout(std::time::Duration::from_secs(5), child.wait())
            .await
            .expect("the workspace process stopped")
            .unwrap();
        assert!(!status.success());
    }

    #[test]
    fn normalizes_agent_trigger_and_native_function_calls() {
        let transcript = json!({
            "messages": [{
                "message": {
                    "role": "assistant",
                    "content": [
                        {
                            "type": "function_call",
                            "id": "call-state",
                            "function_id": "agent_trigger",
                            "arguments": {
                                "function": "state::set",
                                "payload": { "scope": "s", "key": "k", "value": 1 }
                            }
                        },
                        {
                            "type": "function_call",
                            "id": "call-native",
                            "function_id": "native::call",
                            "arguments": { "value": 2 }
                        }
                    ]
                }
            }]
        });
        let calls = function_calls(&transcript);
        assert_eq!(calls[0].function_id, "state::set");
        assert_eq!(calls[0].arguments["key"], "k");
        assert_eq!(calls[1].function_id, "native::call");
    }

    #[test]
    fn graded_call_lists_skip_harness_todo_native_or_wrapped() {
        let transcript = json!({"messages": [
            {"message": {"role": "assistant", "content": [
                {"type": "function_call", "id": "todo-native", "function_id": "harness::todo",
                 "arguments": {"items": [{"label": "read", "status": "in_progress"}]}},
                {"type": "function_call", "id": "todo-wrapped", "function_id": "agent_call",
                 "arguments": {"function": "harness::todo", "payload": {"items": []}}},
                {"type": "function_call", "id": "set", "function_id": "agent_call",
                 "arguments": {"function": "state::set", "payload": {"key": "k"}}},
            ]}},
            {"message": {"role": "function_result", "function_call_id": "todo-native",
                         "function_id": "harness::todo", "is_error": false}},
            {"message": {"role": "function_result", "function_call_id": "set",
                         "function_id": "state::set", "is_error": false}},
        ]});
        let calls = function_calls(&transcript);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].function_id, "state::set");
        let invocations = function_invocations(&transcript);
        assert_eq!(invocations.len(), 1);
        assert_eq!(invocations[0].call_id.as_deref(), Some("set"));
        assert_eq!(invocations[0].call.function_id, "state::set");
        let outcomes = function_outcomes(&transcript);
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].function_id, "state::set");
        assert_eq!(outcomes[0].is_error, Some(false));
    }

    #[test]
    fn correlates_a_function_result_with_its_call_id() {
        let transcript = json!({
            "messages": [
                {"message": {"role": "assistant", "content": [{
                    "type": "function_call",
                    "id": "call-match",
                    "function_id": "agent_trigger",
                    "arguments": {
                        "function": "state::set",
                        "payload": { "scope": "s", "key": "k", "value": 1 }
                    }
                }]}},
                {"message": {
                    "role": "function_result",
                    "function_call_id": "call-other",
                    "function_id": "state::set",
                    "is_error": false,
                    "details": { "ok": false }
                }},
                {"message": {
                    "role": "function_result",
                    "function_call_id": "call-match",
                    "function_id": "state::set",
                    "is_error": false,
                    "details": { "ok": true }
                }}
            ]
        });
        let invocations = function_invocations(&transcript);
        let result = function_result(&transcript, &invocations[0]).expect("matching result");

        assert_eq!(invocations[0].call_id.as_deref(), Some("call-match"));
        assert_eq!(
            result.pointer("/details/ok").and_then(Value::as_bool),
            Some(true)
        );
    }

    #[test]
    fn outcomes_keep_successes_errors_and_missing_results_in_call_order() {
        let transcript = json!({"messages": [
            // A call block is a call in an assistant message alone, and only as that type of block.
            {"message": {"role": "user", "content": [
                {"type": "function_call", "id": "quoted", "function_id": "fixture::read", "arguments": {}}
            ]}},
            {"message": {"role": "assistant", "content": [
                {"type": "thinking", "id": "thought", "function_id": "fixture::read", "arguments": {}},
                {"type": "function_call", "id": "ok", "function_id": "fixture::read", "arguments": {"id": 1}},
                {"type": "function_call", "id": "bad", "function_id": "fixture::write", "arguments": {"id": 2}},
                {"type": "function_call", "id": "lost", "function_id": "fixture::write", "arguments": {"id": 3}}
            ]}},
            {"message": {"role": "function_result", "function_call_id": "ok", "function_id": "fixture::read", "is_error": false, "details": {"ok": true}}},
            {"message": {"role": "function_result", "function_call_id": "bad", "function_id": "fixture::write", "is_error": true, "details": {"error": {"code": "version_conflict"}}}}
        ]});

        let outcomes = function_outcomes(&transcript);
        assert_eq!(outcomes.len(), 3);
        assert_eq!(outcomes[0].ordinal, 0);
        assert_eq!(outcomes[0].is_error, Some(false));
        assert_eq!(outcomes[1].error_code.as_deref(), Some("version_conflict"));
        assert_eq!(outcomes[2].is_error, None);
    }

    /// One `fp::batch` as the stack records it: the model's wrapped call and
    /// the batch's one result.
    fn batch(request: Value, details: Value) -> Value {
        json!({"messages": [
            {"entry_id": "e_call", "message": {"role": "assistant", "content": [
                {"type": "text", "text": "Checking."},
                {"type": "function_call", "id": "b", "function_id": "agent_call", "arguments": {
                    "description": "check", "function": "fp::batch", "payload": request}},
            ]}},
            {"entry_id": "e_result", "origin": {"turn_id": "t"}, "message": {
                "role": "function_result", "function_call_id": "b", "function_id": "fp::batch",
                "is_error": false, "timestamp": 7, "details": details,
                "content": [{"type": "text", "text": "the whole batch"}]}},
        ]})
    }

    #[test]
    fn a_batch_reads_as_the_calls_it_carried() {
        let transcript = batch(
            json!({"calls": [
                {"function": "shell::exec", "payload": {"command": "true"}},
                {"function": "coder::read-file", "payload": {"path": "a"}, "namespace": "other"},
                {"id": "mine", "function": "state::get"},
                {"id": "mine", "function": "state::set", "payload": {"key": "k"}},
            ]}),
            json!({"ok": false, "results": [
                {"id": "0", "function": "shell::exec", "status": "ok", "chars": 15,
                 "result": {"exit_code": 0}},
                {"id": "1", "function": "coder::read-file", "status": "ok", "chars": 99,
                 "truncated": true, "result": "{\"content\":\"cut"},
                {"id": "mine", "function": "state::get", "status": "error",
                 "code": "NOT_FOUND", "message": "no such key"},
                {"id": "mine", "function": "state::set", "status": "ok", "chars": 17,
                 "result": {"is_error": true}},
            ]}),
        );
        let view = unbatched(&transcript);

        let outcomes = function_outcomes(&view);
        let read: Vec<_> = outcomes
            .iter()
            .map(|call| {
                (
                    call.call_id.as_deref(),
                    call.function_id.as_str(),
                    call.is_error,
                )
            })
            .collect();
        assert_eq!(
            read,
            [
                (Some("b#0"), "shell::exec", Some(false)),
                (Some("b#1"), "coder::read-file", Some(false)),
                (Some("b#2"), "state::get", Some(true)),
                (Some("b#3"), "state::set", Some(true)),
            ]
        );
        assert_eq!(outcomes[0].arguments, json!({"command": "true"}));
        assert_eq!(outcomes[0].details, Some(json!({"exit_code": 0})));
        // A cut result is text, not a structure to read fields from.
        assert_eq!(outcomes[1].details, None);
        assert_eq!(outcomes[2].arguments, json!({}));
        assert_eq!(outcomes[2].error_code.as_deref(), Some("NOT_FOUND"));
        assert!(outcomes
            .iter()
            .all(|call| rode_a_batch(call.call_id.as_deref())));
        let ran = function_result(&view, &function_invocations(&view)[0]).unwrap();
        assert_eq!(ran.pointer("/details/exit_code"), Some(&json!(0)));

        // Each call and each answer stands where the batch and its result stood.
        let messages = view["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 5);
        let content = &messages[0]["message"]["content"];
        assert_eq!(content[0]["text"], "Checking.");
        assert_eq!(
            content[2],
            json!({"type": "function_call", "id": "b#1", "function_id": "agent_call", "arguments": {
                "description": "check", "function": "coder::read-file",
                "payload": {"path": "a"}, "namespace": "other"}})
        );
        let texts: Vec<_> = messages[1..]
            .iter()
            .map(|entry| entry["message"]["content"][0]["text"].as_str().unwrap())
            .collect();
        assert_eq!(
            texts,
            [
                "{\"exit_code\":0}",
                "{\"content\":\"cut",
                "no such key",
                "{\"is_error\":true}"
            ]
        );
        assert_eq!(messages[2]["origin"]["turn_id"], "t");
        assert_eq!(messages[2]["message"]["timestamp"], 7);
        // Read again, the view is the same view.
        assert_eq!(unbatched(&view), view);
    }

    #[test]
    fn a_batch_called_by_its_own_name_carries_calls_by_their_own_name() {
        let blocks = json!([{"type": "text", "text": "kept"}]);
        let fetched = |content: Value| json!({"function": "web::fetch", "status": "ok", "result": {"content": content}});
        let mut transcript = batch(
            json!({}),
            json!({"results": [
                {"id": "0", "function": "state::get", "status": "ok", "chars": 2, "result": "v"},
                fetched(blocks.clone()), fetched(json!([])), fetched(json!(["a"])),
            ]}),
        );
        let fetch = json!({"function": "web::fetch", "payload": {"url": "u"}});
        transcript["messages"][0]["message"]["content"][1] = json!({
        "type": "function_call", "id": "b", "function_id": "fp::batch",
        "arguments": {"calls": [
            {"function": "state::get", "payload": {"key": "k"}}, fetch, fetch, fetch,
        ]}});
        let view = unbatched(&transcript);
        assert_eq!(
            view["messages"][0]["message"]["content"][1],
            json!({"type": "function_call", "id": "b#0", "function_id": "state::get",
                   "arguments": {"key": "k"}})
        );
        assert_eq!(function_outcomes(&view)[0].details, Some(json!("v")));
        // A value's own content blocks are the result's content, as in a direct call.
        assert_eq!(view["messages"][2]["message"]["content"], blocks);
        assert_eq!(view["messages"][2]["message"]["details"]["content"], blocks);
        // No block, or one that is none, leaves the value's JSON as the text.
        let text = |entry: usize| view["messages"][entry]["message"]["content"][0]["text"].clone();
        assert_eq!(text(3), r#"{"content":[]}"#);
        assert_eq!(text(4), r#"{"content":["a"]}"#);
    }

    #[test]
    fn calls_of_one_batch_are_not_known_to_follow_one_another() {
        assert!(rode_a_batch(Some("b#0")));
        assert!(rode_one_batch(Some("b#0"), Some("b#11")));
        assert!(!rode_one_batch(Some("b#0"), Some("c#1")));
        // A direct call, with or without a `#` of its provider's own.
        for direct in [None, Some("b"), Some("b#"), Some("b#x1")] {
            assert!(!rode_a_batch(direct));
            assert!(!rode_one_batch(direct, direct));
            assert!(!rode_one_batch(Some("b#0"), direct));
        }
    }

    #[test]
    fn a_call_a_batch_stopped_before_never_ran() {
        let ids = |stops: bool| {
            let transcript = batch(
                json!({"stop_on_error": stops, "calls": [
                    {"function": "state::get"}, {"function": "state::set"},
                ]}),
                json!({"results": [
                    {"id": "0", "function": "state::get", "status": "error",
                     "code": "NOT_FOUND", "message": "no such key"},
                    {"id": "1", "function": "state::set", "status": "error",
                     "code": "SKIPPED", "message": "not run"},
                ]}),
            );
            let view = unbatched(&transcript);
            assert_eq!(
                view["messages"].as_array().unwrap().len(),
                1 + function_calls(&view).len()
            );
            function_invocations(&view)
                .into_iter()
                .filter_map(|invocation| invocation.call_id)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(true), ["b#0"]);
        // A batch that does not stop ran every call: the code is the function's own.
        assert_eq!(ids(false), ["b#0", "b#1"]);
    }

    #[test]
    fn statements_a_batch_carried_as_text_are_the_ones_the_database_ran() {
        let statements = json!(["INSERT INTO t VALUES (1)"]);
        let carried = |function: &str, text: &str| {
            let view = unbatched(&batch(
                json!({"calls": [{"function": function, "payload": {"statements": text}}]}),
                json!({"results": [{"function": function, "status": "ok", "result": {}}]}),
            ));
            function_calls(&view)[0].arguments["statements"].clone()
        };
        let text = statements.to_string();
        assert_eq!(carried("database::executeBatch", &text), statements);
        // Text that is no array is no batch the database ran.
        assert_eq!(carried("database::executeBatch", "5"), json!("5"));
        // `database::transaction` does not read `statements` from text: it received the text.
        assert_eq!(carried("database::transaction", &text), json!(text));
    }

    #[test]
    fn a_batch_that_does_not_answer_each_call_stays_as_recorded() {
        let calls = json!({"calls": [{"function": "state::get"}, {"function": "state::set"}]});
        let answer = |function: &str, status: &str| json!({"id": "0", "function": function, "status": status, "result": {}});
        let whole = json!({"results": [answer("state::get", "ok"), answer("state::set", "ok")]});
        assert_eq!(
            function_calls(&unbatched(&batch(calls.clone(), whole.clone()))).len(),
            2
        );

        let mut refused = batch(calls.clone(), json!({"error": {"code": "FORBIDDEN"}}));
        refused["messages"][1]["message"]["is_error"] = true.into();
        let mut failed_whole = batch(calls.clone(), whole.clone());
        failed_whole["messages"][1]["message"]["is_error"] = true.into();
        let mut answered_twice = batch(calls.clone(), whole.clone());
        let again = answered_twice["messages"][1].clone();
        answered_twice["messages"]
            .as_array_mut()
            .unwrap()
            .push(again);
        let mut called_twice = batch(calls.clone(), whole.clone());
        let again = called_twice["messages"][0].clone();
        called_twice["messages"].as_array_mut().unwrap().push(again);
        let folded = [
            refused,
            failed_whole,
            answered_twice,
            called_twice,
            // The Harness's result cap, one answer too few, another function, another status.
            batch(
                calls.clone(),
                json!({"result_capped": {"original_bytes": 300_000}}),
            ),
            batch(
                calls.clone(),
                json!({"results": [answer("state::get", "ok")]}),
            ),
            batch(
                calls.clone(),
                json!({"results": [answer("state::get", "ok"), answer("state::get", "ok")]}),
            ),
            batch(
                calls.clone(),
                json!({"results": [answer("state::get", "ok"), answer("state::set", "late")]}),
            ),
            // No call, and a call with no function.
            batch(json!({"calls": []}), json!({"results": []})),
            batch(
                json!({"calls": [{"payload": {}}]}),
                json!({"results": [answer("state::get", "ok")]}),
            ),
            // Stopped before its only call.
            batch(
                json!({"stop_on_error": true, "calls": [{"function": "state::get"}]}),
                json!({"results": [{"function": "state::get", "status": "error", "code": "SKIPPED"}]}),
            ),
        ];
        for transcript in folded {
            assert_eq!(unbatched(&transcript), transcript);
            assert_eq!(function_calls(&transcript)[0].function_id, "fp::batch");
        }
        // A request the Harness repaired is the batch it ran: sent as JSON
        // text, or with `calls` as text and the repair on its result.
        let as_text = batch(json!(calls.to_string()), whole.clone());
        let mut repaired = batch(json!({"calls": calls["calls"].to_string()}), whole);
        assert_eq!(unbatched(&repaired), repaired);
        repaired["messages"][1]["origin"]["reconciled"] = json!([
            {"path": "/calls", "kind": "parsed", "from": calls["calls"].to_string(), "to": calls["calls"]},
        ]);
        for transcript in [as_text, repaired] {
            let view = unbatched(&transcript);
            assert_eq!(function_calls(&view).len(), 2);
            assert_eq!(unbatched(&view), view);
        }
        // Not a transcript at all.
        assert_eq!(
            unbatched(&json!([{"role": "assistant"}])),
            json!([{"role": "assistant"}])
        );
    }

    /// One call of turn `turn` and its answer, with the repairs the Harness recorded.
    fn exchange(
        turn: &str,
        id: &str,
        function: &str,
        written: &Value,
        repairs: &Value,
    ) -> [Value; 2] {
        [
            json!({"origin": {"turn_id": turn}, "message": {"role": "assistant", "content": [
                {"type": "function_call", "id": id, "function_id": function, "arguments": written},
            ]}}),
            json!({"origin": {"turn_id": turn, "reconciled": repairs}, "message": {
                "role": "function_result", "function_call_id": id, "is_error": false}}),
        ]
    }

    fn arguments_of(transcript: &Value, entry: usize) -> &Value {
        &transcript["messages"][entry]["message"]["content"][0]["arguments"]
    }

    #[test]
    fn a_call_reads_as_the_harness_dispatched_it() {
        let wrapper = |payload: Value| json!({"function": "state::set", "payload": payload});
        let repair = |kind: &str, path: &str, from: Value, to: Value| json!({"path": path, "kind": kind, "from": from, "to": to});
        let none = json!(null);
        // The block's function, the arguments as written, the repairs recorded, the arguments dispatched.
        let cases = [
            // Fields beside `function` are the payload; the wrapper keeps its own three.
            (
                "agent_call",
                json!({"function": "state::set", "description": "d", "namespace": "n", "key": "k", "value": 1}),
                none.clone(),
                json!({"function": "state::set", "description": "d", "namespace": "n", "payload": {"key": "k", "value": 1}}),
            ),
            // A payload that is the JSON text of one object is that object.
            (
                "agent_call",
                wrapper(json!(" {\"key\":\"k\"}\n")),
                none.clone(),
                wrapper(json!({"key": "k"})),
            ),
            (
                "agent_trigger",
                wrapper(json!("{}")),
                none.clone(),
                wrapper(json!({})),
            ),
            // Any other text is refused, and stays.
            (
                "agent_call",
                wrapper(json!("{\"key\":\"k\"} and more")),
                none.clone(),
                wrapper(json!("{\"key\":\"k\"} and more")),
            ),
            (
                "agent_call",
                wrapper(json!("[1]")),
                none.clone(),
                wrapper(json!("[1]")),
            ),
            // A call cut short, and one with no target, are refused unread.
            (
                "agent_call",
                json!({"function": "state::set", "_partial": true, "key": "k"}),
                none.clone(),
                json!({"function": "state::set", "_partial": true, "key": "k"}),
            ),
            (
                "agent_call",
                json!({"function": "state::set", "_raw": "{", "payload": "{}"}),
                none.clone(),
                json!({"function": "state::set", "_raw": "{", "payload": "{}"}),
            ),
            (
                "agent_call",
                json!({"payload": "{}"}),
                none.clone(),
                json!({"payload": "{}"}),
            ),
            // The repairs, in the order the Harness made them, on the planned payload.
            (
                "agent_call",
                json!({"function": "state::list", "filters": "{\"a\":1}", "limt": "5", "extra": true, "kept": "5"}),
                json!([
                    repair("parsed", "/filters", json!("{\"a\":1}"), json!({"a": 1})),
                    repair("renamed", "/limt", json!("limt"), json!("limit")),
                    repair("replaced", "/limit", json!("5"), json!(5)),
                    repair("dropped", "/extra", json!(true), none.clone()),
                ]),
                json!({"function": "state::list", "payload": {"filters": {"a": 1}, "limit": 5, "kept": "5"}}),
            ),
            // A call under the function's own name carries its arguments bare.
            (
                "state::set",
                json!({"value": "{\"a\":1}", "payload": "p"}),
                json!([repair(
                    "parsed",
                    "/value",
                    json!("{\"a\":1}"),
                    json!({"a": 1})
                )]),
                json!({"value": {"a": 1}, "payload": "p"}),
            ),
            // A renamed or dropped key is written raw after its object's escaped pointer.
            (
                "state::set",
                json!({"a/b": {"x/y": 1, "gone/now": 2, "~": 3}}),
                json!([
                    repair("renamed", "/a~1b/x/y", json!("x/y"), json!("z")),
                    repair("dropped", "/a~1b/gone/now", json!(2), none.clone()),
                ]),
                json!({"a/b": {"~": 3, "z": 1}}),
            ),
            // A key that took a dropped key's name is not the dropped one.
            (
                "state::set",
                json!({"x": 1, "y": 2}),
                json!([
                    repair("dropped", "/x", json!(1), none.clone()),
                    repair("renamed", "/y", json!("y"), json!("x")),
                ]),
                json!({"x": 2}),
            ),
        ];
        let mut messages = Vec::new();
        for (index, (function, written, repairs, _)) in cases.iter().enumerate() {
            messages.extend(exchange(
                "t",
                &format!("c{index}"),
                function,
                written,
                repairs,
            ));
        }
        let view = dispatched(&json!({"messages": messages}));
        for (index, (.., sent)) in cases.iter().enumerate() {
            assert_eq!(arguments_of(&view, 2 * index), sent, "case {index}");
        }
        // Read again, it says the same.
        assert_eq!(dispatched(&view), view);
    }

    #[test]
    fn a_repair_is_read_from_the_one_answer_of_the_call_s_turn() {
        let written = json!({"value": "1"});
        let to =
            |value: i64| json!([{"path": "/value", "kind": "replaced", "from": "1", "to": value}]);
        let mut messages = Vec::new();
        // The Harness numbers its calls again in each turn.
        messages.extend(exchange("t1", "c", "state::set", &written, &to(1)));
        messages.extend(exchange("t2", "c", "state::set", &written, &to(2)));
        // An answer of another turn, two answers in one turn, and a call a batch carried.
        messages.push(exchange("t3", "other", "state::set", &written, &to(3))[0].clone());
        messages.push(exchange("t4", "other", "state::set", &written, &to(4))[1].clone());
        messages.extend(exchange("t5", "twice", "state::set", &written, &to(5)));
        messages.push(exchange("t5", "twice", "state::set", &written, &to(6))[1].clone());
        messages.extend(exchange("t6", "b#0", "state::set", &written, &to(7)));
        // An answer that names no turn is the call's.
        let mut untimed = exchange("t7", "free", "state::set", &written, &to(8));
        untimed[1]["origin"] = json!({"reconciled": to(8)});
        messages.extend(untimed);
        let view = dispatched(&json!({"messages": messages}));
        let values: Vec<_> = [0, 2, 4, 6, 9, 11]
            .map(|entry| arguments_of(&view, entry)["value"].clone())
            .to_vec();
        assert_eq!(
            values,
            [
                json!(1),
                json!(2),
                json!("1"),
                json!("1"),
                json!("1"),
                json!(8)
            ]
        );
    }

    #[test]
    fn a_call_the_breaker_answered_reads_as_the_call_it_repeats() {
        let written = json!({"args": "[1]"});
        let parsed = json!([{"path": "/args", "kind": "parsed", "from": "[1]", "to": [1]}]);
        let refused = |turn: &str, id: &str, function: &str, written: &Value| {
            let mut refused = exchange(turn, id, function, written, &json!([]));
            refused[1]["message"]["details"] = json!({"error": "repeated_failure"});
            refused
        };
        let wrapped = |description: &str| json!({"function": "shell::exec", "description": description, "payload": written});
        let mut messages = Vec::new();
        messages.extend(exchange("t1", "a", "shell::exec", &written, &parsed));
        messages.extend(refused("t1", "b", "shell::exec", &written));
        // Other arguments, another target and another turn are not that call.
        messages.extend(refused("t1", "c", "shell::exec", &json!({"args": "[2]"})));
        messages.extend(refused("t1", "d", "shell::run", &written));
        messages.extend(refused("t2", "e", "shell::exec", &written));
        // The breaker does not read what the model says about a call.
        messages.extend(exchange(
            "t3",
            "f",
            "agent_call",
            &wrapped("first"),
            &parsed,
        ));
        messages.extend(refused("t3", "g", "agent_call", &wrapped("again")));
        // Nor is the same request to another namespace that call.
        let mut elsewhere = wrapped("again");
        elsewhere["namespace"] = json!("other");
        messages.extend(refused("t3", "h", "agent_call", &elsewhere));
        // A call under the function's own name and one through the wrapper
        // are one call to the breaker.
        messages.extend(exchange("t4", "i", "shell::exec", &written, &parsed));
        messages.extend(refused("t4", "j", "agent_call", &wrapped("again")));
        // A blank namespace names none.
        let mut blank = wrapped("again");
        blank["namespace"] = json!(" ");
        messages.extend(refused("t4", "k", "agent_call", &blank));
        // The call it repeats is the last one sent, repaired or not. That
        // call failed, as the one before it did.
        let failed = |turn: &str, id: &str, repairs: &Value| {
            let mut failed = exchange(turn, id, "shell::exec", &written, repairs);
            failed[1]["message"]["details"] = json!({"error": "failed"});
            failed
        };
        messages.extend(failed("t5", "l", &parsed));
        messages.extend(failed("t5", "m", &json!([])));
        messages.extend(refused("t5", "n", "shell::exec", &written));
        messages.extend(failed("t6", "o", &json!([])));
        messages.extend(failed("t6", "p", &parsed));
        messages.extend(refused("t6", "q", "shell::exec", &written));
        // A namespace written with spaces around it is the same one.
        let mut padded = wrapped("again");
        padded["namespace"] = json!(" other ");
        messages.extend(exchange("t7", "r", "agent_call", &elsewhere, &parsed));
        messages.extend(refused("t7", "s", "agent_call", &padded));
        // A call nothing answered is not the breaker's: it stays as written.
        messages.extend(exchange("t8", "u", "shell::exec", &written, &parsed));
        messages.push(exchange("t8", "v", "shell::exec", &written, &json!([]))[0].clone());
        let view = dispatched(&json!({"messages": messages}));
        let read = |entry: usize| {
            let arguments = arguments_of(&view, entry);
            arguments.get("payload").unwrap_or(arguments)["args"].clone()
        };
        assert_eq!(
            [0, 2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 26, 32, 36, 40].map(read),
            [
                json!([1]),
                json!([1]),
                json!("[2]"),
                json!("[1]"),
                json!("[1]"),
                json!([1]),
                json!([1]),
                json!("[1]"),
                json!([1]),
                json!([1]),
                json!([1]),
                json!("[1]"),
                json!([1]),
                json!([1]),
                json!("[1]")
            ]
        );
        // Read again, it says the same.
        assert_eq!(dispatched(&view), view);
    }

    /// An outcome is the answer of the call's own turn, and `unsent` is the
    /// breaker's answer alone.
    #[test]
    fn an_outcome_is_the_answer_of_the_call_s_own_turn() {
        let call = |turn: &str, id: &str| {
            json!({"origin": {"turn_id": turn}, "message": {"role": "assistant", "content": [
                {"type": "function_call", "id": id, "function_id": "shell::exec", "arguments": {}},
            ]}})
        };
        let result = |turn: &str, id: &str, details: Value| {
            json!({"origin": {"turn_id": turn}, "message": {
                "role": "function_result", "function_call_id": id, "function_id": "shell::exec",
                "is_error": true, "details": details,
            }})
        };
        // The breaker's answer to a call made under a native tool's name.
        let mut resolved = result("t2", "e", json!({"error": "repeated_failure", "count": 2}));
        resolved["message"]["function_id"] = json!("resolved::exec");
        let transcript = json!({"messages": [
            call("t1", "a"), result("t1", "a", json!({"error": {"code": "failed"}})),
            call("t1", "b"), result("t1", "b", json!({"error": "repeated_failure", "count": 2})),
            // Cut off by a restart: it may have run.
            call("t1", "c"), result("t1", "c", json!({"error": "interrupted"})),
            // Nothing answered it.
            call("t1", "d"),
            // The id of the call the breaker answered, used again in another turn.
            call("t2", "b"), result("t2", "b", json!({"error": {"code": "failed"}})),
            // The reverse: the breaker answers the id of a call that was sent before.
            call("t2", "a"), result("t2", "a", json!({"error": "repeated_failure", "count": 2})),
            call("t2", "e"), resolved,
        ]});
        let outcomes = function_outcomes(&transcript);
        let unsent: Vec<bool> = outcomes.iter().map(|outcome| outcome.unsent).collect();
        assert_eq!(unsent, [false, true, false, false, false, true, true]);
        let codes: Vec<_> = outcomes.iter().map(|o| o.error_code.as_deref()).collect();
        assert_eq!(
            codes,
            [Some("failed"), None, None, None, Some("failed"), None, None]
        );
        assert_eq!(outcomes[3].is_error, None);
        assert_eq!(outcomes[5].details, outcomes[1].details);
        assert_eq!(outcomes[6].details, None);

        // A result that did not fail answers the call of its turn alone, and
        // one that names no turn pairs by the id as before.
        let mut transcript = transcript;
        transcript["messages"][1]["message"]["is_error"] = json!(false);
        let ran = |transcript: &Value| {
            let invocations = function_invocations(transcript);
            let ran =
                |call: &ObservedFunctionInvocation| function_result(transcript, call).is_some();
            invocations.iter().map(ran).collect::<Vec<_>>()
        };
        assert_eq!(
            ran(&transcript),
            [true, false, false, false, false, false, false]
        );
        for entry in transcript["messages"].as_array_mut().unwrap() {
            if entry["message"]["role"] == "function_result" {
                entry.as_object_mut().unwrap().remove("origin");
            }
        }
        assert_eq!(
            ran(&transcript),
            [true, false, false, false, false, true, false]
        );
    }

    #[test]
    fn a_call_comes_with_the_answer_of_its_own_turn() {
        let spawn = |task: &str| json!({"function": "harness::spawn", "task": task});
        let child = |mut exchange: [Value; 2], child: &str| {
            exchange[1]["message"]["details"] = json!({"child_session_id": child});
            exchange
        };
        let none = json!([]);
        let mut messages = Vec::new();
        // One call id in two turns, another function, and a call nothing answered.
        let first = exchange("t1", "a", "agent_call", &spawn("first"), &none);
        messages.extend(child(first, "one"));
        let second = exchange("t2", "a", "agent_call", &spawn("second"), &none);
        messages.extend(child(second, "two"));
        messages.extend(exchange("t2", "b", "state::get", &json!({}), &none));
        let [unanswered, _] = exchange(
            "t3",
            "c",
            "harness::spawn",
            &json!({"task": "third"}),
            &none,
        );
        messages.push(unanswered);

        let spawns = answered(&json!({"messages": messages}), "harness::spawn");

        let read = spawns
            .iter()
            .map(|(arguments, answer)| {
                let answer = answer.as_ref();
                let child =
                    answer.and_then(|answer| answer["details"]["child_session_id"].as_str());
                (arguments["task"].as_str(), child)
            })
            .collect::<Vec<_>>();
        assert_eq!(
            read,
            [
                (Some("first"), Some("one")),
                (Some("second"), Some("two")),
                (Some("third"), None)
            ]
        );
    }

    #[test]
    fn extracts_the_last_nonempty_assistant_response() {
        let transcript = json!({
            "messages": [
                {"message": {"role": "user", "content": [{"type": "text", "text": "no"}]}},
                {"message": {"role": "assistant", "content": [
                    {"type": "text", "text": "yes "},
                    {"type": "text", "text": "indeed"},
                    {"type": "function_call", "function_id": "x", "arguments": {}}
                ]}},
                {"message": {"role": "assistant", "content": [
                    {"type": "function_call", "function_id": "x", "arguments": {}}
                ]}},
            ]
        });
        assert_eq!(final_response(&transcript), "yes indeed");
    }

    #[test]
    fn recognizes_only_the_allowed_contract_discovery_functions() {
        assert!(is_contract_discovery("engine::functions::list"));
        assert!(is_contract_discovery("engine::functions::info"));
        assert!(is_contract_discovery("directory::engine::functions::info"));

        assert!(!is_contract_discovery("directory::engine::functions::list"));
        assert!(!is_contract_discovery("directory::workers::info"));
        assert!(!is_contract_discovery("engine::function::info"));
    }

    fn call(id: &str, function: &str) -> Value {
        json!({"type": "function_call", "id": id, "function_id": "agent_trigger",
               "arguments": {"function": function, "payload": {}}})
    }

    fn response(calls: &[(&str, &str)]) -> Value {
        let content: Vec<Value> = calls
            .iter()
            .map(|(id, function)| call(id, function))
            .collect();
        json!({"message": {"role": "assistant", "content": content}})
    }

    fn result(id: &str, function: &str) -> Value {
        json!({"message": {"role": "function_result", "function_call_id": id, "function_id": function}})
    }

    #[test]
    fn one_spawn_per_response_is_still_one_fan_out() {
        let spread: Vec<Value> = (0..16)
            .flat_map(|index| {
                let id = format!("s{index}");
                [
                    response(&[(&id, "harness::spawn")]),
                    result(&id, "harness::spawn"),
                ]
            })
            .collect();
        assert_eq!(back_to_back_spawns(&json!({"messages": spread})), 16);
    }

    #[test]
    fn a_call_that_does_not_normalize_breaks_the_run() {
        let messages = json!({"messages": [
            response(&[("a", "harness::spawn")]),
            {"message": {"role": "assistant", "content": [
                {"type": "function_call", "id": "x", "function_id": "state::get"}
            ]}},
            response(&[("b", "harness::spawn")]),
        ]});
        assert_eq!(back_to_back_spawns(&messages), 1);
    }

    #[test]
    fn back_to_back_spawn_responses_are_one_fan_out() {
        // The Harness prompt allows one large call per response, so a model
        // spawns three writers in three responses with only their results between.
        let split = json!({"messages": [
            response(&[("r", "harness::observe")]),
            result("r", "harness::observe"),
            response(&[("a", "harness::spawn")]),
            result("a", "harness::spawn"),
            {"custom": {"custom_type": "observer_fired"}},
            response(&[("b", "harness::spawn")]),
            result("b", "harness::spawn"),
            response(&[("c", "harness::spawn")]),
            result("c", "harness::spawn"),
        ]});
        assert_eq!(back_to_back_spawns(&split), 3);

        let batched = json!({"messages": [
            response(&[("r", "harness::observe"), ("a", "harness::spawn"), ("b", "harness::spawn")]),
        ]});
        assert_eq!(back_to_back_spawns(&batched), 2);
    }

    #[test]
    fn a_todo_call_among_spawns_neither_extends_nor_ends_the_run() {
        let native = json!({"type": "function_call", "id": "t", "function_id": "harness::todo",
                            "arguments": {"items": []}});
        let wrapped = json!({"type": "function_call", "id": "t", "function_id": "agent_call",
                             "arguments": {"function": "harness::todo"}});
        let between = |middle: Value, middle_result: Value| {
            json!({"messages": [
                {"message": {"role": "assistant", "content": [call("a", "harness::spawn"), middle, call("b", "harness::spawn")]}},
                result("a", "harness::spawn"),
                middle_result,
                result("b", "harness::spawn"),
                response(&[("c", "harness::spawn")]),
                result("c", "harness::spawn"),
            ]})
        };
        let without = json!({"messages": [
            response(&[("a", "harness::spawn"), ("b", "harness::spawn")]),
            result("a", "harness::spawn"),
            result("b", "harness::spawn"),
            response(&[("c", "harness::spawn")]),
            result("c", "harness::spawn"),
        ]});
        assert_eq!(back_to_back_spawns(&without), 3);
        for todo in [native, wrapped, call("t", "harness::todo")] {
            let transcript = between(todo.clone(), result("t", "harness::todo"));
            assert_eq!(back_to_back_spawns(&transcript), 3, "{todo}");
        }
        let other = between(call("q", "state::get"), result("q", "state::get"));
        assert_eq!(back_to_back_spawns(&other), 1);
    }

    #[test]
    fn a_spawn_after_another_call_does_not_join_the_fan_out() {
        let interrupted = json!({"messages": [
            response(&[("a", "harness::spawn")]),
            result("a", "harness::spawn"),
            response(&[("q", "state::get")]),
            result("q", "state::get"),
            response(&[("b", "harness::spawn")]),
            result("b", "harness::spawn"),
            response(&[("c", "harness::spawn")]),
        ]});
        assert_eq!(back_to_back_spawns(&interrupted), 2);

        let mixed = json!({"messages": [
            response(&[("a", "harness::spawn"), ("q", "state::get")]),
            result("a", "harness::spawn"),
            result("q", "state::get"),
            response(&[("b", "harness::spawn")]),
        ]});
        assert_eq!(back_to_back_spawns(&mixed), 1);

        let next_turn = json!({"messages": [
            response(&[("a", "harness::spawn")]),
            result("a", "harness::spawn"),
            {"message": {"role": "user", "content": [{"type": "text", "text": "next"}]}},
            response(&[("b", "harness::spawn")]),
        ]});
        assert_eq!(back_to_back_spawns(&next_turn), 1);
    }

    const CANDIDATE_FUNCTION: &str = "chess_ab12::health";

    fn sdk(error: iii_sdk::errors::Error) -> anyhow::Error {
        anyhow::Error::new(error).context("sent")
    }

    fn silent() -> anyhow::Error {
        sdk(iii_sdk::errors::Error::Timeout)
    }

    fn rejected() -> anyhow::Error {
        sdk(iii_sdk::errors::Error::Remote {
            code: "invocation_failed".into(),
            message: "illegal move".into(),
            stacktrace: None,
        })
    }

    /// Settles one candidate call over scripted answers and returns the
    /// outcome, the calls sent and the stack checks run.
    async fn settle(
        answers: Vec<Result<Value>>,
        stack: Vec<Result<()>>,
    ) -> (Result<Result<Value>>, usize, usize) {
        let mut answers = answers.into_iter();
        let mut stack = stack.into_iter();
        let (mut calls, mut stack_checks) = (0, 0);
        let outcome = settle_candidate_call(
            CANDIDATE_FUNCTION,
            || {
                calls += 1;
                let answer = answers.next().expect("no further call is sent");
                async move { answer }
            },
            || {
                stack_checks += 1;
                let checked = stack.next().expect("no further stack check is run");
                async move { checked }
            },
        )
        .await;
        (outcome, calls, stack_checks)
    }

    #[tokio::test]
    async fn a_silent_candidate_call_is_charged_only_when_the_stack_answers_and_it_stays_silent() {
        let (outcome, calls, stack_checks) = settle(vec![Ok(json!({"ok":true}))], vec![]).await;
        assert_eq!(outcome.unwrap().unwrap(), json!({"ok":true}));
        assert_eq!((calls, stack_checks), (1, 0));

        let (outcome, calls, stack_checks) = settle(vec![Err(rejected())], vec![]).await;
        let rejection = outcome.unwrap().unwrap_err();
        assert!(is_remote_failure(&rejection) && !is_unanswered(&rejection));
        assert_eq!((calls, stack_checks), (1, 0));

        let (outcome, calls, stack_checks) =
            settle(vec![Err(silent()), Err(silent())], vec![Ok(()), Ok(())]).await;
        let silence = outcome.unwrap().unwrap_err();
        let text = format!("{silence:#}");
        assert!(
            text.contains(CANDIDATE_FUNCTION) && text.contains(UNANSWERED),
            "{text}"
        );
        assert!(is_unanswered(&silence) && !is_remote_failure(&silence));
        assert_eq!((calls, stack_checks), (2, 2));

        // The stack went down while the second attempt waited.
        let (outcome, calls, stack_checks) = settle(
            vec![Err(silent()), Err(silent())],
            vec![Ok(()), Err(anyhow::anyhow!("engine gone"))],
        )
        .await;
        let text = format!("{:#}", outcome.unwrap_err());
        assert!(
            text.contains("infrastructure failure") && text.contains(CANDIDATE_FUNCTION),
            "{text}"
        );
        assert_eq!((calls, stack_checks), (2, 2));

        let (outcome, calls, stack_checks) =
            settle(vec![Err(silent()), Ok(json!("late"))], vec![Ok(())]).await;
        assert_eq!(outcome.unwrap().unwrap(), json!("late"));
        assert_eq!((calls, stack_checks), (2, 1));

        let (outcome, calls, stack_checks) =
            settle(vec![Err(silent()), Err(rejected())], vec![Ok(())]).await;
        assert!(is_remote_failure(&outcome.unwrap().unwrap_err()));
        assert_eq!((calls, stack_checks), (2, 1));

        let (outcome, calls, stack_checks) = settle(
            vec![Err(silent())],
            vec![Err(anyhow::anyhow!("engine gone"))],
        )
        .await;
        let text = format!("{:#}", outcome.unwrap_err());
        assert!(
            text.contains("infrastructure failure") && text.contains(CANDIDATE_FUNCTION),
            "{text}"
        );
        assert_eq!((calls, stack_checks), (1, 1));

        let (outcome, calls, stack_checks) =
            settle(vec![Err(sdk(iii_sdk::errors::Error::NotConnected))], vec![]).await;
        assert!(format!("{:#}", outcome.unwrap_err()).contains("infrastructure failure"));
        assert_eq!((calls, stack_checks), (1, 0));

        let (outcome, calls, stack_checks) = settle(
            vec![
                Err(silent()),
                Err(sdk(iii_sdk::errors::Error::NotConnected)),
            ],
            vec![Ok(())],
        )
        .await;
        assert!(format!("{:#}", outcome.unwrap_err()).contains("infrastructure failure"));
        assert_eq!((calls, stack_checks), (2, 1));
    }

    #[tokio::test]
    #[ignore = "requires iii on PATH; CI runs this explicitly with the pinned Engine"]
    async fn a_real_engine_tells_a_hung_candidate_function_from_its_own_death() {
        use std::time::Duration;
        const HUNG: &str = "harness_e2e_test::hung";
        let temp = tempfile::tempdir().unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let config = temp.path().join("engine.yaml");
        fs::write(&config, format!("workers:\n  - name: iii-worker-manager\n    config:\n      host: 127.0.0.1\n      port: {port}\n")).unwrap();
        let mut engine = tokio::process::Command::new("iii")
            .arg("--no-update-check")
            .arg("--config")
            .arg(&config)
            .current_dir(temp.path())
            .env("III_TELEMETRY_ENABLED", "false")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let context = E2eContext::connect(&format!("ws://127.0.0.1:{port}"))
            .await
            .expect("isolated engine ready");
        // Without local_dispatch(false) the SDK runs a call to this client's own function in-process, and nothing here would cross the engine.
        let hung = context.client().register_function(
            HUNG,
            iii_sdk::RegisterFunction::new_async(|_: Value| {
                std::future::pending::<Result<Value, iii_sdk::errors::Error>>()
            })
            .local_dispatch(false),
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            while !context.function_exists(HUNG).await.unwrap() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        assert!(
            !hung.local_dispatch_active(),
            "the hung call must cross the engine"
        );
        // invoke_candidate with a 3 s timeout in place of its 30 s.
        let call = || async {
            let request = CallRequest {
                function_id: HUNG.into(),
                payload: json!({}),
                action: None,
                timeout_ms: Some(3_000),
            };
            Ok(context.client().call(request).await?)
        };
        let stack_alive = || context.function_exists(HUNG);

        let silence = settle_candidate_call(HUNG, call, stack_alive)
            .await
            .unwrap()
            .unwrap_err();
        assert!(is_unanswered(&silence), "{silence:#}");
        assert!(format!("{silence:#}").contains(UNANSWERED), "{silence:#}");

        let (dead, killed) = tokio::join!(settle_candidate_call(HUNG, call, stack_alive), async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            engine.kill().await
        });
        killed.unwrap();
        let text = format!("{:#}", dead.unwrap_err());
        assert!(text.contains("infrastructure failure"), "{text}");
    }

    #[test]
    fn chess_and_visual_call_candidate_functions_only_through_invoke_candidate() {
        for source in [
            include_str!("chess_engine_build.rs"),
            include_str!("visual_worker_build.rs"),
        ] {
            let flat: String = source.split_whitespace().collect();
            for (at, _) in flat.match_indices("common::invoke(") {
                // A plain invoke must name a stack function by literal.
                assert!(
                    flat[at..].starts_with("common::invoke(context.client(),\""),
                    "{}",
                    &flat[at..at + 80]
                );
            }
        }
    }

    #[test]
    fn only_unanswered_candidate_calls_are_named_in_a_failed_check() {
        let silence = format!(
            "{CANDIDATE_FUNCTION} {UNANSWERED} twice while the stack still answered: sent: invocation timed out"
        );
        let rejection = "sent: remote error (invocation_failed): illegal move";
        let mut checks = serde_json::Map::new();
        checks.insert(
            "silent".into(),
            json!({"passed":false,"reason":"play contract failed","observed":[{"ok":false,"error":rejection},{"ok":false,"error":silence}]}),
        );
        checks.insert(
            "rejected".into(),
            json!({"passed":false,"reason":"play contract failed","observed":{"ok":false,"error":rejection}}),
        );
        checks.insert(
            "passed".into(),
            json!({"passed":true,"reason":"Worker stayed healthy","observed":{"ok":false,"error":silence}}),
        );
        let before = checks.clone();

        name_unanswered_calls(&mut checks);

        assert_eq!(
            checks["silent"]["reason"],
            format!("play contract failed; {silence}")
        );
        assert_eq!(checks["silent"]["observed"], before["silent"]["observed"]);
        assert_eq!(checks["rejected"], before["rejected"]);
        assert_eq!(checks["passed"], before["passed"]);
    }

    const PAGE_URL: &str = "http://127.0.0.1:3113/#/worker/chess_ab12/chess";

    fn page_error(message: &str) -> anyhow::Error {
        sdk(iii_sdk::errors::Error::Remote {
            code: "invocation_failed".into(),
            message: message.into(),
            stacktrace: None,
        })
    }

    #[test]
    fn only_a_page_step_error_becomes_a_failed_browser_check() {
        let error = page_error("handler error: navigation failed");
        let failure = page_step_failure(&error, PAGE_URL).expect("page step failure");
        assert_eq!(failure["passed"], false);
        assert!(failure.get("status").is_none());
        assert_eq!(failure["captures"], json!([]));
        assert_eq!(failure["url"], PAGE_URL);
        assert!(failure["reason"]
            .as_str()
            .unwrap()
            .ends_with(&format!("{error:#}")));
        // The page serializes its own script envelope, so it can echo the
        // browser's words back; serde's position suffix then ends the text.
        for forged in [
            "handler error: script envelope did not parse: invalid type: string \"unknown session 'b1'; list tabs with browser::sessions::list\", expected struct Envelope at line 1 column 62",
            "handler error: script envelope did not parse: invalid type: string \"screenshot failed: Request timed out.\", expected struct Envelope at line 1 column 39",
        ] {
            assert!(
                page_step_failure(&page_error(forged), PAGE_URL).is_some(),
                "{forged}"
            );
        }
        for error in [
            // A hung page and a crashed renderer both end in one of these.
            page_error("handler error: key down failed: Request timed out."),
            page_error("handler error: resize failed: Request timed out."),
            page_error("handler error: screenshot failed: Request timed out."),
            silent(),
            sdk(iii_sdk::errors::Error::NotConnected),
            anyhow::anyhow!("browser screenshot session identity mismatch"),
            // The Canvas-page steps drop the SDK error type this way.
            anyhow::anyhow!("{:#}", page_error("handler error: navigation failed")),
        ] {
            assert_eq!(page_step_failure(&error, PAGE_URL), None, "{error:#}");
        }
    }

    #[test]
    fn the_browser_check_runs_the_browser_functions_its_scenario_calls_and_no_others() {
        fn functions(text: &str) -> impl Iterator<Item = &str> {
            text.match_indices("\"browser::")
                .map(move |(at, _)| &text[at..at + 2 + text[at + 1..].find('"').unwrap()])
        }
        let common = include_str!("common.rs");
        let shared = &common[common.find("pub async fn browser_answers").unwrap()..];
        let shared = &shared[..shared.find("\npub fn ").unwrap()];
        for source in [
            include_str!("chess_engine_build.rs"),
            include_str!("visual_worker_build.rs"),
        ] {
            let own = &source[source.find("browser_answers(").unwrap()..];
            let own = &own[..own.find("\n}").unwrap()];
            for function in functions(source) {
                // Navigation loads the candidate page; the blank session has none.
                if function != "\"browser::navigate\"" {
                    assert!(
                        shared.contains(function) || own.contains(function),
                        "{function}"
                    );
                }
            }
            // A command the scenario never sends must not decide its page faults.
            for function in functions(shared) {
                assert!(source.contains(function), "{function}");
            }
        }
    }

    #[tokio::test]
    async fn a_page_step_failure_counts_only_when_the_browser_passes_its_own_check() {
        let page_failed = || Err(page_error("handler error: navigation failed"));

        let charged = settle_page_capture(page_failed(), true, PAGE_URL, async { Ok(()) })
            .await
            .unwrap();
        assert_eq!(charged["passed"], false);
        assert!(charged.get("status").is_none());

        let unhealthy = settle_page_capture(page_failed(), true, PAGE_URL, async {
            Err(anyhow::anyhow!("browser::resize timed out"))
        })
        .await
        .unwrap_err();
        let unhealthy = format!("{unhealthy:#}");
        assert!(unhealthy.contains("navigation failed") && unhealthy.contains("resize timed out"));

        let checked = std::cell::Cell::new(false);
        let browser_check = || async {
            checked.set(true);
            Ok(())
        };
        let captured = json!({"passed":true,"captures":["before"]});
        assert_eq!(
            settle_page_capture(Ok(captured.clone()), true, PAGE_URL, browser_check())
                .await
                .unwrap(),
            captured
        );
        let internal = settle_page_capture(
            Err(anyhow::anyhow!("browser screenshot omitted PNG")),
            true,
            PAGE_URL,
            browser_check(),
        )
        .await
        .unwrap_err();
        assert_eq!(format!("{internal:#}"), "browser screenshot omitted PNG");
        // The browser closed the session under the step (Chromium died) or
        // lost its record of it.
        for message in [
            "handler error: screenshot failed: oneshot canceled",
            "handler error: unknown session 'b1'; list tabs with browser::sessions::list",
        ] {
            let closed =
                settle_page_capture(Err(page_error(message)), false, PAGE_URL, browser_check())
                    .await
                    .unwrap_err();
            assert!(format!("{closed:#}").contains(message));
        }
        assert!(!checked.get());
    }
}
