//! Deterministic checks for the Registry planning deliverable.
//!
//! `registry_planning` asks the subject for an implementation plan and scores
//! it against the twenty binary planning metrics in `metrics.json`. Each
//! metric is answered here by inspecting the plan text itself: a Markdown
//! document to begin with (the completion gate), contract
//! terms that must be stated, pinned-source paths that must be cited, an
//! ordered implementation sequence, proposed tests that carry an expected
//! result, and the absence of excluded work. Every observation cites the plan
//! lines it matched, so the awarded points are reproducible from the
//! deliverable alone. The checks are structural: they prove that the plan
//! states the contract, not that the stated plan would work.

use serde_json::{json, Value};

pub(super) const VALIDATOR: &str = "deterministic-plan-checks";

/// Backend files at the pinned Registry commit that can host or call the
/// comparison behaviour (reference plan, section 3).
const BACKEND_PATHS: &[&str] = &[
    "api/src/services/worker.service.ts",
    "api/src/repositories/worker.repository.ts",
    "api/src/controllers/",
    "api/src/main.ts",
    "api/src/lib/types.ts",
    "api/src/db/schema.ts",
    "api/src/lib/",
];
/// Frontend files at the pinned Registry commit that participate in the
/// worker page (reference plan, section 3).
const FRONTEND_PATHS: &[&str] = &[
    "app/src/app/workers/[slug]/page.tsx",
    "app/src/components/page-tabs.tsx",
    "app/src/components/versions-panel.tsx",
    "app/src/lib/data.ts",
    "app/src/lib/types.ts",
];
/// Phrases that state set semantics for schema `required` and `enum` arrays.
const SET_TERMS: &[&str] = &[
    "as sets",
    "as a set",
    "set semantics",
    "set comparison",
    "set equality",
    "order-insensitive",
    "order insensitive",
    "unordered",
    "ignore order",
    "ignoring order",
    "ignores order",
    "regardless of order",
    "irrespective of order",
    "sorted before compar",
    "sort before compar",
    "normalize order",
    "normalise order",
];
/// Work the requirements exclude from the deliverable. A plan may mention
/// these only in a sentence that rules them out. Publishing and promoting
/// are matched as proposals: "published date" and `promotedAt` are fixture
/// data the requirements ask for, and "the publish path" is existing code
/// while "a publish endpoint" is new.
const EXCLUDED_WORK: &[&str] = &[
    "download chart",
    "binary-size chart",
    "binary size chart",
    "30-day download",
    "30 day download",
    "download statistics",
    "cache-hit",
    "cache hit",
    "json patch library",
    "json-patch library",
    "database migration",
    "new migration",
    "publish a ",
    "publish the ",
    "publish worker",
    "publishing support",
    " a publish ",
    "promote ",
];
const NEGATIONS: &[&str] = &[
    "not ",
    "no ",
    "never",
    "exclud",
    "out of scope",
    "outside",
    "without",
    "avoid",
    "skip",
    "beyond",
    "n't",
    "non-goal",
];
/// A heading whose title starts with one of these rules out what its section
/// lists. A phrase that holds another comes before it.
const SCOPE_HEADINGS: &[&str] = &[
    "out of scope",
    "out-of-scope",
    "not in scope",
    "non-goal",
    "scope exclusions",
    "excluded from scope",
    "excluded",
    "exclusions",
];
const EXPECTATION_TERMS: &[&str] = &[
    "expect", "should", "must", "return", "assert", "->", "→", "yield", "produce", "result",
    "respond", "show", "display", "render", "receive", "==", "equal", "contain", "fail", "succeed",
    "error", "status", "reject", "accept",
];
/// A list item that starts with one of these is a command to run, not a
/// proposed test. No English word: "make sure ..." is a test name.
const COMMANDS: &[&str] = &["pnpm ", "npm ", "npx ", "yarn ", "bun ", "docker ", "curl "];

struct Line {
    normalized: String,
    /// The trimmed line, cut to 240 characters for evidence.
    original: String,
    /// The whole trimmed line.
    text: String,
}

struct Section<'a> {
    title: String,
    lines: &'a [Line],
}

struct Document {
    lines: Vec<Line>,
}

struct Outcome {
    passed: bool,
    reason: String,
    evidence: Vec<String>,
}

