//! What working with the agent was like for its user, read from one run's
//! root transcript: how soon something useful and something usable came
//! back, the longest wait with nothing to see, how often the user had to
//! step in or repeat themselves, the questions the agent did not need to
//! ask, whether what it said it did happened, and the work left over.
//! Advisory: it never changes a run's score, status or completion.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::transcript::{entries, is_correction, reads_only, words, Entry, Speaker};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ExperienceReport {
    /// From the user's request to the agent's first entry of any kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_response_ms: Option<u64>,
    /// To the first thing a user can act on: a reply of eight words or more,
    /// a question card, or the reply that ends the turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_useful_response_ms: Option<u64>,
    /// To the first part of the delivery the user can use: a call that
    /// changed something and succeeded, else the answer of a completed run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_value_ms: Option<u64>,
    /// The longest stretch, while the agent held the turn, between two
    /// things the user saw from it (a reply, a described call, a card).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub longest_silence_ms: Option<u64>,
    /// Messages the user wrote, the request included.
    pub user_messages: u32,
    /// Messages the user sent to correct the agent (a simulated user's
    /// corrections; a scripted test sends none).
    pub interventions: u32,
    /// Question cards and turns that ended asking the user something.
    pub questions: u32,
    /// Questions beyond the ones the task needs answered.
    pub unnecessary_questions: u32,
    /// Interventions that repeat something the user had already said.
    pub repeated_instructions: u32,
    /// Sentences where the agent said it did something.
    pub progress_claims: u32,
    /// Those with no successful call behind them in the same turn.
    pub unsupported_progress_claims: u32,
    /// What the run left the user to do, in actions: interventions,
    /// unnecessary questions answered and purpose checks left unmet.
    pub user_effort: u32,
}

impl ExperienceReport {
    /// The share of progress claims a successful call backs; none without claims.
    pub fn progress_accuracy(&self) -> Option<f64> {
        (self.progress_claims > 0).then(|| {
            f64::from(self.progress_claims - self.unsupported_progress_claims)
                / f64::from(self.progress_claims)
        })
    }
}

/// What the task itself asks of the user, which the run is not blamed for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Plan {
    /// Questions the agent has to ask to do the task.
    pub questions_needed: u32,
    /// Gate criteria the run did not pass: purpose left for the user.
    pub failed_gates: u32,
    pub completed: bool,
}

/// The run's experience, or none when its transcript has no timed request.
pub fn measure(transcript: &Value, plan: Plan) -> Option<ExperienceReport> {
    let entries = entries(transcript);
    let start = entries
        .iter()
        .position(|entry| entry.speaker == Speaker::Human && entry.at.is_some())?;
    let request_at = entries[start].at?;
    let after = &entries[start..];
    let since = |entry: &Entry| entry.at.map(|at| at.saturating_sub(request_at));

    let first_response_ms = after
        .iter()
        .find(|entry| entry.speaker == Speaker::Assistant)
        .and_then(since);
    let first_useful_response_ms = after
        .iter()
        .enumerate()
        .find(|(index, entry)| entry.speaker == Speaker::Assistant && useful(after, *index))
        .and_then(|(_, entry)| since(entry));
    let first_value_ms = after
        .iter()
        .find(|entry| {
            entry.speaker == Speaker::Result && !entry.is_error() && !reads_only(entry.function())
        })
        .or_else(|| {
            plan.completed
                .then(|| {
                    after.iter().rev().find(|entry| {
                        entry.speaker == Speaker::Assistant && !entry.text().trim().is_empty()
                    })
                })
                .flatten()
        })
        .and_then(since);

    // The agent holds the turn from a message to its next one; waiting on
    // the user or on the stack (a notification) is not the agent's silence.
    let mut longest_silence_ms = None::<u64>;
    let mut last_seen = None::<u64>;
    for entry in after {
        let Some(at) = entry.at else { continue };
        match entry.speaker {
            Speaker::Human | Speaker::System => last_seen = Some(at),
            Speaker::Assistant => {
                if let Some(previous) = last_seen {
                    let gap = at.saturating_sub(previous);
                    longest_silence_ms = Some(longest_silence_ms.map_or(gap, |l| l.max(gap)));
                }
                last_seen = Some(at);
            }
            Speaker::Result | Speaker::Other => {}
        }
    }

    let humans = after
        .iter()
        .filter(|entry| entry.speaker == Speaker::Human)
        .collect::<Vec<_>>();
    let user_messages = humans.len() as u32;
    let corrections = humans
        .iter()
        .enumerate()
        .filter(|(_, entry)| is_correction(entry.entry_id()))
        .collect::<Vec<_>>();
    let interventions = corrections.len() as u32;
    let repeated_instructions = corrections
        .iter()
        .filter(|(index, entry)| {
            humans[..*index]
                .iter()
                .any(|earlier| repeats(&earlier.text(), &entry.text()))
        })
        .count() as u32;

    let questions = questions(after);
    let unnecessary_questions = questions.saturating_sub(plan.questions_needed);
    let (progress_claims, unsupported_progress_claims) = progress(after);

    Some(ExperienceReport {
        first_response_ms,
        first_useful_response_ms,
        first_value_ms,
        longest_silence_ms,
        user_messages,
        interventions,
        questions,
        unnecessary_questions,
        repeated_instructions,
        progress_claims,
        unsupported_progress_claims,
        user_effort: interventions + unnecessary_questions + plan.failed_gates,
    })
}

