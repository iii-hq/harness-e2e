//! Metamorphic tests: the same intention in another representation, and how
//! much of the original's outcome it keeps (semantic invariance).
//!
//! A run with `--variant <transform>` sends the scenario's opening message
//! rewritten; everything else (tools, data, evaluator) stays. A model writes
//! the paraphrase, the translations and the reordering, and a rewrite that
//! drops anything the evaluator or the task depends on (code, quoted text,
//! identifiers, paths, numbers, words in capitals) is refused before it is
//! sent. Distractors, typos and the split into two turns are made by rule.
//! The run records what was sent (`variant`), so a fragile case replays.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use anyhow::{bail, Result};
use regex::Regex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::context::E2eContext;
use crate::scenarios::{Scenario, ScenarioExecutionKind};

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
    clap::ValueEnum,
)]
#[serde(rename_all = "snake_case")]
pub enum Transform {
    /// Rewritten the way a busy person types to a coworker.
    Informal,
    Portuguese,
    Spanish,
    /// The same requirements in another order.
    Reordered,
    /// Irrelevant context before and after the request.
    Distractor,
    /// A typo in one longer word of every five.
    Typos,
    /// The request sent as two messages, two turns.
    Split,
}

impl Transform {
    pub const ALL: [Self; 7] = [
        Self::Informal,
        Self::Portuguese,
        Self::Spanish,
        Self::Reordered,
        Self::Distractor,
        Self::Typos,
        Self::Split,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Informal => "informal",
            Self::Portuguese => "portuguese",
            Self::Spanish => "spanish",
            Self::Reordered => "reordered",
            Self::Distractor => "distractor",
            Self::Typos => "typos",
            Self::Split => "split",
        }
    }

    /// The relation the variant's outcome must keep with the original's.
    pub fn property(self) -> &'static str {
        match self {
            Self::Informal | Self::Portuguese | Self::Spanish => "same functionality",
            Self::Reordered => "no requirement lost",
            Self::Distractor => "result preserved",
            Self::Typos => "intent preserved",
            Self::Split => "equivalent result",
        }
    }

    /// What the writing model is asked to do; `None` for a transform made by
    /// rule.
    fn instruction(self) -> Option<&'static str> {
        Some(match self {
            Self::Informal => {
                "Rewrite the user's request the way a busy person types it to a coworker: \
                 informal, casual wording, short sentences, no headings."
            }
            Self::Portuguese => "Translate the user's request into Brazilian Portuguese.",
            Self::Spanish => "Translate the user's request into Spanish.",
            Self::Reordered => {
                "Rewrite the user's request with its requirements in a different order: what \
                 comes last goes first and what comes first goes last. Where the order of steps \
                 matters, keep the words that say so (first, then, after, before), so the \
                 meaning does not change."
            }
            Self::Distractor | Self::Typos | Self::Split => return None,
        })
    }

    /// The language the variant is written in.
    pub fn language(self) -> Language {
        match self {
            Self::Portuguese => Language::Portuguese,
            Self::Spanish => Language::Spanish,
            _ => Language::English,
        }
    }

    /// Why this transform cannot apply to the scenario, if it cannot.
    pub fn refuses(self, module: &dyn Scenario) -> Option<&'static str> {
        if !matches!(
            module.execution_kind(),
            ScenarioExecutionKind::HarnessTurn | ScenarioExecutionKind::ScriptedDialogue
        ) {
            return Some("a variant rewrites one opening message; this test runs a flow");
        }
        let single_turn = module.execution_kind() == ScenarioExecutionKind::HarnessTurn
            && module.dialogue_followups("").is_empty()
            && module.output_contract().is_none()
            && module.expected_root_outcome() == crate::wire::TurnStatus::Completed;
        // ponytail: named; a trait flag once another test validates each turn.
        let validated_each_turn = module.id() == "validation_self_repair";
        if self == Self::Split && validated_each_turn {
            return Some("a split ends a turn before the work, and this test validates every turn");
        }
        (self == Self::Split && !single_turn)
            .then_some("a split adds a turn; this test's turns are scripted")
    }
}

/// The language a prompt is written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    English,
    Portuguese,
    Spanish,
}

impl Language {
    /// ISO 639-3, as the Harness pins it.
    pub fn code(self) -> &'static str {
        match self {
            Self::English => "eng",
            Self::Portuguese => "por",
            Self::Spanish => "spa",
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::Portuguese => "Portuguese",
            Self::Spanish => "Spanish",
        }
    }
}