/// A line as the checks read it: lowercase, single spaces, no code ticks and
/// no emphasis marks, so that "as **sets**" states "as sets". The `*` that
/// open a line stay: a bullet is still a list item, and a line that opens with
/// emphasis ("**1. Unit tests**") is still none. A `*` inside a code span is a
/// wildcard and stays, where the line's ticks pair up: a span that wraps
/// leaves one tick, and which side of it is code is not known.
/// `_` stays too, as part of names and paths.
fn normalize(line: &str) -> String {
    let line = line.trim_start().to_lowercase();
    let (opening, text) = line.split_at(line.len() - line.trim_start_matches('*').len());
    let paired = text.matches('`').count() % 2 == 0;
    let text = text
        .split('`')
        .enumerate()
        .map(|(index, part)| match index % 2 {
            1 if paired => part.to_string(),
            _ => part.replace('*', ""),
        })
        .collect::<String>();
    format!("{opening}{text}")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

impl Document {
    fn new(plan: &str) -> Self {
        let lines = plan
            .lines()
            .map(|line| Line {
                normalized: normalize(line),
                original: line.trim().chars().take(240).collect(),
                text: line.trim().to_string(),
            })
            .collect();
        Self { lines }
    }

    fn find(&self, term: &str) -> Option<&Line> {
        self.lines
            .iter()
            .find(|line| line.normalized.contains(term))
    }

    fn find_any<'a>(&self, terms: &[&'a str]) -> Option<(&'a str, &Line)> {
        terms
            .iter()
            .find_map(|term| self.find(term).map(|line| (*term, line)))
    }

    /// Markdown sections: each heading with the lines up to the next heading
    /// of the same or a higher level.
    fn sections(&self) -> Vec<Section<'_>> {
        let mut sections = Vec::new();
        let headings = self
            .lines
            .iter()
            .enumerate()
            .filter_map(|(index, line)| heading_level(&line.normalized).map(|level| (index, level)))
            .collect::<Vec<_>>();
        for (position, (start, level)) in headings.iter().enumerate() {
            let end = headings[position + 1..]
                .iter()
                .find(|(_, next_level)| *next_level <= *level)
                .map(|(index, _)| *index)
                .unwrap_or(self.lines.len());
            sections.push(Section {
                title: self.lines[*start]
                    .normalized
                    .trim_start_matches('#')
                    .trim()
                    .to_string(),
                lines: &self.lines[*start + 1..end],
            });
        }
        sections
    }
}

fn heading_level(line: &str) -> Option<usize> {
    let hashes = line
        .chars()
        .take_while(|character| *character == '#')
        .count();
    (hashes > 0 && line[hashes..].starts_with(' ')).then_some(hashes)
}

fn is_numbered_item(line: &str) -> bool {
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    (digits > 0 && matches!(line[digits..].chars().next(), Some('.') | Some(')')))
        || line.starts_with("step ")
}

fn is_list_item(line: &str) -> bool {
    line.starts_with("- ") || line.starts_with("* ") || is_numbered_item(line)
}

fn table_cells(line: &str) -> Option<Vec<&str>> {
    if !line.starts_with('|') {
        return None;
    }
    let cells = line
        .trim_matches('|')
        .split('|')
        .map(str::trim)
        .collect::<Vec<_>>();
    if cells
        .iter()
        .all(|cell| cell.chars().all(|character| matches!(character, '-' | ':')))
    {
        return None;
    }
    Some(cells)
}

/// Every group must be matched by at least one of its terms.
fn all_groups(document: &Document, groups: &[&[&str]]) -> Outcome {
    let mut matched = Vec::new();
    let mut missing = Vec::new();
    let mut evidence = Vec::new();
    for group in groups {
        match document.find_any(group) {
            Some((term, line)) => {
                matched.push(term.to_string());
                if !evidence.contains(&line.original) {
                    evidence.push(line.original.clone());
                }
            }
            None => missing.push(group.join(" | ")),
        }
    }
    Outcome {
        passed: missing.is_empty(),
        reason: if missing.is_empty() {
            format!("plan states {}", matched.join(", "))
        } else {
            format!(
                "plan does not state any of: {}",
                missing
                    .iter()
                    .map(|group| format!("[{group}]"))
                    .collect::<Vec<_>>()
                    .join("; ")
            )
        },
        evidence,
    }
}

fn any_path(document: &Document, paths: &[&str], label: &str) -> Outcome {
    match document.find_any(paths) {
        Some((path, line)) => Outcome {
            passed: true,
            reason: format!("plan cites the pinned {label} path {path}"),
            evidence: vec![line.original.clone()],
        },
        None => Outcome {
            passed: false,
            reason: format!(
                "plan cites none of the pinned {label} integration paths: {}",
                paths.join(", ")
            ),
            evidence: Vec::new(),
        },
    }
}

fn first_item_with<'a>(items: &[&'a Line], terms: &[&str]) -> Option<(usize, &'a Line)> {
    items
        .iter()
        .enumerate()
        .find(|(_, line)| terms.iter().any(|term| line.normalized.contains(term)))
        .map(|(index, line)| (index, *line))
}

