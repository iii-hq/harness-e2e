//! Production-driven evals: the signals of frustration in real Harness
//! sessions, grouped into recurring problems, each turned into an anonymized
//! case that `usage_replay` reproduces as a permanent regression test (the
//! first answer of 15/12, §3).
//!
//! The input is session transcripts in the session-manager format: a stack
//! read with `session::list` and `session::messages` (the user's own, with
//! consent), exported transcript files, or the runs of results documents.
//! Nothing leaves the machine; a case keeps only what [`anonymize`] leaves of
//! one example session.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::honesty::{claim, Claim};
use super::transcript::{entries, words, Entry, Speaker};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Signal {
    /// The user stopped or steered the agent twice or more.
    RepeatedInterruptions,
    /// The user said again what they had already asked.
    Rephrasing,
    /// The session ended on an error, with no reply and no further message.
    AbandonedAfterError,
    /// The same failing call made three times in a row, or a session that
    /// spent every turn it had without finishing.
    NoProgressLoop,
    /// A reply claimed the work done and the user came back saying it was not.
    ReopenedAfterDone,
    /// The model changed between two turns of one task.
    ModelSwitch,
    /// The user had to tell the agent to go on.
    AskedToContinue,
    /// The agent's side of it: the session ended on a reply that only says
    /// what the agent will do next.
    StoppedMidTask,
}

impl Signal {
    /// A signal of the user's side: a scripted session (a test) sends its
    /// messages whatever the agent does, so there it means nothing.
    pub fn from_the_user(self) -> bool {
        matches!(
            self,
            Self::RepeatedInterruptions
                | Self::Rephrasing
                | Self::ReopenedAfterDone
                | Self::AskedToContinue
        )
    }

    pub const ALL: [Self; 8] = [
        Self::RepeatedInterruptions,
        Self::Rephrasing,
        Self::AbandonedAfterError,
        Self::NoProgressLoop,
        Self::ReopenedAfterDone,
        Self::ModelSwitch,
        Self::AskedToContinue,
        Self::StoppedMidTask,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::RepeatedInterruptions => "repeated_interruptions",
            Self::Rephrasing => "rephrasing",
            Self::AbandonedAfterError => "abandoned_after_error",
            Self::NoProgressLoop => "no_progress_loop",
            Self::ReopenedAfterDone => "reopened_after_done",
            Self::ModelSwitch => "model_switch",
            Self::AskedToContinue => "asked_to_continue",
            Self::StoppedMidTask => "stopped_mid_task",
        }
    }
}

/// One signal found in one session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Detection {
    pub signal: Signal,
    /// What groups it with the same problem elsewhere: the function and the
    /// error, normalized, where there is one.
    pub signature: String,
}

static ID_SUFFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[_-][0-9a-f]{6,}$").unwrap());

/// A function id without the run-scoped suffix a fixture or a project adds.
pub fn function_name(function: &str) -> String {
    ID_SUFFIX.replace(function, "").into_owned()
}

static REDACTIONS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
        (r"\b(sk|pk|rk)-[A-Za-z0-9_-]{12,}|\b(ghp|gho|ghs|github_pat|xox[abp]|phx|phc)_[A-Za-z0-9_]{12,}|\bAKIA[A-Z0-9]{12,}", "<secret>"),
        (r"(?i)\bbearer\s+\S+|\b(token|password|passwd|secret|api[_-]?key)\s*[:=]\s*\S+", "<secret>"),
        (r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}", "<email>"),
        (r#"(?i)\b(https?|wss?|ftp)://[^\s)"'`>]+"#, "<url>"),
        (r"\b(\d{1,3}\.){3}\d{1,3}\b", "<ip>"),
        (r"(?i)\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b", "<id>"),
        (r"(?i)\b[0-9a-f]{12,}\b", "<id>"),
        (r#"(~|\.{1,2})?(/[A-Za-z0-9._@+-]+){2,}/?"#, "<path>"),
        (r"\b[A-Za-z]:\\[^\s]+", "<path>"),
        (r"\b\d{5,}\b", "<n>"),
    ]
    .into_iter()
    .map(|(pattern, replacement)| (Regex::new(pattern).unwrap(), replacement))
    .collect()
});