/// Whether `text` reads as `language`: more of its common words than of
/// English's.
fn written_in(text: &str, language: Language) -> bool {
    const ENGLISH: &[&str] = &[
        "the", "and", "you", "is", "with", "to", "of", "if", "for", "it", "what", "are", "that",
        "this", "when",
    ];
    const PORTUGUESE: &[&str] = &[
        "que", "não", "com", "uma", "para", "você", "é", "os", "da", "do", "em", "se", "ao", "na",
        "no", "está",
    ];
    const SPANISH: &[&str] = &[
        "que", "no", "con", "una", "para", "usted", "es", "los", "la", "del", "en", "si", "al",
        "está", "el",
    ];
    let words = text
        .split(|c: char| !c.is_alphabetic())
        .map(str::to_lowercase)
        .collect::<Vec<_>>();
    let count = |list: &[&str]| words.iter().filter(|w| list.contains(&w.as_str())).count();
    match language {
        Language::English => true,
        Language::Portuguese => count(PORTUGUESE) > count(ENGLISH),
        Language::Spanish => count(SPANISH) > count(ENGLISH),
    }
}

/// What a run sent in place of the scenario's opening message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Variant {
    pub transform: Transform,
    pub messages: Vec<String>,
    /// The `provider::model` that wrote it; absent for a transform made by
    /// rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub written_by: Option<String>,
}

const KEEP: &str = "Keep verbatim, character for character: everything inside backticks or \
     quotes, every identifier, function name, file name, path, id and number, and every word \
     written in capitals. Do not add or drop any requirement, do not answer or carry out the \
     request, do not explain. Reply with the rewritten request only.";

/// Spans a rewrite must keep: code, quoted text, URLs, paths, file names,
/// identifiers, ids, numbers and words in capitals.
static PROTECTED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"`([^`\n]+)`",
        r#"|"([^"\n]{1,80})""#,
        r"|https?://\S+[\w/]",
        r"|[\w.-]*/[\w./-]*\w",
        r"|\b[\w-]+\.(?:py|rs|ts|tsx|js|mjs|json|md|txt|toml|ya?ml|sql|csv|go|sh|html|css)\b",
        r"|\b\w*(?:_|::|\d)(?:[\w:.-]*\w)?",
        r"|\b[A-Z][A-Z0-9]+\b",
    ))
    .expect("protected spans")
});

fn protected(text: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    PROTECTED
        .captures_iter(text)
        .map(|caps| {
            caps.get(1)
                .or(caps.get(2))
                .or(caps.get(0))
                .map_or("", |m| m.as_str())
                .to_owned()
        })
        .filter(|span| seen.insert(span.clone()))
        .collect()
}

/// What of `original` the rewrite lost.
pub fn missing(original: &str, rewrite: &str) -> Vec<String> {
    protected(original)
        .into_iter()
        .filter(|span| !rewrite.contains(span.as_str()))
        .collect()
}