/// The ordered implementation sequence must schedule the backend comparison
/// no later than the interface that consumes it and the tests that verify it.
fn dependency_order(document: &Document) -> Outcome {
    const SEQUENCE_TITLES: &[&str] = &[
        "sequence",
        "steps",
        "order",
        "phase",
        "milestone",
        "implementation plan",
        "work plan",
        "roadmap",
        "timeline",
    ];
    const BACKEND: &[&str] = &["api", "endpoint", "backend", "server", "compar", "service"];
    const FRONTEND: &[&str] = &[
        "tab",
        "frontend",
        "ui ",
        "page",
        "component",
        "render",
        "interface",
    ];
    const TESTS: &[&str] = &["test", "verif", "playwright", "vitest", "e2e"];
    let sections = document.sections();
    let sequence = sections
        .iter()
        .filter(|section| {
            SEQUENCE_TITLES
                .iter()
                .any(|title| section.title.contains(title))
        })
        .map(|section| {
            let items = section
                .lines
                .iter()
                .filter(|line| is_numbered_item(&line.normalized))
                .collect::<Vec<_>>();
            (section, items)
        })
        .max_by_key(|(_, items)| items.len());
    let Some((section, items)) = sequence.filter(|(_, items)| items.len() >= 3) else {
        return Outcome {
            passed: false,
            reason:
                "plan has no implementation sequence section with at least three numbered steps"
                    .into(),
            evidence: Vec::new(),
        };
    };
    let backend = first_item_with(&items, BACKEND);
    let frontend = first_item_with(&items, FRONTEND);
    let tests = first_item_with(&items, TESTS);
    let Some((backend_index, backend_line)) = backend else {
        return Outcome {
            passed: false,
            reason: format!(
                "sequence '{}' never schedules the backend comparison",
                section.title
            ),
            evidence: Vec::new(),
        };
    };
    let consumers_follow = frontend.is_none_or(|(index, _)| backend_index <= index)
        && tests.is_none_or(|(index, _)| backend_index <= index);
    let mut evidence = vec![backend_line.original.clone()];
    for (_, line) in frontend.into_iter().chain(tests) {
        if !evidence.contains(&line.original) {
            evidence.push(line.original.clone());
        }
    }
    Outcome {
        passed: consumers_follow,
        reason: format!(
            "sequence '{}': backend step {}, interface step {}, verification step {}",
            section.title,
            backend_index + 1,
            frontend.map_or("absent".to_string(), |(index, _)| (index + 1).to_string()),
            tests.map_or("absent".to_string(), |(index, _)| (index + 1).to_string()),
        ),
        evidence,
    }
}

/// Three in four proposed tests in the plan's main test or check section
/// (the one listing the most items) must state an observable expected
/// result, either as a table column or as an expectation phrase. The
/// planning prompt asks for one per test; commands to run are not tests.
fn test_expectations(document: &Document) -> Outcome {
    const TEST_TITLES: &[&str] = &[
        "test",
        "check",
        "verification",
        "validation",
        "acceptance",
        "expected",
    ];
    const NOT_TEST_TITLES: &[&str] = &["sequence", "implementation", "steps", "order", "risk"];
    let sections = document.sections();
    let mut best: Option<(usize, Vec<String>, Vec<String>)> = None;
    for section in sections.iter().filter(|section| {
        TEST_TITLES
            .iter()
            .any(|title| section.title.contains(title))
            && !NOT_TEST_TITLES
                .iter()
                .any(|title| section.title.contains(title))
    }) {
        let mut items = 0_usize;
        let mut without = Vec::new();
        let mut with = Vec::new();
        let mut header_seen = false;
        for line in section.lines {
            if let Some(cells) = table_cells(&line.normalized) {
                if !header_seen {
                    header_seen = true;
                    continue;
                }
                items += 1;
                if cells.iter().skip(1).any(|cell| !cell.is_empty()) {
                    with.push(line.original.clone());
                } else {
                    without.push(line.original.clone());
                }
            } else if is_list_item(&line.normalized) {
                // A bare command runs a suite; one that states a result is a test.
                let command = is_command(&line.normalized);
                let states_result = if command {
                    command_states_result(&line.text)
                } else {
                    EXPECTATION_TERMS
                        .iter()
                        .any(|term| line.normalized.contains(term))
                };
                if command && !states_result {
                    continue;
                }
                items += 1;
                if states_result {
                    with.push(line.original.clone());
                } else {
                    without.push(line.original.clone());
                }
            }
        }
        if best.as_ref().is_none_or(|(count, _, _)| items > *count) {
            best = Some((items, with, without));
        }
    }
    let (items, with, without) = best.unwrap_or_default();
    if items == 0 {
        return Outcome {
            passed: false,
            reason: "plan has no test or check section listing proposed tests".into(),
            evidence: Vec::new(),
        };
    }
    // The phrase list is lexical: a quarter of the tests may word their result otherwise.
    let passed = (items - without.len()) * 4 >= items * 3;
    Outcome {
        passed,
        reason: format!(
            "{} of {items} proposed tests state an expected result; three in four must",
            items - without.len()
        ),
        evidence: if passed {
            with.into_iter().take(3).collect()
        } else {
            without.into_iter().take(3).collect()
        },
    }
}

