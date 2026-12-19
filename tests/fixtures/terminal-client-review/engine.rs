//! Hidden-suite stand-in for the engine connection: the same public interface
//! as the real `engine.rs`, with no network. Every call is recorded and
//! answered by the driver (`main.rs`): at once from its answer rules, or held
//! until a script step releases it or its timeout passes on the driver's
//! clock. An engine event reaches the app only through a live, undisposed
//! subscription whose filter matches, as the real engine delivers it.
//!
//! Two answers no rule gives come from the engine itself, as the crate's
//! contracts describe them: `approval::list-pending` lists the requests the
//! emitted `approval::on-pending-created` events added and
//! `approval::on-pending-resolved` events did not remove, and
//! `harness::ask::answer` closes a question on its first answer and refuses a
//! later one. A script's own `answer` rule or `release` value still wins.

use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use crate::event::{AppEvent, Topic};

/// Ordinary reads and writes.
pub const CALL_TIMEOUT_MS: u64 = 30_000;
/// Compaction summarises the whole history with a model.
pub const SLOW_CALL_TIMEOUT_MS: u64 = 300_000;

/// The error text of a call whose timeout passed, as the SDK words it.
pub const TIMEOUT_ERROR: &str = "invocation timed out";

#[derive(Clone)]
pub struct Engine {
    state: Arc<Mutex<State>>,
    tx: UnboundedSender<AppEvent>,
}

/// One observer. Like the real one, dropping it leaves it delivering;
/// only [`Subscription::dispose`] removes it.
pub struct Subscription {
    id: usize,
    state: Arc<Mutex<State>>,
}

impl Subscription {
    pub async fn dispose(self) {
        if let Some(sub) = lock(&self.state).subs.get_mut(self.id) {
            sub.live = false;
        }
    }
}

pub struct CallRecord {
    pub function_id: String,
    pub payload: Value,
    pub timeout_ms: u64,
    /// The driver clock when the call was made.
    pub at_ms: u64,
    /// answered | failed | held | timed_out | dropped
    pub state: &'static str,
}

pub struct Rule {
    pub function_id: String,
    /// A payload subset (see [`matches`]); `null` matches every payload.
    pub pattern: Value,
    /// `Ok(value)` or `Err(error text)`. `${request/<pointer>}` strings are
    /// filled from the call's payload when it is answered.
    pub outcome: std::result::Result<Value, String>,
    /// How many more calls it answers; `None` for every one.
    pub times: Option<u64>,
}

pub struct SubRecord {
    pub topic: Topic,
    pub function_id: String,
    pub filter: Option<Value>,
    pub live: bool,
}

pub struct State {
    pub calls: Vec<CallRecord>,
    /// Newest last: the newest matching rule answers.
    pub rules: Vec<Rule>,
    /// Calls to these (function, payload subset) are held.
    pub holds: Vec<(String, Value)>,
    pub subs: Vec<SubRecord>,
    pub clock_ms: u64,
    pub connected: bool,
    /// The approval inbox as the emitted events left it, oldest first.
    pub pending: Vec<Value>,
    /// Questions `harness::ask::answer` closed: (session_id, question_id, by.channel).
    pub asks_closed: Vec<(String, String, String)>,
    waiting: Vec<(usize, oneshot::Sender<std::result::Result<Value, String>>)>,
}