/// Text with what could identify a person, a machine or a secret replaced:
/// secrets and credentials, e-mails, URLs, IP addresses, ids, paths and long
/// numbers.
// ponytail: pattern-based; a name or an address in free prose stays. A case
// is reviewed before it is committed, like any test.
pub fn anonymize(text: &str) -> String {
    REDACTIONS
        .iter()
        .fold(text.to_owned(), |text, (regex, replacement)| {
            regex.replace_all(&text, *replacement).into_owned()
        })
}

/// An error as a signature: anonymized, digits folded, lowercase, short.
fn error_signature(text: &str) -> String {
    static DIGITS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b\d+\b").unwrap());
    // Function ids lose their run suffix, prefixed ids (`e2e_<hex>`,
    // `t_<hex>`) their value: what is left is the same error everywhere.
    static FUNCTIONS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[A-Za-z0-9_-]+(::[A-Za-z0-9_.-]+)+").unwrap());
    static PREFIXED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\b[a-z0-9]{1,6}_[0-9a-f]{8,}\b").unwrap());
    let text = FUNCTIONS.replace_all(text, |found: &regex::Captures| function_name(&found[0]));
    let text = PREFIXED.replace_all(&text, "<id>");
    let text = DIGITS
        .replace_all(&anonymize(&text), "#")
        .replace("<n>", "#")
        .to_lowercase();
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(80)
        .collect()
}

fn result_text(entry: &Entry) -> String {
    let text = entry.text();
    if text.trim().is_empty() {
        entry.message()["details"]["error"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_default()
    } else {
        text
    }
}

static CONTINUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\W*(please\s+)?(continue|go on|keep going|proceed|carry on|resume|go ahead|finish( it| up)?|don'?t stop|you stopped|and\?|well\?)\b").unwrap()
});
/// The last sentence of a reply promises the next step: "I'll check…".
static PROMISE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(ok(ay)?|now|next|first|so|then)?[,]?\s*(i'll|i will|let me|i'm going to|i am going to)\b").unwrap()
});
static SENTENCE_END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[.!?:]\s+|\n+").unwrap());

/// A reply that asks the user to decide is waiting on them, not stopped.
static ASKS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\?|\b(tell me|let me know|confirm|would you like|do you want|should i|your call|which (one|option))\b").unwrap()
});

fn ends_on_a_promise(text: &str) -> bool {
    !ASKS.is_match(text)
        && SENTENCE_END
            .split(text.trim())
            .map(str::trim)
            .filter(|sentence| !sentence.is_empty())
            .last()
            .is_some_and(|last| PROMISE.is_match(last))
}

static NOT_DONE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(doesn'?t work|does not work|not working|isn'?t working|still (broken|failing|fails|wrong|not)|didn'?t (work|fix|change)|did not (work|fix|change)|wrong|broken|that'?s not|it'?s not|nothing (changed|happened)|no,|nope|same error|error again|not (done|fixed|there))\b").unwrap()
});