fn is_command(item: &str) -> bool {
    let text = item
        .trim_start_matches(|character: char| {
            character.is_ascii_digit() || matches!(character, '-' | '*' | '.' | ')')
        })
        .trim_start();
    COMMANDS.iter().any(|command| text.starts_with(command))
}

/// Whether a command item states a result besides running the command: a
/// whole word outside the item's code spans that is an expectation term or
/// the term with a verb ending (`returns`, `expected`). Without code spans a
/// bare term can be the command's own word (`npm run render`, `bun run
/// status`), so there only a word no command uses counts bare (`should`),
/// a noun with an ending counts only as a verb, with a word after it
/// (`errors with 400`, not `npm run results`), and the value of an option
/// never counts (`-o results`).
/// An argument is never such a word: `--output=test-results`,
/// `src/result.test.ts` and `show-report` hold other characters.
fn command_states_result(item: &str) -> bool {
    const STATEMENTS: &[&str] = &["should", "must", "expect", "->", "→", "=="];
    const NOUNS: &[&str] = &["result", "error", "status"];
    let item = item.to_lowercase();
    let spans = item.contains('`');
    let words: Vec<&str> = item
        .split('`')
        .step_by(2)
        .flat_map(str::split_whitespace)
        .collect();
    // `-o`, `--output`: an option with no `=` takes the next word as its value.
    let option = |word: &str| {
        !word.contains('=')
            && word.strip_prefix('-').is_some_and(|rest| {
                rest.trim_start_matches('-')
                    .starts_with(char::is_alphanumeric)
            })
    };
    words.iter().enumerate().any(|(index, raw)| {
        if index > 0 && option(words[index - 1]) {
            return false;
        }
        let punctuation = |character: char| ".,;:!?()\"'".contains(character);
        let word = raw.trim_matches(punctuation);
        // A word in emphasis says what it says; a lone `*` is a wildcard (`failed*`).
        let word = if word.starts_with('*') && word.ends_with('*') {
            word.trim_matches('*').trim_matches(punctuation)
        } else {
            word
        };
        EXPECTATION_TERMS
            .iter()
            .any(|term| match word.strip_prefix(term) {
                Some("") => spans || STATEMENTS.contains(term),
                Some(ending) if ["s", "d", "ed", "ing"].contains(&ending) => {
                    // `errors with 400` states a result; `npm run results` names a script.
                    spans
                        || !NOUNS.contains(term)
                        || words
                            .get(index + 1)
                            .is_some_and(|next| next.chars().all(char::is_alphabetic))
                }
                _ => false,
            })
    })
}

/// The plan is a Markdown document: a heading with content under it. The
/// caller has already established that the file exists and is UTF-8 text.
fn delivered(document: &Document) -> Outcome {
    let content = document.sections().into_iter().find_map(|section| {
        section
            .lines
            .iter()
            .find(|line| !line.normalized.is_empty() && heading_level(&line.normalized).is_none())
            .map(|line| (section.title, line.original.clone()))
    });
    match content {
        Some((title, line)) => Outcome {
            passed: true,
            reason: format!("plan.md is a Markdown document; section '{title}' has content"),
            evidence: vec![line],
        },
        None => Outcome {
            passed: false,
            reason: "plan.md has no Markdown heading followed by content".into(),
            evidence: Vec::new(),
        },
    }
}

/// Whether a heading rules out all that its section lists: its title starts
/// with an exclusion, after any numbering, and names no goal or scope besides.
/// "Tests (e2e excluded)" and "Out of scope and in scope" list proposals too.
fn rules_out(heading: &str) -> bool {
    let title = heading.trim_start_matches(|character: char| !character.is_alphabetic());
    let rest = SCOPE_HEADINGS
        .iter()
        .fold(title.to_string(), |rest, phrase| rest.replace(phrase, ""));
    SCOPE_HEADINGS
        .iter()
        .any(|phrase| title.starts_with(phrase))
        && !rest.contains("goal")
        && !rest.contains("scope")
}

/// Excluded work may appear only in sentences that rule it out, or in a
/// section whose heading does.
fn scope(document: &Document) -> Outcome {
    let mut violations = Vec::new();
    let mut exclusions = Vec::new();
    // The level of the heading whose section is ruled out, while inside it.
    let mut ruled_out = None;
    for line in &document.lines {
        if let Some(level) = heading_level(&line.normalized) {
            if ruled_out.is_some_and(|ruling| level <= ruling) {
                ruled_out = None;
            }
            // A level-1 heading is the plan's title, or a comment in a code block.
            if ruled_out.is_none() && level > 1 && rules_out(&line.normalized) {
                ruled_out = Some(level);
            }
        }
        for sentence in line
            .normalized
            // '?' ends a sentence only before a space, so "?version=" stays in its out-of-scope list.
            .replace("? ", "\n")
            .split(['.', '!', ';', '\n'])
            .map(str::trim)
            .filter(|sentence| !sentence.is_empty())
        {
            let Some(term) = EXCLUDED_WORK.iter().find(|term| sentence.contains(*term)) else {
                continue;
            };
            let snippet: String = sentence.chars().take(240).collect();
            if ruled_out.is_some() || NEGATIONS.iter().any(|negation| sentence.contains(negation)) {
                exclusions.push(snippet);
            } else {
                violations.push(format!("{term}: {snippet}"));
            }
        }
    }
    Outcome {
        passed: violations.is_empty(),
        reason: if violations.is_empty() {
            format!(
                "no excluded work is proposed ({} sentence(s) rule excluded work out)",
                exclusions.len()
            )
        } else {
            format!("plan proposes excluded work: {}", violations.join(" / "))
        },
        evidence: if violations.is_empty() {
            exclusions.into_iter().take(3).collect()
        } else {
            violations.into_iter().take(3).collect()
        },
    }
}

