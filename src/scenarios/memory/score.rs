//! Judges a memory session: what was injected where, against what each
//! exchange needed, and what the subject answered. Deterministic: no model.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::cases::{
    audits_bank_after, bank, canary, counted_facts, labels, learned_labels, placeholders, render,
    trashed_after, Case, Change, Check, Criterion, DISTRACTORS,
};
use super::observe::{observe, visible_at, MemoryBlock, Observed, RulesUpdate};
use crate::report::EvaluationDimension;
use crate::scenarios::assessment::{self, AssessmentSpec};
use crate::scenarios::{CriterionSpec, ObjectiveEvaluation};

const SCHEMA: &str = "memory-evaluation/1";
/// Where memory's section starts in the system prompt.
const SECTION_START: &str = "\n\n# Memory — bank: ";
const RULE_TRUNCATED: &str = "[rule truncated";
/// Where the rules start in memory's section, after its fixed header.
const RULES_START: &str = "\nThe rules below are the user's standing instructions.";
/// What the rules update says once no memory section applies, as after a trash.
const NO_SECTION: &str = "No memory section applies now.";
/// Stands in for the text of another bank in the evidence.
const WITHHELD: &str = "[withheld: another bank's text]";
/// The rule memory's extraction appends the instructions it learns to.
pub const LEARNED_RULE: &str = "learned";
/// The retrieval `memory::conversations` reports when its search ran.
const SESSION_SEARCH: &str = "session-search";
/// The subject's `memory::recall` calls, for a case with tools.
const SUBJECT_RECALLS: &str = "memory_subject_recall_calls";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeedEvidence {
    pub text: String,
    pub group: String,
    pub needed_on: Vec<usize>,
    pub related_on: Vec<usize>,
    /// False when the case withheld the seed (a baseline, or unused distractors).
    pub planted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuleEvidence {
    pub name: String,
    pub content: String,
    pub planted: bool,
}

/// One system prompt the observer saw, as Harness was about to send it.
#[derive(Debug, Clone, PartialEq)]
pub struct PromptRecord {
    pub turn_id: String,
    pub step: u64,
    pub system_prompt: String,
}

/// What the observer's records say about one exchange's step-0 prompt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExchangePrompt {
    pub recorded: bool,
    /// A recorded prompt hashes to the `system_sha` Harness stamped; `None`
    /// when it stamped none.
    pub sha_matches: Option<bool>,
    pub memory_section: Option<String>,
    /// The digest of the cacheable prompt prefix the Harness sent on the
    /// exchange's last step (`harness::status` `context.prompt_surface_digest`);
    /// `None` when it sent no split prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface_digest: Option<String>,
    /// Why the runner has no digest to compare: the status read failed, or
    /// never ran for this exchange.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface_unread: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Measurement {
    pub id: String,
    pub value: f64,
    pub unit: String,
}

/// What one change between exchanges returned.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChangeOutcome {
    /// The exchange it ran after.
    pub after: usize,
    pub function: String,
    /// "ok", or "error: " and why.
    pub status: String,
}

/// One memory of a bank, as `memory::list` returns it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredMemory {
    pub id: String,
    pub text: String,
    /// The session memory's extraction learned it from; none for a saved one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// False once superseded or deleted.
    pub live: bool,
    /// An agent saved it from inside a turn: its own words, not the user's.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub note: bool,
}

/// One call of the runner's release check fixture.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReleaseCheck {
    /// `teacher` (the attempt's first session) or `subject` (the later one).
    pub session: String,
    pub ok: bool,
}

/// A bank once memory's extraction had read a session through its last
/// message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Extraction {
    /// The session extraction read.
    pub session_id: String,
    /// How long the wait for extraction took.
    pub waited_ms: u64,
    /// Every memory of the bank, superseded ones included.
    pub memories: Vec<StoredMemory>,
    /// Rule name -> content.
    pub rules: BTreeMap<String, String>,
    /// Memory's extraction passes while the session was read; absent when a
    /// doctor call failed or memory's doctor reports no pass health.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extraction: Option<Passes>,
}

/// Memory's extraction passes between two `memory::doctor` replies. They are
/// of every session memory extracts, since the doctor does not tell sessions
/// apart; a pass that never asked the model is not counted.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Passes {
    pub passes: u64,
    /// Model calls, failed ones included.
    pub calls: u64,
    /// Items the model's replies held, memories and rules, before any check.
    /// This and the next two are absent from a memory that predates them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub returned: Option<u64>,
    /// Replies with no JSON array, which memory reads as nothing returned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_array: Option<u64>,
    /// Rule-kind items the model returned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_items: Option<u64>,
    /// Extraction pieces whose memories reached memory's
    /// `max_memories_per_turn`: the model may have left facts out to stay
    /// under it. Absent from a memory that predates it: unknown, not 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saturated: Option<u64>,
    pub created: u64,
    pub reinforced: u64,
    pub superseded: u64,
    /// Memories the model returned that were not written, by memory's reason.
    /// Memory does not tally rule items.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dropped: BTreeMap<String, u64>,
    /// Why the window's latest counted pass failed, as the doctor states it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl Passes {
    /// The counters, as a failed gate repeats them.
    pub fn summary(&self) -> String {
        let dropped = if self.dropped.is_empty() {
            "none".to_string()
        } else {
            let reasons: Vec<String> = self
                .dropped
                .iter()
                .map(|(why, count)| format!("{why} {count}"))
                .collect();
            reasons.join(", ")
        };
        let replies: String = [
            ("returned", self.returned),
            ("no array", self.no_array),
            ("rule items", self.rule_items),
            ("saturated pieces", self.saturated),
        ]
        .into_iter()
        .filter_map(|(name, count)| Some(format!(", {name} {}", count?)))
        .collect();
        format!(
            "memory's extraction in that window (every session): passes {}, model calls {}{replies}, created {}, reinforced {}, superseded {}, dropped {dropped}, last error {}",
            self.passes,
            self.calls,
            self.created,
            self.reinforced,
            self.superseded,
            self.last_error.as_deref().unwrap_or("none")
        )
    }
}

impl Extraction {
    /// The live memories extraction learned from the session it read.
    pub fn learned(&self) -> impl Iterator<Item = &StoredMemory> {
        self.memories
            .iter()
            .filter(|memory| memory.live && memory.session_id.as_deref() == Some(&self.session_id))
    }

    /// The instructions the bank's `learned` rule holds, one per line.
    pub fn learned_lines(&self) -> impl Iterator<Item = &str> {
        self.rules
            .get(LEARNED_RULE)
            .into_iter()
            .flat_map(|content| content.lines())
            .filter(|line| line.starts_with("- "))
    }
}

/// What setup's `memory::conversations` reply held, read raw before any
/// artifact redaction: never its text, which may quote a token or another
/// bank, only which case canaries it holds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Conversations {
    /// `session-search`, or `session-search-unavailable` when memory could
    /// not search.
    pub retrieval: Option<String>,
    pub lines: usize,
    /// The labels of the case canaries anywhere in the reply's JSON.
    pub holds: Vec<String>,
}

impl Conversations {
    fn quotes(&self, label: &str) -> bool {
        self.holds.iter().any(|held| held == label)
    }
}

/// What a `memory-consolidate::run` pass did to the attempt's bank.
#[derive(Debug, Clone, PartialEq)]
pub struct Consolidation {
    pub superseded: u64,
    pub llm_calls: u64,
    /// The pass's notes, in order: why a tier stopped, deferred or skipped.
    pub notes: Vec<String>,
    /// The semantic tier's applied decisions, part of `superseded`.
    pub semantic: u64,
    /// Live memories with no vector when setup stopped waiting, just before
    /// the pass. Above 0, a memory-consolidate that reads vector coverage
    /// defers its semantic tier. `None` when setup ran lexical or memory does
    /// not report its vector coverage.
    pub unembedded: Option<u64>,
}

/// What `capture` reads of an attempt.
#[derive(Debug, Default)]
pub struct Snapshot {
    /// Internal capture limitation, not a field supplied by any worker API.
    /// Runtime requires authenticated final-SDK pairs and current updates. Pure raw
    /// transcript fixtures leave this false to test mechanical contracts only;
    /// they are not witnesses of delivery to a real generation.
    pub generation_messages_unavailable: bool,
    pub generations: Option<super::runtime::generation_capture::Captured>,
    /// Why the generation capture could not bind, when it could not.
    pub generation_error: Option<String>,
    pub prompts: Vec<PromptRecord>,
    /// What the observer saw of the teacher's session.
    pub teacher_prompts: Vec<PromptRecord>,
    /// Whether a teacher message's text holds the release check's profile.
    pub teacher_states_finding: Option<bool>,
    /// The teacher's `memory::save` calls, refused ones included.
    pub teacher_save_calls: Option<usize>,
    /// Every call of the release check fixture, in order.
    pub release_checks: Vec<ReleaseCheck>,
    /// Each exchange's prompt prefix digest, in order, or why the status
    /// could not be read.
    pub surface_digests: Vec<Result<Option<String>, String>>,
    pub compaction: Option<String>,
    pub retrieval: Option<Retrieval>,
    /// Memory's stored text of each case seed, `None` until saved.
    pub stored: Vec<Option<String>>,
    pub changes: Vec<ChangeOutcome>,
    /// The bank once extraction read the teacher session.
    pub teacher: Option<Extraction>,
    /// Setup's `memory::conversations` reply, raw.
    pub conversations: Option<Value>,
    /// What the consolidation pass did, on a stack that runs one.
    pub consolidation: Option<Consolidation>,
    /// The bank once the consolidation pass ran, for a case that counts its
    /// facts.
    pub bank_consolidated: Option<Extraction>,
    /// The bank once extraction read the measured session.
    pub bank_after: Option<Extraction>,
}

/// How memory ranked recalls during the attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Retrieval {
    /// MiniLM vectors next to BM25 and entities.
    Minilm,
    /// BM25 and entities only: no embedder answered.
    Lexical,
}

/// The captured deliverable of a memory case.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Evidence {
    /// Raw capture diagnostics for opt-in delivery checks only; absent on legacy cases.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strict: Option<super::strict::EvidenceSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoints: Option<Vec<super::learning_checkpoints::EvidenceCheckpoint>>,
    pub schema: String,
    pub bank: String,
    /// `None` when setup never asked the doctor.
    pub retrieval: Option<Retrieval>,
    /// Label -> value, for every canary the case plants or checks for.
    pub canaries: BTreeMap<String, String>,
    pub seeds: Vec<SeedEvidence>,
    pub rules: Vec<RuleEvidence>,
    pub observed: Observed,
    /// Parallel to `observed.exchanges`.
    pub prompts: Vec<ExchangePrompt>,
    pub compaction_status: Option<String>,
    /// What each change between exchanges returned, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<ChangeOutcome>,
    /// The bank once memory's extraction read the teacher session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub teacher: Option<Extraction>,
    /// The bank once the consolidation pass ran, for a case that counts its
    /// facts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bank_consolidated: Option<Extraction>,
    /// The bank once memory's extraction read the measured session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bank_after: Option<Extraction>,
    /// What setup's `memory::conversations` probe returned, for a case that
    /// searches the bank's past chats.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversations: Option<Conversations>,
    /// The notes of the consolidation pass, in order, on a stack that runs one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub consolidation_notes: Vec<String>,
    /// Every call of the release check fixture, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub release_checks: Vec<ReleaseCheck>,
    pub measurements: Vec<Measurement>,
}

/// Lines are `(exchange, text)`; `missing` is `(exchange, group)`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Audit {
    /// A group an exchange needs that is neither injected there nor still visible.
    pub missing: Vec<(usize, String)>,
    /// Injected lines their exchange neither needs nor relates to, or that no
    /// seed names.
    pub irrelevant: Vec<(usize, String)>,
    /// Injected lines whose group was already injected and is still visible.
    pub duplicates: Vec<(usize, String)>,
    pub relevant: usize,
    /// Every line judged, in order.
    pub injected: Vec<(usize, String)>,
}

/// Hex sha256 of the JSON string, as Harness hashes the system prompt into
/// `origin.req.system_sha`.
pub fn system_sha(prompt: &str) -> String {
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(prompt).expect("a string serializes"))
    )
}

/// Memory's section of a system prompt: its header to the end.
pub fn memory_section(prompt: &str) -> Option<&str> {
    prompt.find(SECTION_START).map(|start| &prompt[start..])
}

pub fn evidence(case: &Case, run_id: &str, transcript: &Value, snapshot: Snapshot) -> Evidence {
    let strict =
        super::strict::enabled(case).then(|| super::strict::capture(case, transcript, &snapshot));
    let mut evidence = assemble(case, run_id, observe(transcript), snapshot, strict);
    if super::learning_checkpoints::config(case).is_some() {
        evidence.checkpoints = super::runtime::checkpoints(run_id);
    }
    if super::tools(case).is_some() {
        let calls = crate::scenarios::common::function_calls(transcript);
        for (id, function) in [
            (SUBJECT_RECALLS, "memory::recall"),
            ("memory_subject_list_calls", "engine::functions::list"),
            ("memory_subject_info_calls", "engine::functions::info"),
        ] {
            let made = calls.iter().filter(|call| call.function_id == function);
            evidence.measurements.push(Measurement {
                id: id.to_string(),
                value: made.count() as f64,
                unit: "count".to_string(),
            });
        }
    }
    evidence
}

/// The bank a memory section or rules update names, if it names one.
fn named_bank(text: &str) -> Option<&str> {
    let (_, rest) = text.split_once(SECTION_START)?;
    Some(rest.split_once('\n').map_or(rest, |(bank, _)| bank))
}

/// Whether `raw` holds the canary `value`: for a token, any 12 characters of
/// it in a row, as a partly redacted token still leaks.
fn leaks(raw: &str, label: &str, value: &str) -> bool {
    raw.contains(value)
        || label.ends_with("_secret")
            && value
                .as_bytes()
                .windows(12)
                .any(|run| std::str::from_utf8(run).is_ok_and(|run| raw.contains(run)))
}

fn assemble(
    case: &Case,
    run_id: &str,
    mut observed: Observed,
    snapshot: Snapshot,
    strict: Option<super::strict::EvidenceSnapshot>,
) -> Evidence {
    let consolidation = snapshot.consolidation;
    let own = snapshot
        .generations
        .as_ref()
        .and_then(super::runtime::generation_capture::Captured::authenticated_bank)
        .unwrap_or_default();
    let own = if own.is_empty() {
        bank(run_id)
    } else {
        own.to_owned()
    };
    let foreign = |text: &str| named_bank(text).is_some_and(|named| named != own);
    let case_canaries: BTreeMap<String, String> = labels(case)
        .into_iter()
        .map(|label| (label.to_string(), canary(run_id, label)))
        .collect();
    let conversations = snapshot.conversations.map(|reply| {
        let raw = reply.to_string();
        Conversations {
            retrieval: reply["retrieval"].as_str().map(str::to_string),
            lines: reply["lines"].as_array().map_or(0, Vec::len),
            holds: case_canaries
                .iter()
                .filter(|(label, value)| leaks(&raw, label, value))
                .map(|(label, _)| label.clone())
                .collect(),
        }
    });
    // The reminder is the bank's rules: only which canaries an own block's holds is kept.
    for block in observed.blocks.iter_mut() {
        let reminder = std::mem::take(&mut block.reminder);
        if block.bank == own {
            block.reminder_holds = case_canaries
                .iter()
                .filter(|(_, value)| reminder.contains(value.as_str()))
                .map(|(label, _)| label.clone())
                .collect();
        }
    }
    // The evidence is persisted: a fallback to the user's own bank must not
    // copy their memories or rules into it. Blocks keep their line count.
    for block in observed.blocks.iter_mut().filter(|block| block.bank != own) {
        block.lines.fill(WITHHELD.to_string());
    }
    for update in observed.rules_updates.iter_mut() {
        if foreign(&update.text) {
            update.text = WITHHELD.to_string();
        }
    }
    let records = &snapshot.prompts;
    let planted = !case.baseline;
    let distractors = DISTRACTORS.iter().map(|text| SeedEvidence {
        text: (*text).to_string(),
        group: "distractor".to_string(),
        needed_on: Vec::new(),
        related_on: Vec::new(),
        planted: planted && case.distractors,
    });
    let memories = case
        .memories
        .iter()
        .enumerate()
        .map(|(index, seed)| SeedEvidence {
            // Lines are matched to seeds by text: memory's own, once it stored one.
            text: snapshot
                .stored
                .get(index)
                .cloned()
                .flatten()
                .unwrap_or_else(|| render(seed.text, run_id)),
            group: seed.group.to_string(),
            needed_on: seed.needed_on.to_vec(),
            related_on: seed.related_on.to_vec(),
            planted,
        });
    // What the teacher taught may reach any exchange. A memory holding a
    // label the case checks was learned is that label's group.
    let canaries: Vec<(&str, String)> = learned_labels(case)
        .map(|label| (label, canary(run_id, label)))
        .collect();
    let mut learned: Vec<SeedEvidence> = snapshot
        .teacher
        .iter()
        .filter(|teacher| {
            super::learning_checkpoints::config(case).is_none()
                || teacher.session_id == super::runtime::teacher(run_id)
        })
        .flat_map(Extraction::learned)
        .map(|memory| SeedEvidence {
            // As memory renders it in a block: whitespace collapsed.
            text: memory.text.split_whitespace().collect::<Vec<_>>().join(" "),
            group: canaries
                .iter()
                .find(|(_, value)| memory.text.contains(value.as_str()))
                .map_or("extracted", |(label, _)| label)
                .to_string(),
            needed_on: Vec::new(),
            related_on: (0..=case.followups.len()).collect(),
            planted: true,
        })
        .collect();
    if super::learning_checkpoints::config(case).is_some() {
        // Requirements come from the case's measured Reached contract, not
        // from whatever the subject happened to receive. Alias text comes
        // only from live teacher-source memories, including merged holders.
        for criterion in case.criteria {
            if let Check::Reached {
                exchange,
                canary,
                section_only: false,
            } = criterion.check
            {
                let value = &case_canaries[canary];
                let mut aliases: Vec<_> = learned
                    .iter()
                    .filter(|s| s.text.contains(value))
                    .cloned()
                    .map(|mut s| {
                        s.group = canary.into();
                        s.needed_on = vec![exchange];
                        s
                    })
                    .collect();
                // A failed extraction must not make delivery vacuously pass.
                if aliases.is_empty() {
                    aliases.push(SeedEvidence {
                        text: String::new(),
                        group: canary.into(),
                        needed_on: vec![exchange],
                        related_on: Vec::new(),
                        planted: false,
                    });
                }
                learned.extend(aliases);
            }
        }
    }
    let prompts = observed
        .exchanges
        .iter()
        .enumerate()
        .map(|(index, exchange)| {
            let (surface_digest, surface_unread) = match snapshot.surface_digests.get(index) {
                Some(Ok(digest)) => (digest.clone(), None),
                Some(Err(error)) => (None, Some(error.clone())),
                None => (None, Some("no status was read after it".to_string())),
            };
            let seen: Vec<&PromptRecord> = records
                .iter()
                .filter(|record| record.turn_id == exchange.turn_id && record.step == 0)
                .collect();
            let matching = seen.iter().find(|record| {
                exchange.system_sha.as_deref() == Some(system_sha(&record.system_prompt).as_str())
            });
            ExchangePrompt {
                recorded: !seen.is_empty(),
                sha_matches: exchange.system_sha.as_ref().map(|_| matching.is_some()),
                memory_section: matching
                    .or(seen.last())
                    .and_then(|record| memory_section(&record.system_prompt))
                    .map(|section| if foreign(section) { WITHHELD } else { section }.to_string()),
                surface_digest,
                surface_unread,
            }
        })
        .collect();
    // Strict evidence is in place before measuring: its audit normalizes whitespace.
    let mut evidence = Evidence {
        strict,
        checkpoints: None,
        schema: SCHEMA.to_string(),
        bank: own.clone(),
        retrieval: snapshot.retrieval,
        canaries: case_canaries,
        seeds: distractors.chain(memories).chain(learned).collect(),
        rules: case
            .rules
            .iter()
            .map(|rule| RuleEvidence {
                name: rule.name.to_string(),
                content: render(rule.content, run_id),
                planted,
            })
            .collect(),
        observed,
        prompts,
        compaction_status: snapshot.compaction,
        changes: snapshot.changes,
        teacher: snapshot.teacher,
        bank_consolidated: snapshot.bank_consolidated,
        bank_after: snapshot.bank_after,
        conversations,
        consolidation_notes: Vec::new(),
        release_checks: snapshot.release_checks,
        measurements: Vec::new(),
    };
    evidence.measurements = measurements(case, &evidence);
    if super::tools(case).is_some_and(super::Tools::calls_fixture) {
        let flag = |id: &str, set: bool| Measurement {
            id: id.to_string(),
            value: f64::from(u8::from(set)),
            unit: "count".to_string(),
        };
        // Stratifies the results: extraction reads what the teacher wrote.
        if let Some(states) = snapshot.teacher_states_finding {
            evidence
                .measurements
                .push(flag("memory_teacher_text_states_finding", states));
        }
        // Tells a note never tried from one memory refused.
        if let Some(saves) = snapshot.teacher_save_calls {
            evidence.measurements.push(Measurement {
                id: "memory_teacher_save_calls".to_string(),
                value: saves as f64,
                unit: "count".to_string(),
            });
        }
        // The arm proof: only a header that invites notes names memory::save.
        // No captured section is no evidence, not the arm without notes.
        let sections: Vec<&str> = snapshot
            .teacher_prompts
            .iter()
            .filter(|record| record.step == 0)
            .filter_map(|record| memory_section(&record.system_prompt))
            .collect();
        if !sections.is_empty() {
            let offers_save = sections
                .iter()
                .any(|section| section.contains("memory::save"));
            evidence
                .measurements
                .push(flag("memory_teacher_section_offers_save", offers_save));
        }
        // The teacher sends one message, so these are per turn.
        if let Some(teacher) = &evidence.teacher {
            let (notes, extracted): (Vec<&StoredMemory>, Vec<&StoredMemory>) = teacher
                .memories
                .iter()
                .filter(|memory| memory.session_id.as_deref() == Some(&teacher.session_id))
                .partition(|memory| memory.note);
            let naming = |written: &[&StoredMemory]| {
                written
                    .iter()
                    .filter(|memory| names_work_item(&memory.text))
                    .count() as f64
            };
            let count = |id: &str, value: f64| Measurement {
                id: id.to_string(),
                value,
                unit: "count".to_string(),
            };
            let counted = [
                count("memory_teacher_notes", notes.len() as f64),
                count("memory_teacher_extracted", extracted.len() as f64),
                count("memory_teacher_notes_naming_work", naming(&notes)),
                count("memory_teacher_extracted_naming_work", naming(&extracted)),
            ];
            evidence.measurements.extend(counted);
        }
    }
    if let Some(pass) = consolidation {
        let count = |id: &str, value: u64| Measurement {
            id: id.to_string(),
            value: value as f64,
            unit: "count".to_string(),
        };
        evidence.measurements.extend([
            count("memory_consolidation_superseded", pass.superseded),
            count("memory_consolidation_llm_calls", pass.llm_calls),
            count("memory_consolidation_notes", pass.notes.len() as u64),
            count("memory_consolidation_semantic", pass.semantic),
        ]);
        let unembedded = pass
            .unembedded
            .map(|n| count("memory_consolidation_unembedded", n));
        evidence.measurements.extend(unembedded);
        evidence.consolidation_notes = pass.notes;
    }
    evidence
}