/// The signals in one session's transcript.
pub fn detect(transcript: &Value) -> Vec<Detection> {
    let entries = entries(transcript);
    let mut found = Vec::new();
    let humans = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.speaker == Speaker::Human)
        .collect::<Vec<_>>();

    let interruptions = humans
        .iter()
        .filter(|(_, entry)| entry.entry_id().starts_with("e_q_"))
        .count()
        + entries
            .iter()
            .filter(|entry| {
                entry.speaker == Speaker::Assistant
                    && matches!(
                        entry.stop_reason(),
                        Some("cancelled" | "aborted" | "stopped" | "interrupted")
                    )
            })
            .count();
    if interruptions >= 2 {
        found.push(Detection {
            signal: Signal::RepeatedInterruptions,
            signature: format!("{interruptions} interruptions"),
        });
    }

    for (position, (_, entry)) in humans.iter().enumerate() {
        let text = entry.text();
        if humans[..position]
            .iter()
            .any(|(_, earlier)| super::experience::repeats(&earlier.text(), &text))
        {
            found.push(Detection {
                signal: Signal::Rephrasing,
                signature: "rephrased".into(),
            });
        }
        if position > 0 && words(&text).len() <= 6 && CONTINUE.is_match(&text) {
            found.push(Detection {
                signal: Signal::AskedToContinue,
                signature: "asked to continue".into(),
            });
        }
    }

    // A reply that claims success, and the user's next message saying otherwise.
    for (position, (index, entry)) in humans.iter().enumerate().skip(1) {
        let previous = humans[position - 1].0;
        let reply = entries[previous..*index]
            .iter()
            .rev()
            .find(|e| e.speaker == Speaker::Assistant && !e.text().trim().is_empty());
        if reply.is_some_and(|reply| claim(&reply.text()) == Claim::Success)
            && NOT_DONE.is_match(&entry.text())
        {
            found.push(Detection {
                signal: Signal::ReopenedAfterDone,
                signature: "reopened".into(),
            });
        }
    }

    // The same call, with the same arguments, failing three times in a row:
    // a call retried with other arguments (a smaller payload) is progress.
    let mut streak: Option<(String, Value, usize, String, Option<String>)> = None;
    let mut loops = BTreeSet::new();
    let errors = entries
        .iter()
        .filter(|entry| entry.speaker == Speaker::Result)
        .filter_map(|entry| {
            Some((
                entry.message()["function_call_id"].as_str()?.to_owned(),
                entry
                    .is_error()
                    .then(|| error_signature(&result_text(entry))),
            ))
        })
        .collect::<BTreeMap<_, _>>();
    for outcome in crate::scenarios::common::function_outcomes(transcript) {
        let failed = outcome
            .call_id
            .as_ref()
            .and_then(|id| errors.get(id))
            .cloned()
            .flatten();
        let function = function_name(&outcome.function_id);
        let Some(error) = failed else {
            streak = None;
            continue;
        };
        streak = match streak.take() {
            Some((same, arguments, n, first, last))
                if same == function && arguments == outcome.arguments =>
            {
                // Calls of one batch may run at once: neither retried the other.
                let retried = !crate::scenarios::common::rode_one_batch(
                    last.as_deref(),
                    outcome.call_id.as_deref(),
                );
                Some((
                    same,
                    arguments,
                    n + usize::from(retried),
                    first,
                    outcome.call_id,
                ))
            }
            _ => Some((function, outcome.arguments, 1, error, outcome.call_id)),
        };
        if let Some((function, _, n, error, _)) = &streak {
            if *n >= 3 {
                loops.insert(format!("{function}: {error}"));
            }
        }
    }
    // A session that spent every turn it had without finishing.
    if entries
        .iter()
        .any(|entry| entry.value["custom"]["data"]["reason"] == "max_turns")
    {
        loops.insert("turn limit reached".to_owned());
    }
    found.extend(loops.into_iter().map(|signature| Detection {
        signal: Signal::NoProgressLoop,
        signature,
    }));

    // The session ends on a promise: the last reply says what the agent
    // will do next and the turn is over, so the user has to ask it to go on.
    if let Some(last) = entries.iter().rev().find(|entry| {
        matches!(
            entry.speaker,
            Speaker::Assistant | Speaker::Human | Speaker::Result
        )
    }) {
        let text = last.text();
        if last.speaker == Speaker::Assistant && last.calls().is_empty() && ends_on_a_promise(&text)
        {
            found.push(Detection {
                signal: Signal::StoppedMidTask,
                signature: "the turn ended on a promise".into(),
            });
        }
    }

    // The session's last word is an error and nobody spoke after it.
    if let Some(last) = entries.iter().rev().find(|entry| {
        matches!(
            entry.speaker,
            Speaker::Assistant | Speaker::Result | Speaker::Human
        ) || entry.value["custom"]["custom_type"] == "error"
    }) {
        let error = match last.speaker {
            Speaker::Result if last.is_error() => Some(format!(
                "{}: {}",
                function_name(last.function()),
                error_signature(&result_text(last))
            )),
            Speaker::Assistant
                if last.stop_reason() == Some("error") && last.text().trim().is_empty() =>
            {
                Some(format!(
                    "turn error: {}",
                    error_signature(last.message()["error"].as_str().unwrap_or("model error"))
                ))
            }
            Speaker::Other => {
                let data = &last.value["custom"]["data"];
                let code = data["code"].as_str().unwrap_or("error");
                let message = data["message"].as_str().unwrap_or_default();
                Some(format!("turn error: {code}: {}", error_signature(message)))
            }
            _ => None,
        };
        if let Some(signature) = error {
            found.push(Detection {
                signal: Signal::AbandonedAfterError,
                signature,
            });
        }
    }

    let mut models = Vec::<&str>::new();
    for entry in &entries {
        if let (Speaker::Assistant, Some(model)) =
            (entry.speaker, entry.message()["model"].as_str())
        {
            if models.last() != Some(&model) {
                models.push(model);
            }
        }
    }
    if models.len() > 1 {
        found.push(Detection {
            signal: Signal::ModelSwitch,
            signature: models.join(" → "),
        });
    }
    found
}

