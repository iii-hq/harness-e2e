use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{watch, Notify};

use crate::wire::{
    SessionMetricsResponse, StatusReport, TurnCompletedEvent, TurnCompletedPayload, TurnStatus,
};

pub const SINK_FUNCTION_ID: &str = "e2e::on-turn-completed";
pub const TURN_COMPLETED_TRIGGER: &str = "harness::on-turn-completed";
pub const ENTRY_SINK_FUNCTION_ID: &str = "e2e::on-message-added";
pub const MESSAGE_ADDED_TRIGGER: &str = "session::on-message-added";

#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct SinkAck {
    pub accepted: bool,
}

#[derive(Clone)]
pub struct ObserveHub {
    inner: Arc<ObserveHubInner>,
}

struct ObserveHubInner {
    events: Mutex<VecDeque<(u64, TurnCompletedEvent)>>,
    next_sequence: Mutex<u64>,
    notify: Notify,
}

const MAX_RETAINED_EVENTS: usize = 4_096;

pub struct ObserveSubscription {
    inner: Arc<ObserveHubInner>,
    cursor: Mutex<u64>,
}

impl ObserveHub {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(ObserveHubInner {
                events: Mutex::new(VecDeque::new()),
                next_sequence: Mutex::new(0),
                notify: Notify::new(),
            }),
        }
    }

    pub fn push(&self, event: TurnCompletedEvent) {
        // The queue lock first, as in `subscribe`: a subscription made on an
        // empty queue then cannot start past an event about to be queued.
        let mut events = self.lock_events();
        let sequence = {
            let mut next = self
                .inner
                .next_sequence
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let sequence = *next;
            *next = next.saturating_add(1);
            sequence
        };
        events.push_back((sequence, event));
        while events.len() > MAX_RETAINED_EVENTS {
            events.pop_front();
        }
        drop(events);
        self.inner.notify.notify_waiters();
    }

    pub fn drain(&self) {
        self.lock_events().clear();
    }

    pub fn subscribe(&self) -> ObserveSubscription {
        let cursor = self
            .lock_events()
            .front()
            .map(|(sequence, _)| *sequence)
            .unwrap_or_else(|| {
                *self
                    .inner
                    .next_sequence
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
            });
        ObserveSubscription {
            inner: self.inner.clone(),
            cursor: Mutex::new(cursor),
        }
    }

    fn lock_events(&self) -> std::sync::MutexGuard<'_, VecDeque<(u64, TurnCompletedEvent)>> {
        self.inner
            .events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl ObserveSubscription {
    pub async fn wait_event(&self, timeout: Duration) -> Option<TurnCompletedEvent> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.inner.notify.notified();
            if let Some(event) = self.next_retained() {
                return Some(event);
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() || tokio::time::timeout(remaining, notified).await.is_err() {
                return None;
            }
        }
    }

    fn next_retained(&self) -> Option<TurnCompletedEvent> {
        let events = self
            .inner
            .events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut cursor = self
            .cursor
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((first, _)) = events.front() {
            *cursor = (*cursor).max(*first);
        }
        let (sequence, event) = events.iter().find(|(sequence, _)| *sequence >= *cursor)?;
        *cursor = sequence.saturating_add(1);
        Some(event.clone())
    }
}

/// The function ids of an `engine::functions::list` answer.
pub fn function_ids(listed: &Value) -> impl Iterator<Item = &str> {
    listed
        .as_array()
        .or_else(|| listed.as_object()?.values().find_map(Value::as_array))
        .into_iter()
        .flatten()
        .filter_map(|item| {
            item.as_str()
                .or_else(|| item.get("function_id").and_then(Value::as_str))
                .or_else(|| item.get("id").and_then(Value::as_str))
        })
}

pub fn turn_completed_available(listed: &Value) -> bool {
    function_ids(listed).any(|id| id == TURN_COMPLETED_TRIGGER)
}

pub fn missing_turn_completed_trigger() -> anyhow::Error {
    anyhow!(
        "unsupported: required event {TURN_COMPLETED_TRIGGER} is not registered; \
         event-driven observation cannot proceed"
    )
}

/// An event function observed for the event itself. Each event function's
/// handler returns the event it is called with, so its output is the event;
/// the default delivery would wrap it in the call's envelope instead.
pub fn event(function_id: &str) -> iii_sdk::Source {
    iii_sdk::Source::function(function_id).deliver(iii_sdk::Deliver::Output)
}

/// How long an observer may stay `pending` once its source and target are
/// registered.
const OBSERVER_READY_TIMEOUT: Duration = Duration::from_secs(10);

/// Observes `source` into `target` and waits until the engine holds the
/// observer, as registering a trigger did: a refusal is an error.
pub async fn active(
    client: &iii_sdk::IIIClient,
    source: impl Into<iii_sdk::Source>,
    target: impl Into<iii_sdk::Target>,
) -> Result<iii_sdk::ObserverHandle> {
    let source = source.into();
    let function_id = source.function_id().to_string();
    let handle = client.observe(source, target);
    tokio::time::timeout(OBSERVER_READY_TIMEOUT, handle.ready())
        .await
        .map_err(|_| {
            anyhow!("observer of {function_id} not active after {OBSERVER_READY_TIMEOUT:?}")
        })?
        .map_err(|error| anyhow!("observe {function_id}: {error}"))?;
    Ok(handle)
}