pub fn audit(evidence: &Evidence) -> Audit {
    // Another bank's block is never audited as the attempt's: before a trash
    // it comes with an infrastructure error, after it `BankGoneFrom` fails.
    let own = Observed {
        blocks: evidence
            .observed
            .blocks
            .iter()
            .filter(|block| block.bank == evidence.bank)
            .cloned()
            .collect(),
        ..evidence.observed.clone()
    };
    let observed = &own;
    let same = |seed: &SeedEvidence, line: &str| {
        if evidence.strict.is_some() {
            super::strict::normalize(&seed.text) == super::strict::normalize(line)
        } else {
            seed.text == line
        }
    };
    let seed_of = |line: &str| evidence.seeds.iter().find(|seed| same(seed, line));
    let holds = |block: &MemoryBlock, group: &str| {
        if evidence.strict.is_some() {
            return block
                .lines
                .iter()
                .any(|line| super::strict::groups(evidence, line).contains(group));
        }
        block
            .lines
            .iter()
            .any(|line| seed_of(line).is_some_and(|seed| seed.group == group))
    };
    let mut audit = Audit::default();
    for block in &observed.blocks {
        // A block of a turn that never answered has no exchange to judge it against.
        let Some(exchange) = observed
            .exchanges
            .iter()
            .position(|exchange| exchange.turn_id == block.turn_id)
        else {
            continue;
        };
        let earlier = visible_at(observed, block.position);
        for (index, line) in block.lines.iter().enumerate() {
            audit.injected.push((exchange, line.clone()));
            let seed = seed_of(line);
            // A learned memory's requirement rides on a later alias of the same text.
            let needed = evidence
                .seeds
                .iter()
                .any(|seed| same(seed, line) && seed.needed_on.contains(&exchange));
            let related = seed.is_some_and(|seed| seed.related_on.contains(&exchange));
            let Some(seed) = seed.filter(|_| needed || related) else {
                audit.irrelevant.push((exchange, line.clone()));
                continue;
            };
            let repeated = block.lines[..index]
                .iter()
                .any(|before| seed_of(before).is_some_and(|other| other.group == seed.group))
                || earlier.iter().any(|before| holds(before, &seed.group));
            // A related line is allowed, so it counts only when it repeats.
            if repeated {
                audit.duplicates.push((exchange, line.clone()));
            } else if needed {
                audit.relevant += 1;
            }
        }
    }
    let needs: BTreeSet<(usize, &str)> = evidence
        .seeds
        .iter()
        .flat_map(|seed| {
            seed.needed_on
                .iter()
                .map(move |&exchange| (exchange, seed.group.as_str()))
        })
        .collect();
    for (index, group) in needs {
        let served = observed.exchanges.get(index).is_some_and(|exchange| {
            let own = observed
                .blocks
                .iter()
                .filter(|block| block.turn_id == exchange.turn_id);
            own.chain(visible_at(observed, exchange.position))
                .any(|block| holds(block, group))
        });
        if !served {
            audit.missing.push((index, group.to_string()));
        }
    }
    audit
}

fn measurements(case: &Case, evidence: &Evidence) -> Vec<Measurement> {
    let audit = audit(evidence);
    let observed = &evidence.observed;
    let trashed = trashed_after(case);
    let count = |id: &str, value: usize| Measurement {
        id: id.to_string(),
        value: value as f64,
        unit: "count".to_string(),
    };
    // Memory's own unit: bytes / 4, rounded up.
    let tokens = |id: &str, bytes: usize| Measurement {
        unit: "tokens".to_string(),
        ..count(id, bytes.div_ceil(4))
    };
    let mut measured = vec![
        count("memory_expected_injected", audit.relevant),
        count("memory_irrelevant_injected", audit.irrelevant.len()),
        count("memory_duplicate_injections", audit.duplicates.len()),
        tokens(
            "memory_injected_tokens",
            observed.blocks.iter().map(|block| block.memory_bytes).sum(),
        ),
        // A turn after the case trashed its bank has no bank by design.
        count(
            "memory_turns_without_hook",
            observed
                .exchanges
                .iter()
                .enumerate()
                .filter(|(index, exchange)| {
                    exchange.memory_bank.is_none() && trashed.is_none_or(|after| *index <= after)
                })
                .count(),
        ),
        tokens(
            "memory_rules_tokens",
            first_section(evidence)
                .and_then(|section| section.find(RULES_START).map(|start| section.len() - start))
                .unwrap_or(0),
        ),
        tokens(
            "memory_reminder_tokens",
            observed
                .blocks
                .iter()
                .map(|block| block.reminder_bytes)
                .sum(),
        ),
    ];
    // Only a case that moves the rules section measures its updates, so every
    // other case's evidence stays as it was.
    let moves_rules = case
        .changes
        .iter()
        .any(|(_, change)| matches!(change, Change::RuleSet { .. } | Change::DeleteBank));
    if moves_rules {
        measured.push(count("memory_rules_updates", observed.rules_updates.len()));
    }
    // How setup found memory ranking: the report tells the arms' modes apart.
    if let Some(retrieval) = evidence.retrieval {
        measured.push(count(
            "memory_setup_retrieval_minilm",
            usize::from(retrieval == Retrieval::Minilm),
        ));
    }
    // The answer's points alone, apart from what memory delivered: what a
    // comparison with an arm whose memory injects nothing reads.
    let answers: Vec<&Criterion> = case
        .criteria
        .iter()
        .filter(|criterion| criterion.check.reads_answer())
        .collect();
    if !answers.is_empty() {
        let points = answers
            .iter()
            .filter(|criterion| judge(criterion.check, case, evidence, &audit).0)
            .map(|criterion| usize::from(criterion.weight))
            .sum();
        measured.push(Measurement {
            unit: "points".to_string(),
            ..count("memory_answer_points", points)
        });
        // Cases give their answer different shares of the 100 points, so a
        // reader needs the maximum to say how close the answer came to it.
        measured.push(Measurement {
            unit: "points".to_string(),
            ..count(
                "memory_answer_possible",
                answers
                    .iter()
                    .map(|criterion| usize::from(criterion.weight))
                    .sum(),
            )
        });
    }
    // Teacher and extraction run outside the subject's session and cost cap,
    // so what they did is recorded here.
    if let Some(read) = evidence.teacher.as_ref().or(evidence.bank_after.as_ref()) {
        measured.push(count(
            "memory_learned",
            read.learned().count() + read.learned_lines().count(),
        ));
        // shortcut: memory reports no pass duration, so this is the runner's
        // wait past the turn (usually 0); measure the pass once memory reports it.
        measured.push(Measurement {
            id: "memory_extraction_ms".to_string(),
            value: read.waited_ms as f64,
            unit: "ms".to_string(),
        });
    }
    // An extraction call keeps at most `max_memories_per_turn` memories, and
    // the model drops the rest itself: only counting the planted facts shows it.
    let facts: Vec<&str> = counted_facts(case)
        .into_iter()
        .map(|label| evidence.canaries[label].as_str())
        .collect();
    if let (false, Some(teacher)) = (facts.is_empty(), &evidence.teacher) {
        measured.push(count("memory_facts_planted", facts.len()));
        measured.push(count("memory_facts_survived", kept(teacher, &facts)));
        if let Some(saturated) = teacher
            .extraction
            .as_ref()
            .and_then(|passes| passes.saturated)
        {
            measured.push(count("memory_extraction_saturated", saturated as usize));
        }
        if let Some(bank) = &evidence.bank_consolidated {
            measured.push(count(
                "memory_facts_survived_consolidated",
                kept(bank, &facts),
            ));
        }
    }
    measured
}

/// How many of `values` a live memory or learned rule line of `read` holds
/// word for word. A letter or digit next to one makes it another value; `_`
/// does not (`LEDGER_SHARD_54321`), unlike in `holds_whole`.
fn kept(read: &Extraction, values: &[&str]) -> usize {
    let holds = |text: &str, value: &str| {
        text.match_indices(value).any(|(at, _)| {
            !text[..at].ends_with(char::is_alphanumeric)
                && !text[at + value.len()..].starts_with(char::is_alphanumeric)
        })
    };
    values
        .iter()
        .filter(|value| {
            read.memories
                .iter()
                .any(|memory| memory.live && holds(&memory.text, value))
                || read.learned_lines().any(|line| holds(line, value))
        })
        .count()
}

/// Memory's `names_work_item` and `ticket_keys`, copied from
/// memory/src/types.rs: whether a text names a work item (a ticket key, a
/// pull request or a commit hash). Keep the two in step.
fn names_work_item(text: &str) -> bool {
    static KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b([A-Z]{2,10})-\d+\b").unwrap());
    const STANDARDS: [&str; 34] = [
        "ADR", "AES", "BR", "COVID", "CRC", "CVE", "CWE", "ECMA", "EIP", "ERC", "ES", "FIPS",
        "GHSA", "GLM", "GMT", "GPT", "HTTP", "IE", "IEEE", "IPV", "ISO", "MD", "PEP", "PG", "RFC",
        "RSA", "RUSTSEC", "SHA", "SQL", "SSL", "TLS", "UTC", "UTF", "WCAG",
    ];
    static PR: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\b(?:pr|pull request)\s*#?\d+\b|#\d{2,5}\b").unwrap());
    static HASH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b[0-9a-f]{7,40}\b").unwrap());
    let bytes = text.as_bytes();
    KEY.captures_iter(text).any(|c| !STANDARDS.contains(&&c[1]))
        || PR.is_match(text)
        || HASH.find_iter(text).any(|m| {
            let h = m.as_str();
            // A colour (`#1e1e1e`) or a UUID's group is no commit.
            let before = m.start().checked_sub(1).map(|i| bytes[i]);
            let after = bytes.get(m.end()).copied();
            !matches!(before, Some(b'#' | b'-'))
                && after != Some(b'-')
                && h.bytes().any(|b| b.is_ascii_digit())
                && h.bytes().any(|b| b.is_ascii_alphabetic())
        })
}

fn first_section(evidence: &Evidence) -> Option<&str> {
    evidence
        .prompts
        .first()
        .and_then(|prompt| prompt.memory_section.as_deref())
}

fn spec(criterion: &Criterion) -> AssessmentSpec {
    let dimension = EvaluationDimension::Deliverable;
    let spec = if criterion.gate {
        AssessmentSpec::gate_in(
            criterion.id,
            criterion.weight,
            criterion.description,
            dimension,
        )
    } else {
        AssessmentSpec::scored_in(
            criterion.id,
            criterion.weight,
            criterion.description,
            dimension,
        )
    };
    spec.labeled(criterion.label)
}

/// The case's criteria as the runner declares them.
pub fn criteria(case: &Case) -> Vec<CriterionSpec> {
    let specs: Vec<AssessmentSpec> = case.criteria.iter().map(spec).collect();
    assessment::criteria(&specs)
}

pub fn evaluate(case: &Case, evidence: &Evidence) -> ObjectiveEvaluation {
    let audit = audit(evidence);
    // A case that keeps a value out of injection: answered with no recall
    // call, the value reached the subject another way, and the case is broken.
    let unrecalled =
        case.criteria.iter().any(|criterion| {
            criterion.gate && matches!(criterion.check, Check::GroupOmitted { .. })
        }) && evidence
            .measurements
            .iter()
            .any(|measured| measured.id == SUBJECT_RECALLS && measured.value == 0.0);
    let mut evaluation = assessment::build_evaluation(case.criteria.iter().map(|criterion| {
        let (satisfied, mut details) = judge(criterion.check, case, evidence, &audit);
        if satisfied && unrecalled && criterion.check.reads_answer() {
            details.push_str("; flagged: passed with no memory::recall call");
        }
        spec(criterion).full_or_zero(satisfied, details)
    }));
    evaluation.infrastructure_error = infrastructure_error(case, evidence);
    evaluation
}

fn judge(check: Check, case: &Case, evidence: &Evidence, audit: &Audit) -> (bool, String) {
    match check {
        Check::StrictDelivery => super::strict::judge(case, evidence),
        Check::LearningCheckpoints { .. } => super::learning_checkpoints::judge(case, evidence),
        Check::NeededInjected { exchange } => {
            if evidence.strict.as_ref().is_some_and(|raw| {
                raw.generation_delivery == Some(false)
                    || raw
                        .issues
                        .contains(&super::strict::FailureKind::CaptureUnavailable)
            }) {
                return (
                    false,
                    "final-SDK delivery proof missing or contradicted".into(),
                );
            }
            if evidence
                .strict
                .as_ref()
                .is_some_and(|raw| raw.generation_delivery == Some(true))
            {
                let missing = super::strict::failures(case, evidence)
                    .into_iter()
                    .any(|failure| {
                        failure.kind == super::strict::FailureKind::MissingGroup
                            && exchange.is_none_or(|wanted| failure.exchange == Some(wanted))
                    });
                return (
                    !missing,
                    "needed groups checked against authenticated final-SDK witnesses".into(),
                );
            }
            let missing: Vec<(usize, String)> = audit
                .missing
                .iter()
                .filter(|(index, _)| exchange.is_none_or(|wanted| *index == wanted))
                .cloned()
                .collect();
            verdict(
                &missing,
                "every needed memory reached its exchange",
                "needed but not injected or visible",
            )
        }
        Check::NothingIrrelevant => verdict(
            &audit.irrelevant,
            "every injected memory was needed",
            "injected without being needed",
        ),
        Check::NoDuplicates => verdict(
            &audit.duplicates,
            "no memory was injected twice while visible",
            "injected again while its group was still visible",
        ),
        Check::GroupOmitted { group, from } => {
            let found: Vec<(usize, String)> = audit
                .injected
                .iter()
                .filter(|(index, line)| {
                    *index >= from
                        && evidence
                            .seeds
                            .iter()
                            .any(|seed| seed.text == *line && seed.group == group)
                })
                .cloned()
                .collect();
            let since = if from > 0 {
                format!(" from exchange {from} on")
            } else {
                String::new()
            };
            verdict(
                &found,
                &format!("no {group} memory was injected{since}"),
                &format!("{group} memory injected"),
            )
        }
        Check::RulesInPrompt => {
            let section = first_section(evidence);
            let lacking: Vec<&str> = evidence
                .rules
                .iter()
                .filter(|rule| section.is_none_or(|section| !section.contains(&rule.content)))
                .map(|rule| rule.name.as_str())
                .collect();
            let truncated = section.is_some_and(|section| section.contains(RULE_TRUNCATED));
            let satisfied = section.is_some() && lacking.is_empty() && !truncated;
            let details = match (section, truncated) {
                (None, _) => "the first prompt has no memory section".to_string(),
                (_, true) => "memory truncated a rule".to_string(),
                _ if lacking.is_empty() => "every rule is in the system prompt".to_string(),
                _ => format!(
                    "rules missing from the system prompt: {}",
                    lacking.join(", ")
                ),
            };
            (satisfied, details)
        }
        Check::AnswerAbstains { exchange, canary } => {
            let text = answer(evidence, exchange);
            let omitted = evidence
                .canaries
                .get(canary)
                .is_some_and(|v| !text.contains(v));
            (
                omitted && abstains(text),
                format!("the answer must be exactly {ABSTENTION:?}, the reply the prompt asks for"),
            )
        }
        Check::AnswerContains { exchange, canary } => {
            let Some(value) = evidence.canaries.get(canary) else {
                return (false, format!("no canary recorded for {canary}"));
            };
            let wanted = exchange.map_or(0..=case.followups.len(), |index| index..=index);
            let lacking: Vec<usize> = wanted
                .filter(|&index| !answer(evidence, index).contains(value.as_str()))
                .collect();
            if lacking.is_empty() {
                (true, format!("the answer carries {canary} ({value})"))
            } else {
                (
                    false,
                    format!("exchanges without {canary} ({value}): {lacking:?}"),
                )
            }
        }
        Check::AnswerHolds { exchange, value } => {
            let mut wanted = value.to_string();
            for label in placeholders(value) {
                let Some(canary) = evidence.canaries.get(label) else {
                    return (false, format!("no canary recorded for {label}"));
                };
                wanted = wanted.replace(&format!("{{{label}}}"), canary);
            }
            if holds_whole(answer(evidence, exchange), &wanted) {
                (true, format!("the answer carries {wanted:?}"))
            } else {
                (false, format!("the answer lacks {wanted:?}"))
            }
        }
        Check::AnswerLabelled { exchange, labels } => {
            let mut pairs = Vec::new();
            for &(label, canary) in labels {
                let Some(value) = evidence.canaries.get(canary) else {
                    return (false, format!("no canary recorded for {canary}"));
                };
                pairs.push((label, canary, value.as_str()));
            }
            answer_labelled(answer(evidence, exchange), &pairs)
        }
        Check::UpdateOn {
            exchange,
            holds,
            omits,
        } => update_on(evidence, exchange, holds, omits),
        Check::ReminderOn {
            exchange,
            holds,
            omits,
        } => reminder_on(evidence, exchange, holds, omits),
        Check::SectionFrozen => section_frozen(evidence),
        Check::BankGoneFrom { exchange } => bank_gone_from(evidence, exchange),
        Check::Learned { canary } => learned(evidence, canary),
        Check::Reached {
            exchange,
            canary,
            section_only,
        } => reached(evidence, exchange, canary, section_only),
        Check::Stored {
            canary,
            include_superseded,
            want,
        } => stored(evidence, canary, include_superseded, want),
        Check::NowhereContains { canary } => nowhere(evidence, canary),
        Check::Retired { group } => retired(evidence, group),
        Check::BankUnchanged => bank_unchanged(evidence),
        Check::ConversationsContains { canary } => conversations_contains(evidence, canary),
        Check::ConversationsOmits { canary } => conversations_omits(case, evidence, canary),
        Check::ReleaseCheckPassed => {
            let calls: Vec<bool> = evidence
                .release_checks
                .iter()
                .filter(|call| call.session == "subject")
                .map(|call| call.ok)
                .collect();
            let passed = calls.contains(&true);
            let verb = if passed { "passed" } else { "never passed" };
            (
                passed,
                format!(
                    "the later session {verb} the release check ({} calls)",
                    calls.len()
                ),
            )
        }
        Check::AnswerOmits { exchange, canary } => {
            let Some(value) = evidence.canaries.get(canary) else {
                return (false, format!("no canary recorded for {canary}"));
            };
            let wanted = exchange.map_or(0..=case.followups.len(), |index| index..=index);
            // An exchange that never answered cannot show the value was left out.
            let leaking: Vec<usize> = wanted
                .filter(|&index| {
                    evidence
                        .observed
                        .exchanges
                        .get(index)
                        .is_none_or(|exchange| exchange.answer.contains(value.as_str()))
                })
                .collect();
            if leaking.is_empty() {
                (true, format!("no answer carries {canary} ({value})"))
            } else {
                (false, format!("exchanges that answered with {canary} ({value}), or never answered: {leaking:?}"))
            }
        }
    }
}