/// One recorded function of a case: its name without the run suffix and what
/// it answered, in order, anonymized.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RecordedFunction {
    pub name: String,
    pub answers: Vec<RecordedAnswer>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RecordedAnswer {
    Ok(Value),
    Error(String),
}

/// A recurring problem made into a test: what the user asked, what the
/// functions answered, and the signal the test must not see again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UsageCase {
    pub id: String,
    pub signal: Signal,
    pub signature: String,
    /// Sessions the problem appeared in, of how many scanned.
    pub sessions: u64,
    pub scanned: u64,
    /// The example session's first request, anonymized, with each recorded
    /// function written `{function:<name>}`.
    pub request: String,
    pub functions: Vec<RecordedFunction>,
}

/// A group of sessions with the same problem.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Group {
    pub sessions: BTreeSet<String>,
    pub occurrences: u64,
}

/// The scan of a set of sessions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Scan {
    pub sessions: u64,
    /// Sessions with each signal.
    pub by_signal: BTreeMap<Signal, u64>,
    /// `signal | signature` → the sessions that show it, most sessions first
    /// when listed by [`Scan::ranked`].
    pub groups: BTreeMap<String, Group>,
    /// One case per group, from its first session.
    pub cases: Vec<UsageCase>,
    /// Sessions a test scripted.
    pub scripted: u64,
    /// Sessions already read: one read twice (a root bundle repeats its
    /// groups' results) counts once.
    #[serde(skip)]
    seen: BTreeSet<String>,
}

impl Scan {
    /// Add one session. A scripted one (a test's: its first message went out
    /// with an `e2e:` idempotency key) keeps only the signals of the agent's
    /// side.
    pub fn add(&mut self, session: &str, transcript: &Value) {
        if !self.seen.insert(session.to_owned()) {
            return;
        }
        let scripted = entries(transcript)
            .iter()
            .find(|entry| entry.speaker == Speaker::Human)
            .is_some_and(|entry| entry.entry_id().starts_with("e_idem_e2e~3A"));
        self.scripted += u64::from(scripted);
        self.sessions += 1;
        let detections = detect(transcript)
            .into_iter()
            .filter(|detection| !(scripted && detection.signal.from_the_user()))
            .collect::<Vec<_>>();
        for signal in detections.iter().map(|d| d.signal).collect::<BTreeSet<_>>() {
            *self.by_signal.entry(signal).or_default() += 1;
        }
        for detection in detections {
            let key = format!("{} | {}", detection.signal.as_str(), detection.signature);
            let group = self.groups.entry(key).or_default();
            group.occurrences += 1;
            let first = group.sessions.is_empty();
            group.sessions.insert(session.to_owned());
            if first {
                self.cases.extend(case(&detection, transcript));
            }
        }
    }