/// Disposes an observer without waiting for the engine, as unbinding a
/// trigger did; with no runtime left there is no connection to unobserve on.
pub fn release(handle: iii_sdk::ObserverHandle) {
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        runtime.spawn(async move {
            let _ = handle.dispose().await;
        });
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MetricsProgress {
    sessions: u64,
    function_calls: u64,
    function_call_errors: u64,
}

impl From<&SessionMetricsResponse> for MetricsProgress {
    fn from(metrics: &SessionMetricsResponse) -> Self {
        Self {
            sessions: metrics.totals.sessions,
            function_calls: metrics.totals.function_calls,
            function_call_errors: metrics.totals.function_call_errors,
        }
    }
}

struct ObserveMachine {
    root_session_id: String,
    expected_turn_id: Option<String>,
    expected_outcome: TurnStatus,
    seen: HashSet<(String, String)>,
}

enum EventKind {
    Duplicate,
    Unrelated,
    Progress,
    RootFailed { message: String },
}

impl ObserveMachine {
    fn new(
        root_session_id: impl Into<String>,
        expected_turn_id: Option<&str>,
        expected_outcome: TurnStatus,
    ) -> Self {
        Self {
            root_session_id: root_session_id.into(),
            expected_turn_id: expected_turn_id.map(str::to_owned),
            expected_outcome,
            seen: HashSet::new(),
        }
    }

    fn classify(&mut self, event: &TurnCompletedPayload) -> EventKind {
        let key = (event.session_id.clone(), event.turn_id.clone());
        if !self.seen.insert(key) {
            return EventKind::Duplicate;
        }
        if event.session_id != self.root_session_id {
            return EventKind::Unrelated;
        }
        if let Some(expected) = self.expected_turn_id.as_deref() {
            if expected != event.turn_id {
                return EventKind::Unrelated;
            }
            // Once the initiating turn has been observed, later completions
            // from the same root are legitimate wake-driven resumptions.
            self.expected_turn_id = None;
        }
        match unexpected_outcome(
            event.status,
            event.result_error.as_deref(),
            self.expected_outcome,
        ) {
            Some(message) => EventKind::RootFailed { message },
            None => EventKind::Progress,
        }
    }
}

/// Why a root turn that ended other than `expected` fails the run.
fn unexpected_outcome(
    status: TurnStatus,
    result_error: Option<&str>,
    expected: TurnStatus,
) -> Option<String> {
    // A provider that dropped the turn is never the failure a scenario drives.
    let transport = result_error
        .is_some_and(|reason| crate::suite::PROVIDER_TRANSPORT_FAILURES.contains(&reason));
    if status == expected && !transport {
        return None;
    }
    match status {
        TurnStatus::Running | TurnStatus::AwaitingFunctions => None,
        TurnStatus::Completed => Some(format!(
            "turn ended as Completed; the scenario expects {expected:?}"
        )),
        // The report classifies the cause from this copy.
        TurnStatus::Failed | TurnStatus::Cancelled => Some(format!(
            "turn ended as {status:?}: {}",
            result_error.unwrap_or("no error was reported")
        )),
    }
}

/// The watchdog's copy when the session tree could not be sampled at all, the
/// engine unreachable: the runner's failure, not the subject's.
pub(crate) const UNOBSERVABLE: &str = "could not sample the session tree";

/// The watchdog's copy when a session another harness runs asked the person a
/// question and no turn followed: nobody was there to answer, or the answer
/// started nothing. The stack's failure, not the subject's.
pub(crate) const ASKED_PERSON: &str = "the session asked the person";

fn ensure_not_cancelled(cancellation: Option<&watch::Receiver<bool>>) -> Result<()> {
    if cancellation.is_some_and(|receiver| *receiver.borrow()) {
        bail!(crate::report::EXECUTION_CANCELLED);
    }
    Ok(())
}

fn totals_changed(
    previous: &mut Option<MetricsProgress>,
    metrics: &SessionMetricsResponse,
) -> bool {
    let observed = MetricsProgress::from(metrics);
    if previous.as_ref() == Some(&observed) {
        return false;
    }
    let changed = previous.is_some();
    *previous = Some(observed);
    changed
}

fn settled(metrics: SessionMetricsResponse, at_turn_end: bool) -> SessionMetricsResponse {
    if at_turn_end {
        metrics.complete_at_turn_end()
    } else {
        metrics
    }
}

#[async_trait]
pub(crate) trait TreeObserver: Send + Sync {
    async fn next_turn_completed(&self, timeout: Duration) -> Option<TurnCompletedEvent>;
    async fn pull_metrics(&self, root_session_id: &str) -> Result<SessionMetricsResponse>;
    async fn pull_root_status(&self, root_session_id: &str) -> Result<Option<StatusReport>>;
    async fn stop_tree(&self, root_session_id: &str);
}

pub(crate) struct WaitOptions<'a> {
    pub stuck_timeout: Duration,
    pub sample_interval: Duration,
    pub log_heartbeat: bool,
    pub cancellation: Option<&'a watch::Receiver<bool>>,
    pub expected_turn_id: Option<&'a str>,
    /// How the root's turns are meant to end (`Scenario::expected_root_outcome`).
    pub expected_outcome: TurnStatus,
    /// Another harness runs the session (`SubjectConfig::harness`): the tree
    /// is complete when the awaited root turn has ended as expected, or, when
    /// that turn ended on a question to the person, when a later one has.
    pub foreign: bool,
}

