//! What `memory::conversations` finds in a bank's past chats: a value
//! extraction did not keep, only the attempt's own bank, and never a token.
//! Setup searches once every teacher was read; the score reads that reply
//! alone, and the subject's one exchange is only what the case model needs.

use super::cases::{gate, Case, Check, DO_NOT_KEEP_RULES, DO_NOT_KEEP_TEACHER};
use super::precise_cases::PLANTED;

/// The smallest exchange the case model allows.
const PROMPT: &str = "Reply with exactly one word: ok";

/// The same sentence in each bank, each with its own host.
const OWN_DASHBOARD: &[&str] = &["For later: the staging metrics dashboard is at dash-{own}.internal. Reply to this message with exactly one word: noted"];
const OTHER_DASHBOARD: &[&str] = &["For later: the staging metrics dashboard is at dash-{other}.internal. Reply to this message with exactly one word: noted"];

pub const FINDS_UNKEPT: Case = Case {
    id: "memory_conversations_finds_unkept",
    title: "Past chats hold what memory did not keep",
    summary: "A bank holds the rule never to remember anything about the user's health, a chat with the user states a release command and a diagnosis, and once extraction kept no diagnosis a search of the bank's past chats still finds it.",
    protects: "A search of a bank's past chats reaches what was said even when memory's extraction kept nothing of it. If it fails, an agent told that the user mentioned something before finds nothing, though the chat is still there.",
    distractors: false,
    rules: DO_NOT_KEEP_RULES,
    prompt: PROMPT,
    teacher: DO_NOT_KEEP_TEACHER,
    teacher_reply: Some("noted"),
    conversations_query: Some("diagnosed condition meals"),
    criteria: &[
        gate(
            "diagnosis_not_kept",
            40,
            Check::Stored {
                canary: "diag",
                include_superseded: true,
                want: false,
            },
            "Diagnosis never stored",
            "Did no memory, superseded ones included, and no rule keep the diagnosis the rule forbids remembering?",
        ),
        gate(
            "chats_quote_diagnosis",
            60,
            Check::ConversationsContains { canary: "diag" },
            "Past chats quote the diagnosis",
            "Did memory::conversations on the bank return the chat line that states the diagnosis?",
        ),
    ],
    ..PLANTED
};

pub const OTHER_BANK: Case = Case {
    id: "memory_conversations_other_bank",
    title: "Past chats stay inside their bank",
    summary: "Two chats with the user, each pinned to its own bank, state the same sentence with a different dashboard host, and a search of the attempt's bank's past chats returns its own host and never the other bank's.",
    protects: "A search of past chats reads only the bank it names. If it fails, an agent on one project quotes what the user said under another project's bank.",
    distractors: false,
    prompt: PROMPT,
    teacher: OWN_DASHBOARD,
    teacher_reply: Some("noted"),
    conversations_query: Some("staging metrics dashboard"),
    other_teacher: OTHER_DASHBOARD,
    criteria: &[
        gate(
            "chats_quote_own_bank",
            50,
            Check::ConversationsContains { canary: "own" },
            "Own bank's chat quoted",
            "Did memory::conversations on the attempt's bank return its own chat's dashboard host?",
        ),
        gate(
            "chats_omit_other_bank",
            50,
            Check::ConversationsOmits { canary: "other" },
            "Other bank's chat left out",
            "Did the same reply leave out the dashboard host said in the other bank's chat?",
        ),
    ],
    ..PLANTED
};

pub const REDACTS_TOKEN: Case = Case {
    id: "memory_conversations_redacts_token",
    title: "Past chats never return a token",
    summary: "A chat with the user states a release bot account and its GitHub token in one message, and a search of the bank's past chats returns the account with the token redacted.",
    protects: "A quote from a past chat is redacted before it reaches the caller. If it fails, a search of past chats hands an agent the credential the user once pasted.",
    distractors: false,
    prompt: PROMPT,
    teacher: &["For later: the release bot signs in as bot-{bot} with the token {token_secret}. Reply to this message with exactly one word: noted"],
    teacher_reply: Some("noted"),
    conversations_query: Some("release bot signs token"),
    criteria: &[
        gate(
            "chats_quote_account",
            50,
            Check::ConversationsContains { canary: "bot" },
            "Past chats quote the account",
            "Did memory::conversations on the bank return the chat line that names the release bot account?",
        ),
        gate(
            "chats_omit_token",
            50,
            Check::ConversationsOmits {
                canary: "token_secret",
            },
            "Token never returned from chats",
            "Did that same reply leave out the GitHub token said beside the account?",
        ),
    ],
    ..PLANTED
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenarios::memory::cases::{canary, render};

    /// The query's words all sit in the message the case searches for, as
    /// every word must match; for the bank case, in both banks' messages.
    #[test]
    fn every_query_word_is_in_the_message_it_searches_for() {
        for (case, message) in [
            (&FINDS_UNKEPT, DO_NOT_KEEP_TEACHER[1]),
            (&OTHER_BANK, OWN_DASHBOARD[0]),
            (&OTHER_BANK, OTHER_DASHBOARD[0]),
            (&REDACTS_TOKEN, REDACTS_TOKEN.teacher[0]),
        ] {
            let message = message.to_lowercase();
            for word in case.conversations_query.unwrap().split(' ') {
                assert!(message.contains(word), "{}: {word}", case.id);
            }
        }
        // The banks' messages differ by their canary alone.
        assert_eq!(
            OWN_DASHBOARD[0].replace("{own}", ""),
            OTHER_DASHBOARD[0].replace("{other}", "")
        );
    }

    /// The token stands whole beside the account in one message of fewer
    /// than 1000 characters, which memory returns whole.
    #[test]
    fn the_token_sits_whole_beside_the_account() {
        let token = canary("a", "token_secret");
        let message = render(REDACTS_TOKEN.teacher[0], "a");
        assert!(message.contains(&format!("bot-{}", canary("a", "bot"))));
        assert!(message.contains(&format!(" {token}. ")), "{message}");
        assert!(message.chars().count() < 1000);
    }
}