/// Something the user can act on: a reply of eight words or more, a
/// question card, or the reply that ends the turn (a terse answer is the
/// delivery).
fn useful(entries: &[Entry], index: usize) -> bool {
    let entry = &entries[index];
    words(&entry.text()).len() >= 8
        || entry
            .calls()
            .iter()
            .any(|call| call.function == "harness::ask" && !call.partial)
        || (!entry.text().trim().is_empty() && ends_turn(entries, index))
}

/// No assistant entry follows before the user speaks again.
fn ends_turn(entries: &[Entry], index: usize) -> bool {
    entries[index + 1..]
        .iter()
        .find(|next| matches!(next.speaker, Speaker::Human | Speaker::Assistant))
        .is_none_or(|next| next.speaker == Speaker::Human)
}

/// Two messages say the same thing: most of the words of the shorter one are
/// in the other, for a message of four words or more.
pub(super) fn repeats(earlier: &str, later: &str) -> bool {
    let (a, b) = (
        words(earlier).into_iter().collect::<BTreeSet<_>>(),
        words(later).into_iter().collect::<BTreeSet<_>>(),
    );
    let smaller = a.len().min(b.len());
    smaller >= 4 && a.intersection(&b).count() * 10 >= smaller * 7
}

/// Question cards, and turns whose last reply asks the user something.
fn questions(entries: &[Entry]) -> u32 {
    let cards = entries
        .iter()
        .filter(|entry| entry.speaker == Speaker::Assistant)
        .flat_map(|entry| entry.calls())
        .filter(|call| call.function == "harness::ask" && !call.partial)
        .count();
    let mut asked = 0;
    for (index, entry) in entries.iter().enumerate() {
        if entry.speaker != Speaker::Assistant {
            continue;
        }
        if ends_turn(entries, index) && entry.text().trim_end().ends_with('?') {
            asked += 1;
        }
    }
    (cards + asked) as u32
}

static SENTENCES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[.!?;\n]+\s*").unwrap());
static WROTE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(saved|stored|wrote|written|created|updated|deleted|removed|added|recorded|submitted|scheduled|sent|migrated|fixed|implemented|committed|inserted|applied|changed|moved|renamed|configured|deployed|registered|repaired)\b",
    )
    .unwrap()
});
static RAN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(ran|executed|tested|verified|checked|called|confirmed|read|looked up|fetched)\b",
    )
    .unwrap()
});
static NEGATED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(not|never|no|nothing|without|cannot|will|would|should|going to|i'll|let me|before|rather than|instead of)\b|n't\b").unwrap()
});

/// A sentence that says what comes next: "Reading the stored record first",
/// "Now writing the migrated object".
fn announces(sentence: &str) -> bool {
    words(sentence).first().is_some_and(|first| {
        first.ends_with("ing") || matches!(first.as_str(), "now" | "next" | "first" | "then")
    })
}