pub fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl State {
    fn answer(&mut self, function_id: &str, payload: &Value) -> std::result::Result<Value, String> {
        let rule = self.rules.iter_mut().rev().find(|r| {
            (r.function_id == function_id || r.function_id == "*")
                && r.times != Some(0)
                && matches(&r.pattern, payload)
        });
        let Some(rule) = rule else {
            return match function_id {
                "approval::list-pending" => Ok(json!({ "pending": self.pending })),
                "harness::ask::answer" => self.answer_ask(payload),
                _ => Ok(json!({})),
            };
        };
        if let Some(n) = rule.times.as_mut() {
            *n -= 1;
        }
        match &rule.outcome {
            Ok(value) => Ok(fill_request(value, payload)),
            Err(error) => Err(error.clone()),
        }
    }

    /// `harness::ask::answer { session_id, question_id, answers | dismissed,
    /// by }` as docs/contracts/harness.md describes it: the first answer or
    /// dismissal closes the question, a later one fails with `already
    /// answered by <channel>`. A row is a `header` and one of `choice`,
    /// `choices`, `other` or `skipped: true`. The engine does not know the
    /// questions, so it takes any such rows, and `dismissed` for every question.
    fn answer_ask(&mut self, payload: &Value) -> std::result::Result<Value, String> {
        let text = |pointer: &str| payload.pointer(pointer).and_then(Value::as_str);
        let (Some(session_id), Some(question_id), Some(channel)) =
            (text("/session_id"), text("/question_id"), text("/by/channel"))
        else {
            return Err("harness::ask::answer takes session_id, question_id and by.channel".to_string());
        };
        if !matches!(channel, "chat" | "control-plane" | "kanban" | "expiry") {
            return Err(format!("unknown by.channel {channel:?}"));
        }
        let row_ok = |row: &Value| {
            row.as_object().is_some_and(|row| {
                row.len() == 2
                    && row.get("header").is_some_and(Value::is_string)
                    && (row.get("choice").is_some_and(Value::is_string)
                        || row.get("other").is_some_and(Value::is_string)
                        || row.get("skipped") == Some(&Value::Bool(true))
                        || row.get("choices").and_then(Value::as_array).is_some_and(|c| c.iter().all(Value::is_string)))
            })
        };
        let rows = payload.get("answers").and_then(Value::as_array);
        let dismissed = match (payload.get("answers"), payload.get("dismissed")) {
            (Some(_), None) if rows.is_some_and(|r| !r.is_empty() && r.iter().all(row_ok)) => false,
            (None, Some(Value::Bool(true))) => true,
            _ => {
                return Err("harness::ask::answer takes answers (rows of a header and one answer) or dismissed: true".to_string());
            }
        };
        if let Some((_, _, by)) = self.asks_closed.iter().find(|(s, q, _)| s == session_id && q == question_id) {
            return Err(format!("already answered by {by}"));
        }
        self.asks_closed.push((session_id.to_string(), question_id.to_string(), channel.to_string()));
        let outcome = if dismissed { "dismissed" } else { "answered" };
        Ok(json!({
            "session_id": session_id,
            "question_id": question_id,
            "state": outcome,
            "outcome": outcome,
            "answers": rows,
            "by": payload["by"],
        }))
    }

    /// Keep the approval inbox in step with the gate's events: a created
    /// request is listed (once), a resolved one no longer.
    fn note_event(&mut self, function_id: &str, event: &Value) {
        let created = function_id == "approval::on-pending-created";
        if !created && function_id != "approval::on-pending-resolved" {
            return;
        }
        let key = |r: &Value| (r.get("session_id").cloned(), r.get("function_call_id").cloned());
        self.pending.retain(|r| key(r) != key(event));
        if created {
            self.pending.push(event.clone());
        }
    }

    /// Answer held call `index`; `None` uses the answer rules. False when it
    /// is not held.
    pub fn release(&mut self, index: usize, outcome: Option<std::result::Result<Value, String>>) -> bool {
        let Some(at) = self.waiting.iter().position(|(i, _)| *i == index) else {
            return false;
        };
        let (_, reply) = self.waiting.remove(at);
        let (function_id, payload) = {
            let call = &self.calls[index];
            (call.function_id.clone(), call.payload.clone())
        };
        let outcome = outcome.unwrap_or_else(|| self.answer(&function_id, &payload));
        self.calls[index].state = if outcome.is_ok() { "answered" } else { "failed" };
        // The app may have dropped the call's future: then nobody hears it.
        if reply.send(outcome).is_err() {
            self.calls[index].state = "dropped";
        }
        true
    }

    /// Move the clock on: held calls whose timeout passed fail as the SDK's do.
    pub fn advance(&mut self, ms: u64) {
        self.clock_ms += ms;
        let now = self.clock_ms;
        let expired: Vec<usize> = self
            .waiting
            .iter()
            .map(|(i, _)| *i)
            .filter(|&i| self.calls[i].at_ms + self.calls[i].timeout_ms <= now)
            .collect();
        for index in expired {
            self.release(index, Some(Err(TIMEOUT_ERROR.to_string())));
            self.calls[index].state = "timed_out";
        }
    }
}

impl Engine {
    /// The driver's engine: answers come from `state`, events go to `tx`.
    pub fn scripted(tx: UnboundedSender<AppEvent>) -> Self {
        let state = State {
            calls: Vec::new(),
            rules: Vec::new(),
            holds: Vec::new(),
            subs: Vec::new(),
            clock_ms: 0,
            connected: true,
            pending: Vec::new(),
            asks_closed: Vec::new(),
            waiting: Vec::new(),
        };
        Self {
            state: Arc::new(Mutex::new(state)),
            tx,
        }
    }

    pub fn state(&self) -> Arc<Mutex<State>> {
        self.state.clone()
    }

    pub fn is_connected(&self) -> bool {
        lock(&self.state).connected
    }

    pub async fn call(&self, function_id: &str, payload: Value) -> Result<Value> {
        self.call_with_timeout(function_id, payload, CALL_TIMEOUT_MS)
            .await
    }

    pub async fn call_with_timeout(
        &self,
        function_id: &str,
        payload: Value,
        timeout_ms: u64,
    ) -> Result<Value> {
        let waiting = {
            let mut st = lock(&self.state);
            let index = st.calls.len();
            let held = st
                .holds
                .iter()
                .any(|(f, p)| f == function_id && matches(p, &payload));
            let at_ms = st.clock_ms;
            let answer = (!held).then(|| st.answer(function_id, &payload));
            let state = match &answer {
                None => "held",
                Some(Ok(_)) => "answered",
                Some(Err(_)) => "failed",
            };
            st.calls.push(CallRecord {
                function_id: function_id.to_string(),
                payload,
                timeout_ms,
                at_ms,
                state,
            });
            match answer {
                Some(outcome) => Err(outcome),
                None => {
                    let (reply, waiting) = oneshot::channel();
                    st.waiting.push((index, reply));
                    Ok(waiting)
                }
            }
        };
        let outcome = match waiting {
            Err(now) => now,
            Ok(waiting) => waiting
                .await
                .unwrap_or_else(|_| Err("the engine connection closed".to_string())),
        };
        outcome
            .map_err(|e| anyhow!(e))
            .with_context(|| format!("{function_id} failed"))
    }

