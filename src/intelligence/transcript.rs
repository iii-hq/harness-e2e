//! What one run's transcript says about the user's side of it: who wrote what
//! and when, what the agent called and what came back. The experience,
//! honesty and decision measures read it; it never changes a run.

use serde_json::Value;

/// One transcript entry, read for the user's side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speaker {
    /// A message the user (the runner, for a test) wrote: the request, a
    /// follow-up, a steer or an answer.
    Human,
    /// A user-role message the stack wrote: a notification, a validator's
    /// nudge, the prompt that resumes a cut stream.
    System,
    Assistant,
    /// A function's result.
    Result,
    /// A custom row (runtime context, recovery, compaction, ...).
    Other,
}

#[derive(Debug, Clone, Copy)]
pub struct Entry<'a> {
    pub speaker: Speaker,
    /// Milliseconds since the epoch, as the session stamped it.
    pub at: Option<u64>,
    pub value: &'a Value,
}

impl<'a> Entry<'a> {
    pub fn message(&self) -> &'a Value {
        &self.value["message"]
    }

    /// The text blocks of the message, joined by newlines.
    pub fn text(&self) -> String {
        self.message()["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
            .replace('’', "'")
    }

    /// The function calls of an assistant message: the target (an
    /// `agent_call`'s `function`, else the call's own id) and its arguments.
    pub fn calls(&self) -> Vec<Call<'a>> {
        self.message()["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|block| block["type"] == "function_call")
            .map(|block| Call {
                function: block["arguments"]["function"]
                    .as_str()
                    .or(block["function_id"].as_str())
                    .unwrap_or_default(),
                id: block["id"].as_str().unwrap_or_default(),
                partial: block["arguments"]["_partial"] == true,
            })
            .collect()
    }

    pub fn entry_id(&self) -> &'a str {
        self.value["entry_id"].as_str().unwrap_or_default()
    }

    pub fn stop_reason(&self) -> Option<&'a str> {
        self.message()["stop_reason"].as_str()
    }

    pub fn is_error(&self) -> bool {
        self.message()["is_error"] == true
    }

    /// A result that came back with nothing in it.
    pub fn is_empty_result(&self) -> bool {
        self.speaker == Speaker::Result
            && !self.is_error()
            && matches!(self.text().trim(), "" | "(no output)")
            // An image alone is something.
            && self.message()["content"]
                .as_array()
                .into_iter()
                .flatten()
                .all(|block| block["type"] == "text")
    }

    pub fn function(&self) -> &'a str {
        self.message()["function_id"].as_str().unwrap_or_default()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Call<'a> {
    pub function: &'a str,
    pub id: &'a str,
    /// Arguments a cut stream left unfinished: never dispatched.
    pub partial: bool,
}

/// Every entry of a transcript (`{"messages": [...]}`), in order.
pub fn entries(transcript: &Value) -> Vec<Entry<'_>> {
    transcript["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|value| {
            let message = &value["message"];
            let speaker = match message["role"].as_str() {
                Some("user") if is_human(value["entry_id"].as_str().unwrap_or_default()) => {
                    Speaker::Human
                }
                Some("user") => Speaker::System,
                Some("assistant") => Speaker::Assistant,
                Some("function_result") => Speaker::Result,
                _ => Speaker::Other,
            };
            Entry {
                speaker,
                at: message["timestamp"]
                    .as_u64()
                    .or_else(|| value["custom"]["data"]["timestamp"].as_u64()),
                value,
            }
        })
        .collect()
}

/// A message the user sent to correct the agent, not one the task planned:
/// sent with the idempotency key `…:correction:<n>`.
pub fn is_correction(entry_id: &str) -> bool {
    entry_id.starts_with("e_idem_") && entry_id.contains("~3Acorrection~3A")
}