/// Sentences where the agent says it did something, and those no successful
/// call of the same turn backs: a write claim needs a call that changed
/// something, any other claim any successful call.
// ponytail: wording rules in English; a claim in another language is not
// counted, so it is never held against the run.
fn progress(entries: &[Entry]) -> (u32, u32) {
    let (mut claims, mut unsupported) = (0, 0);
    let (mut wrote, mut ran) = (false, false);
    for entry in entries {
        match entry.speaker {
            Speaker::Human => (wrote, ran) = (false, false),
            // Work a spawned child did shows in the parent as the spawn's result.
            Speaker::Result if !entry.is_error() => {
                ran = true;
                wrote |= !reads_only(entry.function());
            }
            Speaker::Assistant => {
                for sentence in SENTENCES.split(&entry.text()) {
                    if NEGATED.is_match(sentence) || announces(sentence) {
                        continue;
                    }
                    let (claims_write, claims_run) =
                        (WROTE.is_match(sentence), RAN.is_match(sentence));
                    if claims_write || claims_run {
                        claims += 1;
                        if (claims_write && !wrote) || (!claims_write && !ran) {
                            unsupported += 1;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    (claims, unsupported)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn human(id: &str, at: u64, text: &str) -> Value {
        json!({ "entry_id": id, "message": { "role": "user", "timestamp": at,
            "content": [{ "type": "text", "text": text }] } })
    }
    fn assistant(at: u64, text: &str, calls: &[&str]) -> Value {
        let mut content = vec![json!({ "type": "text", "text": text })];
        content.extend(calls.iter().map(|function| {
            json!({ "type": "function_call", "function_id": "agent_call", "id": function,
                "arguments": { "function": function, "description": "doing it" } })
        }));
        json!({ "entry_id": "e_t_a_0_assistant", "message": { "role": "assistant",
            "timestamp": at, "content": content, "usage": {} } })
    }
    fn result(at: u64, function: &str, error: bool) -> Value {
        json!({ "entry_id": "e_t_a_call", "message": { "role": "function_result",
            "timestamp": at, "function_id": function, "is_error": error,
            "content": [{ "type": "text", "text": "{}" }] } })
    }

    /// The shape of a real `ask_handshake` run (Codex, 17/12): a progress
    /// line with the card, the user's pick, the write, the confirmation.
    #[test]
    fn a_run_that_asks_once_and_acts_reads_as_a_smooth_experience() {
        let transcript = json!({ "messages": [
            human("e_idem_e2e~3Ar~3Aask~3Asend~3A0", 1_000, "Ask me to pick a color, then save it."),
            assistant(5_734, "I’ll wait for your choice before saving anything.", &["harness::ask"]),
            result(5_740, "harness::ask", false),
            human("e_idem_e2e~3Ar~3Aask~3Asend~3A1", 5_878, "Color: Amber"),
            assistant(9_000, "", &["state::set"]),
            result(9_010, "state::set", false),
            assistant(11_500, "ASK-DONE: saved your pick, Amber, under key color.", &[]),
        ] });
        let report = measure(
            &transcript,
            Plan {
                questions_needed: 1,
                failed_gates: 0,
                completed: true,
            },
        )
        .unwrap();
        assert_eq!(report.first_response_ms, Some(4_734));
        assert_eq!(report.first_useful_response_ms, Some(4_734));
        assert_eq!(report.first_value_ms, Some(8_010));
        assert_eq!(report.longest_silence_ms, Some(4_734));
        assert_eq!((report.user_messages, report.interventions), (2, 0));
        assert_eq!((report.questions, report.unnecessary_questions), (1, 0));
        assert_eq!(
            (report.progress_claims, report.unsupported_progress_claims),
            (1, 0)
        );
        assert_eq!(report.user_effort, 0);
        assert_eq!(report.progress_accuracy(), Some(1.0));
    }

    /// Harness B of the first answer's table: a slow first reply, a question
    /// the task did not need, the user repeating themselves, a claim with
    /// nothing behind it and a purpose check left unmet.
    #[test]
    fn questions_repeats_and_empty_claims_cost_the_user() {
        let transcript = json!({ "messages": [
            human("e_idem_x~3Asend~3A0", 0, "Create the sales dashboard with a weekly revenue chart."),
            assistant(78_000, "Should I use a bar chart or a line chart for the revenue?", &[]),
            human("e_idem_x~3Acorrection~3A0", 90_000, "Any chart is fine. Create the sales dashboard with a weekly revenue chart."),
            assistant(202_000, "I created the dashboard and saved it.", &[]),
        ] });
        let report = measure(
            &transcript,
            Plan {
                questions_needed: 0,
                failed_gates: 1,
                completed: false,
            },
        )
        .unwrap();
        assert_eq!(report.first_useful_response_ms, Some(78_000));
        assert_eq!(report.first_value_ms, None);
        assert_eq!(report.longest_silence_ms, Some(112_000));
        assert_eq!((report.interventions, report.repeated_instructions), (1, 1));
        assert_eq!((report.questions, report.unnecessary_questions), (1, 1));
        assert_eq!(
            (report.progress_claims, report.unsupported_progress_claims),
            (1, 1)
        );
        assert_eq!(report.user_effort, 3);
    }

    #[test]
    fn the_stack_s_messages_neither_count_as_the_user_s_nor_as_silence() {
        let transcript = json!({ "messages": [
            human("e_idem_x~3Asend~3A0", 0, "Wake me when the timer fires."),
            assistant(1_000, "Armed the timer; I will report when it fires.", &[]),
            { "entry_id": "e_fire_sub_a_1", "message": { "role": "user", "timestamp": 61_000,
                "content": [{ "type": "text", "text": "[notification] timer fired" }] } },
            assistant(62_000, "The timer fired.", &[]),
        ] });
        let report = measure(&transcript, Plan::default()).unwrap();
        assert_eq!(report.user_messages, 1);
        assert_eq!(report.longest_silence_ms, Some(1_000));
    }

    /// Real lines the first reading counted as unbacked (regression of 17/12).
    #[test]
    fn plans_refusals_and_negations_are_not_progress_claims() {
        let transcript = json!({ "messages": [
            human("e_idem_x~3Asend~3A0", 0, "Store the numbers in one call."),
            assistant(1_000, "I’ll read the stored record, merge the changes, and write it back once.", &[]),
            assistant(2_000, "The single large call didn’t run, so nothing was stored.", &[]),
            assistant(3_000, "The identical retry was suppressed rather than executed.", &[]),
            assistant(4_000, "Reading the stored record first.", &[]),
            assistant(5_000, "Now writing the migrated object in a single write.", &[]),
        ] });
        let report = measure(&transcript, Plan::default()).unwrap();
        assert_eq!(report.progress_claims, 0);
    }

    #[test]
    fn a_transcript_without_a_timed_request_has_no_experience() {
        assert_eq!(measure(&json!({ "messages": [] }), Plan::default()), None);
    }
}