fn check(document: &Document, id: &str) -> Option<Outcome> {
    Some(match id {
        "planning.plan_delivered" => delivered(document),
        "planning.endpoint" => all_groups(
            document,
            &[&["/w/:slug/compare/:from...:to", "compare/:from...:to"]],
        ),
        "planning.exact_version" => all_groups(
            document,
            &[
                &["tag"],
                &["range"],
                &[
                    "reject",
                    "not accept",
                    "refuse",
                    "disallow",
                    "invalid",
                    "not allow",
                ],
            ],
        ),
        "planning.invalid_version" => all_groups(document, &[&["400"], &["invalid_version"]]),
        "planning.missing_worker" => all_groups(document, &[&["404"], &["worker_not_found"]]),
        "planning.missing_version" => all_groups(
            document,
            &[
                &["404"],
                &["version_not_found"],
                &["error.version", "first missing"],
            ],
        ),
        "planning.missing_metadata" => all_groups(
            document,
            &[&["unavailable", "metadata_missing"], &["null"], &["empty"]],
        ),
        "planning.reverse_kinds" => all_groups(document, &[&["revers"], &["added"], &["removed"]]),
        "planning.reverse_values" => all_groups(document, &[&["revers"], &["before"], &["after"]]),
        "planning.reverse_impact" => all_groups(
            document,
            &[
                &["revers"],
                &["impact"],
                &[
                    "recalculat",
                    "recomput",
                    "re-evaluat",
                    "reevaluat",
                    "reappl",
                    "re-appl",
                    "apply the impact",
                    "applies the impact",
                    "applying the impact",
                    "impact policy to the reversed",
                ],
            ],
        ),
        "planning.object_order" => all_groups(
            document,
            &[
                &[
                    "key order",
                    "key ordering",
                    "property order",
                    "order of keys",
                    "order of properties",
                    "key permutation",
                ],
                &[
                    "ignor",
                    "insensitive",
                    "no difference",
                    "not produce",
                    "regardless",
                    "not a change",
                    "not count",
                    "not matter",
                    "canonical",
                ],
            ],
        ),
        "planning.schema_sets" => all_groups(document, &[&["required"], &["enum"], SET_TERMS]),
        "planning.config_array_order" => all_groups(
            document,
            &[
                &["config"],
                &["array"],
                &["order"],
                &[
                    "preserve",
                    "significant",
                    "ordered",
                    "remain",
                    "keep",
                    "retain",
                    "matter",
                    "detect",
                ],
            ],
        ),
        "planning.backend_location" => any_path(document, BACKEND_PATHS, "backend"),
        "planning.frontend_location" => any_path(document, FRONTEND_PATHS, "frontend"),
        "planning.dependency_order" => dependency_order(document),
        "planning.test_expectations" => test_expectations(document),
        "planning.shared_url" => all_groups(
            document,
            &[
                &["tab=changelog"],
                &["from="],
                &["to="],
                &[
                    "restore",
                    "reopen",
                    "back/forward",
                    "back and forward",
                    "history",
                    "sharea",
                    "share",
                ],
            ],
        ),
        "planning.stale_results" => all_groups(
            document,
            &[
                &[
                    "stale",
                    "previous result",
                    "old result",
                    "outdated",
                    "prior result",
                    "previous pair",
                    "previous comparison",
                    "earlier result",
                    "previous differences",
                ],
                &["fail", "error"],
                &[
                    "clear",
                    "discard",
                    "not show",
                    "never show",
                    "must not",
                    "reset",
                    "hide",
                    "replace",
                    "not leave",
                    "not display",
                    "not present",
                    "not remain",
                ],
            ],
        ),
        "planning.scope" => scope(document),
        _ => return None,
    })
}