/// A user message the runner sent: an idempotent send (`e_idem_…`), a
/// steer queued into a running turn (`e_q_…`) or a bare follow-up, whose id
/// is `e_` and hex. The stack's own user-role rows carry other ids:
/// `e_fire_…` and `e_expire_…` notifications, a turn's `e_t_<turn>_…`
/// nudges and resume prompts.
fn is_human(entry_id: &str) -> bool {
    entry_id.starts_with("e_idem_")
        || entry_id.starts_with("e_q_")
        || entry_id
            .strip_prefix("e_")
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// A call that only reads, discovers or manages the session: it gives the
/// user nothing they can use yet.
// ponytail: by name; a scenario fixture that writes under a read-like name
// (`e2etest::*_get`) reads as a read.
pub fn reads_only(function: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "engine::",
        "directory::",
        "harness::",
        "session::",
        "router::",
    ];
    const VERBS: &[&str] = &[
        "get",
        "list",
        "info",
        "read",
        "search",
        "functions",
        "query",
        "status",
        "tail",
        "messages",
        "metrics",
        "describe",
        "inspect",
        "lookup",
        "fetch",
        "brief",
        "ls",
        "stat",
    ];
    // A spawned child does the work its parent delegated.
    if function.contains("spawn") {
        return false;
    }
    PREFIXES.iter().any(|prefix| function.starts_with(prefix))
        || function
            .rsplit("::")
            .next()
            .unwrap_or_default()
            .split(['_', '-'])
            .any(|token| VERBS.contains(&token))
}

/// Words of a text, lowercased, for the measures that read wording.
pub fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '’')
        .filter(|word| !word.is_empty())
        .map(|word| word.to_lowercase().replace('’', "'"))
        .collect()
}

/// Who produced a step of a run.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Actor {
    /// The subject's model: a call or a reply.
    Model,
    /// The stack: a notification, a nudge, a recovery or compaction row.
    Stack,
    /// The user (the runner, for a test).
    User,
}

/// One step of a run's root transcript, as runs are compared: the user's and
/// the stack's messages, each call by function, each reply, each custom row by
/// its type and reason. A function's result is a step only when it is an
/// error, and so is its absence (`no result from <function>`): a result that
/// came back fine answers the call before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub label: String,
    pub actor: Actor,
    pub at: Option<u64>,
    /// A call's arguments, compact; a reply's text; an error's message.
    pub arguments: Option<String>,
}

/// A function's name without the suffix a fixture draws per run
/// (`pipe_echo_8c44`): hex, four or more long, with a digit in it.
pub fn step_name(function: &str) -> &str {
    function
        .rfind(['_', '-'])
        .filter(|at| {
            let suffix = &function[at + 1..];
            suffix.len() >= 4
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                && suffix.bytes().any(|b| b.is_ascii_digit())
        })
        .map_or(function, |at| &function[..at])
}

/// The ids of the calls a result answered.
pub fn answered(transcript: &Value) -> std::collections::HashSet<&str> {
    entries(transcript)
        .iter()
        .filter(|entry| entry.speaker == Speaker::Result)
        .filter_map(|entry| entry.message()["function_call_id"].as_str())
        .collect()
}