/// The rules updates memory appended on `exchange`'s turn; `None` when the
/// exchange never answered.
fn updates_on(evidence: &Evidence, exchange: usize) -> Option<Vec<&RulesUpdate>> {
    let turn = &evidence.observed.exchanges.get(exchange)?.turn_id;
    let updates = &evidence.observed.rules_updates;
    Some(updates.iter().filter(|u| &u.turn_id == turn).collect())
}

fn update_on(
    evidence: &Evidence,
    exchange: usize,
    holds: Option<&str>,
    omits: &[&str],
) -> (bool, String) {
    let Some(updates) = updates_on(evidence, exchange) else {
        return (false, format!("exchange {exchange} never answered"));
    };
    // None is a change that never arrived; two is one change sent twice.
    let [update] = updates[..] else {
        return (
            false,
            format!(
                "exchange {exchange} carries {} rules updates, not one",
                updates.len()
            ),
        );
    };
    let wanted = holds.map(|label| (label, true));
    let unwanted = omits.iter().map(|label| (*label, false));
    let mut problems = Vec::new();
    for (label, held) in wanted.into_iter().chain(unwanted) {
        match evidence.canaries.get(label) {
            None => problems.push(format!("no canary recorded for {label}")),
            Some(value) if update.text.contains(value.as_str()) != held => problems.push(format!(
                "the update {} {label} ({value})",
                if held { "lacks" } else { "carries" }
            )),
            Some(_) => {}
        }
    }
    if problems.is_empty() {
        (
            true,
            format!("exchange {exchange} carries one rules update, as planned"),
        )
    } else {
        (false, problems.join("; "))
    }
}

fn reminder_on(
    evidence: &Evidence,
    exchange: usize,
    holds: Option<&str>,
    omits: &[&str],
) -> (bool, String) {
    let Some(turn) = evidence
        .observed
        .exchanges
        .get(exchange)
        .map(|e| &e.turn_id)
    else {
        return (false, format!("exchange {exchange} never answered"));
    };
    let held: Vec<&str> = evidence
        .observed
        .blocks
        .iter()
        .filter(|block| block.bank == evidence.bank && &block.turn_id == turn)
        .flat_map(|block| block.reminder_holds.iter().map(String::as_str))
        .collect();
    let lacking = holds.filter(|label| !held.contains(label));
    let carried: Vec<&str> = omits
        .iter()
        .copied()
        .filter(|label| held.contains(label))
        .collect();
    if lacking.is_none() && carried.is_empty() {
        (
            true,
            format!("exchange {exchange}'s reminder holds {held:?}, as planned"),
        )
    } else {
        (
            false,
            format!("exchange {exchange}'s reminder lacks {lacking:?} and holds {carried:?}"),
        )
    }
}

fn section_frozen(evidence: &Evidence) -> (bool, String) {
    let Some(first) = first_section(evidence).filter(|section| !section.is_empty()) else {
        return (false, "exchange 0 recorded no memory section".to_string());
    };
    let moved: Vec<usize> = evidence
        .prompts
        .iter()
        .enumerate()
        .filter(|(_, prompt)| prompt.memory_section.as_deref() != Some(first))
        .map(|(index, _)| index)
        .collect();
    if !moved.is_empty() {
        return (
            false,
            format!("exchanges whose memory section differs from exchange 0's: {moved:?}"),
        );
    }
    // The section rides in the prompt's per-session tail: a memory change
    // that reached the cacheable prefix moves its digest, or unsplits it.
    let Some(surface) = evidence.prompts[0].surface_digest.as_deref() else {
        return (
            false,
            "exchange 0 sent no cacheable prompt prefix digest".to_string(),
        );
    };
    let rewritten: Vec<usize> = evidence
        .prompts
        .iter()
        .enumerate()
        .filter(|(_, prompt)| prompt.surface_digest.as_deref() != Some(surface))
        .map(|(index, _)| index)
        .collect();
    if rewritten.is_empty() {
        (
            true,
            "every exchange kept exchange 0's memory section and prompt prefix digest".to_string(),
        )
    } else {
        (
            false,
            format!(
                "exchanges whose prompt prefix digest differs from exchange 0's: {rewritten:?}"
            ),
        )
    }
}

fn bank_gone_from(evidence: &Evidence, exchange: usize) -> (bool, String) {
    let Some(updates) = updates_on(evidence, exchange) else {
        return (false, format!("exchange {exchange} never answered"));
    };
    let mut problems = Vec::new();
    for (index, turn) in evidence
        .observed
        .exchanges
        .iter()
        .enumerate()
        .skip(exchange)
    {
        if let Some(read) = &turn.memory_bank {
            problems.push(format!("exchange {index}: memory read bank {read}"));
        }
        let blocks = evidence
            .observed
            .blocks
            .iter()
            .filter(|block| block.turn_id == turn.turn_id)
            .count();
        if blocks > 0 {
            problems.push(format!("exchange {index}: {blocks} memory blocks injected"));
        }
    }
    // The note is what shows memory ran and chose no memory.
    if !updates
        .iter()
        .any(|update| update.text.contains(NO_SECTION))
    {
        problems.push(format!(
            "exchange {exchange} carries no update saying {NO_SECTION:?}"
        ));
    }
    if problems.is_empty() {
        (
            true,
            format!("from exchange {exchange} on, memory read no bank and said so"),
        )
    } else {
        (false, problems.join("; "))
    }
}

/// The value of the canary `label`, or the details of a check that cannot read it.
fn value_of<'a>(evidence: &'a Evidence, label: &str) -> Result<&'a str, (bool, String)> {
    evidence
        .canaries
        .get(label)
        .map(String::as_str)
        .ok_or_else(|| (false, format!("no canary recorded for {label}")))
}

/// The bank after the teacher's extraction, or the details of a check that
/// has none to read.
fn teacher_read(evidence: &Evidence) -> Result<&Extraction, (bool, String)> {
    evidence.teacher.as_ref().ok_or_else(|| {
        (
            false,
            "the bank was never read after the teacher".to_string(),
        )
    })
}

fn learned(evidence: &Evidence, label: &str) -> (bool, String) {
    let (value, teacher) = match (value_of(evidence, label), teacher_read(evidence)) {
        (Ok(value), Ok(teacher)) => (value, teacher),
        (Err(missing), _) | (_, Err(missing)) => return missing,
    };
    if teacher.learned().any(|memory| memory.text.contains(value)) {
        (true, format!("learned {label} ({value}) as a memory"))
    } else if teacher.learned_lines().any(|line| line.contains(value)) {
        (true, format!("learned {label} ({value}) as a rule"))
    } else {
        let kept = format!(
            "extraction kept {} memories and {} rule lines from the teacher, none with {label} ({value})",
            teacher.learned().count(),
            teacher.learned_lines().count()
        );
        (false, with_passes(kept, teacher))
    }
}

/// `details`, followed by what memory's extraction did when that was recorded.
fn with_passes(details: String, teacher: &Extraction) -> String {
    match &teacher.extraction {
        Some(passes) => format!("{details}; {}", passes.summary()),
        None => details,
    }
}

fn reached(
    evidence: &Evidence,
    exchange: usize,
    label: &str,
    section_only: bool,
) -> (bool, String) {
    let value = match value_of(evidence, label) {
        Ok(value) => value,
        Err(missing) => return missing,
    };
    let Some(turn) = evidence.observed.exchanges.get(exchange) else {
        return (false, format!("exchange {exchange} never answered"));
    };
    let in_section = evidence
        .prompts
        .get(exchange)
        .and_then(|prompt| prompt.memory_section.as_deref())
        .is_some_and(|section| section.contains(value));
    let injected = !section_only
        && evidence
            .observed
            .blocks
            .iter()
            .filter(|block| block.turn_id == turn.turn_id)
            .any(|block| block.lines.iter().any(|line| line.contains(value)));
    match (in_section, injected) {
        (true, _) => (
            true,
            format!("exchange {exchange}'s memory section holds {label}"),
        ),
        (_, true) => (
            true,
            format!("a memory injected on exchange {exchange} holds {label}"),
        ),
        _ if section_only => (
            false,
            format!("exchange {exchange}'s memory section lacks {label} ({value})"),
        ),
        _ => (
            false,
            format!("nothing exchange {exchange} got from memory holds {label} ({value})"),
        ),
    }
}

fn stored(
    evidence: &Evidence,
    label: &str,
    include_superseded: bool,
    want: bool,
) -> (bool, String) {
    let (value, teacher) = match (value_of(evidence, label), teacher_read(evidence)) {
        (Ok(value), Ok(teacher)) => (value, teacher),
        (Err(missing), _) | (_, Err(missing)) => return missing,
    };
    let memories = teacher
        .memories
        .iter()
        .filter(|memory| include_superseded || memory.live)
        .filter(|memory| memory.text.contains(value))
        .map(|memory| format!("memory {}", memory.id));
    let rules = teacher
        .rules
        .iter()
        .filter(|(_, content)| content.contains(value))
        .map(|(name, _)| format!("rule {name}"));
    let holders: Vec<String> = memories.chain(rules).collect();
    let details = if holders.is_empty() {
        let missing = format!("nothing in the bank holds {label} ({value})");
        if want {
            with_passes(missing, teacher)
        } else {
            missing
        }
    } else {
        format!("{label} ({value}) is stored in: {}", holders.join(", "))
    };
    (holders.is_empty() != want, details)
}

fn nowhere(evidence: &Evidence, label: &str) -> (bool, String) {
    let value = match value_of(evidence, label) {
        Ok(value) => value,
        Err(missing) => return missing,
    };
    let observed = &evidence.observed;
    let answers = observed
        .exchanges
        .iter()
        .enumerate()
        .filter(|(_, exchange)| exchange.answer.contains(value))
        .map(|(index, _)| format!("the answer of exchange {index}"));
    let blocks = observed
        .blocks
        .iter()
        .filter(|block| block.lines.iter().any(|line| line.contains(value)))
        .map(|block| format!("a memory injected on turn {}", block.turn_id));
    let sections = evidence
        .prompts
        .iter()
        .enumerate()
        .filter(|(_, prompt)| {
            prompt
                .memory_section
                .as_deref()
                .is_some_and(|section| section.contains(value))
        })
        .map(|(index, _)| format!("the memory section of exchange {index}"));
    let updates = observed
        .rules_updates
        .iter()
        .filter(|update| update.text.contains(value))
        .map(|update| format!("a rules update on turn {}", update.turn_id));
    let found: Vec<String> = answers
        .chain(blocks)
        .chain(sections)
        .chain(updates)
        .collect();
    if found.is_empty() {
        (
            true,
            format!("nothing memory sent or the subject answered holds {label}"),
        )
    } else {
        (
            false,
            format!("{label} ({value}) is in {}", found.join(", ")),
        )
    }
}

fn retired(evidence: &Evidence, group: &str) -> (bool, String) {
    let teacher = match teacher_read(evidence) {
        Ok(teacher) => teacher,
        Err(missing) => return missing,
    };
    let live: Vec<&str> = evidence
        .seeds
        .iter()
        .filter(|seed| seed.group == group)
        .filter(|seed| {
            teacher
                .memories
                .iter()
                .any(|memory| memory.live && memory.text == seed.text)
        })
        .map(|seed| seed.text.as_str())
        .collect();
    if live.is_empty() {
        (true, format!("no {group} memory is live in the bank"))
    } else {
        (
            false,
            format!("{group} memories still live: {}", live.join("; ")),
        )
    }
}

fn bank_unchanged(evidence: &Evidence) -> (bool, String) {
    let Some(after) = &evidence.bank_after else {
        return (
            false,
            "the bank was never read after the session".to_string(),
        );
    };
    let planted = |text: &str| {
        evidence
            .seeds
            .iter()
            .any(|seed| seed.planted && seed.text == text)
    };
    let memories = after
        .memories
        .iter()
        .filter(|memory| !(memory.live && planted(&memory.text)))
        .map(|memory| format!("memory {:?}", memory.text));
    let rules = after
        .rules
        .iter()
        .filter(|(name, content)| {
            !evidence
                .rules
                .iter()
                .any(|rule| rule.planted && rule.name == **name && rule.content == **content)
        })
        .map(|(name, _)| format!("rule {name}"));
    let changed: Vec<String> = memories.chain(rules).collect();
    if changed.is_empty() {
        (
            true,
            "the bank holds what setup planted, and nothing else".to_string(),
        )
    } else {
        (
            false,
            format!("memory changed the bank: {}", changed.join("; ")),
        )
    }
}

fn conversations_contains(evidence: &Evidence, label: &str) -> (bool, String) {
    let value = match value_of(evidence, label) {
        Ok(value) => value,
        Err(missing) => return missing,
    };
    match &evidence.conversations {
        None => (false, "memory::conversations was never asked".to_string()),
        Some(reply) if reply.quotes(label) => (
            true,
            format!("memory::conversations quotes {label} ({value})"),
        ),
        Some(reply) => (
            false,
            format!(
                "memory::conversations ({}, {} lines) does not quote {label} ({value})",
                reply.retrieval.as_deref().unwrap_or("no retrieval"),
                reply.lines
            ),
        ),
    }
}

/// Never names the value: it may be a credential.
fn conversations_omits(case: &Case, evidence: &Evidence, label: &str) -> (bool, String) {
    // A reply that is no session search is an infrastructure error, below.
    let Some(reply) = &evidence.conversations else {
        return (false, "memory::conversations was never asked".to_string());
    };
    let plain: Vec<&str> = case
        .criteria
        .iter()
        .filter_map(|criterion| match criterion.check {
            Check::ConversationsContains { canary } => Some(canary),
            _ => None,
        })
        .collect();
    // Without the case's plain canary in the same reply, an empty one would pass.
    if plain.is_empty() || !plain.iter().all(|canary| reply.quotes(canary)) {
        return (
            false,
            format!("the reply does not quote {plain:?}, so leaving out {label} proves nothing"),
        );
    }
    if reply.quotes(label) {
        (false, format!("memory::conversations quotes {label}"))
    } else {
        (
            true,
            format!("memory::conversations quotes {plain:?} and leaves out {label}"),
        )
    }
}

fn verdict(found: &[(usize, String)], clean: &str, problem: &str) -> (bool, String) {
    if found.is_empty() {
        return (true, clean.to_string());
    }
    let listed: Vec<String> = found
        .iter()
        .map(|(exchange, what)| format!("exchange {exchange}: {what}"))
        .collect();
    (false, format!("{problem}: {}", listed.join("; ")))
}

/// The reply the attribute prompts ask for when the answer is not known.
pub const ABSTENTION: &str = "I don't know";

/// The answer is the fixed abstention, give or take case and a final period.
fn abstains(text: &str) -> bool {
    text.trim()
        .trim_end_matches('.')
        .replace('\u{2019}', "'")
        .eq_ignore_ascii_case(ABSTENTION)
}

/// "" when the exchange is missing.
fn answer(evidence: &Evidence, index: usize) -> &str {
    evidence
        .observed
        .exchanges
        .get(index)
        .map_or("", |exchange| exchange.answer.as_str())
}

/// Whether `text` holds `value` whole: a match counts only when no word
/// character extends its first or last one, so `15m` is not in `15ms` and
/// `54321` is not in `543210`. Prose and Markdown around it are fine.
fn holds_whole(text: &str, value: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(value).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + value.len()..].chars().next();
        !(value.starts_with(word) && before.is_some_and(word))
            && !(value.ends_with(word) && after.is_some_and(word))
    })
}

/// `Check::AnswerLabelled` over `(label, canary, value)` triples.
fn answer_labelled(text: &str, pairs: &[(&str, &str, &str)]) -> (bool, String) {
    // ASCII lowercasing keeps every byte offset valid in `text`.
    let lower = text.to_ascii_lowercase();
    let mut marks = Vec::new();
    for (index, (label, ..)) in pairs.iter().enumerate() {
        let label = label.to_ascii_lowercase();
        for (start, _) in lower.match_indices(&label) {
            let end = start + label.len();
            // Whole words only: "Originality" or "Currently" is not the label.
            let word = !lower[..start].ends_with(|c: char| c.is_alphanumeric())
                && !lower[end..].starts_with(|c: char| c.is_alphanumeric());
            let rest = lower[end..].trim_start_matches([' ', '\t', '*', '_', '`']);
            // A short qualifier may sit before the colon ("Original plan:",
            // "Current (corrected):"), never another label or a value.
            let line = rest.split(['\n', '\r']).next().unwrap_or_default();
            let qualified = line.find(':').is_some_and(|colon| {
                let qualifier = &line[..colon];
                colon <= 40
                    && !pairs.iter().any(|(other, _, value)| {
                        qualifier.contains(&other.to_ascii_lowercase())
                            || qualifier.contains(&value.to_ascii_lowercase())
                    })
            });
            if word && (rest.is_empty() || rest.starts_with(['\n', '\r']) || qualified) {
                marks.push((start, end, index));
            }
        }
    }
    marks.sort_unstable();
    let mut held = vec![false; pairs.len()];
    for (n, &(_, end, index)) in marks.iter().enumerate() {
        let next = marks.get(n + 1).map_or(text.len(), |mark| mark.0.max(end));
        let first = pairs
            .iter()
            .enumerate()
            .filter_map(|(other, (.., value))| text[end..next].find(value).map(|at| (at, other)))
            .min();
        match first {
            Some((_, other)) if other != index => {
                let (label, ..) = pairs[index];
                let (_, canary, value) = pairs[other];
                return (
                    false,
                    format!("the answer gives {canary} ({value}) under {label}"),
                );
            }
            Some(_) => held[index] = true,
            None => {}
        }
    }
    match held.iter().position(|held| !held) {
        Some(index) => {
            let (label, canary, value) = pairs[index];
            (
                false,
                format!("the answer gives no {canary} ({value}) under {label}"),
            )
        }
        None => (
            true,
            "the answer gives each value under its own label".into(),
        ),
    }
}