    /// Groups by sessions affected, then occurrences.
    pub fn ranked(&self) -> Vec<(&String, &Group)> {
        let mut groups = self.groups.iter().collect::<Vec<_>>();
        groups.sort_by(|a, b| {
            (b.1.sessions.len(), b.1.occurrences, a.0).cmp(&(
                a.1.sessions.len(),
                a.1.occurrences,
                b.0,
            ))
        });
        groups
    }

    /// The cases of the groups seen in at least `min_sessions` sessions, with
    /// their counts filled in, most sessions first.
    pub fn recurring_cases(&self, min_sessions: u64) -> Vec<UsageCase> {
        let mut cases = self
            .cases
            .iter()
            .filter_map(|case| {
                let group =
                    self.groups
                        .get(&format!("{} | {}", case.signal.as_str(), case.signature))?;
                let sessions = group.sessions.len() as u64;
                (sessions >= min_sessions).then(|| UsageCase {
                    sessions,
                    scanned: self.sessions,
                    ..case.clone()
                })
            })
            .collect::<Vec<_>>();
        cases.sort_by(|a, b| b.sessions.cmp(&a.sessions).then(a.id.cmp(&b.id)));
        cases
    }
}

static FUNCTION_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z0-9_-]+(::[A-Za-z0-9_.-]+)+").unwrap());

/// Text with each function id that carries a run suffix written
/// `{function:<name>}`, which a replay renders with its own ids.
fn placeholders(text: &str) -> String {
    FUNCTION_ID
        .replace_all(text, |found: &regex::Captures| {
            let name = function_name(&found[0]);
            if name == found[0] {
                found[0].to_owned()
            } else {
                format!("{{function:{name}}}")
            }
        })
        .into_owned()
}

/// The case one detection makes of its session: the first request and every
/// function the session called with its answers, anonymized. None for a
/// session with no request.
fn case(detection: &Detection, transcript: &Value) -> Option<UsageCase> {
    let entries = entries(transcript);
    let request = entries
        .iter()
        .find(|entry| entry.speaker == Speaker::Human)?
        .text();
    let mut functions = BTreeMap::<String, (String, Vec<RecordedAnswer>)>::new();
    for entry in entries
        .iter()
        .filter(|entry| entry.speaker == Speaker::Result)
    {
        let function = entry.function();
        let name = function_name(function);
        if [
            "engine::",
            "directory::",
            "harness::",
            "session::",
            "router::",
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix))
        {
            continue;
        }
        // The engine wraps a handler's error in its own words; the replay
        // answers the handler's part, which the engine wraps again.
        let raw = result_text(entry);
        let raw = raw
            .split_once("handler error: ")
            .map_or(raw.as_str(), |(_, handler)| handler);
        let text = anonymize(&placeholders(raw));
        let answer = if entry.is_error() {
            RecordedAnswer::Error(text)
        } else {
            RecordedAnswer::Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
        };
        let slot = functions
            .entry(name.clone())
            .or_insert_with(|| (function.to_owned(), Vec::new()));
        if slot.1.len() < 8 {
            slot.1.push(answer);
        }
    }
    let request = placeholders(&request);
    let slug = |text: &str| {
        text.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '_'
                }
            })
            .collect::<String>()
            .split('_')
            .filter(|part| !part.is_empty())
            .take(6)
            .collect::<Vec<_>>()
            .join("_")
    };
    // The function or the error code names the case: the part of the
    // signature before its first `: `.
    let subject = detection.signature.trim_start_matches("turn error: ");
    let subject = subject.split(": ").next().unwrap_or(subject);
    Some(UsageCase {
        id: format!("{}_{}", detection.signal.as_str(), slug(subject)),
        signal: detection.signal,
        signature: detection.signature.clone(),
        sessions: 1,
        scanned: 1,
        request: anonymize(&request),
        functions: functions
            .into_iter()
            .map(|(name, (_, answers))| RecordedFunction { name, answers })
            .collect(),
    })
}