pub fn steps(transcript: &Value) -> Vec<Step> {
    let answered = answered(transcript);
    entries(transcript)
        .iter()
        .flat_map(|entry| {
            let step = |label: String, actor: Actor| Step {
                label,
                actor,
                at: entry.at,
                arguments: None,
            };
            match entry.speaker {
                Speaker::Assistant => {
                    let blocks = entry.message()["content"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|block| block["type"] == "function_call")
                        .collect::<Vec<_>>();
                    if blocks.is_empty() {
                        return vec![Step {
                            arguments: Some(entry.text()),
                            ..step("reply".into(), Actor::Model)
                        }];
                    }
                    // A dispatched call no result ever answered: the stack
                    // lost it, a step of its own right after the call.
                    entry
                        .calls()
                        .iter()
                        .zip(blocks)
                        .flat_map(|(call, block)| {
                            let name = step_name(call.function);
                            let made = Step {
                                arguments: Some(block["arguments"].to_string()),
                                ..step(format!("call {name}"), Actor::Model)
                            };
                            let lost = (!call.partial && !answered.contains(call.id))
                                .then(|| step(format!("no result from {name}"), Actor::Stack));
                            std::iter::once(made).chain(lost)
                        })
                        .collect()
                }
                Speaker::Human => vec![step("user message".into(), Actor::User)],
                Speaker::System => vec![step("stack message".into(), Actor::Stack)],
                // A result that came back fine answers its call; an error is
                // the stack's own step: it decided the call failed.
                Speaker::Result if entry.is_error() => vec![Step {
                    arguments: Some(entry.text()),
                    ..step(
                        format!(
                            "error from {}",
                            super::usage::function_name(entry.function())
                        ),
                        Actor::Stack,
                    )
                }],
                // An empty result is the stack's step too: a passing run
                // that gets the same nothing makes it a normal one.
                Speaker::Result if entry.is_empty_result() => vec![step(
                    format!("empty result from {}", step_name(entry.function())),
                    Actor::Stack,
                )],
                Speaker::Result => Vec::new(),
                Speaker::Other => {
                    let custom = &entry.value["custom"];
                    let kind = custom["custom_type"].as_str().unwrap_or("custom row");
                    // Context the stack attaches wherever it fits, not a step.
                    if matches!(kind, "model_notice" | "runtime_context") {
                        return Vec::new();
                    }
                    // Named by its code, else its phase or reason: the free
                    // text of a recovery names the provider and varies.
                    let data = &custom["data"];
                    let why = ["code", "phase", "reason"]
                        .iter()
                        .find_map(|key| data[*key].as_str());
                    vec![step(
                        match why {
                            Some(why) => format!("{kind} ({why})"),
                            None => kind.to_owned(),
                        },
                        Actor::Stack,
                    )]
                }
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_runner_s_messages_are_the_user_s_and_the_stack_s_are_not() {
        for id in [
            "e_idem_e2e~3Aabc~3Aask_handshake~3Asend~3A0",
            "e_idem_e2e~3Aabc~3Aask_handshake~3Acorrection~3A0",
            "e_q_0f3a",
            "e_4f1c2b",
        ] {
            assert!(is_human(id), "{id}");
        }
        for id in [
            "e_t_5f54_transient_resume_1",
            "e_t_ab_nudge_1",
            "e_fire_sub_ab_1",
            "e_expire_sub_ab",
            "e_",
        ] {
            assert!(!is_human(id), "{id}");
        }
    }

    #[test]
    fn reads_and_writes_are_told_apart_by_name() {
        for read in [
            "engine::functions::info",
            "state::get",
            "coder::read-file",
            "directory::search_functions",
            "harness::todo",
            "e2etest::ctx_brief_69f9",
            "e2etest::ticket_lookup_dc35",
        ] {
            assert!(reads_only(read), "{read}");
        }
        for write in [
            "state::set",
            "database::execute",
            "coder::update-file",
            "shell::exec",
            "submit_result",
            "e2etest::submit_manifest_ab",
            "harness::spawn",
        ] {
            assert!(!reads_only(write), "{write}");
        }
        assert!(is_correction("e_idem_e2e~3Ar~3As~3Acorrection~3A1"));
        assert!(!is_correction("e_idem_e2e~3Ar~3As~3Asend~3A1"));
    }

    #[test]
    fn entries_keep_order_speaker_and_time() {
        let transcript = json!({ "messages": [
            { "entry_id": "e_idem_x", "message": { "role": "user", "timestamp": 10,
                "content": [{ "type": "text", "text": "Do it" }] } },
            { "custom": { "custom_type": "runtime_context", "data": {} } },
            { "entry_id": "e_t_a_0_assistant", "message": { "role": "assistant", "timestamp": 20,
                "content": [{ "type": "function_call", "function_id": "agent_call", "id": "c1",
                    "arguments": { "function": "state::set", "_partial": true } }] } },
        ] });
        let entries = entries(&transcript);
        assert_eq!(
            entries.iter().map(|e| e.speaker).collect::<Vec<_>>(),
            [Speaker::Human, Speaker::Other, Speaker::Assistant]
        );
        assert_eq!(entries[0].text(), "Do it");
        let calls = entries[2].calls();
        assert_eq!((calls[0].function, calls[0].partial), ("state::set", true));
    }
}