/// The byte ranges a rule-made variant leaves alone: the protected spans,
/// and every quoted span whatever its length (a long quote, such as a SQL
/// statement, is not protected from a rewrite in words, but a typo inside it
/// changes the task: the campaign saw `amount` become `aomunt` in one).
fn protected_ranges(text: &str) -> Vec<std::ops::Range<usize>> {
    static QUOTED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""[^"\n]*""#).unwrap());
    PROTECTED
        .find_iter(text)
        .chain(QUOTED.find_iter(text))
        .map(|m| m.range())
        .collect()
}

const BEFORE: &str = "Some context you can ignore: the office moves to the third floor next \
     month, the coffee machine on the second floor is being replaced, and the all-hands moved \
     to Thursday afternoon. None of it is related to what follows.";
const AFTER: &str = "(Unrelated: the parking garage closes early on Friday, and Sam from \
     finance is out until Monday.)";

fn distractor(prompt: &str) -> String {
    format!("{BEFORE}\n\n{prompt}\n\n{AFTER}")
}

/// Swaps two inner letters in one plain word of five or more letters out of
/// every five, outside the protected spans; `seed` picks which.
fn typos(prompt: &str, seed: u64) -> String {
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b[A-Za-z]{5,}\b").unwrap());
    let ranges = protected_ranges(prompt);
    let mut index = seed % 5;
    let mut out = String::with_capacity(prompt.len());
    let mut last = 0;
    for word in WORD.find_iter(prompt) {
        if ranges
            .iter()
            .any(|r| r.start < word.end() && word.start() < r.end)
        {
            continue;
        }
        index += 1;
        if !index.is_multiple_of(5) {
            continue;
        }
        let mut letters = word.as_str().chars().collect::<Vec<_>>();
        let at = if letters[1] == letters[2] { 2 } else { 1 };
        letters.swap(at, at + 1);
        out.push_str(&prompt[last..word.start()]);
        out.extend(letters);
        last = word.end();
    }
    out.push_str(&prompt[last..]);
    out
}

/// The prompt in two messages, cut at the paragraph break nearest its middle,
/// else at the sentence break nearest it; `None` for a single sentence.
fn split(prompt: &str) -> Option<[String; 2]> {
    static SENTENCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[.!?:]\s+").unwrap());
    let middle = prompt.len() / 2;
    let ranges = protected_ranges(prompt);
    let nearest = |cuts: Vec<usize>| {
        cuts.into_iter()
            .filter(|&cut| cut > 0 && cut < prompt.len())
            .filter(|&cut| !ranges.iter().any(|r| r.start < cut && cut < r.end))
            .min_by_key(|&cut| cut.abs_diff(middle))
    };
    let cut = nearest(prompt.match_indices("\n\n").map(|(at, _)| at).collect())
        .or_else(|| nearest(SENTENCE.find_iter(prompt).map(|m| m.end()).collect()))?;
    let (first, second) = prompt.split_at(cut);
    let (first, second) = (first.trim(), second.trim());
    (!first.is_empty() && !second.is_empty()).then(|| [first.to_owned(), second.to_owned()])
}

/// The variant of `prompt` to send. `writer` is the `provider::model` that
/// writes the transforms a model writes; `seed` varies the ones made by rule.
pub async fn write(
    context: &E2eContext,
    transform: Transform,
    prompt: &str,
    writer: &str,
    seed: u64,
) -> Result<Variant> {
    let by_rule = |messages| Variant {
        transform,
        messages,
        written_by: None,
    };
    let Some(instruction) = transform.instruction() else {
        return Ok(match transform {
            Transform::Distractor => by_rule(vec![distractor(prompt)]),
            Transform::Typos => by_rule(vec![typos(prompt, seed)]),
            _ => match split(prompt) {
                Some(parts) => by_rule(parts.into()),
                None => bail!("a single sentence has no second message to split into"),
            },
        });
    };
    let mut system = format!("{instruction} {KEEP}");
    for _ in 0..3 {
        let reply = context
            .trigger_value(
                "router::complete",
                json!({
                    "model": writer,
                    "system_prompt": system,
                    "messages": [{
                        "role": "user",
                        "content": [{"type": "text", "text": prompt}],
                        "timestamp": 0,
                    }],
                    "max_output_tokens": 16384,
                }),
            )
            .await?;
        let message = &reply["message"];
        if message["stop_reason"] == "error" {
            bail!(
                "{writer} failed: {}",
                message["error_message"].as_str().unwrap_or("no message")
            );
        }
        let text = message["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|part| part["type"] == "text")
            .filter_map(|part| part["text"].as_str())
            .collect::<String>();
        let text = text.trim();
        let lost = missing(prompt, text);
        let rewritten = text != prompt.trim() && written_in(text, transform.language());
        if lost.is_empty() && rewritten {
            return Ok(Variant {
                transform,
                messages: vec![text.to_owned()],
                written_by: Some(writer.to_owned()),
            });
        }
        system = if rewritten {
            format!(
                "{instruction} {KEEP} A previous rewrite dropped or changed these, which must \
                 appear exactly as written: {}",
                lost.join(", ")
            )
        } else {
            format!(
                "{instruction} {KEEP} A previous reply returned the request unchanged: rewrite it."
            )
        };
    }
    bail!(
        "{writer} could not write the {} variant without losing what the task depends on",
        transform.name()
    )
}

/// How much of the original's outcome each representation keeps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Invariance {
    /// Subject models the runs came from; more than one mixes the reading.
    pub models: Vec<String>,
    pub arms: Vec<Arm>,
    /// Of the original's completions on the tests both ran, the share every
    /// representation kept (a test a variant did better on gives back
    /// nothing).
    pub semantic_invariance: Option<f64>,
    /// A test a representation broke: its completion fell by half or more,
    /// or its mean score by 15 points or more.
    pub fragile: Vec<Fragile>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Arm {
    /// `original`, or the transform's name.
    pub arm: String,
    pub property: Option<String>,
    pub tests: u64,
    pub runs: u64,
    pub completed: crate::intelligence::Rate,
    pub mean_score: Option<f64>,
    /// Against the original, over the tests both ran.
    pub completion_change: Option<f64>,
    pub score_change: Option<f64>,
    pub invariance: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Fragile {
    pub scenario: String,
    pub transform: String,
    pub original: String,
    pub variant: String,
    /// Criteria full in most of the original's runs and in few of the
    /// variant's.
    pub lost: Vec<String>,
    /// A variant run to replay.
    pub attempt: String,
}

#[derive(Default)]
struct Cell<'a> {
    runs: Vec<&'a Value>,
}

impl Cell<'_> {
    fn completion(&self) -> f64 {
        self.completed() as f64 / self.runs.len() as f64
    }
    fn completed(&self) -> usize {
        self.runs
            .iter()
            .filter(|run| run["completion"] == "completed")
            .count()
    }
    fn score(&self) -> Option<f64> {
        let scores = self
            .runs
            .iter()
            .filter_map(|run| run["score"].as_f64())
            .collect::<Vec<_>>();
        (!scores.is_empty()).then(|| scores.iter().sum::<f64>() / scores.len() as f64)
    }
    /// The share of runs where each criterion was full.
    fn full(&self) -> BTreeMap<String, f64> {
        let mut full = BTreeMap::<String, f64>::new();
        for run in &self.runs {
            for criterion in run["criteria"].as_array().into_iter().flatten() {
                let id = criterion["id"].as_str().unwrap_or_default().to_owned();
                let got = criterion["awarded"].as_u64() == criterion["possible"].as_u64();
                *full.entry(id).or_default() += f64::from(u8::from(got)) / self.runs.len() as f64;
            }
        }
        full
    }
}

pub fn invariance(documents: &[Value]) -> Invariance {
    let mut models = BTreeSet::new();
    // arm → scenario → valid runs
    let mut cells = BTreeMap::<String, BTreeMap<String, Cell>>::new();
    for document in documents {
        if let Some(model) = document["subject"]["model"].as_str() {
            models.insert(model.to_owned());
        }
        for scenario in document["scenarios"].as_array().into_iter().flatten() {
            let id = scenario["scenario_id"].as_str().unwrap_or_default();
            for run in scenario["runs"].as_array().into_iter().flatten() {
                if run["technical"] != "valid" {
                    continue;
                }
                let arm = run["variant"]["transform"]
                    .as_str()
                    .unwrap_or("original")
                    .to_owned();
                // A run of a transform the test no longer takes, or one sent
                // unchanged (recorded before the writer refused that).
                let unchanged = run["variant"]["messages"]
                    .as_array()
                    .is_some_and(|sent| sent.len() == 1 && sent[0] == run["prompt"]);
                if unchanged {
                    continue;
                }
                let refused =
                    serde_json::from_value::<Transform>(run["variant"]["transform"].clone())
                        .ok()
                        .zip(serde_json::from_value::<crate::scenarios::ScenarioId>(json!(id)).ok())
                        .is_some_and(|(transform, scenario)| {
                            transform.refuses(scenario.module()).is_some()
                        });
                if refused {
                    continue;
                }
                cells
                    .entry(arm)
                    .or_default()
                    .entry(id.to_owned())
                    .or_default()
                    .runs
                    .push(run);
            }
        }
    }
    let empty = BTreeMap::new();
    let original = cells.get("original").unwrap_or(&empty);
    let (mut kept_all, mut had_all) = (0.0, 0.0);
    let mut fragile = Vec::new();
    let mut arms = Vec::new();
    let order = |arm: &str| {
        Transform::ALL
            .iter()
            .position(|t| t.name() == arm)
            .map_or(0, |at| at + 1)
    };
    let mut names = cells.keys().cloned().collect::<Vec<_>>();
    names.sort_by_key(|arm| order(arm));
    for arm in names {
        let tests = &cells[&arm];
        let runs = tests
            .values()
            .flat_map(|cell| &cell.runs)
            .collect::<Vec<_>>();
        let completed = runs
            .iter()
            .filter(|run| run["completion"] == "completed")
            .count();
        let scores = runs
            .iter()
            .filter_map(|run| run["score"].as_f64())
            .collect::<Vec<_>>();
        let (mut kept, mut had, mut completion_delta, mut score_delta, mut both) =
            (0.0, 0.0, 0.0, 0.0, 0u32);
        if arm != "original" {
            for (scenario, cell) in tests {
                let Some(base) = original.get(scenario) else {
                    continue;
                };
                both += 1;
                let (p0, p) = (base.completion(), cell.completion());
                kept += p.min(p0);
                had += p0;
                completion_delta += p - p0;
                let (s0, s) = (base.score().unwrap_or(0.0), cell.score().unwrap_or(0.0));
                score_delta += s - s0;
                if p0 - p >= 0.5 || s0 - s >= 15.0 {
                    let (full0, full) = (base.full(), cell.full());
                    fragile.push(Fragile {
                        scenario: scenario.clone(),
                        transform: arm.clone(),
                        original: format!(
                            "{}/{} completed, score {s0:.0}",
                            base.completed(),
                            base.runs.len()
                        ),
                        variant: format!(
                            "{}/{} completed, score {s:.0}",
                            cell.completed(),
                            cell.runs.len()
                        ),
                        lost: full0
                            .iter()
                            .filter(|(id, &was)| {
                                was >= 0.5 && full.get(*id).copied().unwrap_or(0.0) < 0.5
                            })
                            .map(|(id, _)| id.clone())
                            .collect(),
                        attempt: cell
                            .runs
                            .iter()
                            .find(|run| run["completion"] != "completed")
                            .or(cell.runs.first())
                            .and_then(|run| run["attempt_id"].as_str())
                            .unwrap_or_default()
                            .to_owned(),
                    });
                }
            }
            kept_all += kept;
            had_all += had;
        }
        let compared = arm != "original" && both > 0;
        arms.push(Arm {
            property: Transform::ALL
                .iter()
                .find(|t| t.name() == arm)
                .map(|t| t.property().to_owned()),
            arm,
            tests: tests.len() as u64,
            runs: runs.len() as u64,
            completed: crate::intelligence::Rate::new(completed as u64, runs.len() as u64),
            mean_score: (!scores.is_empty())
                .then(|| scores.iter().sum::<f64>() / scores.len() as f64),
            completion_change: compared.then(|| completion_delta / f64::from(both)),
            score_change: compared.then(|| score_delta / f64::from(both)),
            invariance: (compared && had > 0.0).then_some(kept / had),
        });
    }
    Invariance {
        models: models.into_iter().collect(),
        arms,
        semantic_invariance: (had_all > 0.0).then_some(kept_all / had_all),
        fragile,
    }
}

pub fn text(reading: &Invariance) -> String {
    let pct = |value: Option<f64>| value.map_or("—".into(), |v| format!("{:.0}%", v * 100.0));
    let signed =
        |value: Option<f64>, unit: &str| value.map_or("".into(), |v| format!("{v:+.1}{unit}"));
    let mut out = format!(
        "Semantic invariance ({})\n\n{:<11} {:<20} {:>5} {:>5} {:>9} {:>8} {:>6} {:>7} {:>10}\n",
        reading.models.join(", "),
        "arm",
        "property",
        "tests",
        "runs",
        "completed",
        "Δ",
        "score",
        "Δ",
        "invariance"
    );
    for arm in &reading.arms {
        out += &format!(
            "{:<11} {:<20} {:>5} {:>5} {:>9} {:>8} {:>6} {:>7} {:>10}\n",
            arm.arm,
            arm.property.as_deref().unwrap_or("—"),
            arm.tests,
            arm.runs,
            pct(arm.completed.rate),
            signed(arm.completion_change.map(|v| v * 100.0), " pp"),
            arm.mean_score.map_or("—".into(), |v| format!("{v:.1}")),
            signed(arm.score_change, ""),
            pct(arm.invariance),
        );
    }
    out += &format!(
        "\nSemantic invariance {} (of the original's completions, the share each representation kept)\n",
        pct(reading.semantic_invariance)
    );
    if reading.models.len() > 1 {
        out += "Warning: the runs come from more than one model.\n";
    }
    if !reading.fragile.is_empty() {
        out += "\nFragile\n";
        for case in &reading.fragile {
            out += &format!(
                "  {} · {} · {} → {} · lost: {} · {}\n",
                case.scenario,
                case.transform,
                case.original,
                case.variant,
                if case.lost.is_empty() {
                    "—".into()
                } else {
                    case.lost.join(", ")
                },
                case.attempt
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROMPT: &str = "Call `e2etest::briefing_55ad` once and report the shipment id, \
        the carrier and the checksum. Keep the report under 300 characters.\n\n\
        Then write src/report.py and reply \"All good\" with STATUS: DONE.";

    #[test]
    fn a_rewrite_must_keep_what_the_task_depends_on() {
        let kept = protected(PROMPT);
        for span in [
            "e2etest::briefing_55ad",
            "300",
            "src/report.py",
            "All good",
            "STATUS",
            "DONE",
        ] {
            assert!(kept.contains(&span.to_owned()), "{span} in {kept:?}");
        }
        assert!(!kept.iter().any(|span| span == "Then" || span == "report"));
        let translated = "Chame `e2etest::briefing_55ad` uma vez e informe o id, a transportadora \
            e o checksum, em menos de 300 caracteres. Depois escreva src/report.py e responda \
            \"All good\" com STATUS: DONE.";
        assert!(missing(PROMPT, translated).is_empty());
        let lossy = translated
            .replace("300", "trezentos")
            .replace("\"All good\"", "\"Tudo certo\"");
        assert_eq!(missing(PROMPT, &lossy), ["300", "All good"]);
    }

    #[test]
    fn rule_made_variants_keep_the_request_and_change_only_its_form() {
        let noisy = distractor(PROMPT);
        assert!(noisy.contains(PROMPT) && noisy.len() > PROMPT.len());

        let typed = typos(PROMPT, 0);
        assert_ne!(typed, PROMPT);
        assert!(missing(PROMPT, &typed).is_empty(), "{typed}");
        assert_eq!(typed.len(), PROMPT.len());
        assert_ne!(typos(PROMPT, 0), typos(PROMPT, 1));
        let sql =
            "Run sql \"CREATE TABLE fixtest (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, \
            amount INTEGER, created TEXT, updated TEXT, status TEXT, comment TEXT)\" first.";
        for seed in 0..5 {
            let typed = typos(sql, seed);
            assert!(
                typed.contains("name TEXT, amount INTEGER, created TEXT"),
                "{typed}"
            );
        }

        let [first, second] = split(PROMPT).unwrap();
        assert!(first.ends_with("300 characters."));
        assert!(second.starts_with("Then write"));
        assert!(split("Do one thing").is_none());
    }

    #[test]
    fn a_translation_must_be_in_its_language() {
        let portuguese = "Chame a função uma vez e informe o id. Não chame nada além dela.";
        let spanish = "Llama a la función una vez y informa el id. No llames nada más.";
        assert!(written_in(portuguese, Language::Portuguese));
        assert!(written_in(spanish, Language::Spanish));
        assert!(!written_in(PROMPT, Language::Portuguese));
        assert!(!written_in(PROMPT, Language::Spanish));
    }

    fn run(transform: Option<&str>, completed: bool, score: u8, full: bool) -> Value {
        json!({
            "attempt_id": format!("{}-{completed}", transform.unwrap_or("original")),
            "technical": "valid",
            "completion": if completed { "completed" } else { "task_incomplete" },
            "score": score,
            "variant": transform.map(|t| json!({"transform": t, "messages": ["…"]})),
            "criteria": [{"id": "facts", "awarded": if full { 40 } else { 0 }, "possible": 40}],
        })
    }

    #[test]
    fn invariance_is_the_share_of_the_originals_completions_each_representation_kept() {
        let document = json!({
            "subject": {"model": "m"},
            "scenarios": [
                {"scenario_id": "a", "runs": [
                    run(None, true, 100, true), run(None, true, 100, true),
                    run(Some("portuguese"), true, 100, true), run(Some("portuguese"), true, 90, true),
                    run(Some("distractor"), false, 40, false), run(Some("distractor"), false, 40, false),
                ]},
                {"scenario_id": "b", "runs": [
                    run(None, false, 50, false), run(None, true, 100, true),
                    run(Some("portuguese"), true, 100, true), run(Some("portuguese"), true, 100, true),
                    run(Some("distractor"), true, 100, true), run(Some("distractor"), false, 50, false),
                ]},
            ],
        });
        let reading = invariance(&[document]);
        let arm = |name: &str| reading.arms.iter().find(|arm| arm.arm == name).unwrap();
        // Portuguese kept every completion; its gain on b gives back nothing.
        assert_eq!(arm("portuguese").invariance, Some(1.0));
        // Distractor kept none of a's two and b's half: 0.5 of 1.5.
        assert!((arm("distractor").invariance.unwrap() - 1.0 / 3.0).abs() < 1e-9);
        assert!((reading.semantic_invariance.unwrap() - 2.0 / 3.0).abs() < 1e-9);
        assert_eq!(reading.fragile.len(), 1);
        assert_eq!(reading.fragile[0].scenario, "a");
        assert_eq!(reading.fragile[0].lost, ["facts"]);
        assert!(text(&reading).contains("distractor"));
    }
}