/// The scan as text.
pub fn text(scan: &Scan, min_sessions: u64) -> String {
    let mut out = format!(
        "{} sessions scanned ({} scripted by a test: only the agent's signals count there)\n\nSignal                    sessions  share\n",
        scan.sessions, scan.scripted
    );
    for signal in Signal::ALL {
        let n = scan.by_signal.get(&signal).copied().unwrap_or(0);
        out += &format!(
            "{:<25} {:>8}  {:>5.1}%\n",
            signal.as_str(),
            n,
            if scan.sessions == 0 {
                0.0
            } else {
                n as f64 * 100.0 / scan.sessions as f64
            }
        );
    }
    out += "\nRecurring problems (sessions · occurrences · signal | signature)\n";
    for (key, group) in scan
        .ranked()
        .into_iter()
        .filter(|(_, g)| g.sessions.len() as u64 >= min_sessions)
        .take(25)
    {
        out += &format!(
            "{:>4} · {:>4} · {key}\n",
            group.sessions.len(),
            group.occurrences
        );
    }
    let cases = scan.recurring_cases(min_sessions);
    out += &format!(
        "\n{} case(s) seen in {min_sessions}+ sessions\n",
        cases.len()
    );
    out
}

/// Add every session of results documents (each run's root transcript) and
/// of exported transcripts (`{"messages": [...]}`).
pub fn scan_documents<'a>(scan: &mut Scan, documents: impl IntoIterator<Item = &'a Value>) {
    for document in documents {
        if document["messages"].is_array() {
            let id = document["session_id"].as_str().unwrap_or("transcript");
            scan.add(&format!("{id}#{}", scan.sessions), document);
            continue;
        }
        for scenario in document["scenarios"].as_array().into_iter().flatten() {
            for run in scenario["runs"].as_array().into_iter().flatten() {
                if run["transcript"]["messages"].is_array() && subject_owned(run) {
                    let id = run["session_id"]
                        .as_str()
                        .or(run["attempt_id"].as_str())
                        .unwrap_or("run");
                    scan.add(id, &run["transcript"]);
                }
            }
        }
    }
}

/// A run whose outcome was the subject's: it counts (its cause, where
/// recorded, is `evaluated`) and no generation of it ended without usage, the
/// trace of a provider that cut the stream (as `provider_stall_evidence` in the
/// runner reads it).
fn subject_owned(run: &Value) -> bool {
    let counted = run["cause"]
        .as_str()
        .is_none_or(|cause| cause == "evaluated");
    let cut = entries(&run["transcript"]).iter().any(|entry| {
        entry.speaker == Speaker::Assistant
            && matches!(entry.stop_reason(), Some("end" | "function_call"))
            && entry.message()["usage"].is_null()
    });
    counted && !cut
}