    /// Observe `function_id` and forward each matching call's input to the
    /// app as `AppEvent::Engine(topic, input)`.
    pub fn subscribe(
        &self,
        topic: Topic,
        function_id: &str,
        filters: Option<Value>,
    ) -> Subscription {
        let mut st = lock(&self.state);
        st.subs.push(SubRecord {
            topic,
            function_id: function_id.to_string(),
            filter: filters,
            live: true,
        });
        Subscription {
            id: st.subs.len() - 1,
            state: self.state.clone(),
        }
    }

    /// The engine calls `function_id` with `input`: every live subscription
    /// whose filter matches gets it once. Returns how many did.
    pub fn emit(&self, function_id: &str, input: &Value) -> usize {
        let mut st = lock(&self.state);
        st.note_event(function_id, input);
        let topics: Vec<Topic> = st
            .subs
            .iter()
            .filter(|s| {
                s.live
                    && s.function_id == function_id
                    && s.filter.as_ref().is_none_or(|f| filter_matches(f, input))
            })
            .map(|s| s.topic)
            .collect();
        drop(st);
        for topic in &topics {
            let _ = self.tx.send(AppEvent::Engine(*topic, input.clone()));
        }
        topics.len()
    }

    pub fn shutdown(&self) {}
}

/// Filter an observer to one session's calls.
pub fn session_filter(session_id: &str) -> Value {
    json!({ "input.session_id": { "$eq": session_id } })
}

/// `pattern` is a subset of `actual`: objects match key by key (extra keys
/// in `actual` are fine), arrays element by element with the same length,
/// anything else by equality. `null` as the whole pattern matches anything.
pub fn matches(pattern: &Value, actual: &Value) -> bool {
    pattern.is_null() || subset(pattern, actual)
}

fn subset(pattern: &Value, actual: &Value) -> bool {
    match (pattern, actual) {
        (Value::Object(p), Value::Object(a)) => p
            .iter()
            .all(|(k, v)| a.get(k).is_some_and(|av| subset(v, av))),
        (Value::Array(p), Value::Array(a)) => {
            p.len() == a.len() && p.iter().zip(a).all(|(pv, av)| subset(pv, av))
        }
        _ => pattern == actual,
    }
}

/// An observer filter as the engine evaluates it: every `input.<path>` key
/// must hold, with `$eq`, `$ne`, `$in`, `$nin`, `$exists` or a bare value.
pub fn filter_matches(filter: &Value, input: &Value) -> bool {
    let Some(filter) = filter.as_object() else {
        return true;
    };
    filter.iter().all(|(key, condition)| {
        let path = key
            .strip_prefix("input.")
            .or_else(|| key.strip_prefix("output."))
            .unwrap_or(key);
        let value = path
            .split('.')
            .try_fold(input, |v, part| v.get(part));
        match condition.as_object().filter(|c| c.keys().all(|k| k.starts_with('$'))) {
            Some(ops) => ops.iter().all(|(op, arg)| match op.as_str() {
                "$eq" => value == Some(arg),
                "$ne" => value != Some(arg),
                "$in" => arg.as_array().is_some_and(|list| value.is_some_and(|v| list.contains(v))),
                "$nin" => !arg.as_array().is_some_and(|list| value.is_some_and(|v| list.contains(v))),
                "$exists" => value.is_some() == arg.as_bool().unwrap_or(true),
                _ => false,
            }),
            None => value == Some(condition),
        }
    })
}

/// `${request/<pointer>}` strings filled from the call's payload: a whole
/// string takes the value as it is, a part of one its text.
fn fill_request(value: &Value, payload: &Value) -> Value {
    match value {
        Value::String(s) if s.contains("${request") => {
            let lookup = |pointer: &str| payload.pointer(pointer).cloned().unwrap_or(Value::Null);
            if let Some(pointer) = s.strip_prefix("${request").and_then(|r| r.strip_suffix('}'))
                && !pointer.contains('}')
            {
                return lookup(pointer);
            }
            let mut out = String::new();
            let mut rest = s.as_str();
            while let Some(start) = rest.find("${request") {
                out.push_str(&rest[..start]);
                let tail = &rest[start + "${request".len()..];
                let Some(end) = tail.find('}') else {
                    out.push_str(&rest[start..]);
                    rest = "";
                    break;
                };
                match lookup(&tail[..end]) {
                    Value::String(text) => out.push_str(&text),
                    other => out.push_str(&other.to_string()),
                }
                rest = &tail[end + 1..];
            }
            out.push_str(rest);
            Value::String(out)
        }
        Value::Array(list) => Value::Array(list.iter().map(|v| fill_request(v, payload)).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), fill_request(v, payload)))
                .collect(),
        ),
        other => other.clone(),
    }
}