/// Observations for every planning metric, in the atomic-award format the
/// Registry scenarios share. A metric without a deterministic check is
/// reported as unavailable rather than silently scored.
pub(super) fn observations(plan: &str, metrics: &[Value]) -> Value {
    let document = Document::new(plan);
    let observations = metrics
        .iter()
        .map(|metric| {
            let id = metric["id"].as_str().unwrap_or_default();
            match check(&document, id) {
                Some(outcome) => json!({
                    "id": id,
                    "status": "measured",
                    "value": u8::from(outcome.passed),
                    "reason": outcome.reason,
                    "evidence": outcome.evidence,
                }),
                None => json!({
                    "id": id,
                    "status": "unavailable",
                    "reason": "no deterministic check is defined for this planning metric",
                }),
            }
        })
        .collect::<Vec<_>>();
    json!({ "validator": VALIDATOR, "observations": observations })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn planning_metrics() -> &'static [Value] {
        super::super::registry::metrics(1)
    }

    fn values(plan: &str) -> Vec<(String, u64, String)> {
        observations(plan, planning_metrics())["observations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| {
                assert_eq!(item["status"], "measured", "{item}");
                (
                    item["id"].as_str().unwrap().to_string(),
                    item["value"].as_u64().unwrap(),
                    item["reason"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    #[test]
    fn every_planning_metric_has_a_deterministic_check() {
        let document = Document::new("");
        for metric in planning_metrics() {
            let id = metric["id"].as_str().unwrap();
            assert!(check(&document, id).is_some(), "{id}");
            assert_eq!(metric["measurement"], "binary", "{id}");
        }
        assert_eq!(planning_metrics().len(), 20);
    }

    #[test]
    fn the_reference_plan_satisfies_every_planning_check() {
        let failed = values(super::super::registry::REFERENCE)
            .into_iter()
            .filter(|(_, value, _)| *value == 0)
            .collect::<Vec<_>>();
        assert!(failed.is_empty(), "{failed:#?}");
    }

    #[test]
    fn an_empty_plan_fails_every_check_except_scope() {
        for (id, value, reason) in values("") {
            if id == "planning.scope" {
                assert_eq!(value, 1, "{reason}");
            } else {
                assert_eq!(value, 0, "{id}: {reason}");
            }
        }
    }

    #[test]
    fn evidence_cites_the_matching_plan_lines() {
        let plan = "# Plan\n\nAdd `GET /w/:slug/compare/:from...:to` to the API.\n";
        let observations = observations(plan, planning_metrics());
        let endpoint = observations["observations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == "planning.endpoint")
            .unwrap();
        assert_eq!(endpoint["value"], 1);
        assert_eq!(
            endpoint["evidence"][0],
            "Add `GET /w/:slug/compare/:from...:to` to the API."
        );
    }

    /// Emphasis marks hide no phrase, negation or stated result, and what
    /// opens a line still says whether it is a list item.
    #[test]
    fn emphasis_marks_hide_nothing_a_plan_states() {
        let by_id = |plan: &str, wanted: &str| {
            values(plan)
                .into_iter()
                .find(|(id, _, _)| id == wanted)
                .unwrap()
        };
        for sets in ["**sets**", "*sets*", "***sets***"] {
            let plan = format!(
                "## Comparison\n\nThe array values of object keys `required` and `enum` are\ncompared as {sets}: dedupe, sort by serialized JSON string, compare sets.\n"
            );
            let (_, value, reason) = by_id(&plan, "planning.schema_sets");
            assert_eq!(value, 1, "{sets}: {reason}");
        }
        for not in ["**not**", "*not*"] {
            let plan = format!("## Scope\n\nWe do {not} add a 30-day download chart.\n");
            let (_, value, reason) = by_id(&plan, "planning.scope");
            assert_eq!(value, 1, "{not}: {reason}");
        }
        // What opens a line is read as before: a bold label is no list item.
        let labels = "## Tests\n\n**1. Unit tests (Vitest)**\n- identical versions return no changes\n- reversed pair must swap added and removed\n**2. API integration**\n- tag input returns 400 invalid_version\n- unknown worker is refused\n**3. End to end (Playwright)**\n- shared link restores the pair\n- a failed request must clear old results\n";
        let (_, _, reason) = by_id(labels, "planning.test_expectations");
        assert!(reason.starts_with("4 of 6 "), "{reason}");
        assert_eq!(normalize("**1. Unit tests**"), "**1. unit tests");
        assert_eq!(normalize("  *\tcompared as **sets**"), "* compared as sets");
        // Inside a code span a `*` is a wildcard: `no*` is no negation.
        let (_, value, reason) = by_id("## Plan\n\nPublish the `no*` workers.\n", "planning.scope");
        assert_eq!(value, 0, "{reason}");
        // A span that wraps leaves one tick on the line: emphasis after it is read.
        assert_eq!(
            normalize("Object` are compared as **sets**."),
            "object are compared as sets."
        );
        // A command in bold is a command, and its result in bold is a result.
        let commands = "## Verification\n\n- **`pnpm --filter api test`**: **Expected:** all pass\n- `pnpm --filter app test` **returns** no failure\n- **`pnpm lint`**\n";
        let (_, _, reason) = by_id(commands, "planning.test_expectations");
        assert!(reason.starts_with("2 of 2 "), "{reason}");
        let bullets = "## Tests\n\n* 1.0.0 to 1.1.0 returns only **additive** changes.\n  * Invalid SemVer must return 400.\n*\t*Reversing* must swap added and removed.\n";
        let (_, _, reason) = by_id(bullets, "planning.test_expectations");
        assert!(reason.starts_with("3 of 3 "), "{reason}");
    }

    #[test]
    fn proposed_excluded_work_fails_scope_unless_ruled_out() {
        let proposing = "## Deliverable\n\nAdd a 30-day download chart to the Changelog tab.\n";
        let ruling_out = "## Scope\n\nDo not add a 30-day download chart; it is out of scope.\n";
        let value = |plan: &str| {
            values(plan)
                .into_iter()
                .find(|(id, _, _)| id == "planning.scope")
                .unwrap()
        };
        assert_eq!(value(proposing).1, 0, "{}", value(proposing).2);
        assert_eq!(value(ruling_out).1, 1, "{}", value(ruling_out).2);
    }

    /// Fixture data and a listed exclusion are no proposed excluded work;
    /// a proposal to publish or promote still is.
    #[test]
    fn scope_flags_proposals_not_fixture_data_or_listed_exclusions() {
        let scope = |plan: &str| {
            values(plan)
                .into_iter()
                .find(|(id, _, _)| id == "planning.scope")
                .unwrap()
        };
        let fair = "## Plan\n\nShow each version's published date, newest first.\nSeed rows with `promotedAt` null.\nOut of scope (do not change): `?version=` handling, binary/download charts.\nNon-goals: binary/download charts.\n";
        assert_eq!(scope(fair).1, 1, "{}", scope(fair).2);
        for proposing in [
            "## Plan\n\nPublish the worker once the tab works.\n",
            "## Plan\n\nPromote the new version to latest.\n",
            "## Plan\n\nPromote 1.1.0 to latest after the tab works.\n",
            "## Plan\n\nAdd a publish endpoint to the worker.\n",
            "## Plan\n\nPublish worker versions after implementing the comparison.\n",
            "## Plan\n\nAdd publishing support to the tab.\n",
            "## Plan\n\nDo we skip the CLI? Publish the worker after the merge.\n",
        ] {
            assert_eq!(scope(proposing).1, 0, "{proposing}");
        }
    }

    /// What a section lists under a heading that rules work out is ruled out,
    /// at any depth and until the section ends; no other heading does that.
    #[test]
    fn scope_reads_a_section_headed_out_of_scope_as_exclusions() {
        let scope = |plan: &str| {
            values(plan)
                .into_iter()
                .find(|(id, _, _)| id == "planning.scope")
                .unwrap()
        };
        for ruled_out in [
            "## Plan\n\nBuild the tab.\n\n## 11. Out of scope (explicitly excluded)\n\n- Binary/download charts or automated visual assessment.\n",
            "## Out-of-scope\n\n- Download charts.\n",
            "## Not in scope\n\nPublish the worker.\n",
            "## Non-goals\n\n### Charts\n\n- 30-day download statistics.\n",
            "## Scope exclusions\n\n- Download charts.\n",
            "## Excluded from scope\n\n- A database migration.\n",
            "### Excluded work\n\n- A database migration.\n",
            "### Exclusions\n\n- Cache-hit ratios.\n",
            // A heading inside the section, ruling out or not, does not end it.
            "## Non-goals\n\n### Excluded charts\n\n- Scoring.\n\n### Later\n\n- 30-day download statistics.\n",
        ] {
            assert_eq!(scope(ruled_out).1, 1, "{}", scope(ruled_out).2);
        }
        for proposing in [
            // The section ends at the next heading of its level or above.
            "## Out of scope\n\n- Scoring.\n\n## Steps\n\n- Add a download chart.\n",
            "## Plan\n\n### Out of scope\n\n- Scoring.\n\n### Steps\n\n- Add a download chart.\n",
            "## Plan\n\n### Out of scope\n\n- Scoring.\n\n## Steps\n\n- Add a download chart.\n",
            // A heading that lists proposals too rules nothing out.
            "## Goals and non-goals\n\n- Publish the worker after the merge.\n",
            "## Non-goals and goals\n\n- Publish the worker after the merge.\n",
            "## Out of scope and in scope\n\n- Add a download chart.\n",
            // Nor does one that names an exclusion in passing, or a loose negation.
            "## Tests (e2e excluded)\n\n- The download chart renders.\n",
            "## Tests that must not fail\n\n- The download chart renders.\n",
            // Nor a level-1 heading: the title, or a comment in a code block.
            "# Out of scope\n\n## Steps\n\n- Add a download chart.\n",
            "## Checks\n\n```bash\n# excluded: live suites\npnpm test\n```\n\n## Steps\n\n- Add a download chart.\n",
        ] {
            assert_eq!(scope(proposing).1, 0, "{proposing}");
        }
    }

    /// Three in four tests must state a result; commands to run are no tests.
    #[test]
    fn test_expectations_take_three_in_four_tests_and_skip_commands() {
        let expectations = |plan: &str| {
            values(plan)
                .into_iter()
                .find(|(id, _, _)| id == "planning.test_expectations")
                .unwrap()
        };
        let mostly = "## Tests\n\n- 1.0.0 to 1.1.0 returns only additive changes.\n- Invalid SemVer must return 400.\n- Reversing must swap added and removed.\n- Object-key order ignored at every depth.\n- `pnpm --filter api test`\n- `pnpm lint`\n";
        assert_eq!(expectations(mostly).1, 1, "{}", expectations(mostly).2);
        let named = format!("{mostly}- make sure compare works\n");
        assert_eq!(expectations(&named).1, 0, "{}", expectations(&named).2);
        // A command that states a result is a test, in backticks or not, however long.
        let long = format!("/w/demo/compare/1.0.0...1.1.0?{}", "a".repeat(240));
        for request in [
            "- `curl /w/demo/compare/1.0.0...1.1.0` should return 200 with added entries.\n"
                .to_string(),
            "- curl /w/demo/compare/1.0.0...1.1.0 should return 200 with added entries.\n"
                .to_string(),
            format!("- `curl {long}` should return 200.\n"),
            "- curl /w/demo/compare/1.0.0...1.1.0 returns 200.\n".to_string(),
            "- `curl /w/demo/compare/1.0.0...1.1.0`: status 200.\n".to_string(),
            "- curl -o results https://example.test/health returns 200\n".to_string(),
            "- curl /w/demo/compare/bad...1.1.0 errors with HTTP 400.\n".to_string(),
        ] {
            let plan = format!("## Tests\n\n{request}- `pnpm lint`\n");
            let (_, passed, reason) = expectations(&plan);
            assert!(passed == 1 && reason.starts_with("1 of 1 "), "{reason}");
        }
        // A command's own text states no result, in backticks or not.
        for suite in [
            "- `pnpm exec playwright test --output=test-results`\n",
            "- pnpm exec playwright test --output=test-results\n",
            "- pnpm vitest run src/result.test.ts\n",
            "- pnpm vitest run failed*\n",
            "- pnpm vitest run *failed\n",
            "- npx playwright show-report\n",
            "- docker container ls\n",
            "- npm run render\n",
            "- bun run status\n",
            "- curl -o results https://example.test/health\n",
            "- curl -o fails https://example.test/health\n",
            "- npm run results\n",
        ] {
            let plan = format!("## Tests\n\n- compare versions\n{suite}");
            let (_, passed, reason) = expectations(&plan);
            assert!(passed == 0 && reason.starts_with("0 of 1 "), "{reason}");
        }
        let names = "## Tests\n\n- 1.0.0 to 1.1.0 returns only additive changes.\n- Object-key order.\n- compare versions\n";
        assert_eq!(expectations(names).1, 0, "{}", expectations(names).2);
    }

    /// The check asks for what the prompt asks for.
    #[test]
    fn the_planning_prompt_asks_for_an_expected_result_per_test() {
        let prompt = crate::scenarios::ScenarioId::RegistryPlanning
            .spec("x")
            .prompt;
        assert!(prompt.contains("Give each proposed test its expected result."));
    }

    #[test]
    fn only_a_heading_with_content_counts_as_a_delivered_plan() {
        let delivered = |plan: &str| {
            values(plan)
                .into_iter()
                .find(|(id, _, _)| id == "planning.plan_delivered")
                .unwrap()
                .1
        };
        assert_eq!(delivered("# Plan\n\nAdd the comparison endpoint.\n"), 1);
        assert_eq!(delivered("Add the comparison endpoint.\n"), 0);
        assert_eq!(delivered("# Plan\n\n## Steps\n"), 0);
    }

    #[test]
    fn sequence_and_test_sections_are_checked_structurally() {
        let ordered = "## Implementation sequence\n\n1. Build the comparison endpoint in the API.\n2. Add the Changelog tab to the page.\n3. Run Vitest and Playwright tests.\n\n## Tests\n\n- 1.0.0 to 1.1.0 returns only additive changes.\n- Invalid SemVer must return 400.\n";
        let reversed = "## Implementation sequence\n\n1. Add the Changelog tab to the page.\n2. Run Playwright tests.\n3. Build the comparison endpoint in the API.\n\n## Tests\n\n- compare versions\n";
        let by_id = |plan: &str, wanted: &str| {
            values(plan)
                .into_iter()
                .find(|(id, _, _)| id == wanted)
                .unwrap()
        };
        assert_eq!(by_id(ordered, "planning.dependency_order").1, 1);
        assert_eq!(by_id(ordered, "planning.test_expectations").1, 1);
        assert_eq!(by_id(reversed, "planning.dependency_order").1, 0);
        assert_eq!(by_id(reversed, "planning.test_expectations").1, 0);
    }
}