pub(crate) async fn wait_until_complete<O: TreeObserver>(
    observer: &O,
    scenario_id: &str,
    root_session_id: &str,
    options: WaitOptions<'_>,
) -> Result<SessionMetricsResponse> {
    let WaitOptions {
        stuck_timeout,
        sample_interval,
        log_heartbeat,
        cancellation,
        expected_turn_id,
        expected_outcome,
        foreign,
    } = options;
    let started = tokio::time::Instant::now();
    let mut last_progress = started;
    let mut previous_metrics = None;
    let mut unobservable = None;
    let mut expects_wake = false;
    // The root turn of another harness that ended on a question to the person
    // (a folder-trust card, say). The answer opens the turn that goes on, so
    // this one is never the end, answered or not.
    let mut asked: Option<String> = None;
    // Whether the last status showed a turn other than the one that asked.
    let mut followed = false;
    let mut open_asks = 0;
    let mut machine = ObserveMachine::new(root_session_id, expected_turn_id, expected_outcome);
    let mut cancellation = cancellation.cloned();

    loop {
        ensure_not_cancelled(cancellation.as_ref())?;
        let remaining = stuck_timeout.saturating_sub(last_progress.elapsed());
        if remaining.is_zero() {
            observer.stop_tree(root_session_id).await;
            // Progress nobody could sample is not proof the subject stalled.
            if let Some(error) = unobservable {
                bail!(
                    "scenario {scenario_id} {UNOBSERVABLE} {root_session_id} for {}s: {error}",
                    stuck_timeout.as_secs()
                );
            }
            // A root parked on an armed wake that never fires reads as stuck too.
            let parked = if expects_wake {
                "; the root status still expects a wake".to_string()
            } else if open_asks > 0 {
                format!("; {ASKED_PERSON} {open_asks} question(s) that nobody answered")
            } else if asked.is_some() && !followed {
                format!("; {ASKED_PERSON} a question, and no turn followed its answer")
            } else {
                String::new()
            };
            bail!(
                "scenario {scenario_id} made no observable progress for {}s while waiting for \
                 the complete session tree {root_session_id}{parked}",
                stuck_timeout.as_secs()
            );
        }
        let wait = remaining.min(sample_interval);
        let event = match cancellation.as_mut() {
            Some(receiver) => {
                tokio::select! {
                    _ = receiver.changed() => {
                        ensure_not_cancelled(Some(receiver))?;
                        continue;
                    }
                    event = observer.next_turn_completed(wait) => event,
                }
            }
            None => observer.next_turn_completed(wait).await,
        };

        if let Some(event) = event {
            match machine.classify(&event) {
                EventKind::Duplicate | EventKind::Unrelated => continue,
                EventKind::RootFailed { message } => {
                    // The operator's stop ends the turn too: the cancellation,
                    // not the turn it stopped, is the cause.
                    ensure_not_cancelled(cancellation.as_ref())?;
                    // Another harness's turn says why it failed in its status alone.
                    if foreign && event.result_error.is_none() {
                        let status = observer.pull_root_status(root_session_id).await;
                        if let Some(reason) =
                            status.ok().flatten().and_then(|s| s.stop_reason.clone())
                        {
                            bail!("turn ended as {:?}: {reason}", event.status);
                        }
                    }
                    bail!("{message}")
                }
                EventKind::Progress => {
                    last_progress = tokio::time::Instant::now();
                    if foreign {
                        open_asks = event.open_asks;
                        if open_asks > 0 {
                            asked = Some(event.turn_id.clone());
                        }
                    }
                    match observer.pull_metrics(root_session_id).await {
                        Ok(metrics) => {
                            let _ = totals_changed(&mut previous_metrics, &metrics);
                            let ended =
                                foreign && event.status == expected_outcome && open_asks == 0;
                            // Complete metrics do not tell a turn that ended on a question.
                            if ended || (metrics.complete && !foreign) {
                                // An expected cancellation may be the operator's stop.
                                if event.status == TurnStatus::Cancelled {
                                    ensure_not_cancelled(cancellation.as_ref())?;
                                }
                                return Ok(settled(metrics, ended));
                            }
                        }
                        Err(error) => tracing::debug!(
                            scenario = scenario_id,
                            session_id = root_session_id,
                            %error,
                            "could not sample E2E metrics after turn-completed"
                        ),
                    }
                }
            }
            continue;
        }

        let metrics = match observer.pull_metrics(root_session_id).await {
            Ok(metrics) => {
                unobservable = None;
                metrics
            }
            Err(error) => {
                tracing::debug!(
                    scenario = scenario_id,
                    session_id = root_session_id,
                    %error,
                    "could not sample E2E progress metrics"
                );
                unobservable = Some(format!("{error:#}"));
                continue;
            }
        };
        let mut current_turn_observed = machine.expected_turn_id.is_none() && asked.is_none();
        match observer.pull_root_status(root_session_id).await {
            Ok(Some(status)) => {
                ensure_not_cancelled(cancellation.as_ref())?;
                expects_wake = status.expects_wake;
                // An older turn that completed is not the awaited turn's outcome.
                // shortcut: a foreign turn whose end is never delivered, with the
                // turn an answer opened already in the first status seen, reads as
                // older and the wait stalls; goes when a turn names its send.
                let older_completed = status.status == TurnStatus::Completed
                    && machine
                        .expected_turn_id
                        .as_deref()
                        .is_some_and(|expected| status.turn_id.as_deref() != Some(expected));
                let reason = status
                    .result_error
                    .as_deref()
                    .or(status.stop_reason.as_deref().filter(|_| foreign));
                if let Some(message) = unexpected_outcome(status.status, reason, expected_outcome)
                    .filter(|_| !older_completed)
                {
                    bail!("{message}");
                }
                let expected_ended = machine.expected_turn_id.as_deref().is_some_and(|expected| {
                    status.turn_id.as_deref() == Some(expected) && status.status == expected_outcome
                });
                if expected_ended {
                    machine.expected_turn_id = None;
                    current_turn_observed = true;
                }
                if foreign {
                    open_asks = status.open_asks;
                    let ended =
                        machine.expected_turn_id.is_none() && status.status == expected_outcome;
                    if ended && open_asks > 0 {
                        asked = status.turn_id.clone();
                    }
                    followed = asked.is_some() && status.turn_id != asked;
                    current_turn_observed =
                        ended && open_asks == 0 && (asked.is_none() || status.turn_id != asked);
                }
                if log_heartbeat {
                    tracing::info!(
                        scenario = scenario_id,
                        session_id = root_session_id,
                        elapsed_seconds = started.elapsed().as_secs(),
                        inactive_seconds = last_progress.elapsed().as_secs(),
                        status = ?status.status,
                        step = status.step,
                        turns = status.turn_count,
                        max_turns = status.max_turns,
                        pending_functions = status.pending_function_calls.len(),
                        children = status.children.len(),
                        queued_messages = status.queued.len(),
                        expects_wake = status.expects_wake,
                        sessions = metrics.totals.sessions,
                        tree_complete = metrics.complete,
                        "E2E scenario progress"
                    );
                }
            }
            Ok(None) => {}
            Err(error) => tracing::debug!(
                scenario = scenario_id,
                session_id = root_session_id,
                %error,
                "could not sample E2E root status"
            ),
        }
        // `current_turn_observed` holds only once the awaited turn ended as expected.
        if (metrics.complete || foreign) && current_turn_observed {
            if !foreign {
                return Ok(metrics);
            }
            // The turn can end between the sample above and the status that
            // shows it, so it is sampled again; the sample above stands if
            // that fails.
            let after = observer.pull_metrics(root_session_id).await;
            return Ok(settled(after.unwrap_or(metrics), true));
        }
        if totals_changed(&mut previous_metrics, &metrics) {
            last_progress = tokio::time::Instant::now();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    use serde_json::json;
    use tokio::sync::watch;

    use super::*;
    use crate::wire::{SessionMetricsPayload, SessionUsageTotals, StatusReportPayload};

    struct Injected {
        hub: ObserveHub,
        subscription: ObserveSubscription,
        metrics: Mutex<SessionMetricsResponse>,
        status: Mutex<StatusReport>,
        stopped: AtomicBool,
        metrics_error: Mutex<Option<String>>,
        /// Cancels the execution while the metrics are sampled, between the
        /// loop's own cancellation check and the root status.
        cancel_on_sample: Mutex<Option<watch::Sender<bool>>>,
        /// What the metrics become once the root status is read: other
        /// totals, or an error.
        metrics_at_status: Mutex<Option<Result<SessionMetricsResponse, String>>>,
    }

    impl Injected {
        fn new(metrics: SessionMetricsResponse, status: StatusReport) -> Self {
            let hub = ObserveHub::new();
            Self {
                subscription: hub.subscribe(),
                hub,
                metrics: Mutex::new(metrics),
                status: Mutex::new(status),
                stopped: AtomicBool::new(false),
                metrics_error: Mutex::new(None),
                cancel_on_sample: Mutex::new(None),
                metrics_at_status: Mutex::new(None),
            }
        }

        fn push(&self, event: TurnCompletedEvent) {
            self.hub.push(event);
        }

        fn set_metrics(&self, metrics: SessionMetricsResponse) {
            *self.metrics.lock().unwrap() = metrics;
        }

        fn set_status(&self, status: StatusReport) {
            *self.status.lock().unwrap() = status;
        }
    }

    #[async_trait]
    impl TreeObserver for Injected {
        async fn next_turn_completed(&self, timeout: Duration) -> Option<TurnCompletedEvent> {
            self.subscription.wait_event(timeout).await
        }

        async fn pull_metrics(&self, _root_session_id: &str) -> Result<SessionMetricsResponse> {
            if let Some(sender) = self.cancel_on_sample.lock().unwrap().take() {
                sender.send(true).unwrap();
            }
            if let Some(error) = self.metrics_error.lock().unwrap().clone() {
                bail!("{error}");
            }
            Ok(self.metrics.lock().unwrap().clone())
        }

        async fn pull_root_status(&self, _root_session_id: &str) -> Result<Option<StatusReport>> {
            match self.metrics_at_status.lock().unwrap().take() {
                Some(Ok(metrics)) => self.set_metrics(metrics),
                Some(Err(error)) => *self.metrics_error.lock().unwrap() = Some(error),
                None => {}
            }
            Ok(Some(self.status.lock().unwrap().clone()))
        }

        async fn stop_tree(&self, _root_session_id: &str) {
            self.stopped.store(true, Ordering::SeqCst);
        }
    }

    fn event(
        session_id: &str,
        turn_id: &str,
        status: TurnStatus,
        terminal: bool,
        result_error: Option<&str>,
    ) -> TurnCompletedEvent {
        TurnCompletedEvent::from_normalized(TurnCompletedPayload {
            session_id: session_id.to_string(),
            turn_id: turn_id.to_string(),
            status,
            terminal,
            result_error: result_error.map(str::to_string),
            open_asks: 0,
        })
    }

    fn metrics(complete: bool, sessions: u64, function_calls: u64) -> SessionMetricsResponse {
        SessionMetricsResponse::from_normalized(SessionMetricsPayload {
            root_session_id: "root".to_string(),
            complete,
            totals: SessionUsageTotals {
                sessions,
                turns: 1,
                function_calls,
                function_call_errors: 0,
                ..Default::default()
            },
            by_session: Vec::new(),
            traces: None,
        })
    }

    fn status(turn_status: TurnStatus, expects_wake: bool) -> StatusReport {
        root_status("turn-1", turn_status, expects_wake, None)
    }

    fn root_status(
        turn_id: &str,
        turn_status: TurnStatus,
        expects_wake: bool,
        result_error: Option<&str>,
    ) -> StatusReport {
        StatusReport::from_normalized(StatusReportPayload {
            session_id: "root".to_string(),
            turn_id: Some(turn_id.to_string()),
            status: turn_status,
            step: 1,
            turn_count: 1,
            max_turns: Some(100),
            pending_function_calls: Vec::new(),
            children: Vec::new(),
            queued: Vec::new(),
            expects_wake,
            result_error: result_error.map(str::to_string),
            stop_reason: None,
            open_asks: 0,
            validation_retries: 0,
            transient_resumes: 0,
        })
    }

    async fn wait(
        observer: &Injected,
        stuck: Duration,
        sample: Duration,
        cancellation: Option<&watch::Receiver<bool>>,
    ) -> Result<SessionMetricsResponse> {
        wait_until_complete(
            observer,
            "direct_answer",
            "root",
            WaitOptions {
                stuck_timeout: stuck,
                sample_interval: sample,
                log_heartbeat: false,
                cancellation,
                expected_turn_id: None,
                expected_outcome: TurnStatus::Completed,
                foreign: false,
            },
        )
        .await
    }

    #[test]
    fn extras_on_the_event_payload_do_not_break_parse() {
        let raw = json!({
            "session_id": "root",
            "turn_id": "t1",
            "status": "completed",
            "terminal": true,
            "timestamp": 99,
            "reason": "ok",
            "context": { "budget": 1 },
            "unexpected": [1, 2, 3]
        });
        let event: TurnCompletedEvent = serde_json::from_value(raw).unwrap();
        assert_eq!(event.session_id, "root");
        assert_eq!(event.turn_id, "t1");
        assert!(event.terminal);
    }

    #[test]
    fn preflight_without_the_event_function_is_unsupported() {
        assert!(!turn_completed_available(&json!({ "functions": [] })));
        assert!(!turn_completed_available(&json!({})));
        let listed = json!({
            "functions": [
                { "function_id": "harness::on-turn-started" },
                { "function_id": "harness::on-turn-completed", "description": "done" }
            ]
        });
        assert!(turn_completed_available(&listed));
        let error = missing_turn_completed_trigger().to_string();
        assert!(error.contains("unsupported"), "{error}");
        assert!(error.contains(TURN_COMPLETED_TRIGGER), "{error}");
    }

    /// A turn can end before the runner starts to wait for it: the hub
    /// keeps the event for the subscription made afterwards.
    #[tokio::test]
    async fn an_event_pushed_before_the_subscription_is_delivered_to_it() {
        let hub = ObserveHub::new();
        hub.push(event("root", "turn-1", TurnStatus::Completed, true, None));
        let late = hub.subscribe();
        let seen = late.wait_event(Duration::from_millis(20)).await.unwrap();
        assert_eq!(seen.turn_id, "turn-1");
    }

    #[tokio::test]
    async fn concurrent_session_subscribers_receive_the_same_broadcast_without_cross_attribution() {
        let hub = ObserveHub::new();
        let first = hub.subscribe();
        let second = hub.subscribe();
        hub.push(event(
            "session-a",
            "turn-a",
            TurnStatus::Completed,
            true,
            None,
        ));
        hub.push(event(
            "session-b",
            "turn-b",
            TurnStatus::Completed,
            true,
            None,
        ));

        let first_events = [
            first.wait_event(Duration::from_millis(20)).await.unwrap(),
            first.wait_event(Duration::from_millis(20)).await.unwrap(),
        ];
        let second_events = [
            second.wait_event(Duration::from_millis(20)).await.unwrap(),
            second.wait_event(Duration::from_millis(20)).await.unwrap(),
        ];
        assert_eq!(
            first_events
                .iter()
                .map(|event| (event.session_id.as_str(), event.turn_id.as_str()))
                .collect::<Vec<_>>(),
            second_events
                .iter()
                .map(|event| (event.session_id.as_str(), event.turn_id.as_str()))
                .collect::<Vec<_>>()
        );

        let mut session_a = ObserveMachine::new("session-a", None, TurnStatus::Completed);
        let mut session_b = ObserveMachine::new("session-b", None, TurnStatus::Completed);
        assert!(matches!(
            session_a.classify(&first_events[0]),
            EventKind::Progress
        ));
        assert!(matches!(
            session_a.classify(&first_events[1]),
            EventKind::Unrelated
        ));
        assert!(matches!(
            session_b.classify(&second_events[0]),
            EventKind::Unrelated
        ));
        assert!(matches!(
            session_b.classify(&second_events[1]),
            EventKind::Progress
        ));
    }

    #[test]
    fn scripted_dialogue_ignores_completion_from_an_older_turn() {
        let mut machine =
            ObserveMachine::new("session-a", Some("turn-current"), TurnStatus::Completed);
        assert!(matches!(
            machine.classify(&event(
                "session-a",
                "turn-old",
                TurnStatus::Completed,
                true,
                None
            )),
            EventKind::Unrelated
        ));
        assert!(matches!(
            machine.classify(&event(
                "session-a",
                "turn-current",
                TurnStatus::Completed,
                true,
                None
            )),
            EventKind::Progress
        ));
        assert!(matches!(
            machine.classify(&event(
                "session-a",
                "turn-after-wake",
                TurnStatus::Completed,
                true,
                None
            )),
            EventKind::Progress
        ));
    }

    #[tokio::test]
    async fn expected_initial_turn_allows_a_later_wake_turn_to_complete_the_tree() {
        let observer = Injected::new(metrics(false, 1, 0), status(TurnStatus::Completed, true));
        let wait_fut = wait_until_complete(
            &observer,
            "wake_flow",
            "root",
            WaitOptions {
                stuck_timeout: Duration::from_secs(2),
                sample_interval: Duration::from_millis(20),
                log_heartbeat: false,
                cancellation: None,
                expected_turn_id: Some("turn-1"),
                expected_outcome: TurnStatus::Completed,
                foreign: false,
            },
        );
        let drive = async {
            observer.push(event(
                "root",
                "turn-older",
                TurnStatus::Completed,
                true,
                None,
            ));
            observer.push(event("root", "turn-1", TurnStatus::Completed, false, None));
            tokio::time::sleep(Duration::from_millis(30)).await;
            observer.set_metrics(metrics(true, 3, 10));
            observer.push(event(
                "root",
                "turn-after-wake",
                TurnStatus::Completed,
                true,
                None,
            ));
        };
        let (result, _) = tokio::join!(wait_fut, drive);
        assert!(result.unwrap().complete);
        assert!(!observer.stopped.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn completed_terminal_root_with_complete_metrics_returns() {
        let observer = Injected::new(metrics(true, 1, 0), status(TurnStatus::Completed, false));
        observer.push(event("root", "turn-1", TurnStatus::Completed, true, None));

        let observed = wait(
            &observer,
            Duration::from_secs(2),
            Duration::from_millis(200),
            None,
        )
        .await
        .unwrap();
        assert!(observed.complete);
        assert!(!observer.stopped.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn parked_root_completion_keeps_waiting() {
        let observer = Injected::new(metrics(false, 1, 0), status(TurnStatus::Completed, true));
        observer.push(event("root", "turn-1", TurnStatus::Completed, false, None));
        let wait_fut = wait(
            &observer,
            Duration::from_secs(2),
            Duration::from_millis(20),
            None,
        );
        let drive = async {
            tokio::time::sleep(Duration::from_millis(40)).await;
            observer.set_metrics(metrics(true, 1, 1));
            observer.push(event("root", "turn-2", TurnStatus::Completed, true, None));
        };
        let (result, _) = tokio::join!(wait_fut, drive);
        assert!(result.unwrap().complete);
    }

    #[tokio::test]
    async fn failed_root_event_errors_with_result_error() {
        let observer = Injected::new(metrics(false, 1, 0), status(TurnStatus::Failed, false));
        observer.push(event(
            "root",
            "turn-1",
            TurnStatus::Failed,
            true,
            Some("provider stopped"),
        ));

        let error = wait(
            &observer,
            Duration::from_secs(2),
            Duration::from_millis(200),
            None,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("provider stopped"), "{error}");
        assert!(error.contains("Failed"), "{error}");
    }

    async fn wait_expecting(
        observer: &Injected,
        expected_outcome: TurnStatus,
    ) -> Result<SessionMetricsResponse> {
        wait_until_complete(
            observer,
            "turn_failure_surface",
            "root",
            WaitOptions {
                stuck_timeout: Duration::from_secs(2),
                sample_interval: Duration::from_millis(20),
                log_heartbeat: false,
                cancellation: None,
                expected_turn_id: Some("turn-1"),
                expected_outcome,
                foreign: false,
            },
        )
        .await
    }

    async fn wait_foreign(observer: &Injected) -> Result<SessionMetricsResponse> {
        wait_until_complete(
            observer,
            "plain_answer",
            "root",
            WaitOptions {
                stuck_timeout: Duration::from_millis(200),
                sample_interval: Duration::from_millis(20),
                log_heartbeat: false,
                cancellation: None,
                expected_turn_id: Some("turn-1"),
                expected_outcome: TurnStatus::Completed,
                foreign: true,
            },
        )
        .await
    }

    /// The metrics never read complete for a session another harness runs:
    /// the end of its awaited turn, from the event or from the status, ends
    /// the wait, and an older turn's end does not.
    #[tokio::test]
    async fn a_foreign_session_is_complete_when_its_awaited_turn_ends() {
        let observer = Injected::new(metrics(false, 1, 0), status(TurnStatus::Completed, false));
        observer.push(event("root", "turn-1", TurnStatus::Completed, true, None));
        assert!(wait_foreign(&observer).await.unwrap().complete);

        let polled = Injected::new(metrics(false, 1, 0), status(TurnStatus::Completed, false));
        assert!(wait_foreign(&polled).await.unwrap().complete);

        let older = root_status("turn-0", TurnStatus::Completed, false, None);
        let older = Injected::new(metrics(false, 1, 0), older);
        let error = wait_foreign(&older).await.unwrap_err().to_string();
        assert!(error.contains("no observable progress"), "{error}");
    }

    #[tokio::test]
    async fn a_foreign_turn_that_failed_names_the_reason_its_status_gives() {
        let failed = || {
            let status = root_status("turn-1", TurnStatus::Failed, false, None);
            StatusReport::from_normalized(StatusReportPayload {
                stop_reason: Some("Codex has no model \"o9\".".into()),
                ..status.into_normalized()
            })
        };
        let observer = Injected::new(metrics(false, 1, 0), failed());
        observer.push(event("root", "turn-1", TurnStatus::Failed, true, None));
        let error = wait_foreign(&observer).await.unwrap_err().to_string();
        assert_eq!(error, "turn ended as Failed: Codex has no model \"o9\".");

        let polled = Injected::new(metrics(false, 1, 0), failed());
        let error = wait_foreign(&polled).await.unwrap_err().to_string();
        assert_eq!(error, "turn ended as Failed: Codex has no model \"o9\".");
    }

    /// The root turn of another harness, ended as completed with `open_asks`
    /// questions to the person open: its status, and the event of its end.
    fn asked(turn_id: &str, open_asks: u32) -> (StatusReport, TurnCompletedEvent) {
        let status = root_status(turn_id, TurnStatus::Completed, false, None);
        let ended = event("root", turn_id, TurnStatus::Completed, true, None);
        (
            StatusReport::from_normalized(StatusReportPayload {
                open_asks,
                ..status.into_normalized()
            }),
            TurnCompletedEvent::from_normalized(TurnCompletedPayload {
                open_asks,
                ..ended.into_normalized()
            }),
        )
    }

    /// A question to the person (a folder-trust card, say) ends the turn of
    /// another harness as completed, and the answer opens the turn that does
    /// the work: the turn that asked is never the end of the session.
    #[tokio::test]
    async fn a_foreign_turn_that_ended_on_a_question_to_the_person_is_not_the_end() {
        let waits = "the session asked the person 1 question(s) that nobody answered";
        // Nobody answers: the wait ends as stuck, and says what it waited on.
        let (status, ended) = asked("turn-1", 1);
        let observer = Injected::new(metrics(false, 1, 0), status.clone());
        observer.push(ended.clone());
        let error = wait_foreign(&observer).await.unwrap_err().to_string();
        assert!(error.contains(waits), "{error}");

        let polled = Injected::new(metrics(false, 1, 0), status.clone());
        let error = wait_foreign(&polled).await.unwrap_err().to_string();
        assert!(error.contains(waits), "{error}");

        // Answered, with no turn open yet: the turn that asked, now with no
        // question open, is still not the end.
        let (answered, _) = asked("turn-1", 0);
        let observer = Injected::new(metrics(false, 1, 0), status.clone());
        let drive = async {
            observer.push(ended.clone());
            tokio::time::sleep(Duration::from_millis(50)).await;
            observer.set_status(answered.clone());
        };
        let (result, _) = tokio::join!(wait_foreign(&observer), drive);
        let error = result.unwrap_err().to_string();
        assert!(
            error.ends_with(
                "the session asked the person a question, and no turn followed its answer"
            ),
            "{error}"
        );

        // The turn the answer opened ends the session, with the work it did
        // (7 function calls), seen in its event...
        let (_, next) = asked("turn-2", 0);
        let observer = Injected::new(metrics(false, 1, 0), status.clone());
        let drive = async {
            observer.push(ended.clone());
            tokio::time::sleep(Duration::from_millis(50)).await;
            observer.set_metrics(metrics(false, 1, 7));
            observer.push(next);
        };
        let (result, _) = tokio::join!(wait_foreign(&observer), drive);
        let settled = result.unwrap();
        assert!(settled.complete);
        assert_eq!(settled.totals.function_calls, 7);

        // ...or in the status alone, once that turn is the one that ended.
        let observer = Injected::new(metrics(false, 1, 0), status);
        let drive = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let running = root_status("turn-2", TurnStatus::Running, false, None);
            observer.set_status(running);
            observer.set_metrics(metrics(false, 1, 7));
            tokio::time::sleep(Duration::from_millis(50)).await;
            observer.set_status(asked("turn-2", 0).0);
        };
        let (result, _) = tokio::join!(wait_foreign(&observer), drive);
        let settled = result.unwrap();
        assert!(settled.complete);
        assert_eq!(settled.totals.function_calls, 7);
    }

    /// A harness that reports the settled session complete reports it for a
    /// turn that ended on a question too: that turn is still not the end.
    #[tokio::test]
    async fn a_foreign_turn_that_asked_is_not_the_end_when_its_metrics_read_complete() {
        let (status, ended) = asked("turn-1", 1);
        let observer = Injected::new(metrics(true, 1, 0), status.clone());
        observer.push(ended.clone());
        let error = wait_foreign(&observer).await.unwrap_err().to_string();
        assert!(error.contains(ASKED_PERSON), "{error}");

        let observer = Injected::new(metrics(true, 1, 0), status);
        let drive = async {
            observer.push(ended);
            tokio::time::sleep(Duration::from_millis(50)).await;
            observer.set_metrics(metrics(true, 1, 7));
            observer.push(asked("turn-2", 0).1);
        };
        let (result, _) = tokio::join!(wait_foreign(&observer), drive);
        assert_eq!(result.unwrap().totals.function_calls, 7);
    }

    #[tokio::test]
    async fn a_turn_that_followed_an_answer_and_stalled_is_the_subject_s_stall() {
        let (status, ended) = asked("turn-1", 1);
        let observer = Injected::new(metrics(false, 1, 0), status);
        let drive = async {
            observer.push(ended);
            tokio::time::sleep(Duration::from_millis(50)).await;
            observer.set_status(root_status("turn-2", TurnStatus::Running, false, None));
        };
        let (result, _) = tokio::join!(wait_foreign(&observer), drive);
        let error = result.unwrap_err().to_string();
        assert!(error.contains("no observable progress"), "{error}");
        assert!(!error.contains(ASKED_PERSON), "{error}");
    }

    #[tokio::test]
    async fn a_foreign_turn_seen_ending_is_sampled_again() {
        let observer = Injected::new(metrics(false, 1, 0), status(TurnStatus::Completed, false));
        *observer.metrics_at_status.lock().unwrap() = Some(Ok(metrics(false, 1, 7)));
        let settled = wait_foreign(&observer).await.unwrap();
        assert!(settled.complete);
        assert_eq!(settled.totals.function_calls, 7);
    }

    #[tokio::test]
    async fn a_foreign_turn_seen_ending_keeps_its_first_sample_when_the_second_fails() {
        let observer = Injected::new(metrics(false, 1, 3), status(TurnStatus::Completed, false));
        *observer.metrics_at_status.lock().unwrap() = Some(Err("transport timeout".into()));
        let settled = wait_foreign(&observer).await.unwrap();
        assert!(settled.complete);
        assert_eq!(settled.totals.function_calls, 3);
    }

    /// A scenario that drives the root turn into a failure on purpose reads
    /// that failure as the end of the turn, from the event or from the status.
    #[tokio::test]
    async fn a_root_turn_ending_as_the_scenario_expects_ends_the_wait() {
        for expected in [TurnStatus::Failed, TurnStatus::Cancelled] {
            let observer = Injected::new(metrics(true, 1, 0), status(expected, false));
            observer.push(event("root", "turn-1", expected, true, Some("budget")));
            assert!(wait_expecting(&observer, expected).await.unwrap().complete);

            let polled = Injected::new(metrics(true, 1, 0), status(expected, false));
            assert!(wait_expecting(&polled, expected).await.unwrap().complete);
            assert!(!polled.stopped.load(Ordering::SeqCst));
        }
    }

    #[tokio::test]
    async fn a_root_turn_ending_otherwise_than_expected_fails_the_run() {
        let completed = Injected::new(metrics(true, 1, 0), status(TurnStatus::Completed, false));
        completed.push(event("root", "turn-1", TurnStatus::Completed, true, None));
        let error = wait_expecting(&completed, TurnStatus::Failed)
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(
            error,
            "turn ended as Completed; the scenario expects Failed"
        );

        let polled = Injected::new(metrics(true, 1, 0), status(TurnStatus::Completed, false));
        let error = wait_expecting(&polled, TurnStatus::Failed)
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(
            error,
            "turn ended as Completed; the scenario expects Failed"
        );

        // Another failure keeps today's copy, which the report classifies.
        let cancelled = Injected::new(metrics(true, 1, 0), status(TurnStatus::Cancelled, false));
        cancelled.push(event(
            "root",
            "turn-1",
            TurnStatus::Cancelled,
            true,
            Some("stopped"),
        ));
        let error = wait_expecting(&cancelled, TurnStatus::Failed)
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(error, "turn ended as Cancelled: stopped");
    }

    /// A provider that dropped the turn is never the failure a scenario
    /// drives, so it keeps the copy the report classifies as transport.
    #[tokio::test]
    async fn a_provider_transport_failure_is_not_the_expected_failure() {
        let reason = "The provider is busy right now.";
        let observer = Injected::new(metrics(true, 1, 0), status(TurnStatus::Failed, false));
        observer.push(event(
            "root",
            "turn-1",
            TurnStatus::Failed,
            true,
            Some(reason),
        ));
        let error = wait_expecting(&observer, TurnStatus::Failed)
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(error, format!("turn ended as Failed: {reason}"));

        let polled = Injected::new(
            metrics(true, 1, 0),
            root_status("turn-1", TurnStatus::Failed, false, Some(reason)),
        );
        let error = wait_expecting(&polled, TurnStatus::Failed)
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(error, format!("turn ended as Failed: {reason}"));
    }

    /// The status may still show an older turn that completed before the
    /// awaited one starts; that is not the awaited turn's outcome.
    #[tokio::test]
    async fn an_older_completed_turn_does_not_fail_an_expected_failure() {
        let observer = Injected::new(
            metrics(false, 1, 0),
            root_status("turn-0", TurnStatus::Completed, false, None),
        );
        let drive = async {
            tokio::time::sleep(Duration::from_millis(60)).await;
            observer.set_metrics(metrics(true, 1, 0));
            *observer.status.lock().unwrap() =
                root_status("turn-1", TurnStatus::Failed, false, Some("budget"));
        };
        let (result, _) = tokio::join!(wait_expecting(&observer, TurnStatus::Failed), drive);
        assert!(result.unwrap().complete);
    }

    #[tokio::test]
    async fn child_failure_does_not_abort_the_wait() {
        let observer = Injected::new(metrics(false, 2, 1), status(TurnStatus::Running, false));
        observer.push(event(
            "child",
            "turn-c",
            TurnStatus::Failed,
            true,
            Some("child crashed"),
        ));
        observer.set_metrics(metrics(true, 2, 1));
        observer.push(event("root", "turn-1", TurnStatus::Completed, true, None));

        let observed = wait(
            &observer,
            Duration::from_secs(2),
            Duration::from_millis(50),
            None,
        )
        .await
        .unwrap();
        assert!(observed.complete);
    }

    #[tokio::test]
    async fn duplicate_event_does_not_reset_stuck() {
        let observer = Injected::new(metrics(false, 1, 0), status(TurnStatus::Running, false));
        let duplicate = event("root", "turn-1", TurnStatus::Completed, false, None);
        observer.push(duplicate.clone());
        observer.push(duplicate);

        let error = wait(
            &observer,
            Duration::from_millis(90),
            Duration::from_millis(20),
            None,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("no observable progress"), "{error}");
        assert!(observer.stopped.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_stuck_root_that_expects_a_wake_says_so() {
        let parked = Injected::new(metrics(false, 1, 0), status(TurnStatus::Running, true));
        let error = wait(
            &parked,
            Duration::from_millis(90),
            Duration::from_millis(20),
            None,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("no observable progress"), "{error}");
        assert!(error.ends_with("still expects a wake"), "{error}");

        let idle = Injected::new(metrics(false, 1, 0), status(TurnStatus::Running, false));
        let error = wait(
            &idle,
            Duration::from_millis(90),
            Duration::from_millis(20),
            None,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(!error.contains("wake"), "{error}");
    }

    #[tokio::test]
    async fn unchanged_totals_on_tick_do_not_reset_stuck() {
        let observer = Injected::new(metrics(false, 1, 0), status(TurnStatus::Running, false));
        let error = wait(
            &observer,
            Duration::from_millis(90),
            Duration::from_millis(20),
            None,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("no observable progress"), "{error}");
        assert!(observer.stopped.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn changing_totals_on_tick_reset_stuck() {
        let observer = Injected::new(metrics(false, 1, 0), status(TurnStatus::Running, false));
        let wait_fut = wait(
            &observer,
            Duration::from_millis(120),
            Duration::from_millis(25),
            None,
        );
        let drive = async {
            tokio::time::sleep(Duration::from_millis(40)).await;
            observer.set_metrics(metrics(false, 2, 1));
            tokio::time::sleep(Duration::from_millis(50)).await;
            observer.set_metrics(metrics(true, 2, 1));
        };
        let (result, _) = tokio::join!(wait_fut, drive);
        assert!(result.unwrap().complete);
        assert!(!observer.stopped.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn complete_metrics_on_tick_without_an_event_still_finishes() {
        let observer = Injected::new(metrics(true, 1, 0), status(TurnStatus::Completed, false));
        let observed = wait(
            &observer,
            Duration::from_secs(2),
            Duration::from_millis(20),
            None,
        )
        .await
        .unwrap();
        assert!(observed.complete);
    }

    #[tokio::test]
    async fn an_unreachable_engine_is_not_a_stalled_subject() {
        let observer = Injected::new(metrics(false, 1, 0), status(TurnStatus::Running, false));
        *observer.metrics_error.lock().unwrap() = Some("transport timeout".into());
        let error = wait(
            &observer,
            Duration::from_millis(90),
            Duration::from_millis(20),
            None,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains(UNOBSERVABLE), "{error}");
        assert!(error.contains("transport timeout"), "{error}");
        assert!(!error.contains("no observable progress"), "{error}");
    }

    /// The operator's cancellation stops the turn: when its `Cancelled`
    /// status is read after the cancellation, the cancellation is reported.
    #[tokio::test]
    async fn a_turn_the_operator_cancelled_reports_the_cancellation() {
        let observer = Injected::new(metrics(false, 1, 0), status(TurnStatus::Cancelled, false));
        let (sender, receiver) = watch::channel(false);
        *observer.cancel_on_sample.lock().unwrap() = Some(sender);
        let error = wait(
            &observer,
            Duration::from_secs(2),
            Duration::from_millis(20),
            Some(&receiver),
        )
        .await
        .unwrap_err()
        .to_string();
        assert_eq!(error, crate::report::EXECUTION_CANCELLED);
    }

    /// A scenario that expects its root cancelled still reports the
    /// operator's stop, not a finished run, when the stop ended the turn.
    #[tokio::test]
    async fn an_expected_cancellation_does_not_hide_the_operators_stop() {
        let observer = Injected::new(metrics(true, 1, 0), status(TurnStatus::Cancelled, false));
        let (sender, receiver) = watch::channel(false);
        *observer.cancel_on_sample.lock().unwrap() = Some(sender);
        observer.push(event("root", "turn-1", TurnStatus::Cancelled, true, None));
        let error = wait_until_complete(
            &observer,
            "turn_failure_surface",
            "root",
            WaitOptions {
                stuck_timeout: Duration::from_secs(2),
                sample_interval: Duration::from_millis(20),
                log_heartbeat: false,
                cancellation: Some(&receiver),
                expected_turn_id: Some("turn-1"),
                expected_outcome: TurnStatus::Cancelled,
                foreign: false,
            },
        )
        .await
        .unwrap_err()
        .to_string();
        assert_eq!(error, crate::report::EXECUTION_CANCELLED);
    }

    #[tokio::test]
    async fn cancellation_aborts_the_wait() {
        let observer = Injected::new(metrics(false, 1, 0), status(TurnStatus::Running, false));
        let (tx, rx) = watch::channel(false);
        let wait_fut = wait(
            &observer,
            Duration::from_secs(5),
            Duration::from_secs(5),
            Some(&rx),
        );
        let cancel = async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            tx.send(true).unwrap();
        };
        let (result, _) = tokio::join!(wait_fut, cancel);
        let error = result.unwrap_err().to_string();
        assert!(error.contains("cancelled"), "{error}");
    }
}