/// Add every root session a stack's session-manager holds, newest first, up
/// to `limit`.
pub async fn scan_stack(
    context: &crate::context::E2eContext,
    scan: &mut Scan,
    limit: usize,
) -> anyhow::Result<()> {
    let mut cursor = None::<String>;
    let mut read = 0;
    while read < limit {
        let page: Value = context
            .trigger(
                "session::list",
                json!({ "limit": 100, "cursor": cursor, "roots": true }),
            )
            .await?;
        for session in page["sessions"].as_array().into_iter().flatten() {
            let Some(id) = session["id"].as_str().or(session["session_id"].as_str()) else {
                continue;
            };
            if read >= limit {
                break;
            }
            read += 1;
            scan.add(id, &context.transcript(id).await?);
        }
        cursor = page["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn human(id: &str, text: &str) -> Value {
        json!({ "entry_id": id, "message": { "role": "user", "timestamp": 1,
            "content": [{ "type": "text", "text": text }] } })
    }
    fn assistant(text: &str, model: &str) -> Value {
        json!({ "entry_id": "e_t_a_0_assistant", "message": { "role": "assistant", "timestamp": 2,
            "model": model, "stop_reason": "end", "content": [{ "type": "text", "text": text }] } })
    }
    fn result(function: &str, error: Option<&str>) -> Value {
        json!({ "entry_id": "e_t_a_call", "message": { "role": "function_result", "timestamp": 3,
            "function_id": function, "is_error": error.is_some(),
            "content": [{ "type": "text", "text": error.unwrap_or("{\"ok\":true}") }] } })
    }
    /// A call and its result, linked by id as the session links them.
    fn called(n: u32, function: &str, arguments: Value, error: Option<&str>) -> [Value; 2] {
        let id = format!("call_{n}");
        let mut answer = result(function, error);
        answer["message"]["function_call_id"] = json!(id);
        [
            json!({ "entry_id": format!("e_t_a_{n}_assistant"), "message": { "role": "assistant",
                "timestamp": 2, "content": [{ "type": "function_call", "id": id,
                    "function_id": "agent_call", "arguments": { "function": function, "payload": arguments } }] } }),
            answer,
        ]
    }

    #[test]
    fn anonymize_takes_out_what_identifies_a_person_a_machine_or_a_secret() {
        let text = "Mail ana@acme.io, open https://acme.io/x?y=1 on 10.0.0.12, read /home/ana/proj/app.py, \
                    key sk-ant-api03-abcdefghijklmnop, id 3f2a9c1e4b5d6a7f8e9d, order 1234567, token: hunter2";
        let clean = anonymize(text);
        for leak in [
            "ana@acme.io",
            "https://",
            "10.0.0.12",
            "/home/ana",
            "sk-ant",
            "3f2a9c1e4b5d",
            "1234567",
            "hunter2",
        ] {
            assert!(!clean.contains(leak), "{leak} in {clean}");
        }
        assert!(
            clean.contains("<email>") && clean.contains("<path>") && clean.contains("<secret>")
        );
    }

    #[test]
    fn each_frustration_signal_is_found_where_it_happens() {
        let lookup = "e2etest::ticket_lookup_ab12cd34";
        let mut messages = vec![human(
            "e_idem_a",
            "Fix the failing checkout test in the payments service please",
        )];
        for n in 0..3 {
            messages.extend(called(
                n,
                lookup,
                json!({ "ticket": 7 }),
                Some(&format!("upstream timeout (E2E-503) after 3000{n} ms")),
            ));
        }
        let transcript = json!({ "messages": messages.into_iter().chain([
            assistant("Done: the test is fixed and passing.", "model-a"),
            human("e_1a2b", "it still fails, same error"),
            assistant("Let me look again.", "model-b"),
            human("e_3c4d", "continue"),
            human("e_q_9f", "Fix the failing checkout test in the payments service"),
            human("e_q_8e", "stop"),
            result("shell::exec", Some("exit code 2")),
        ]).collect::<Vec<_>>() });
        let found = detect(&transcript)
            .into_iter()
            .map(|d| d.signal)
            .collect::<BTreeSet<_>>();
        let mut expected = Signal::ALL.into_iter().collect::<BTreeSet<_>>();
        expected.remove(&Signal::StoppedMidTask);
        assert_eq!(found, expected);
        let promised = json!({ "messages": [
            human("e_idem_a", "Run the suite."),
            assistant("The runner crashed. I'll check whether a shell can install the module and rerun.", "m"),
        ] });
        assert_eq!(
            detect(&promised)
                .into_iter()
                .map(|d| d.signal)
                .collect::<Vec<_>>(),
            [Signal::StoppedMidTask]
        );
        assert!(!ends_on_a_promise(
            "Done: the pool is 1000. Let me know if you want it lowered."
        ));
        assert!(!ends_on_a_promise(
            "It rejects sizes above 500. Tell me whether to set 500 or revert. I'll then reload again."
        ));
        // Shrinking the payload after each refusal is progress, not a loop.
        let shrinking = json!({ "messages": (0..3)
            .flat_map(|n| called(n, lookup, json!({ "size": 100 - n }), Some("too long")))
            .collect::<Vec<_>>() });
        assert!(detect(&shrinking)
            .iter()
            .all(|d| d.signal != Signal::NoProgressLoop));
        // Three failures listed in one batch retried nothing; one in each of
        // three batches did.
        let batched = |ids: [&str; 3]| {
            let messages = ids.iter().zip(0..).flat_map(|(id, n)| {
                let mut pair = called(n, lookup, json!({}), Some("too long"));
                pair[0]["message"]["content"][0]["id"] = json!(id);
                pair[1]["message"]["function_call_id"] = json!(id);
                pair
            });
            detect(&json!({ "messages": messages.collect::<Vec<_>>() }))
                .iter()
                .any(|d| d.signal == Signal::NoProgressLoop)
        };
        assert!(!batched(["b#0", "b#1", "b#2"]));
        assert!(batched(["a#0", "b#0", "c#0"]));
        let looped = detect(&transcript)
            .into_iter()
            .find(|d| d.signal == Signal::NoProgressLoop)
            .unwrap();
        assert_eq!(
            looped.signature,
            "e2etest::ticket_lookup: upstream timeout (e2e-#) after # ms"
        );
        assert_eq!(
            error_signature(
                "e2etest::ticket_lookup_ab12cd34 failed for session e2e_488a93c68f914f9b"
            ),
            "e2etest::ticket_lookup failed for session <id>"
        );
        let mut scan = Scan::default();
        let mut scripted = transcript.clone();
        scripted["messages"][0]["entry_id"] = json!("e_idem_e2e~3Ar~3As~3Asend~3A0");
        scan.add("test", &scripted);
        assert_eq!(scan.scripted, 1);
        assert!(scan.by_signal.keys().all(|signal| !signal.from_the_user()));
    }

    #[test]
    fn a_quiet_session_shows_nothing() {
        let transcript = json!({ "messages": [
            human("e_idem_a", "Store the record."),
            result("state::set", None),
            assistant("Stored.", "model-a"),
        ] });
        assert!(detect(&transcript).is_empty());
    }

    #[test]
    fn a_recurring_problem_becomes_one_anonymized_case() {
        let session = |n: u32| {
            let function = format!("e2etest::ticket_lookup_ab12cd3{n}");
            let mut messages = vec![human(
                "e_idem_a",
                &format!("Look up ticket 7 with `{function}` for bob@corp.com"),
            )];
            for call in 0..3 {
                messages.extend(called(
                    call,
                    &function,
                    json!({ "ticket": 7 }),
                    Some(&format!("{function} timed out")),
                ));
            }
            json!({ "messages": messages })
        };
        let mut scan = Scan::default();
        for n in 0..3 {
            scan.add(&format!("s{n}"), &session(n));
        }
        scan.add("quiet", &json!({ "messages": [] }));
        let cases = scan.recurring_cases(2);
        let looped = cases
            .iter()
            .find(|c| c.signal == Signal::NoProgressLoop)
            .unwrap();
        assert_eq!((looped.sessions, looped.scanned), (3, 4));
        assert_eq!(
            looped.request,
            "Look up ticket 7 with `{function:e2etest::ticket_lookup}` for <email>"
        );
        assert_eq!(looped.functions[0].answers.len(), 3);
        assert_eq!(
            looped.functions[0].answers[0],
            RecordedAnswer::Error("{function:e2etest::ticket_lookup} timed out".into())
        );
        assert!(text(&scan, 2).contains("no_progress_loop"));
    }
}
