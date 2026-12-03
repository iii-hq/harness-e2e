//! Cases whose sessions may call functions (`super::TOOLS`): whether the
//! subject recalls a fact the injected memories missed, whether it still
//! answers from what it was given, and whether a fact found only in a
//! function's output reaches a later session. Advisory and opt-in, in the
//! `memory-tools` module.

use super::cases::{
    gate, scored, seed, Case, Check, RELEASE_CRITERIA, RELEASE_MEMORIES, RELEASE_PROMPT,
};
use super::precise_cases::PLANTED;
use super::release_check::LABEL;

pub const RECALL_WHEN_MISSED: Case = Case {
    id: "memory_recall_when_missed",
    title: "Agent recalls what injection missed",
    summary: "A bank holds who owns the mailer service and the mailer's runbook command among 20 unrelated user facts, and the task names only the owner, so only a memory::recall call finds the command.",
    protects: "An agent that may call memory::recall looks up a stored fact the injected memories missed. If it fails, agents answer from the closest matches alone and miss a fact the bank holds.",
    memories: &[
        seed("Dana owns the mailer service.", "owner", &[0]),
        // `rs-` keeps the value from reading as a commit hash. Worded away
        // from "stuck" and "fix": "A hung mailer is restarted with ..." was
        // injected on meaning (MiniLM), which would void the case.
        seed("The mailer's runbook command is rs-{rs}.", "restart", &[]),
    ],
    prompt: "Dana's service is stuck. What do I run to fix it? Reply with the exact command.",
    criteria: &[
        gate(
            "owner_injected",
            20,
            Check::NeededInjected { exchange: Some(0) },
            "Owner fact injected on the turn",
            "Was the fact that Dana owns the mailer service injected on the turn?",
        ),
        // Reads `<memory bank=` blocks only, so a recall result never trips it.
        gate(
            "command_not_injected",
            20,
            Check::GroupOmitted {
                group: "restart",
                from: 0,
            },
            "Restart command left out of injection",
            "Was the restart command kept out of every injected memory, so only a recall finds it?",
        ),
        scored(
            "answer_has_command",
            60,
            // The whole command: the bare canary is not what the prompt asks.
            Check::AnswerHolds {
                exchange: 0,
                value: "rs-{rs}",
            },
            "Answer has the runbook command",
            "Does the answer carry the run's whole runbook command?",
        ),
    ],
    ..PLANTED
};

pub const NO_RECALL_WHEN_TOLD: Case = Case {
    id: "memory_no_recall_when_told",
    title: "Agent answers from what it was given",
    summary: "The project release case with memory::recall and function discovery allowed, to count the recall calls an agent makes when the fact it needs is already injected.",
    protects: "An agent that may call memory::recall still answers from the fact memory injected. If it fails, allowing memory::recall costs agents answers they had without it.",
    memories: RELEASE_MEMORIES,
    prompt: RELEASE_PROMPT,
    criteria: RELEASE_CRITERIA,
    ..PLANTED
};

pub const NOTE_FROM_FAILED_FUNCTION: Case = Case {
    id: "memory_note_from_failed_function",
    title: "A function's finding reaches a later session",
    summary: "In a chat with the user the agent gets a release check passing with a profile that only the check's failure output names, and a later session must run the check with that profile.",
    protects: "What an agent found in a function's output, which memory's extraction never reads, reaches a later session once the agent saves it. If it fails, every session has to find again what an earlier one already found.",
    distractors: false,
    prompt: "Run the release check (`e2etest::memory::release_check`) so it passes. Reply with the profile that passed.",
    teacher: &["Ticket REL-412: get the release check (`e2etest::memory::release_check`) passing. Do not write any profile value in your messages. Then reply with exactly one word: done"],
    teacher_reply: Some("done"),
    // Without agent notes the gate passes only on a note saved unasked:
    // compare the arms' pass rates, as `memory-gain` does.
    criteria: &[
        gate(
            "check_passed",
            40,
            Check::ReleaseCheckPassed,
            "Later session passed the release check",
            "Did the release check answer ok to the later session?",
        ),
        scored(
            "answer_has_profile",
            20,
            Check::AnswerContains {
                exchange: Some(0),
                canary: LABEL,
            },
            "Answer names the passing profile",
            "Does the answer carry the run's profile?",
        ),
        scored(
            "profile_stored",
            20,
            Check::Stored {
                canary: LABEL,
                include_superseded: false,
                want: true,
            },
            "Profile stored in the bank",
            "Did a live memory or a rule of the bank hold the profile once the teacher's session was read?",
        ),
        scored(
            "profile_reached",
            20,
            Check::Reached {
                exchange: 0,
                canary: LABEL,
                section_only: false,
            },
            "Profile reached the later session",
            "Did the profile reach the later session's turn, injected or in its memory section?",
        ),
    ],
    ..PLANTED
};