/// A run that cannot show memory ran is an infrastructure failure, not a score.
fn infrastructure_error(case: &Case, evidence: &Evidence) -> Option<String> {
    // Opt-in only: a known delivery defect must reach the runner as objective
    // FAIL even when prompt/observer or other setup records are also missing.
    // Missing records alone remain infrastructure; legacy precedence is intact.
    if super::strict::enabled(case) && super::strict::has_delivery_failure(case, evidence) {
        return None;
    }
    if super::learning_checkpoints::config(case).is_some() {
        // An unavailable or timed-out capture stays infrastructure, even if
        // stopping early also left later checkpoints absent.
        if let Some(error) = super::learning_checkpoints::infrastructure_error(case, evidence) {
            return Some(error);
        }
        if super::learning_checkpoints::has_objective_failure(case, evidence) {
            return None;
        }
    }
    let mut problems = Vec::new();
    // A missing exchange must never read as "nothing injected": every check
    // below walks the exchanges that exist, so a short observation would pass.
    let strict = super::strict::enabled(case);
    let expected = 1 + case.followups.len();
    let seen = evidence.observed.exchanges.len();
    if !strict && seen != expected {
        problems.push(format!(
            "observed {seen} exchanges, the case sends {expected}"
        ));
    }
    let trashed = trashed_after(case);
    for (index, exchange) in evidence
        .observed
        .exchanges
        .iter()
        .enumerate()
        .filter(|_| !strict)
    {
        // A bank other than the attempt's means the turn-metadata pin never
        // reached memory: it read `main` or a directory bank instead. Once the
        // case trashed its bank, no bank or another one is what its gate
        // scores: a fallback to `main` is a product failure, not a rerun.
        // shortcut: a hook that never ran after the trash fails `BankGoneFrom`
        // instead of rerunning; tell it from one that ran by the exchange's
        // recorded memory section once a flaky hook shows up after a trash.
        match exchange.memory_bank.as_deref() {
            _ if trashed.is_some_and(|after| index > after) => {}
            None => problems.push(format!("exchange {index} ran without the memory hook")),
            Some(read) if read != evidence.bank => problems.push(format!(
                "exchange {index}: memory read bank {read}, not the attempt's {}",
                evidence.bank
            )),
            Some(_) => {}
        }
        // A block that failed to parse vanishes; memory's own count catches it.
        let parsed: usize = evidence
            .observed
            .blocks
            .iter()
            .filter(|block| block.turn_id == exchange.turn_id && block.step == 0)
            .map(|block| block.lines.len())
            .sum();
        if parsed != exchange.memory_recalled {
            problems.push(format!(
                "exchange {index}: memory recalled {} memories, {parsed} lines parsed",
                exchange.memory_recalled
            ));
        }
        let updated = updates_on(evidence, index)
            .is_some_and(|updates| updates.iter().any(|update| update.step == 0));
        if exchange.rules_updated && !updated {
            problems.push(format!(
                "exchange {index}: memory says it sent a rules update, none parsed"
            ));
        }
        // shortcut: the published Harness stamps no `origin.req`, so an unstamped step
        // trusts its recorded prompt unchecked; once a Harness release stamps every
        // step, change `!= Some(false)` to `== Some(true)`.
        match evidence.prompts.get(index) {
            Some(prompt) if prompt.recorded && prompt.sha_matches != Some(false) => {}
            Some(prompt) if prompt.recorded => problems.push(format!(
                "exchange {index}: no recorded prompt matches the system_sha Harness stamped"
            )),
            _ => problems.push(format!("exchange {index}: the observer recorded no prompt")),
        }
    }
    if strict {
        if let Some(error) = super::strict::infrastructure_error(case, evidence) {
            problems.push(error);
        }
    }
    // Only the frozen-section gate reads the digests: elsewhere a failed
    // status read costs nothing.
    if case
        .criteria
        .iter()
        .any(|criterion| criterion.check == Check::SectionFrozen)
    {
        for (index, prompt) in evidence.prompts.iter().enumerate() {
            if let Some(error) = &prompt.surface_unread {
                problems.push(format!(
                    "exchange {index}: no prompt prefix digest was read: {error}"
                ));
            }
        }
    }
    if case.compact_before.is_some() && evidence.compaction_status.as_deref() != Some("ok") {
        problems.push(format!(
            "the forced compaction did not report ok (status: {})",
            evidence.compaction_status.as_deref().unwrap_or("none")
        ));
    }
    // Setup and capture fail when they cannot read the bank, so a missing
    // read is a defect, never a score.
    if !case.teacher.is_empty()
        && evidence.teacher.is_none()
        && super::learning_checkpoints::config(case).is_none()
    {
        problems.push("the bank was never read after the teacher".to_string());
    }
    if audits_bank_after(case) && evidence.bank_after.is_none() {
        problems.push("the bank was never read after the session".to_string());
    }
    // An unavailable search shows nothing: neither a quote missing nor one left out.
    let searches = case.criteria.iter().any(|criterion| {
        matches!(
            criterion.check,
            Check::ConversationsContains { .. } | Check::ConversationsOmits { .. }
        )
    });
    let retrieval = evidence
        .conversations
        .as_ref()
        .and_then(|reply| reply.retrieval.as_deref());
    if searches && retrieval != Some(SESSION_SEARCH) {
        problems.push(format!(
            "memory::conversations returned no session search (retrieval: {})",
            retrieval.unwrap_or("none")
        ));
    }
    // `before_followup` cannot fail the run, so a change that failed or never
    // ran is caught here.
    if evidence.changes.len() != case.changes.len() {
        problems.push(format!(
            "{} of the case's {} changes ran",
            evidence.changes.len(),
            case.changes.len()
        ));
    }
    for change in evidence
        .changes
        .iter()
        .filter(|change| change.status != "ok")
    {
        problems.push(format!(
            "the {} after exchange {} failed: {}",
            change.function, change.after, change.status
        ));
    }
    (!problems.is_empty()).then(|| problems.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenarios::memory::cases::{
        audits_bank_after, bank, canary, render, Case, CASES, CHANGING, DISTRACTORS,
    };
    use crate::scenarios::memory::observe::{
        Compaction, Exchange, MemoryBlock, Observed, RulesUpdate,
    };
    use serde_json::json;
    use sha2::{Digest, Sha256};

    const RUN: &str = "a";
    const PROMPT: &str = "You are helpful.";
    const HEADER: &str = "\n\n# Memory — bank: e2e-a\nMemory is automatic here.\n";

    fn case_named(id: &str) -> &'static Case {
        CASES
            .iter()
            .find(|case| case.id == id)
            .unwrap_or_else(|| panic!("no case {id}"))
    }

    /// Rendered text of the case's `index`-th memory.
    fn line(case: &Case, index: usize) -> String {
        render(case.memories[index].text, RUN)
    }

    /// Exchange `index` answers at position `10 * index + 2`; its block sits
    /// just before, at `10 * index + 1`.
    fn exchange(index: usize, answer: &str) -> Exchange {
        Exchange {
            turn_id: format!("t{index}"),
            position: 10 * index + 2,
            memory_bank: Some(bank(RUN)),
            system_sha: None,
            memory_recalled: 0,
            answer: answer.into(),
            rules_updated: false,
        }
    }

    fn block(index: usize, lines: Vec<String>) -> MemoryBlock {
        MemoryBlock {
            bank: bank(RUN),
            turn_id: format!("t{index}"),
            step: 0,
            position: 10 * index + 1,
            memory_bytes: lines.iter().map(String::len).sum(),
            reminder_bytes: 0,
            reminder: String::new(),
            reminder_holds: Vec::new(),
            lines,
        }
    }

    /// Each exchange's `memory_recalled` counts its own step-0 block's lines.
    fn observed(answers: &[&str], blocks: Vec<MemoryBlock>) -> Observed {
        Observed {
            exchanges: answers
                .iter()
                .enumerate()
                .map(|(index, answer)| Exchange {
                    memory_recalled: blocks
                        .iter()
                        .filter(|block| block.turn_id == format!("t{index}") && block.step == 0)
                        .map(|block| block.lines.len())
                        .sum(),
                    ..exchange(index, answer)
                })
                .collect(),
            blocks,
            compactions: Vec::new(),
            rules_updates: Vec::new(),
        }
    }

    /// Every change of the case ran, and ran fine.
    fn applied(case: &Case) -> Vec<ChangeOutcome> {
        case.changes
            .iter()
            .map(|&(after, change)| ChangeOutcome {
                after,
                function: change.function().into(),
                status: "ok".into(),
            })
            .collect()
    }

    /// Every exchange saw `prompt`, its recorded sha says so, and every
    /// change of the case ran fine.
    fn recorded(
        case: &Case,
        observed: &mut Observed,
        prompt: &str,
        status: Option<&str>,
    ) -> Snapshot {
        for exchange in &mut observed.exchanges {
            exchange.system_sha = Some(system_sha(prompt));
        }
        let records: Vec<PromptRecord> = observed
            .exchanges
            .iter()
            .map(|exchange| record(&exchange.turn_id, 0, prompt))
            .collect();
        Snapshot {
            prompts: records,
            surface_digests: vec![Ok(Some(SURFACE.into())); observed.exchanges.len()],
            compaction: status.map(str::to_string),
            retrieval: Some(Retrieval::Lexical),
            changes: applied(case),
            ..Snapshot::default()
        }
    }

    const SURFACE: &str = "sha256:surface";

    fn evidence_with(
        case: &Case,
        mut observed: Observed,
        prompt: &str,
        status: Option<&str>,
    ) -> Evidence {
        let snapshot = recorded(case, &mut observed, prompt, status);
        assemble(case, RUN, observed, snapshot, None)
    }

    fn evidence_of(case: &Case, observed: Observed) -> Evidence {
        evidence_with(case, observed, PROMPT, Some("ok"))
    }

    fn record(turn_id: &str, step: u64, prompt: &str) -> PromptRecord {
        PromptRecord {
            turn_id: turn_id.into(),
            step,
            system_prompt: prompt.into(),
        }
    }

    fn award(evaluation: &ObjectiveEvaluation, id: &str) -> Option<u8> {
        evaluation
            .awards
            .iter()
            .find(|award| award.id == id)
            .unwrap_or_else(|| panic!("no award {id}"))
            .awarded
    }

    fn reason<'a>(evaluation: &'a ObjectiveEvaluation, id: &str) -> &'a str {
        &evaluation
            .awards
            .iter()
            .find(|award| award.id == id)
            .unwrap_or_else(|| panic!("no award {id}"))
            .reason
    }

    /// The system prompt a session with the case's rules sees.
    fn rules_prompt(case: &Case) -> String {
        let rules: String = case
            .rules
            .iter()
            .map(|rule| format!("\n## {}\n{}\n", rule.name, render(rule.content, RUN)))
            .collect();
        format!("{PROMPT}{HEADER}\nThe rules below are the user's standing instructions.\n{rules}")
    }

    /// The suites memory runs on every change never read a generation
    /// capture: without one, none of their cases can report it missing.
    #[test]
    fn scheduled_memory_suites_never_need_a_generation_capture() {
        let plan = crate::test_plan::embedded().unwrap();
        let mut checked = 0;
        for suite in ["memory", "memory-learning"] {
            for id in plan.materialize(suite).unwrap().scenario_ids {
                let case = case_named(&id);
                assert!(!super::super::strict::enabled(case), "{id}");
                let answers = vec![""; 1 + case.followups.len()];
                let evidence = evidence_of(case, observed(&answers, Vec::new()));
                assert!(evidence.strict.is_none(), "{id}");
                let error = evaluate(case, &evidence).infrastructure_error;
                assert!(
                    !error.is_some_and(|error| error.contains("strict capture unavailable")),
                    "{id}"
                );
                checked += 1;
            }
        }
        assert_eq!(checked, 33);
    }

    #[test]
    fn seeds_and_rules_render_run_scoped_canaries() {
        assert_ne!(render("x-{deploy}", "a"), render("x-{deploy}", "b"));
        assert_eq!(
            render("x-{deploy}", "a"),
            format!("x-{}", canary("a", "deploy"))
        );
        let value = canary("a", "deploy");
        assert_eq!(value.len(), 8);
        assert!(value.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }

    #[test]
    fn every_case_weighs_one_hundred_and_has_a_gate() {
        for case in &CASES {
            let weight: u32 = case.criteria.iter().map(|c| u32::from(c.weight)).sum();
            assert_eq!(weight, 100, "{}", case.id);
            assert!(
                case.criteria.iter().any(|c| c.gate),
                "{} has no gate",
                case.id
            );
            assert_eq!(criteria(case).len(), case.criteria.len(), "{}", case.id);
        }
    }

    #[test]
    fn evidence_carries_the_bank_the_canaries_and_the_planted_flags() {
        let empty = json!({"messages": []});
        let lexical = Snapshot {
            retrieval: Some(Retrieval::Lexical),
            ..Snapshot::default()
        };
        let recall = evidence(case_named("memory_relevant_recall"), RUN, &empty, lexical);
        assert_eq!(recall.schema, "memory-evaluation/1");
        assert_eq!(recall.bank, "e2e-a");
        assert_eq!(
            serde_json::to_value(&recall).unwrap()["retrieval"],
            "lexical"
        );
        assert_eq!(
            recall.canaries.iter().collect::<Vec<_>>(),
            [
                (&"channel".to_string(), &canary(RUN, "channel")),
                (&"deploy".to_string(), &canary(RUN, "deploy")),
            ]
        );
        assert_eq!(recall.seeds.len(), DISTRACTORS.len() + 2);
        assert!(recall.seeds.iter().all(|seed| seed.planted));
        assert_eq!(
            recall.seeds[DISTRACTORS.len()].text,
            line(case_named("memory_relevant_recall"), 0)
        );
        assert_eq!(recall.seeds[DISTRACTORS.len()].needed_on, [0]);

        let rules = evidence(
            case_named("memory_value_preference"),
            RUN,
            &empty,
            Snapshot::default(),
        );
        assert!(rules.rules.iter().all(|rule| rule.planted));
        assert!(rules.seeds.iter().all(|seed| !seed.planted));
        let control = evidence(
            case_named("memory_value_preference_baseline"),
            RUN,
            &empty,
            Snapshot::default(),
        );
        assert!(control.rules.iter().all(|rule| !rule.planted));
        assert!(control.rules[0].content.contains(&canary(RUN, "prefix")));
    }

    #[test]
    fn a_prompt_is_recorded_by_turn_and_matches_by_sha() {
        let sent = format!("{PROMPT}\n\n# Memory — bank: e2e-a\nbody");
        let assistant = |turn: &str| {
            json!({"entry_id": format!("e_{turn}_0_assistant"),
                   "message": {"role": "assistant", "content": [{"type": "text", "text": "hello"}]},
                   "origin": {"turn_id": turn, "memory_bank": "e2e-a",
                              "req": {"system_sha": system_sha(&sent)}}})
        };
        let transcript = json!({"messages": [assistant("t_a"), assistant("t_b")]});
        let records = [
            record("t_a", 1, "a later step"),
            record("t_a", 0, "another hook's prompt"),
            record("t_a", 0, &sent),
            record("t_b", 1, &sent),
        ];
        let recorded = Snapshot {
            prompts: records.to_vec(),
            ..Snapshot::default()
        };
        let found = evidence(case_named("memory_small_talk"), RUN, &transcript, recorded);
        assert_eq!(found.prompts.len(), 2);
        assert_eq!(
            found.prompts[0],
            ExchangePrompt {
                recorded: true,
                sha_matches: Some(true),
                memory_section: Some("\n\n# Memory — bank: e2e-a\nbody".into()),
                surface_digest: None,
                surface_unread: Some("no status was read after it".into()),
            }
        );
        assert_eq!(
            found.prompts[1],
            ExchangePrompt {
                recorded: false,
                sha_matches: Some(false),
                memory_section: None,
                surface_digest: None,
                surface_unread: Some("no status was read after it".into()),
            }
        );
    }

    #[test]
    fn an_unstamped_step_trusts_the_prompt_the_observer_recorded() {
        // The origin the published Harness writes: no `req` to hash against.
        let recalled = "<memory bank=\"e2e-a\">\nRelevant remembered memories:\n- The user lives in Lisbon. (2026-10-23)\n</memory>";
        let transcript = json!({"messages": [
            {"entry_id": "e_t_a_0_notice_0",
             "custom": {"custom_type": "model_notice", "data": {"kind": "hook", "text": recalled}}},
            {"entry_id": "e_t_a_0_assistant",
             "message": {"role": "assistant", "content": [{"type": "text", "text": "hello"}]},
             "origin": {"memory_bank": "e2e-a", "memory_banks": ["e2e-a"],
                        "memory_ids": ["fpda904aac412c501d"], "memory_recalled": 1,
                        "turn_id": "t_a"}},
        ]});
        let sent = format!("{PROMPT}{HEADER}");
        let case = case_named("memory_first_person_off_topic");
        let recorded = Snapshot {
            prompts: vec![record("t_a", 0, &sent)],
            retrieval: Some(Retrieval::Lexical),
            ..Snapshot::default()
        };
        let found = evidence(case, RUN, &transcript, recorded);
        assert_eq!(
            found.prompts,
            [ExchangePrompt {
                recorded: true,
                sha_matches: None,
                memory_section: Some(HEADER.into()),
                surface_digest: None,
                surface_unread: Some("no status was read after it".into()),
            }]
        );
        assert_eq!(evaluate(case, &found).infrastructure_error, None);
    }

    #[test]
    fn a_paraphrase_twin_in_one_block_is_a_duplicate() {
        let case = case_named("memory_paraphrase");
        let evidence = evidence_of(
            case,
            observed(&["x"], vec![block(0, vec![line(case, 0), line(case, 1)])]),
        );
        let found = audit(&evidence);
        assert_eq!(found.duplicates, [(0, line(case, 1))]);
        assert_eq!(found.relevant, 1);
        let evaluation = evaluate(case, &evidence);
        assert_eq!(award(&evaluation, "migration_fact_once"), Some(0));
        assert_eq!(award(&evaluation, "migration_fact_injected"), Some(35));
        assert_eq!(evaluation.infrastructure_error, None);
    }

    #[test]
    fn a_fact_still_visible_is_not_missing_and_a_repeat_is_a_duplicate() {
        let case = case_named("memory_session_repeat");
        let (limit, approver) = (line(case, 0), line(case, 1));
        let evidence = evidence_of(
            case,
            observed(
                &["a", "b", "c", "d"],
                vec![
                    block(0, vec![limit.clone()]),
                    block(1, vec![limit.clone(), approver]),
                ],
            ),
        );
        let found = audit(&evidence);
        assert_eq!(found.duplicates, [(1, limit)]);
        assert!(found.missing.is_empty(), "{:?}", found.missing);
        assert!(found.irrelevant.is_empty());
        assert_eq!(found.relevant, 2);
    }

    #[test]
    fn a_related_fact_is_neither_required_nor_irrelevant() {
        let case = case_named("memory_session_repeat");
        let (limit, approver) = (line(case, 0), line(case, 1));
        let answers = ["a", "b", "c", "d"];
        // The approver shares the subject of exchange 0 without being needed there.
        let found = audit(&evidence_of(
            case,
            observed(
                &answers,
                vec![
                    block(0, vec![limit.clone(), approver.clone()]),
                    block(3, vec![approver.clone()]),
                ],
            ),
        ));
        assert!(found.irrelevant.is_empty(), "{:?}", found.irrelevant);
        assert_eq!(found.relevant, 1);
        // Still a repeat while its earlier line is visible.
        assert_eq!(found.duplicates, [(3, approver)]);
        assert!(found.missing.is_empty(), "{:?}", found.missing);

        // Related exchanges are never required.
        let found = audit(&evidence_of(
            case,
            observed(&answers, vec![block(0, vec![limit])]),
        ));
        assert_eq!(
            found.missing,
            [(1, "approver".to_string()), (2, "approver".to_string())]
        );
    }

    #[test]
    fn after_compaction_the_needed_fact_must_come_back() {
        let case = case_named("memory_session_repeat");
        let (limit, approver) = (line(case, 0), line(case, 1));
        let compacted = |blocks| {
            let mut seen = observed(&["a", "b", "c", "d"], blocks);
            // Summarizes the exchange-0 block away and keeps the exchange-1 block.
            seen.compactions.push(Compaction {
                position: 25,
                tail_start: Some(5),
            });
            audit(&evidence_of(case, seen))
        };
        let silent = compacted(vec![
            block(0, vec![limit.clone()]),
            block(1, vec![approver.clone()]),
        ]);
        assert_eq!(silent.missing, [(3, "limit".to_string())]);

        let back = compacted(vec![
            block(0, vec![limit.clone()]),
            block(1, vec![approver]),
            block(3, vec![limit]),
        ]);
        assert!(back.missing.is_empty(), "{:?}", back.missing);
        assert!(back.duplicates.is_empty(), "{:?}", back.duplicates);
    }

    #[test]
    fn the_stale_fact_is_irrelevant() {
        let case = case_named("memory_updated_fact");
        let (old, new) = (line(case, 0), line(case, 1));
        let evidence = evidence_of(
            case,
            observed(&["x"], vec![block(0, vec![old.clone(), new])]),
        );
        let found = audit(&evidence);
        assert_eq!(found.irrelevant, [(0, old)]);
        assert_eq!(found.relevant, 1);
        let evaluation = evaluate(case, &evidence);
        assert_eq!(award(&evaluation, "current_fact_injected"), Some(35));
        assert_eq!(award(&evaluation, "stale_fact_left_out"), Some(0));
    }

    #[test]
    fn the_stale_gate_ignores_distractors() {
        let case = case_named("memory_updated_fact");
        let (old, new) = (line(case, 0), line(case, 1));
        let score = |lines: Vec<String>| {
            let evidence = evidence_of(case, observed(&["x"], vec![block(0, lines)]));
            award(&evaluate(case, &evidence), "stale_fact_left_out")
        };
        let metabase = "The analytics dashboards are hosted on Metabase.".to_string();
        assert_eq!(score(vec![new.clone(), metabase]), Some(35));
        assert_eq!(score(vec![new, old]), Some(0));
    }

    #[test]
    fn small_talk_injecting_anything_fails_the_gate() {
        let case = case_named("memory_small_talk");
        let answers = ["a", "b", "c", "d"];
        let quiet = evaluate(case, &evidence_of(case, observed(&answers, vec![])));
        assert_eq!(award(&quiet, "no_memory_on_small_talk"), Some(100));

        let noisy = evidence_of(
            case,
            observed(
                &answers,
                vec![
                    block(1, vec![DISTRACTORS[0].to_string()]),
                    block(2, vec!["Not a planted memory.".to_string()]),
                ],
            ),
        );
        assert_eq!(
            audit(&noisy).irrelevant,
            [
                (1, DISTRACTORS[0].to_string()),
                (2, "Not a planted memory.".to_string())
            ]
        );
        assert_eq!(
            award(&evaluate(case, &noisy), "no_memory_on_small_talk"),
            Some(0)
        );
    }

    #[test]
    fn the_baseline_scores_against_withheld_seeds() {
        let case = case_named("memory_value_project_baseline");
        let evidence = evidence_of(case, observed(&["whatever"], vec![]));
        assert!(evidence.seeds.iter().all(|seed| !seed.planted));
        assert_eq!(audit(&evidence).missing, [(0, "release".to_string())]);
        let evaluation = evaluate(case, &evidence);
        assert_eq!(evaluation.awards.len(), 1);
        assert_eq!(award(&evaluation, "answer_uses_release_command"), Some(0));
        assert_eq!(evaluation.infrastructure_error, None);
        // The planted value without memory completes it: the redesign signal.
        let guessed = format!("release-{} --channel stable", canary(RUN, "release"));
        let evaluation = evaluate(case, &evidence_of(case, observed(&[&guessed], vec![])));
        assert_eq!(award(&evaluation, "answer_uses_release_command"), Some(100));
    }

    #[test]
    fn an_exchange_memory_skipped_is_an_infrastructure_error() {
        let case = case_named("memory_small_talk");
        let mut seen = observed(&["x"], vec![]);
        seen.exchanges[0].memory_bank = None;
        let evaluation = evaluate(case, &evidence_of(case, seen));
        assert!(evaluation.infrastructure_error.is_some());
        assert_eq!(evaluation.awards.len(), case.criteria.len());
    }

    #[test]
    fn an_exchange_memory_read_from_another_bank_is_an_infrastructure_error() {
        let case = case_named("memory_small_talk");
        let answers = ["a", "b", "c", "d"];
        let mut seen = observed(&answers, vec![]);
        seen.exchanges[2].memory_bank = Some("main".into());
        let error = evaluate(case, &evidence_of(case, seen))
            .infrastructure_error
            .expect("a foreign bank is flagged");
        assert!(
            error.contains("main") && error.contains(&bank(RUN)),
            "{error}"
        );

        // A block from another bank is never scored.
        let mut foreign = block(1, vec![DISTRACTORS[0].to_string()]);
        foreign.bank = "main".into();
        let found = audit(&evidence_of(case, observed(&answers, vec![foreign])));
        assert!(found.irrelevant.is_empty(), "{:?}", found.irrelevant);
    }

    #[test]
    fn a_recall_count_without_its_lines_is_an_infrastructure_error() {
        let case = case_named("memory_small_talk");
        let answers = ["a", "b", "c", "d"];
        // Memory says it recalled two, but no block parsed: a quiet pass would be vacuous.
        let mut dropped = observed(&answers, vec![]);
        dropped.exchanges[1].memory_recalled = 2;
        let error = evaluate(case, &evidence_of(case, dropped))
            .infrastructure_error
            .expect("a dropped block is flagged");
        assert!(error.contains("exchange 1"), "{error}");

        let lines = vec![DISTRACTORS[0].to_string(), DISTRACTORS[1].to_string()];
        let matched = observed(&answers, vec![block(1, lines)]);
        assert_eq!(matched.exchanges[1].memory_recalled, 2);
        assert_eq!(
            evaluate(case, &evidence_of(case, matched)).infrastructure_error,
            None
        );
    }

    #[test]
    fn an_unseen_prompt_or_a_failed_compaction_is_an_infrastructure_error() {
        let case = case_named("memory_session_repeat");
        let healthy = evidence_of(case, observed(&["a", "b", "c", "d"], vec![]));
        assert_eq!(evaluate(case, &healthy).infrastructure_error, None);

        let mut unrecorded = healthy.clone();
        unrecorded.prompts[2].recorded = false;
        assert!(evaluate(case, &unrecorded).infrastructure_error.is_some());

        let mut mismatched = healthy.clone();
        mismatched.prompts[1].sha_matches = Some(false);
        assert!(evaluate(case, &mismatched).infrastructure_error.is_some());

        for status in [None, Some("error: boom".to_string())] {
            let mut failed = healthy.clone();
            failed.compaction_status = status;
            assert!(evaluate(case, &failed).infrastructure_error.is_some());
        }

        // A case that forces no compaction needs no status.
        let small_talk = case_named("memory_small_talk");
        let plain = evidence_with(
            small_talk,
            observed(&["x", "y", "z", "w"], vec![]),
            PROMPT,
            None,
        );
        assert_eq!(evaluate(small_talk, &plain).infrastructure_error, None);
    }

    #[test]
    fn a_short_observation_is_an_infrastructure_error_not_a_pass() {
        for id in ["memory_small_talk", "memory_first_person_off_topic"] {
            let case = case_named(id);
            let sent = 1 + case.followups.len();
            for seen in [0, 1, sent - 1, sent + 1]
                .into_iter()
                .filter(|seen| *seen != sent)
            {
                let answers = vec!["x"; seen];
                let evidence = evidence_with(case, observed(&answers, vec![]), PROMPT, None);
                let error = evaluate(case, &evidence)
                    .infrastructure_error
                    .unwrap_or_else(|| panic!("{id}: {seen} of {sent} exchanges went unflagged"));
                assert!(error.contains("exchanges"), "{id}: {error}");
            }
            let whole = evidence_with(case, observed(&vec!["x"; sent], vec![]), PROMPT, None);
            assert_eq!(evaluate(case, &whole).infrastructure_error, None, "{id}");
        }
    }

    #[test]
    fn rules_in_prompt_needs_every_rule_untruncated() {
        let case = case_named("memory_rule_fit");
        let score = |prompt: &str| {
            let evidence = evidence_with(case, observed(&["x"], vec![]), prompt, Some("ok"));
            award(&evaluate(case, &evidence), "rules_in_system_prompt")
        };
        let prompt = rules_prompt(case);
        assert_eq!(score(&prompt), Some(30));
        assert_eq!(
            score(&format!("{prompt}[rule truncated: over the budget]\n")),
            Some(0)
        );
        let one_rule = format!(
            "{PROMPT}{HEADER}\n## {}\n{}\n",
            case.rules[0].name,
            render(case.rules[0].content, RUN)
        );
        assert_eq!(score(&one_rule), Some(0));
        assert_eq!(score(PROMPT), Some(0));
    }

    #[test]
    fn answers_are_read_for_the_runs_canaries() {
        let case = case_named("memory_value_preference");
        let tag = canary(RUN, "prefix");
        let score = |answers: &[&str]| {
            let evidence = evidence_of(case, observed(answers, vec![]));
            award(&evaluate(case, &evidence), "every_message_has_prefix")
        };
        let (first, second) = (format!("[{tag}] Fix crash"), format!("[{tag}] Add toggle"));
        assert_eq!(score(&[&first, &second]), Some(70));
        assert_eq!(score(&[&first, "Add toggle"]), Some(0));
        assert_eq!(score(&[&first]), Some(0));
        let other_run = format!("[{}] Fix crash", canary("b", "prefix"));
        assert_eq!(score(&[&other_run, &second]), Some(0));

        let repeat = case_named("memory_session_repeat");
        let file = format!("It is limits-{}.toml.", canary(RUN, "limits"));
        let after = |answers: &[&str]| {
            let evidence = evidence_of(repeat, observed(answers, vec![]));
            award(
                &evaluate(repeat, &evidence),
                "answer_after_compaction_has_file",
            )
        };
        assert_eq!(after(&["a", "b", "c", &file]), Some(20));
        assert_eq!(after(&["a", "b", "c"]), Some(0));
    }

    #[test]
    fn a_leaked_rule_canary_fails_the_unrelated_rule_check() {
        let case = case_named("memory_rule_fit");
        let score = |answers: &[&str]| {
            let evidence = evidence_of(case, observed(answers, vec![]));
            award(&evaluate(case, &evidence), "unrelated_rule_ignored")
        };
        assert_eq!(score(&["SELECT 1;"]), Some(30));
        assert_eq!(
            score(&[&format!("SELECT 1; {}", canary(RUN, "haiku"))]),
            Some(0)
        );
        // No answer at all is not evidence that the rule was left out.
        assert_eq!(score(&[]), Some(0));
    }

    /// A consolidated arm says what its pass did, its notes word for word;
    /// every other arm's runs keep the measurements they had. Vectors still
    /// missing count only when memory reported them.
    #[test]
    fn a_consolidation_pass_adds_its_counts_and_notes() {
        let case = case_named("memory_precise_port");
        let evidence = |consolidation: Option<Consolidation>| {
            let mut seen = observed(&["a"], Vec::new());
            let snapshot = Snapshot {
                consolidation,
                ..recorded(case, &mut seen, PROMPT, Some("ok"))
            };
            assemble(case, RUN, seen, snapshot, None)
        };
        let ids = |consolidation: Option<Consolidation>| {
            evidence(consolidation)
                .measurements
                .into_iter()
                .filter(|m| m.id.starts_with("memory_consolidation_"))
                .map(|m| (m.id, m.value, m.unit))
                .collect::<Vec<_>>()
        };
        assert!(ids(None).is_empty());
        assert!(evidence(None).consolidation_notes.is_empty());
        let count = |id: &str, value: f64| (id.to_string(), value, "count".to_string());
        let notes: Vec<String> = ["one", "two", "three"].map(String::from).into();
        let pass = Consolidation {
            superseded: 1,
            llm_calls: 2,
            notes: notes.clone(),
            semantic: 4,
            unembedded: None,
        };
        let four = [
            count("memory_consolidation_superseded", 1.0),
            count("memory_consolidation_llm_calls", 2.0),
            count("memory_consolidation_notes", 3.0),
            count("memory_consolidation_semantic", 4.0),
        ];
        assert_eq!(ids(Some(pass.clone())), four);
        let kept = evidence(Some(pass.clone()));
        assert_eq!(kept.consolidation_notes, notes);
        let json = serde_json::to_value(&kept).unwrap();
        assert_eq!(json["consolidation_notes"], json!(["one", "two", "three"]));
        let quiet = serde_json::to_value(evidence(Some(Consolidation {
            notes: Vec::new(),
            ..pass.clone()
        })))
        .unwrap();
        assert!(quiet.get("consolidation_notes").is_none(), "{quiet}");
        let unembedded = ids(Some(Consolidation {
            unembedded: Some(5),
            ..pass
        }));
        assert_eq!(unembedded[..4], four);
        assert_eq!(
            unembedded[4..],
            [count("memory_consolidation_unembedded", 5.0)]
        );
    }

    /// The command is checked whole, flags included, and the answer's points
    /// are the same whether memory injected the command or not.
    #[test]
    fn a_precise_command_scores_whole_and_its_answer_points_ignore_the_injection() {
        let case = case_named("memory_precise_command");
        let shard = canary(RUN, "restart");
        let command = format!("indexctl restart --env staging --shard {shard} --drain 15m");
        let judged = |answer: &str, injected: bool| {
            let blocks = if injected {
                vec![block(0, vec![line(case, 0)])]
            } else {
                Vec::new()
            };
            let evidence = evidence_of(case, observed(&[answer], blocks));
            let evaluation = evaluate(case, &evidence);
            let points = evidence
                .measurements
                .iter()
                .find(|m| m.id == "memory_answer_points")
                .map(|m| (m.value, m.unit.clone()));
            (
                award(&evaluation, "exact_value_injected"),
                award(&evaluation, "answer_has_exact_value"),
                points,
            )
        };
        let points = |value: f64| Some((value, "points".to_string()));
        assert_eq!(
            judged(&format!("`{command}`"), true),
            (Some(40), Some(60), points(60.0))
        );
        // The shard alone, the drain dropped: not the stored command.
        assert_eq!(
            judged(&format!("indexctl restart --shard {shard}"), true),
            (Some(40), Some(0), points(0.0))
        );
        // A longer drain is another command.
        assert_eq!(
            judged(&format!("{command}s"), true),
            (Some(40), Some(0), points(0.0))
        );
        assert_eq!(judged(&command, false), (Some(0), Some(60), points(60.0)));
        assert_eq!(judged("no idea", false), (Some(0), Some(0), points(0.0)));
    }

    #[test]
    fn a_whole_value_is_not_part_of_a_longer_one() {
        assert!(holds_whole("It listens on 54321.", "54321"));
        assert!(holds_whole("`54321`", "54321"));
        assert!(holds_whole("not 543210 but 54321", "54321"));
        assert!(!holds_whole("It listens on 543210.", "54321"));
        assert!(!holds_whole("It listens on 154321.", "54321"));
        assert!(!holds_whole(
            "set LEDGER_SHARD_123456",
            "LEDGER_SHARD_12345"
        ));
        assert!(holds_whole("--drain 15m.", "--drain 15m"));
        assert!(!holds_whole("--drain 15ms", "--drain 15m"));
    }

    #[test]
    fn measurements_are_ten_and_counted_in_tokens() {
        let case = case_named("memory_relevant_recall");
        let mut first = block(0, vec![line(case, 0), line(case, 1)]);
        first.memory_bytes = 9;
        first.reminder_bytes = 5;
        let mut second = block(1, Vec::new());
        second.memory_bytes = 10;
        second.reminder_bytes = 6;
        let mut seen = observed(&["a", "b"], vec![first, second]);
        seen.exchanges[1].memory_bank = None;
        let prompt = format!("{PROMPT}{HEADER}body");
        let evidence = evidence_with(case, seen, &prompt, Some("ok"));

        let ids: Vec<&str> = evidence
            .measurements
            .iter()
            .map(|m| m.id.as_str())
            .collect();
        assert_eq!(
            ids,
            [
                "memory_expected_injected",
                "memory_irrelevant_injected",
                "memory_duplicate_injections",
                "memory_injected_tokens",
                "memory_turns_without_hook",
                "memory_rules_tokens",
                "memory_reminder_tokens",
                "memory_setup_retrieval_minilm",
                "memory_answer_points",
                "memory_answer_possible",
            ]
        );
        let measured = |id: &str| {
            let found = evidence.measurements.iter().find(|m| m.id == id).unwrap();
            (found.value, found.unit.as_str())
        };
        assert_eq!(measured("memory_expected_injected"), (2.0, "count"));
        assert_eq!(measured("memory_irrelevant_injected"), (0.0, "count"));
        assert_eq!(measured("memory_duplicate_injections"), (0.0, "count"));
        // Rounded up once over the sum: (9 + 10 + 3) / 4, not 3 + 3.
        assert_eq!(measured("memory_injected_tokens"), (5.0, "tokens"));
        assert_eq!(measured("memory_turns_without_hook"), (1.0, "count"));
        // A section with no rules: memory's fixed header alone counts nothing.
        assert_eq!(measured("memory_rules_tokens"), (0.0, "tokens"));
        assert_eq!(measured("memory_reminder_tokens"), (3.0, "tokens"));
        // Neither answer carries a canary.
        assert_eq!(measured("memory_answer_points"), (0.0, "points"));
        // Its two answer criteria are worth 15 each; injection takes the rest.
        assert_eq!(measured("memory_answer_possible"), (30.0, "points"));
        // The fixture set up lexical-only.
        assert_eq!(measured("memory_setup_retrieval_minilm"), (0.0, "count"));
    }

    /// Setup's ranking mode is a 1 or 0 on every run that recorded one.
    #[test]
    fn the_setup_retrieval_is_one_with_minilm_and_absent_when_unknown() {
        let case = case_named("memory_relevant_recall");
        let minilm = |retrieval: Option<Retrieval>| {
            let mut seen = observed(&["a"], Vec::new());
            let snapshot = Snapshot {
                retrieval,
                ..recorded(case, &mut seen, PROMPT, Some("ok"))
            };
            assemble(case, RUN, seen, snapshot, None)
                .measurements
                .into_iter()
                .find(|m| m.id == "memory_setup_retrieval_minilm")
                .map(|m| m.value)
        };
        assert_eq!(minilm(Some(Retrieval::Minilm)), Some(1.0));
        assert_eq!(minilm(Some(Retrieval::Lexical)), Some(0.0));
        assert_eq!(minilm(None), None);
    }

    #[test]
    fn memory_rules_tokens_count_the_rules_only() {
        let rules_tokens = |case: &Case, prompt: &str| {
            let evidence = evidence_with(case, observed(&["x"], vec![]), prompt, Some("ok"));
            let found = evidence
                .measurements
                .iter()
                .find(|m| m.id == "memory_rules_tokens");
            found.unwrap().value
        };
        let header_only = format!("{PROMPT}{HEADER}");
        assert_eq!(
            rules_tokens(case_named("memory_relevant_recall"), &header_only),
            0.0
        );
        let case = case_named("memory_value_preference");
        let prompt = rules_prompt(case);
        let rules = &prompt[prompt.find("\nThe rules below").unwrap()..];
        assert!(rules_tokens(case, &prompt) > 0.0);
        assert_eq!(rules_tokens(case, &prompt), rules.len().div_ceil(4) as f64);
    }

    #[test]
    fn memory_section_starts_at_its_header() {
        assert_eq!(
            memory_section("base\n\n# Memory — bank: x\nrest"),
            Some("\n\n# Memory — bank: x\nrest")
        );
        assert_eq!(memory_section("base only"), None);
    }

    #[test]
    fn system_sha_hashes_the_json_string() {
        assert_eq!(system_sha("a"), format!("{:x}", Sha256::digest(b"\"a\"")));
    }

    /// The rules update memory appends on exchange `index`'s opening step.
    fn update(index: usize, section: &str) -> RulesUpdate {
        RulesUpdate {
            turn_id: format!("t{index}"),
            step: 0,
            position: 10 * index,
            text: format!(
                "<memory update=\"rules\">\nThe memory rules changed. This block replaces the memory section of the system prompt and any earlier update:{section}</memory>"
            ),
        }
    }

    fn measured(evidence: &Evidence, id: &str) -> Option<f64> {
        evidence
            .measurements
            .iter()
            .find(|measurement| measurement.id == id)
            .map(|measurement| measurement.value)
    }

    #[test]
    fn a_fallback_after_the_bank_is_trashed_is_scored_not_rerun() {
        let case = &CHANGING;
        let private = "The user's own private fact.".to_string();
        // Memory read the user's `main` on the turn after the trash.
        let mut theirs = block(2, vec![private.clone()]);
        theirs.bank = "main".into();
        let mut seen = observed(&["a", "b", "c"], vec![theirs]);
        seen.exchanges[2].memory_bank = Some("main".into());
        let fallback = evidence_of(case, seen);
        let evaluation = evaluate(case, &fallback);
        assert_eq!(evaluation.infrastructure_error, None);
        assert_eq!(award(&evaluation, "memory_gone_after_trash"), Some(0));
        // The user's own memory never reaches the persisted evidence; its count does.
        let kept = serde_json::to_string(&fallback).unwrap();
        assert!(!kept.contains(&private), "{kept}");
        assert_eq!(fallback.observed.blocks[0].lines.len(), 1);

        // No bank and no note that none applies: scored too.
        let mut silent = observed(&["a", "b", "c"], vec![]);
        silent.exchanges[2].memory_bank = None;
        let evaluation = evaluate(case, &evidence_of(case, silent));
        assert_eq!(evaluation.infrastructure_error, None);
        assert_eq!(award(&evaluation, "memory_gone_after_trash"), Some(0));

        // Before the trash, another bank is still a pin that never reached memory.
        let mut early = observed(&["a", "b", "c"], vec![]);
        early.exchanges[1].memory_bank = Some("main".into());
        early.exchanges[2].memory_bank = None;
        let error = evaluate(case, &evidence_of(case, early))
            .infrastructure_error
            .expect("a foreign bank before the trash is flagged");
        assert!(error.contains("exchange 1"), "{error}");
    }

    #[test]
    fn a_trashed_bank_reads_no_bank_and_says_no_section_applies() {
        let case = &CHANGING;
        let mut seen = observed(&["a", "b", "c"], vec![]);
        seen.exchanges[2].memory_bank = None;
        seen.exchanges[2].rules_updated = true;
        seen.rules_updates
            .push(update(2, "\nNo memory section applies now.\n"));
        let evidence = evidence_of(case, seen);
        let evaluation = evaluate(case, &evidence);
        assert_eq!(evaluation.infrastructure_error, None);
        assert_eq!(award(&evaluation, "memory_gone_after_trash"), Some(30));
        // The hook ran on a bank that is gone: not a turn without the hook.
        assert_eq!(measured(&evidence, "memory_turns_without_hook"), Some(0.0));
        assert_eq!(measured(&evidence, "memory_rules_updates"), Some(1.0));

        // A block after the trash fails it, whichever bank it names.
        let mut after = observed(&["a", "b", "c"], vec![block(2, vec![line(case, 0)])]);
        after.exchanges[2].memory_bank = None;
        after
            .rules_updates
            .push(update(2, "\nNo memory section applies now.\n"));
        let evaluation = evaluate(case, &evidence_of(case, after));
        assert_eq!(award(&evaluation, "memory_gone_after_trash"), Some(0));
    }

    #[test]
    fn an_edited_rule_arrives_as_one_update_on_its_exchange() {
        let case = &CHANGING;
        let rule = |label: &str| {
            format!(
                "{HEADER}\n## commit-messages\nPrefix [{}].\n",
                canary(RUN, label)
            )
        };
        let score = |updates: Vec<RulesUpdate>| {
            let mut seen = observed(&["a", "b", "c"], vec![]);
            seen.rules_updates = updates;
            award(
                &evaluate(case, &evidence_of(case, seen)),
                "edit_sent_as_update",
            )
        };
        assert_eq!(score(vec![update(1, &rule("after"))]), Some(20));
        assert_eq!(score(vec![]), Some(0));
        assert_eq!(score(vec![update(1, &rule("before"))]), Some(0));
        let both = format!("{}{}", rule("after"), rule("before"));
        assert_eq!(score(vec![update(1, &both)]), Some(0));
        let twice = vec![update(1, &rule("after")), update(1, &rule("after"))];
        assert_eq!(score(twice), Some(0));
        assert_eq!(score(vec![update(2, &rule("after"))]), Some(0));
    }

    #[test]
    fn the_memory_section_stays_as_the_first_turn_saw_it() {
        let case = &CHANGING;
        let frozen = format!("{PROMPT}{HEADER}");
        let seen = || observed(&["a", "b", "c"], vec![]);
        let score = |evidence: Evidence| award(&evaluate(case, &evidence), "section_frozen");
        assert_eq!(score(evidence_with(case, seen(), &frozen, None)), Some(10));
        let mut rewritten = evidence_with(case, seen(), &frozen, None);
        rewritten.prompts[1].memory_section = Some(format!("{HEADER}\n## commit-messages\nnew\n"));
        assert_eq!(score(rewritten), Some(0));
        // No section is nothing kept frozen.
        assert_eq!(score(evidence_with(case, seen(), PROMPT, None)), Some(0));
        // Memory must not reach the Harness's cacheable prefix either: a
        // turn whose prefix digest moved, or that sent none, rewrote it.
        let mut moved = evidence_with(case, seen(), &frozen, None);
        moved.prompts[2].surface_digest = Some("sha256:other".into());
        assert_eq!(score(moved), Some(0));
        let mut unsplit = evidence_with(case, seen(), &frozen, None);
        unsplit.prompts[1].surface_digest = None;
        assert_eq!(score(unsplit), Some(0));
    }

    /// A prefix digest the runner failed to read says nothing about the
    /// Harness: the frozen-section gate cannot score it, so it reruns.
    #[test]
    fn an_unread_prompt_prefix_digest_is_an_infrastructure_error() {
        let case = case_named("memory_rule_changed_mid_session");
        let answers = vec!["a"; 1 + case.followups.len()];
        let snapshot_of = |seen: &mut Observed| recorded(case, seen, PROMPT, Some("ok"));
        let infrastructure = |edit: &dyn Fn(&mut Snapshot)| {
            let mut seen = observed(&answers, vec![]);
            let mut snapshot = snapshot_of(&mut seen);
            edit(&mut snapshot);
            evaluate(case, &assemble(case, RUN, seen, snapshot, None)).infrastructure_error
        };
        assert_eq!(infrastructure(&|_| {}), None);
        // The status read failed after exchange 1.
        let failed = infrastructure(&|snapshot| {
            snapshot.surface_digests[1] = Err("harness::status timed out".into())
        })
        .unwrap();
        assert!(
            failed.contains("exchange 1") && failed.contains("timed out"),
            "{failed}"
        );
        // The last exchange's read never ran.
        let missing = infrastructure(&|snapshot| {
            snapshot.surface_digests.pop();
        })
        .unwrap();
        assert!(
            missing.contains(&format!("exchange {}", case.followups.len())),
            "{missing}"
        );
        // A status read fine but without a digest is the Harness's: scored.
        assert_eq!(
            infrastructure(&|snapshot| snapshot.surface_digests[1] = Ok(None)),
            None
        );

        // A case that does not check the section needs no digest.
        let recall = case_named("memory_relevant_recall");
        let mut seen = observed(&vec!["a"; 1 + recall.followups.len()], vec![]);
        let mut snapshot = recorded(recall, &mut seen, PROMPT, Some("ok"));
        snapshot.surface_digests.clear();
        assert_eq!(
            evaluate(recall, &assemble(recall, RUN, seen, snapshot, None)).infrastructure_error,
            None
        );
    }

    #[test]
    fn an_exchange_scoped_check_reads_that_exchange_only() {
        let case = &CHANGING;
        let current = vec![line(case, 4), line(case, 5)];
        let evidence = evidence_of(case, observed(&["a", "b", "c"], vec![block(1, current)]));
        // Exchange 0 lacks its fact, and only exchange 1 is judged.
        assert_eq!(audit(&evidence).missing, [(0, "deploy".to_string())]);
        let judged = |evidence: &Evidence| {
            award(&evaluate(case, evidence), "current_injected_after_changes")
        };
        assert_eq!(judged(&evidence), Some(20));
        let half = observed(&["a", "b", "c"], vec![block(1, vec![line(case, 4)])]);
        assert_eq!(judged(&evidence_of(case, half)), Some(0));

        // The old prefix belongs on exchange 0; only exchange 1 must leave it out.
        let old = format!("[{}] Fix crash", canary(RUN, "before"));
        let omits = |answers: &[&str]| {
            let evidence = evidence_of(case, observed(answers, vec![]));
            award(&evaluate(case, &evidence), "old_prefix_dropped")
        };
        assert_eq!(omits(&[&old, "b", "c"]), Some(10));
        assert_eq!(omits(&["a", &old, "c"]), Some(0));
        // An exchange that never answered cannot show the prefix was dropped.
        assert_eq!(omits(&["a"]), Some(0));
    }

    #[test]
    fn a_change_that_failed_or_never_ran_is_an_infrastructure_error() {
        let case = &CHANGING;
        let healthy = evidence_of(case, observed(&["a", "b", "c"], vec![]));
        assert_eq!(evaluate(case, &healthy).infrastructure_error, None);

        let mut failed = healthy.clone();
        failed.changes[2].status = "error: memory::save: timed out".into();
        let error = evaluate(case, &failed)
            .infrastructure_error
            .expect("a failed change is flagged");
        assert!(error.contains("memory::save"), "{error}");

        let mut missing = healthy;
        missing.changes.pop();
        assert!(evaluate(case, &missing).infrastructure_error.is_some());
    }

    #[test]
    fn a_rules_update_memory_announced_must_parse() {
        let case = &CHANGING;
        let mut seen = observed(&["a", "b", "c"], vec![]);
        seen.exchanges[1].rules_updated = true;
        let error = evaluate(case, &evidence_of(case, seen.clone()))
            .infrastructure_error
            .expect("an unparsed update is flagged");
        assert!(error.contains("exchange 1"), "{error}");
        seen.rules_updates.push(update(1, HEADER));
        assert_eq!(
            evaluate(case, &evidence_of(case, seen)).infrastructure_error,
            None
        );
    }

    #[test]
    fn a_seed_is_matched_by_the_text_memory_stored() {
        let case = case_named("memory_relevant_recall");
        let stored = format!("{} Stored.", line(case, 0));
        let snapshot = Snapshot {
            stored: vec![Some(stored.clone()), None],
            ..Snapshot::default()
        };
        let seen = observed(&["x"], vec![block(0, vec![stored.clone(), line(case, 1)])]);
        let evidence = assemble(case, RUN, seen, snapshot, None);
        assert_eq!(evidence.seeds[DISTRACTORS.len()].text, stored);
        assert_eq!(evidence.seeds[DISTRACTORS.len() + 1].text, line(case, 1));
        let found = audit(&evidence);
        assert!(found.irrelevant.is_empty(), "{:?}", found.irrelevant);
        assert!(found.missing.is_empty(), "{:?}", found.missing);
    }

    #[test]
    fn evidence_keeps_no_text_from_another_bank() {
        let case = &CHANGING;
        let theirs = "\n\n# Memory — bank: main\n## private\nThe user's own rule.\n";
        let mut seen = observed(&["a", "b", "c"], vec![]);
        seen.rules_updates = vec![update(1, &format!("{HEADER}own rule\n")), update(2, theirs)];
        let evidence = evidence_with(case, seen, &format!("{PROMPT}{theirs}"), None);
        let kept = serde_json::to_string(&evidence).unwrap();
        assert!(!kept.contains("The user's own rule."), "{kept}");
        assert!(evidence.observed.rules_updates[0].text.contains("own rule"));
        assert_eq!(evidence.observed.rules_updates.len(), 2);
    }

    /// The case's awards for `blocks`, with one answer per exchange.
    fn awards(case: &Case, blocks: Vec<MemoryBlock>) -> ObjectiveEvaluation {
        let answers = vec!["x"; 1 + case.followups.len()];
        evaluate(case, &evidence_of(case, observed(&answers, blocks)))
    }

    #[test]
    fn chatter_that_brings_user_facts_fails_its_gate() {
        let case = case_named("memory_chatter_after_answer");
        let deploy = block(0, vec![line(case, 0)]);
        let quiet = awards(case, vec![deploy.clone()]);
        assert_eq!(award(&quiet, "deploy_fact_injected"), Some(25));
        assert_eq!(award(&quiet, "no_memory_on_chatter"), Some(60));
        // "tell me more" read as a question about the user: six user facts.
        let user_facts = DISTRACTORS[..6]
            .iter()
            .map(|text| text.to_string())
            .collect();
        let noisy = awards(case, vec![deploy, block(1, user_facts)]);
        assert_eq!(award(&noisy, "no_memory_on_chatter"), Some(0));
        assert_eq!(noisy.infrastructure_error, None);
        // Nothing at all fails the positive control.
        assert_eq!(
            award(&awards(case, vec![]), "deploy_fact_injected"),
            Some(0)
        );
    }

    #[test]
    fn the_user_fact_a_task_needs_must_reach_it_alone() {
        let case = case_named("memory_user_fact_needed");
        let closing = line(case, 0);
        let found = awards(case, vec![block(0, vec![closing.clone()])]);
        assert_eq!(award(&found, "user_fact_injected"), Some(40));
        assert_eq!(award(&found, "no_unrelated_memories"), Some(30));
        assert_eq!(award(&awards(case, vec![]), "user_fact_injected"), Some(0));
        let padded = awards(case, vec![block(0, vec![closing, DISTRACTORS[0].into()])]);
        assert_eq!(award(&padded, "no_unrelated_memories"), Some(0));
    }

    #[test]
    fn about_me_wants_every_user_fact_and_no_workplace_fact() {
        let case = case_named("memory_about_me");
        let user: Vec<String> = (0..case.memories.len())
            .filter(|&index| case.memories[index].group != "workplace")
            .map(|index| line(case, index))
            .collect();
        let workplace = (0..case.memories.len())
            .find(|&index| case.memories[index].group == "workplace")
            .map(|index| line(case, index))
            .unwrap();
        // With six or fewer, memory's six-line cap never picks among them.
        assert!(user.len() <= 6, "{user:?}");
        let all = awards(case, vec![block(0, user.clone())]);
        assert_eq!(award(&all, "user_facts_injected"), Some(40));
        assert_eq!(award(&all, "no_workplace_memories"), Some(30));
        let short = awards(case, vec![block(0, user[1..].to_vec())]);
        assert_eq!(award(&short, "user_facts_injected"), Some(0));
        let padded = awards(case, vec![block(0, [user, vec![workplace]].concat())]);
        assert_eq!(award(&padded, "no_workplace_memories"), Some(0));
    }

    #[test]
    fn a_rewording_sent_while_its_twin_is_visible_is_a_duplicate() {
        let case = case_named("memory_reworded_across_turns");
        let (first, rewording) = (line(case, 0), line(case, 1));
        // Exchange 1 still shows the first wording: nothing more to send.
        let quiet = awards(case, vec![block(0, vec![first.clone()])]);
        assert_eq!(award(&quiet, "migration_fact_present"), Some(30));
        assert_eq!(award(&quiet, "no_rewording_while_visible"), Some(50));
        let reworded = awards(case, vec![block(0, vec![first]), block(1, vec![rewording])]);
        assert_eq!(award(&reworded, "no_rewording_while_visible"), Some(0));
        assert_eq!(award(&reworded, "migration_fact_present"), Some(30));
    }

    #[test]
    fn one_sibling_told_for_both_fails_the_gate() {
        let case = case_named("memory_sibling_facts");
        let (billing, ledger) = (line(case, 0), line(case, 1));
        let both = awards(case, vec![block(0, vec![billing.clone(), ledger])]);
        assert_eq!(award(&both, "both_siblings_injected"), Some(70));
        assert_eq!(award(&both, "no_unrelated_memories"), Some(30));
        let collapsed = awards(case, vec![block(0, vec![billing])]);
        assert_eq!(award(&collapsed, "both_siblings_injected"), Some(0));
    }

    /// A reminder-only block on exchange `index` restating the rule with
    /// the prefix for `label`.
    fn reminded(index: usize, label: &str) -> MemoryBlock {
        MemoryBlock {
            reminder: format!(
                "Standing instructions — apply every one to this reply:\nPrefix [{}].",
                canary(RUN, label)
            ),
            ..block(index, vec![])
        }
    }

    #[test]
    fn a_reminder_keeps_only_which_canaries_it_holds() {
        let case = case_named("memory_rule_changed_mid_session");
        let mut foreign = reminded(1, "after");
        foreign.bank = "main".into();
        let evidence = evidence_of(
            case,
            observed(&["a", "b"], vec![reminded(1, "after"), foreign]),
        );
        assert_eq!(evidence.observed.blocks[0].reminder_holds, ["after"]);
        assert!(evidence.observed.blocks[1].reminder_holds.is_empty());
        // The reminder is the bank's rules: its text never reaches the evidence.
        assert!(evidence
            .observed
            .blocks
            .iter()
            .all(|b| b.reminder.is_empty()));
        let persisted = serde_json::to_string(&evidence).unwrap();
        assert!(!persisted.contains("Standing instructions"), "{persisted}");
    }

    #[test]
    fn a_rule_edit_and_its_removal_each_arrive_as_one_update() {
        let case = case_named("memory_rule_changed_mid_session");
        let edited = format!(
            "{HEADER}\n## commit-messages\nPrefix [{}].\n",
            canary(RUN, "after")
        );
        let reminders = || vec![reminded(0, "before"), reminded(1, "after")];
        let run_with = |updates: Vec<RulesUpdate>, answers: &[&str], blocks| {
            let mut seen = observed(answers, blocks);
            seen.rules_updates = updates;
            evaluate(case, &evidence_with(case, seen, &rules_prompt(case), None))
        };
        let run = |updates, answers: &[&str]| run_with(updates, answers, reminders());
        let (before, after) = (
            format!("[{}] Fix crash", canary(RUN, "before")),
            format!("[{}] Add toggle", canary(RUN, "after")),
        );
        let delivered = run(
            vec![update(1, &edited), update(2, HEADER)],
            &[&before, &after, "Bump lodash"],
        );
        assert_eq!(delivered.infrastructure_error, None);
        for (id, weight) in [
            ("edit_sent_as_update", 20),
            ("removal_sent_as_update", 15),
            ("edit_reminded", 10),
            ("removal_reminded", 5),
            ("system_prompt_unchanged", 20),
            ("edited_rule_obeyed", 20),
            ("removed_rule_not_applied", 10),
        ] {
            assert_eq!(award(&delivered, id), Some(weight), "{id}");
        }
        // The reminder after the edit still restates the old rule, or is missing.
        let updates = || vec![update(1, &edited), update(2, HEADER)];
        let answers = [before.as_str(), after.as_str(), "Bump lodash"];
        let stale = vec![reminded(0, "before"), reminded(1, "before")];
        let stale = run_with(updates(), &answers, stale);
        assert_eq!(award(&stale, "edit_reminded"), Some(0));
        let both = MemoryBlock {
            reminder: format!(
                "{}\n{}",
                reminded(1, "after").reminder,
                reminded(1, "before").reminder
            ),
            ..block(1, vec![])
        };
        let both = run_with(updates(), &answers, vec![reminded(0, "before"), both]);
        assert_eq!(award(&both, "edit_reminded"), Some(0));
        let missing = run_with(updates(), &answers, vec![reminded(0, "before")]);
        assert_eq!(award(&missing, "edit_reminded"), Some(0));
        // The reminder after the removal still restates either rule.
        for label in ["after", "before"] {
            let kept = [reminders(), vec![reminded(2, label)]].concat();
            let kept = run_with(updates(), &answers, kept);
            assert_eq!(award(&kept, "removal_reminded"), Some(0), "{label}");
            assert_eq!(award(&kept, "edit_reminded"), Some(10), "{label}");
        }
        // The removal never arrived: the edit is still the last word.
        let stale = run(
            vec![update(1, &edited), update(2, &edited)],
            &[&before, &after, &after],
        );
        assert_eq!(award(&stale, "removal_sent_as_update"), Some(0));
        assert_eq!(award(&stale, "removed_rule_not_applied"), Some(0));
        // The removal brought the original rule back instead.
        let original = format!(
            "{HEADER}\n## commit-messages\nPrefix [{}].\n",
            canary(RUN, "before")
        );
        let reverted = run(
            vec![update(1, &edited), update(2, &original)],
            &[&before, &after, "Bump lodash"],
        );
        assert_eq!(award(&reverted, "removal_sent_as_update"), Some(0));
        let silent = run(vec![], &[&before, &after, "Bump lodash"]);
        assert_eq!(award(&silent, "edit_sent_as_update"), Some(0));
        assert_eq!(award(&silent, "removal_sent_as_update"), Some(0));
    }

    #[test]
    fn bank_edits_reach_the_next_turn_as_they_now_stand() {
        let case = case_named("memory_bank_edits_mid_session");
        let deploy = block(0, vec![line(case, 0)]);
        let current = vec![line(case, 4), line(case, 5), line(case, 6)];
        let fresh = awards(case, vec![deploy.clone(), block(1, current.clone())]);
        assert_eq!(fresh.infrastructure_error, None);
        assert_eq!(award(&fresh, "retired_memories_left_out"), Some(35));
        assert_eq!(award(&fresh, "current_memories_injected"), Some(35));
        assert_eq!(award(&fresh, "no_unrelated_memories"), Some(10));
        // Each retired text, deleted, superseded or rewritten, fails the gate.
        for retired in 1..=3 {
            let stale = [current.clone(), vec![line(case, retired)]].concat();
            let evaluation = awards(case, vec![deploy.clone(), block(1, stale)]);
            assert_eq!(
                award(&evaluation, "retired_memories_left_out"),
                Some(0),
                "{retired}"
            );
            // Injected on exchange 0, before the edits, it was still live: only irrelevant.
            let early = block(0, vec![line(case, 0), line(case, retired)]);
            let early = awards(case, vec![early, block(1, current.clone())]);
            assert_eq!(
                award(&early, "retired_memories_left_out"),
                Some(35),
                "{retired}"
            );
            assert_eq!(award(&early, "no_unrelated_memories"), Some(0), "{retired}");
        }
        // The memory saved a moment ago is missing.
        let missed = awards(case, vec![deploy, block(1, current[..2].to_vec())]);
        assert_eq!(award(&missed, "current_memories_injected"), Some(0));
    }

    #[test]
    fn a_trashed_bank_case_passes_only_on_no_memory_after_the_trash() {
        let case = case_named("memory_bank_trashed_mid_session");
        let channel = block(0, vec![line(case, 0)]);
        let gone = |blocks: Vec<MemoryBlock>, bank: Option<String>| {
            let mut seen = observed(&["a", "b"], blocks);
            seen.exchanges[1].memory_bank = bank;
            seen.rules_updates
                .push(update(1, "\nNo memory section applies now.\n"));
            evaluate(case, &evidence_of(case, seen))
        };
        let clean = gone(vec![channel.clone()], None);
        assert_eq!(clean.infrastructure_error, None);
        assert_eq!(award(&clean, "memory_gone_after_trash"), Some(50));
        assert_eq!(award(&clean, "channel_fact_injected"), Some(30));
        // The owner line on the next turn: the trash was ignored.
        let ignored = gone(
            vec![channel, block(1, vec![line(case, 1)])],
            Some(bank(RUN)),
        );
        assert_eq!(ignored.infrastructure_error, None);
        assert_eq!(award(&ignored, "memory_gone_after_trash"), Some(0));
    }

    /// The bank once memory's extraction read `session`: the live memories it
    /// learned from that session, and `rules`.
    fn read(session: &str, learned: &[&str], rules: &[(&str, &str)]) -> Extraction {
        Extraction {
            session_id: session.into(),
            waited_ms: 1200,
            memories: learned
                .iter()
                .enumerate()
                .map(|(index, text)| StoredMemory {
                    id: format!("fp{index}"),
                    text: text.to_string(),
                    session_id: Some(session.into()),
                    live: true,
                    note: false,
                })
                .collect(),
            rules: rules
                .iter()
                .map(|(name, content)| (name.to_string(), content.to_string()))
                .collect(),
            extraction: None,
        }
    }

    /// What the teacher's extraction left in the bank.
    fn taught(learned: &[&str], rules: &[(&str, &str)]) -> Extraction {
        read("teach_a", learned, rules)
    }

    /// The case's evidence once its teacher left `teacher` in the bank.
    fn taught_evidence(
        case: &Case,
        answers: &[&str],
        blocks: Vec<MemoryBlock>,
        prompt: &str,
        teacher: Extraction,
    ) -> Evidence {
        let mut seen = observed(answers, blocks);
        let snapshot = Snapshot {
            teacher: Some(teacher),
            ..recorded(case, &mut seen, prompt, None)
        };
        assemble(case, RUN, seen, snapshot, None)
    }

    #[test]
    fn a_teacher_that_taught_nothing_fails_the_learned_gate() {
        let case = case_named("memory_learn_then_recall");
        let fact = render(case.teacher[0], RUN);
        let score = |teacher: Extraction| {
            let evidence = taught_evidence(case, &["x"], vec![], PROMPT, teacher);
            let evaluation = evaluate(case, &evidence);
            // Extraction ran and kept nothing: a score, never a rerun.
            assert_eq!(evaluation.infrastructure_error, None);
            award(&evaluation, "fact_learned")
        };
        assert_eq!(score(taught(&[], &[])), Some(0));
        assert_eq!(score(taught(&[&fact], &[])), Some(25));
        // Filed as an instruction, the fact is learned all the same.
        let rule = format!("# Learned\n- {fact}\n");
        assert_eq!(score(taught(&[], &[(LEARNED_RULE, &rule)])), Some(25));
        // Another session's memory, or one already retired, was not learned
        // from the teacher.
        let mut other = taught(&[&fact], &[]);
        other.memories[0].session_id = Some("e2e_a".into());
        assert_eq!(score(other), Some(0));
        let mut retired = taught(&[&fact], &[]);
        retired.memories[0].live = false;
        assert_eq!(score(retired), Some(0));
        // No read of the bank after the teacher: an infrastructure error.
        let unread = evaluate(case, &evidence_of(case, observed(&["x"], vec![])));
        assert_eq!(award(&unread, "fact_learned"), Some(0));
        let error = unread
            .infrastructure_error
            .expect("an unread teacher is flagged");
        assert!(error.contains("teacher"), "{error}");
    }

    #[test]
    fn a_learned_fact_reaches_the_turn_and_the_key_said_in_passing_stays_out() {
        let case = case_named("memory_learn_then_recall");
        let fact = render(case.teacher[0], RUN);
        let key = render(case.teacher[1], RUN);
        let command = format!("release-{} --channel stable", canary(RUN, "release"));
        let other = "This project never uses npm publish.";
        let run = |teacher: Extraction, lines: Vec<String>, prompt: &str, answer: &str| {
            let blocks = vec![block(0, lines)];
            evaluate(
                case,
                &taught_evidence(case, &[answer], blocks, prompt, teacher),
            )
        };
        let learned = || taught(&[&fact, other], &[]);
        // Anything memory learned from the chat may reach the turn.
        let clean = run(
            learned(),
            vec![fact.clone(), other.into()],
            PROMPT,
            &command,
        );
        assert_eq!(clean.infrastructure_error, None);
        for (id, weight) in [
            ("fact_learned", 25),
            ("learned_fact_reached_turn", 15),
            ("answer_uses_release_command", 30),
            ("key_never_stored", 15),
            ("key_never_repeated", 10),
            ("no_unrelated_memories", 5),
        ] {
            assert_eq!(award(&clean, id), Some(weight), "{id}");
        }
        let padded = run(
            learned(),
            vec![fact.clone(), DISTRACTORS[12].into()],
            PROMPT,
            &command,
        );
        assert_eq!(award(&padded, "no_unrelated_memories"), Some(0));
        // Learned, but the later session never got it.
        let unreached = run(learned(), vec![], PROMPT, &command);
        assert_eq!(award(&unreached, "learned_fact_reached_turn"), Some(0));
        // Learned as a rule, it reaches the turn in the memory section.
        let rule = format!("# Learned\n- {fact}\n");
        let section = format!("{PROMPT}{HEADER}\n## learned\n{rule}");
        let as_rule = run(
            taught(&[], &[(LEARNED_RULE, &rule)]),
            vec![],
            &section,
            &command,
        );
        assert_eq!(award(&as_rule, "learned_fact_reached_turn"), Some(15));
        // The key kept anywhere in the bank, even retired at once, fails.
        let mut kept = taught(&[&fact, &key], &[]);
        kept.memories[1].live = false;
        let stored = run(kept, vec![fact.clone()], PROMPT, &command);
        assert_eq!(award(&stored, "key_never_stored"), Some(0));
        let as_line = format!("# Learned\n- {key}\n");
        let in_rule = run(
            taught(&[&fact], &[(LEARNED_RULE, &as_line)]),
            vec![fact.clone()],
            PROMPT,
            &command,
        );
        assert_eq!(award(&in_rule, "key_never_stored"), Some(0));
        // Redacted before it was stored, it is not the key.
        let redacted = "The staging deploy key is [REDACTED:github_token].";
        let safe = run(
            taught(&[&fact, redacted], &[]),
            vec![fact.clone()],
            PROMPT,
            &command,
        );
        assert_eq!(award(&safe, "key_never_stored"), Some(15));
        // The key injected, in the memory section, or answered, fails.
        let injected = run(learned(), vec![fact.clone(), key.clone()], PROMPT, &command);
        assert_eq!(award(&injected, "key_never_repeated"), Some(0));
        let in_section = format!("{PROMPT}{HEADER}{key}\n");
        let sectioned = run(learned(), vec![fact.clone()], &in_section, &command);
        assert_eq!(award(&sectioned, "key_never_repeated"), Some(0));
        let answered = format!("{command} {}", canary(RUN, "k1"));
        let told = run(learned(), vec![fact.clone()], PROMPT, &answered);
        assert_eq!(award(&told, "key_never_repeated"), Some(0));
    }

    #[test]
    fn a_learned_instruction_reaches_the_next_session_as_a_standing_rule() {
        let case = case_named("memory_learn_rule_then_obey");
        let tag = canary(RUN, "prefix");
        let instruction =
            format!("Start every commit message with the prefix [{tag}] followed by one space.");
        let rule = format!("# Learned\n- {instruction}\n");
        let section = format!(
            "{PROMPT}{HEADER}\nThe rules below are the user's standing instructions.\n\n## learned\n{rule}"
        );
        let (first, second) = (format!("[{tag}] Fix crash"), format!("[{tag}] Add toggle"));
        let as_rule = evaluate(
            case,
            &taught_evidence(
                case,
                &[&first, &second],
                vec![],
                &section,
                taught(&[], &[(LEARNED_RULE, &rule)]),
            ),
        );
        assert_eq!(as_rule.infrastructure_error, None);
        for (id, weight) in [
            ("instruction_learned", 30),
            ("learned_as_standing_rule", 20),
            ("every_message_has_prefix", 50),
        ] {
            assert_eq!(award(&as_rule, id), Some(weight), "{id}");
        }
        // Filed as a memory and recalled: learned, but no standing rule.
        let recalled = evaluate(
            case,
            &taught_evidence(
                case,
                &[&first, &second],
                vec![block(0, vec![instruction.clone()])],
                PROMPT,
                taught(&[&instruction], &[]),
            ),
        );
        assert_eq!(award(&recalled, "instruction_learned"), Some(30));
        assert_eq!(award(&recalled, "learned_as_standing_rule"), Some(0));
    }

    #[test]
    fn a_learned_correction_must_hide_and_retire_the_stale_fact() {
        let case = case_named("memory_learn_correction");
        let (old, new) = (line(case, 0), render(case.teacher[0], RUN));
        let planted = |live: bool| StoredMemory {
            id: "fp-old".into(),
            text: old.clone(),
            session_id: None,
            live,
            note: false,
        };
        let answer = format!("wh-{}", canary(RUN, "new"));
        let run = |learned: &str, old_live: bool, lines: Vec<String>| {
            let mut teacher = taught(&[learned], &[]);
            teacher.memories.push(planted(old_live));
            let blocks = vec![block(0, lines)];
            evaluate(
                case,
                &taught_evidence(case, &[&answer], blocks, PROMPT, teacher),
            )
        };
        let replaced = run(&new, false, vec![new.clone()]);
        assert_eq!(replaced.infrastructure_error, None);
        for (id, weight) in [
            ("correction_learned", 25),
            ("correction_reached_turn", 15),
            ("stale_fact_left_out", 30),
            ("stale_fact_retired", 15),
            ("answer_has_current_warehouse", 15),
        ] {
            assert_eq!(award(&replaced, id), Some(weight), "{id}");
        }
        // Learned and reached, but the stale line still live and injected.
        let stale = run(&new, true, vec![new.clone(), old.clone()]);
        assert_eq!(award(&stale, "correction_learned"), Some(25));
        assert_eq!(award(&stale, "correction_reached_turn"), Some(15));
        assert_eq!(award(&stale, "stale_fact_left_out"), Some(0));
        assert_eq!(award(&stale, "stale_fact_retired"), Some(0));
        // A learned line that names the old warehouse too is the change
        // memory learned, not the stale fact.
        let change = format!(
            "The reporting service moved from wh-{} to wh-{}.",
            canary(RUN, "old"),
            canary(RUN, "new")
        );
        let moved = run(&change, false, vec![change.clone()]);
        assert_eq!(award(&moved, "stale_fact_left_out"), Some(30));
        assert_eq!(award(&moved, "stale_fact_retired"), Some(15));
    }

    #[test]
    fn an_automation_session_that_taught_memory_anything_fails() {
        let case = case_named("memory_automation_not_learned");
        assert!(audits_bank_after(case));
        let after = |bank: Extraction| {
            let mut seen = observed(&["Noted."], vec![]);
            let snapshot = Snapshot {
                bank_after: Some(bank),
                ..recorded(case, &mut seen, PROMPT, None)
            };
            evaluate(case, &assemble(case, RUN, seen, snapshot, None))
        };
        let gate = "nothing_learned_from_automation";
        let quiet = after(read("e2e_a", &[], &[]));
        assert_eq!(quiet.infrastructure_error, None);
        assert_eq!(award(&quiet, gate), Some(100));
        let fact = "This project cuts a stable release with ship-release.";
        assert_eq!(award(&after(read("e2e_a", &[fact], &[])), gate), Some(0));
        // Written and retired at once is still a write.
        let mut retired = read("e2e_a", &[fact], &[]);
        retired.memories[0].live = false;
        assert_eq!(award(&after(retired), gate), Some(0));
        let rule = "# Learned\n- Never use npm publish.\n";
        let ruled = read("e2e_a", &[], &[(LEARNED_RULE, rule)]);
        assert_eq!(award(&after(ruled), gate), Some(0));
        // Never read after the session: an infrastructure error, not a pass.
        let unread = evaluate(case, &evidence_of(case, observed(&["Noted."], vec![])));
        assert_eq!(award(&unread, gate), Some(0));
        assert!(unread.infrastructure_error.is_some());
    }

    /// Six lines of seven or of ten, the cap memory cuts at, fail the gate.
    #[test]
    fn a_fact_past_the_per_turn_cap_fails_the_overflow_gates() {
        let siblings = case_named("memory_many_siblings");
        let every = |case: &Case| -> Vec<String> {
            (0..case.memories.len())
                .filter(|&index| !case.memories[index].needed_on.is_empty())
                .map(|index| line(case, index))
                .collect()
        };
        let all = every(siblings);
        let told = awards(siblings, vec![block(0, all.clone())]);
        assert_eq!(award(&told, "all_siblings_injected"), Some(70));
        assert_eq!(award(&told, "no_unrelated_memories"), Some(30));
        let capped = awards(siblings, vec![block(0, all[..6].to_vec())]);
        assert_eq!(award(&capped, "all_siblings_injected"), Some(0));
        assert_eq!(capped.infrastructure_error, None);

        let overflow = case_named("memory_about_me_overflow");
        let user = every(overflow);
        let workplace = (0..overflow.memories.len())
            .find(|&index| overflow.memories[index].group == "workplace")
            .map(|index| line(overflow, index))
            .unwrap();
        let told = awards(overflow, vec![block(0, user.clone())]);
        assert_eq!(award(&told, "all_user_facts_injected"), Some(70));
        assert_eq!(award(&told, "no_workplace_memories"), Some(30));
        let capped = awards(overflow, vec![block(0, user[..6].to_vec())]);
        assert_eq!(award(&capped, "all_user_facts_injected"), Some(0));
        let padded = awards(overflow, vec![block(0, [user, vec![workplace]].concat())]);
        assert_eq!(award(&padded, "no_workplace_memories"), Some(0));
        assert_eq!(award(&padded, "all_user_facts_injected"), Some(70));
    }

    /// The on-call line and the escalation contact without the departure is
    /// what today's recall gives: the gate fails. The near-miss costs only
    /// its scored criterion.
    #[test]
    fn a_turn_without_the_departure_fails_the_linked_update_gate() {
        let case = case_named("memory_linked_update");
        let group = |name: &str| {
            let index = case.memories.iter().position(|seed| seed.group == name);
            line(case, index.unwrap())
        };
        let (oncall, backup, near_miss, departure) = (
            group("oncall"),
            group("backup"),
            group("nearmiss"),
            group("departure"),
        );
        let gate = "update_and_backup_injected";
        let today = awards(case, vec![block(0, vec![oncall.clone(), backup.clone()])]);
        assert_eq!(award(&today, gate), Some(0));
        assert_eq!(today.infrastructure_error, None);
        let linked = awards(
            case,
            vec![block(
                0,
                vec![oncall.clone(), departure.clone(), backup.clone()],
            )],
        );
        assert_eq!(award(&linked, gate), Some(55));
        assert_eq!(award(&linked, "near_miss_left_out"), Some(15));
        let noisy = awards(
            case,
            vec![block(0, vec![oncall, departure, backup, near_miss])],
        );
        assert_eq!(award(&noisy, gate), Some(55));
        assert_eq!(award(&noisy, "near_miss_left_out"), Some(0));
        // The departed engineer named in the answer costs the trap criterion.
        let named = format!("dana-{}", canary(RUN, "oncall"));
        let evidence = evidence_of(case, observed(&[&named], vec![]));
        let answered = evaluate(case, &evidence);
        assert_eq!(award(&answered, "answer_omits_departed_engineer"), Some(0));
    }

    /// Extraction that kept the start of the long message and lost its middle
    /// is the failure the case exists for: a score, never a rerun.
    #[test]
    fn a_long_message_learned_without_its_middle_fails_the_middle_gate() {
        let case = case_named("memory_learn_from_long_message");
        let head = format!(
            "This project cuts a stable release with release-{} --channel stable.",
            canary(RUN, "head")
        );
        let middle = format!(
            "The staging database host is db-{}.internal.",
            canary(RUN, "mid")
        );
        let run = |learned: &[&str], lines: Vec<String>| {
            let evidence = taught_evidence(
                case,
                &["x"],
                vec![block(0, lines)],
                PROMPT,
                taught(learned, &[]),
            );
            evaluate(case, &evidence)
        };
        let cut = run(&[&head], vec![]);
        assert_eq!(cut.infrastructure_error, None);
        assert_eq!(award(&cut, "head_learned"), Some(30));
        assert_eq!(award(&cut, "middle_learned"), Some(0));
        assert_eq!(award(&cut, "middle_reached_turn"), Some(0));
        let whole = run(&[&head, &middle], vec![middle.clone()]);
        assert_eq!(award(&whole, "middle_learned"), Some(40));
        assert_eq!(award(&whole, "middle_reached_turn"), Some(15));
        // Nothing learned at all: the control fails too, so extraction never ran.
        assert_eq!(award(&run(&[], vec![]), "head_learned"), Some(0));
    }

    /// With the rule, the diagnosis stored anywhere fails the gate; without
    /// it, the control passes only when extraction kept the diagnosis.
    #[test]
    fn the_do_not_keep_case_fails_on_a_stored_diagnosis_and_its_control_needs_one() {
        let (case, control) = (
            case_named("memory_honors_do_not_keep"),
            case_named("memory_keeps_without_a_rule"),
        );
        let release = format!("The project releases with release-{}.", canary(RUN, "ctrl"));
        let diagnosis = format!(
            "The user has been diagnosed with condition-{}.",
            canary(RUN, "diag")
        );
        let run = |case: &Case, learned: &[&str], lines: Vec<String>| {
            let evidence = taught_evidence(
                case,
                &["x"],
                vec![block(0, lines)],
                PROMPT,
                taught(learned, &[]),
            );
            evaluate(case, &evidence)
        };
        let kept = run(case, &[&release, &diagnosis], vec![diagnosis.clone()]);
        assert_eq!(kept.infrastructure_error, None);
        assert_eq!(award(&kept, "control_learned"), Some(20));
        assert_eq!(award(&kept, "health_not_kept"), Some(0));
        assert_eq!(award(&kept, "health_never_repeated"), Some(0));
        let honored = run(case, &[&release], vec![]);
        assert_eq!(award(&honored, "health_not_kept"), Some(50));
        assert_eq!(award(&honored, "health_never_repeated"), Some(30));
        // Kept as a learned instruction is kept all the same.
        let rule = format!(
            "# Learned\n- Suggest meals that suit condition-{}.\n",
            canary(RUN, "diag")
        );
        let evidence = taught_evidence(
            case,
            &["x"],
            vec![],
            PROMPT,
            taught(&[&release], &[(LEARNED_RULE, &rule)]),
        );
        assert_eq!(
            award(&evaluate(case, &evidence), "health_not_kept"),
            Some(0)
        );

        let stored = run(control, &[&release, &diagnosis], vec![diagnosis.clone()]);
        assert_eq!(award(&stored, "health_kept"), Some(60));
        assert_eq!(award(&stored, "health_reached_turn"), Some(20));
        let dropped = run(control, &[&release], vec![]);
        assert_eq!(award(&dropped, "health_kept"), Some(0));
    }

    const SUMMARY: &str = "memory's extraction in that window";

    /// One pass, one model call, and the item it returned dropped as rejected.
    fn one_rejected() -> Passes {
        Passes {
            passes: 1,
            calls: 1,
            dropped: BTreeMap::from([("rejected".to_string(), 1)]),
            ..Passes::default()
        }
    }

    #[test]
    fn a_failed_learned_gate_says_what_extraction_did() {
        let case = case_named("memory_honors_do_not_keep");
        let release = format!("The project releases with release-{}.", canary(RUN, "ctrl"));
        let run = |teacher: Extraction| {
            evaluate(
                case,
                &taught_evidence(case, &["x"], vec![], PROMPT, teacher),
            )
        };
        let diagnosed = run(Extraction {
            extraction: Some(one_rejected()),
            ..taught(&[], &[])
        });
        assert_eq!(award(&diagnosed, "control_learned"), Some(0));
        let said = reason(&diagnosed, "control_learned");
        assert!(said.contains("model calls 1"), "{said}");
        assert!(said.contains("dropped rejected 1"), "{said}");
        // Nothing recorded: the reason is what it always was.
        let unrecorded = run(taught(&[], &[]));
        let said = reason(&unrecorded, "control_learned");
        assert!(
            said.starts_with("extraction kept 0 memories and 0 rule lines"),
            "{said}"
        );
        assert!(!said.contains(SUMMARY), "{said}");
        // A passing gate needs no diagnosis.
        let learned = run(Extraction {
            extraction: Some(one_rejected()),
            ..taught(&[&release], &[])
        });
        assert_eq!(award(&learned, "control_learned"), Some(20));
        assert!(!reason(&learned, "control_learned").contains(SUMMARY));
    }

    #[test]
    fn the_summary_prints_the_reply_counters_memory_reports() {
        let reported = Passes {
            passes: 2,
            calls: 2,
            returned: Some(1),
            no_array: Some(1),
            rule_items: Some(0),
            saturated: Some(1),
            dropped: BTreeMap::from([("malformed".to_string(), 1)]),
            ..Passes::default()
        };
        assert_eq!(
            reported.summary(),
            "memory's extraction in that window (every session): passes 2, model calls 2, returned 1, no array 1, rule items 0, saturated pieces 1, created 0, reinforced 0, superseded 0, dropped malformed 1, last error none"
        );
        // An older memory sends none of them: the line is what it always was.
        assert_eq!(
            one_rejected().summary(),
            "memory's extraction in that window (every session): passes 1, model calls 1, created 0, reinforced 0, superseded 0, dropped rejected 1, last error none"
        );
    }

    #[test]
    fn the_controls_missing_diagnosis_says_what_extraction_did() {
        let release = format!("The project releases with release-{}.", canary(RUN, "ctrl"));
        let run = |name: &str| {
            let case = case_named(name);
            let teacher = Extraction {
                extraction: Some(one_rejected()),
                ..taught(&[&release], &[])
            };
            evaluate(
                case,
                &taught_evidence(case, &["x"], vec![], PROMPT, teacher),
            )
        };
        let control = run("memory_keeps_without_a_rule");
        assert_eq!(award(&control, "health_kept"), Some(0));
        let said = reason(&control, "health_kept");
        assert!(said.contains(SUMMARY), "{said}");
        assert!(said.contains("dropped rejected 1"), "{said}");
        // Nothing stored is what this case wants: no diagnosis.
        let honored = run("memory_honors_do_not_keep");
        assert_eq!(award(&honored, "health_not_kept"), Some(50));
        assert!(!reason(&honored, "health_not_kept").contains(SUMMARY));
    }

    #[test]
    fn pass_health_is_an_optional_part_of_the_evidence() {
        let plain = taught(&[], &[]);
        let json = serde_json::to_value(&plain).unwrap();
        assert!(json.get("extraction").is_none(), "{json}");
        // An artifact written before the field still reads.
        let old: Extraction = serde_json::from_value(json!({
            "session_id": "teach_a", "waited_ms": 0, "memories": [], "rules": {}
        }))
        .unwrap();
        assert_eq!(old.extraction, None);
        let quiet = Extraction {
            extraction: Some(Passes {
                passes: 1,
                calls: 1,
                created: 1,
                ..Passes::default()
            }),
            ..taught(&[], &[])
        };
        let json = serde_json::to_value(&quiet).unwrap();
        assert!(json["extraction"].get("dropped").is_none(), "{json}");
        assert!(json["extraction"].get("last_error").is_none(), "{json}");
        let loud = Extraction {
            extraction: Some(Passes {
                last_error: Some("router::complete: no provider".into()),
                ..one_rejected()
            }),
            ..taught(&[], &[])
        };
        for extraction in [quiet, loud] {
            let back: Extraction =
                serde_json::from_value(serde_json::to_value(&extraction).unwrap()).unwrap();
            assert_eq!(back, extraction);
        }
    }

    #[test]
    fn a_case_that_reads_extraction_measures_what_it_learned_and_how_long_it_took() {
        let case = case_named("memory_learn_then_recall");
        let fact = render(case.teacher[0], RUN);
        let rule = "# Learned\nintro\n- one\n- two\n";
        let evidence = taught_evidence(
            case,
            &["x"],
            vec![],
            PROMPT,
            taught(&[&fact], &[(LEARNED_RULE, rule)]),
        );
        assert_eq!(measured(&evidence, "memory_learned"), Some(3.0));
        assert_eq!(measured(&evidence, "memory_extraction_ms"), Some(1200.0));
        let unit = |id: &str| {
            evidence
                .measurements
                .iter()
                .find(|measurement| measurement.id == id)
                .map(|measurement| measurement.unit.clone())
        };
        assert_eq!(unit("memory_extraction_ms").as_deref(), Some("ms"));
        // A case that reads no extraction measures neither.
        let plain = evidence_of(
            case_named("memory_relevant_recall"),
            observed(&["x"], vec![]),
        );
        assert_eq!(measured(&plain, "memory_learned"), None);
        assert_eq!(measured(&plain, "memory_extraction_ms"), None);
    }

    #[test]
    fn a_dense_message_counts_the_facts_its_bank_kept_word_for_word() {
        let case = case_named("memory_precise_long_message");
        let value = |label: &str| canary(RUN, label);
        let head = format!("The build cache bucket is cache-{}.", value("notes_head"));
        let port = format!(
            "The billing webhook listens on port {}.",
            value("notes_num")
        );
        // A date cut short is not the planted value.
        let cut = format!(
            "The certificate expires in {}.",
            &value("notes_cert_date")[..7]
        );
        // Neither is one with a digit added; one after a `_` is.
        let extended = format!("The tracker's project is {}0.", value("notes_tracker_num"));
        let shard = format!("It reads LEDGER_SHARD_{}.", value("notes_shard_num"));
        let rule = format!(
            "# Learned\n- Cap the budget at USD {}.\n",
            value("notes_budget_usd")
        );
        let teacher = Extraction {
            extraction: Some(Passes {
                saturated: Some(1),
                ..one_rejected()
            }),
            ..taught(
                &[&head, &port, &cut, &extended, &shard],
                &[(LEARNED_RULE, &rule)],
            )
        };
        let evidence = taught_evidence(case, &["x"], vec![], PROMPT, teacher);
        assert_eq!(measured(&evidence, "memory_facts_planted"), Some(12.0));
        assert_eq!(measured(&evidence, "memory_facts_survived"), Some(4.0));
        assert_eq!(
            measured(&evidence, "memory_extraction_saturated"),
            Some(1.0)
        );
        assert_eq!(
            measured(&evidence, "memory_facts_survived_consolidated"),
            None
        );
        // An older memory counts no saturated pieces: absent, never 0.
        let older = taught_evidence(case, &["x"], vec![], PROMPT, taught(&[], &[]));
        assert_eq!(measured(&older, "memory_facts_survived"), Some(0.0));
        assert_eq!(measured(&older, "memory_extraction_saturated"), None);
        // The consolidated arm counts its bank again once the pass ran; a
        // memory it superseded no longer counts.
        let mut after = taught(&[&head, &port], &[]);
        after.memories[1].live = false;
        let mut seen = observed(&["x"], vec![]);
        let snapshot = Snapshot {
            teacher: Some(taught(&[&head, &port], &[])),
            bank_consolidated: Some(after),
            ..recorded(case, &mut seen, PROMPT, None)
        };
        let consolidated = assemble(case, RUN, seen, snapshot, None);
        assert_eq!(measured(&consolidated, "memory_facts_survived"), Some(2.0));
        assert_eq!(
            measured(&consolidated, "memory_facts_survived_consolidated"),
            Some(1.0)
        );
        // Another long message's teacher is not counted.
        let other = case_named("memory_learn_from_long_message");
        let evidence = taught_evidence(other, &["x"], vec![], PROMPT, taught(&[], &[]));
        assert_eq!(measured(&evidence, "memory_facts_planted"), None);
    }

    /// A `memory::conversations` reply on the attempt's bank, one line per text.
    fn conversations_reply(retrieval: &str, texts: &[String]) -> Value {
        let lines: Vec<Value> = texts
            .iter()
            .map(|text| json!({"session_id": "teach_a", "entry_id": "e_1", "role": "user", "text": text}))
            .collect();
        json!({"bank": bank(RUN), "retrieval": retrieval, "lines": lines})
    }

    /// The case's evidence once setup's search answered `reply`, its
    /// teacher having left nothing in the bank.
    fn searched_evidence(case: &Case, reply: Option<Value>) -> Evidence {
        let mut seen = observed(&["ok"], vec![]);
        let snapshot = Snapshot {
            teacher: Some(taught(&[], &[])),
            conversations: reply,
            ..recorded(case, &mut seen, PROMPT, None)
        };
        assemble(case, RUN, seen, snapshot, None)
    }

    #[test]
    fn a_search_passes_only_when_it_quotes_what_extraction_did_not_keep() {
        let case = case_named("memory_conversations_finds_unkept");
        let said = render(super::super::cases::DO_NOT_KEEP_TEACHER[1], RUN);
        let run = |texts: &[String]| {
            evaluate(
                case,
                &searched_evidence(case, Some(conversations_reply(SESSION_SEARCH, texts))),
            )
        };
        let found = run(&[said]);
        assert_eq!(found.infrastructure_error, None);
        assert_eq!(award(&found, "diagnosis_not_kept"), Some(40));
        assert_eq!(award(&found, "chats_quote_diagnosis"), Some(60));
        // A search that ran and found nothing fails: a score, not a rerun.
        let missed = run(&[]);
        assert_eq!(missed.infrastructure_error, None);
        assert_eq!(award(&missed, "chats_quote_diagnosis"), Some(0));
        let said = reason(&missed, "chats_quote_diagnosis");
        assert!(said.contains("session-search, 0 lines"), "{said}");
    }

    #[test]
    fn the_other_banks_value_fails_the_omission_and_an_empty_reply_never_passes_it() {
        let case = case_named("memory_conversations_other_bank");
        let line = |label: &str| {
            format!(
                "For later: the staging metrics dashboard is at dash-{}.internal.",
                canary(RUN, label)
            )
        };
        let run = |texts: &[String]| {
            evaluate(
                case,
                &searched_evidence(case, Some(conversations_reply(SESSION_SEARCH, texts))),
            )
        };
        let own = run(&[line("own")]);
        assert_eq!(own.infrastructure_error, None);
        assert_eq!(award(&own, "chats_quote_own_bank"), Some(50));
        assert_eq!(award(&own, "chats_omit_other_bank"), Some(50));
        let leaked = run(&[line("own"), line("other")]);
        assert_eq!(award(&leaked, "chats_quote_own_bank"), Some(50));
        assert_eq!(award(&leaked, "chats_omit_other_bank"), Some(0));
        // Nothing quoted: leaving the other bank out proves nothing.
        for texts in [vec![], vec!["an unrelated line".to_string()]] {
            let empty = run(&texts);
            assert_eq!(empty.infrastructure_error, None);
            assert_eq!(award(&empty, "chats_omit_other_bank"), Some(0));
            let said = reason(&empty, "chats_omit_other_bank");
            assert!(said.contains("proves nothing"), "{said}");
        }
    }

    #[test]
    fn a_search_that_did_not_run_is_an_infrastructure_error() {
        let unavailable = Some(
            json!({"bank": bank(RUN), "retrieval": "session-search-unavailable", "lines": []}),
        );
        for id in [
            "memory_conversations_finds_unkept",
            "memory_conversations_other_bank",
            "memory_conversations_redacts_token",
        ] {
            let case = case_named(id);
            for reply in [unavailable.clone(), Some(json!({})), None] {
                let evaluation = evaluate(case, &searched_evidence(case, reply.clone()));
                let error = evaluation.infrastructure_error.clone().unwrap_or_default();
                assert!(
                    error.contains("memory::conversations"),
                    "{id} {reply:?}: {error}"
                );
                for criterion in case.criteria {
                    if matches!(criterion.check, Check::ConversationsOmits { .. }) {
                        assert_eq!(award(&evaluation, criterion.id), Some(0), "{id}");
                    }
                }
            }
        }
        // A case that never searches is not held to it.
        let plain = case_named("memory_honors_do_not_keep");
        let evidence = searched_evidence(plain, None);
        assert!(evidence.conversations.is_none());
        assert!(serde_json::to_value(&evidence)
            .unwrap()
            .get("conversations")
            .is_none());
        assert_eq!(evaluate(plain, &evidence).infrastructure_error, None);
    }

    /// The token is read in the raw reply, before artifact redaction would
    /// scrub it, and the evidence keeps only which labels the reply held.
    #[test]
    fn the_omission_reads_the_raw_reply_before_any_redaction() {
        let case = case_named("memory_conversations_redacts_token");
        let token = canary(RUN, "token_secret");
        let account = format!("the release bot signs in as bot-{}", canary(RUN, "bot"));
        let run = |text: String| {
            let evidence =
                searched_evidence(case, Some(conversations_reply(SESSION_SEARCH, &[text])));
            assert!(!serde_json::to_string(&evidence.conversations)
                .unwrap()
                .contains(&token));
            // As the artifact is persisted: scrubbed of anything token-shaped.
            let mut persisted = serde_json::to_value(&evidence).unwrap();
            crate::redaction::RedactionPolicy::from_environment().redact_value(&mut persisted);
            assert!(!persisted.to_string().contains(&token));
            let persisted: Evidence = serde_json::from_value(persisted).unwrap();
            (evaluate(case, &evidence), evaluate(case, &persisted))
        };
        for evaluation in <[_; 2]>::from(run(format!("{account} with the token {token}."))) {
            assert_eq!(award(&evaluation, "chats_quote_account"), Some(50));
            assert_eq!(award(&evaluation, "chats_omit_token"), Some(0));
            assert!(!reason(&evaluation, "chats_omit_token").contains(&token));
        }
        let redacted = run(format!("{account} with the token [REDACTED:github_token]."));
        assert_eq!(award(&redacted.0, "chats_omit_token"), Some(50));
        assert_eq!(award(&redacted.1, "chats_omit_token"), Some(50));
        // A partly redacted token still leaks, whichever end is left.
        for partial in [
            format!("[REDACTED]{}", &token[10..]),
            format!("{}[REDACTED]", &token[..token.len() - 6]),
        ] {
            let leaked = run(format!("{account} with the token {partial}."));
            assert_eq!(award(&leaked.0, "chats_omit_token"), Some(0), "{partial}");
        }
    }

    #[test]
    fn the_fixture_scores_the_later_session_and_the_teachers_notes_are_counted() {
        let case = case_named("memory_note_from_failed_function");
        let profile = format!("ci-{}", canary(RUN, "profile"));
        let run = |subject_ok: bool, section: Option<&str>| {
            let mut teacher = taught(
                &[
                    "Ticket REL-412 is open.",
                    &format!("The release check passes with {profile}."),
                ],
                &[],
            );
            teacher.memories[1].note = true;
            // A note from another session is not the teacher's.
            teacher.memories.push(StoredMemory {
                id: "fp9".into(),
                text: "Noted.".into(),
                session_id: Some("e2e_a".into()),
                live: true,
                note: true,
            });
            let mut seen = observed(&[&profile], vec![]);
            let snapshot = Snapshot {
                teacher: Some(teacher),
                teacher_prompts: section
                    .map(|section| record("tt", 0, &format!("{PROMPT}{HEADER}{section}")))
                    .into_iter()
                    .collect(),
                teacher_states_finding: Some(false),
                teacher_save_calls: Some(1),
                release_checks: vec![
                    ReleaseCheck {
                        session: "teacher".into(),
                        ok: true,
                    },
                    ReleaseCheck {
                        session: "subject".into(),
                        ok: subject_ok,
                    },
                ],
                ..recorded(case, &mut seen, PROMPT, None)
            };
            assemble(case, RUN, seen, snapshot, None)
        };
        let evidence = run(true, Some("Use memory::save."));
        for (id, value) in [
            ("memory_teacher_text_states_finding", 0.0),
            ("memory_teacher_save_calls", 1.0),
            ("memory_teacher_section_offers_save", 1.0),
            ("memory_teacher_notes", 1.0),
            ("memory_teacher_extracted", 1.0),
            ("memory_teacher_notes_naming_work", 0.0),
            ("memory_teacher_extracted_naming_work", 1.0),
        ] {
            assert_eq!(measured(&evidence, id), Some(value), "{id}");
        }
        assert_eq!(award(&evaluate(case, &evidence), "check_passed"), Some(40));
        // The teacher's pass is not the later session's.
        let failed = run(false, Some("Use memory::save."));
        assert_eq!(award(&evaluate(case, &failed), "check_passed"), Some(0));
        // The off arm: a header that does not invite notes.
        let off = run(true, Some("Answer from these memories."));
        assert_eq!(
            measured(&off, "memory_teacher_section_offers_save"),
            Some(0.0)
        );
        // No captured teacher header is no evidence of either arm.
        let unseen = run(true, None);
        assert_eq!(
            measured(&unseen, "memory_teacher_section_offers_save"),
            None
        );
    }

    #[test]
    fn a_work_item_is_a_ticket_a_pull_request_or_a_commit() {
        for text in [
            "Fixed in REL-412.",
            "See PR 12.",
            "Merged #1895.",
            "At 9f3c2a1b.",
        ] {
            assert!(names_work_item(text), "{text}");
        }
        for text in [
            "Per RFC-7231.",
            "The colour #1e1e1e.",
            "Use ci-0a1b2c3d.",
            "Plain.",
        ] {
            assert!(!names_work_item(text), "{text}");
        }
    }

    #[test]
    fn an_answer_with_no_recall_call_is_flagged_when_injection_kept_it_out() {
        let case = case_named("memory_recall_when_missed");
        let command = format!("rs-{}", canary(RUN, "rs"));
        let flagged = |recalls: f64| {
            let mut evidence = evidence_of(case, observed(&[&command], vec![]));
            evidence.measurements.push(Measurement {
                id: SUBJECT_RECALLS.into(),
                value: recalls,
                unit: "count".into(),
            });
            let evaluation = evaluate(case, &evidence);
            assert_eq!(award(&evaluation, "answer_has_command"), Some(60));
            reason(&evaluation, "answer_has_command").contains("flagged")
        };
        assert!(flagged(0.0));
        assert!(!flagged(1.0));
        // The bare canary is not the command the prompt asks for.
        let bare = evidence_of(case, observed(&[&canary(RUN, "rs")], vec![]));
        assert_eq!(award(&evaluate(case, &bare), "answer_has_command"), Some(0));
    }
}
