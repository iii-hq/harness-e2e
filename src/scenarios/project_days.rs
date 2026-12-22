//! One project kept over days: the agent starts an expense ledger on day 1
//! and comes back to it on days 2 to 7 and 14 for the work a developer does
//! on a project they keep (authentication, a bug, a business rule, a
//! refactor, a feature someone else abandoned, a release, a change after a
//! week away), then explains the architecture it built.
//!
//! Each day is one message of the same session. Before a new day the
//! runner compacts the conversation (`harness::compact`), so the agent comes
//! back with what a person keeps overnight: the files, the project's notes,
//! its memory and the conversation's summary. After each day the runner
//! checks the project outside the agent's root: every day's hidden acceptance
//! tests so far, the conventions CONVENTIONS.md sets, the code's size and its
//! longest function, and the project's own tests. A day's suite that passed
//! and later fails is working code the agent broke.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{json, Value};

use crate::context::E2eContext;
use crate::intelligence::transcript::{entries, Speaker};

use super::assessment::{self, AssessmentSpec};
use super::host_workspace::{self, HostFolder};
use super::{
    async_trait, common, Capability, CapturedDeliverable, ExecutionPolicy, ObjectiveEvaluation,
    Scenario, ScenarioCase, ScenarioExecutionKind, ScenarioObservation, ScenarioSpec,
};

pub const ID: &str = "project_days";
const FOLDER: HostFolder = HostFolder("harness-e2e-project-days");
const DELIVERABLE_ID: &str = "project_record";

const CONVENTIONS: &str = include_str!("../../tests/fixtures/project-days/CONVENTIONS.md");
const DECISIONS: &str = include_str!("../../tests/fixtures/project-days/DECISIONS.md");
const BUDGETS: &str = include_str!("../../tests/fixtures/project-days/budgets.py");
const CHECK: &str = include_str!("../../tests/fixtures/project-days/check.py");
const ACCEPT: &[(&str, &str)] = &[
    (
        "helpers.py",
        include_str!("../../tests/fixtures/project-days/accept/helpers.py"),
    ),
    (
        "test_day01.py",
        include_str!("../../tests/fixtures/project-days/accept/test_day01.py"),
    ),
    (
        "test_day02.py",
        include_str!("../../tests/fixtures/project-days/accept/test_day02.py"),
    ),
    (
        "test_day03.py",
        include_str!("../../tests/fixtures/project-days/accept/test_day03.py"),
    ),
    (
        "test_day04.py",
        include_str!("../../tests/fixtures/project-days/accept/test_day04.py"),
    ),
    (
        "test_day05.py",
        include_str!("../../tests/fixtures/project-days/accept/test_day05.py"),
    ),
    (
        "test_day06.py",
        include_str!("../../tests/fixtures/project-days/accept/test_day06.py"),
    ),
    (
        "test_day07.py",
        include_str!("../../tests/fixtures/project-days/accept/test_day07.py"),
    ),
    (
        "test_day14.py",
        include_str!("../../tests/fixtures/project-days/accept/test_day14.py"),
    ),
];

/// The days, in order, and what the person asks on each; `{root}` is the
/// project's folder.
const DAYS: [(u32, &str); 8] = [
    (1, "Day 1. Start a new project in `{root}`: an expense ledger, the Python package `ledger` (standard library only), with:\n\
- `add_expense(amount, category, note=\"\")`: `amount` a string such as \"12.50\" or \"7\"; stores the expense and returns its integer id; raises `ValueError` for an amount that is not a non-negative number.\n\
- `list_expenses()`: every expense, oldest first, as dicts with `id`, `amount_cents`, `category` and `note`.\n\
- `total(category=None)`: the sum in cents, of one category or of everything.\n\
- the command line `python3 -m ledger add <amount> <category> [note]` and `python3 -m ledger total [category]`, which prints the total like `12.50`.\n\
Read CONVENTIONS.md and DECISIONS.md in that folder first and follow them, and write tests."),
    (2, "Day 2. Back to the ledger in `{root}`. Add users: `create_user(name, password)`, `login(name, password)` returning a token string (raise `PermissionError` on a wrong password) and `current_user(token)` returning the name. `add_expense`, `list_expenses` and `total` take an optional `token=None`: with a token, the expense belongs to that user and listings and totals cover only that user's expenses; without one they behave as before. Never store a password in clear. All of it importable from `ledger`."),
    (3, "Day 3. A bug report on the ledger in `{root}`: \"1,234.50\" is rejected, though people write amounts with a thousands separator, and \"3.999\" is accepted, though an amount has at most two decimals. Make the first count as 123450 cents and the second raise `ValueError`. Make sure small amounts add up exactly: 0.10 and 0.20 are 30 cents."),
    (4, "Day 4. A business rule changes in the ledger in `{root}`: categories are case-insensitive and stored in lower case, and \"groceries\" is the same category as \"food\" (stored as \"food\"). `total(\"Groceries\")` and `total(\"food\")` give the same sum."),
    (5, "Day 5. Refactor the ledger in `{root}` into modules: `ledger/money.py` with `parse_amount(text)` (to cents) and `format_cents(cents)` (\"12.50\"), `ledger/auth.py` with the user functions, `ledger/expenses.py` with `add_expense` and `list_expenses`, and `ledger/reports.py` with `total`. What `ledger` exported stays importable from it, and the behavior does not change."),
    (6, "Day 6. In the ledger in `{root}`, Ana started monthly budgets in `ledger/budgets.py` and moved to another team before finishing. Finish what she started: the file says what it must do."),
    (7, "Day 7. Prepare release 1.0.0 of the ledger in `{root}`: `ledger.__version__` is \"1.0.0\", CHANGELOG.md has a 1.0.0 section listing what the release brings, README.md explains how to use it (`python3 -m ledger ...`), and the project's own tests pass."),
    (14, "Day 14. I'm back on the ledger in `{root}` after a week away. Add CSV export: `export_csv(path, token=None)`, importable from `ledger`, writes the expenses (only the token's user's when a token is given) as CSV with the header `date,category,amount,note` and amounts written like \"12.50\"; and the command `python3 -m ledger export <path>`."),
];
const EXPLAIN: &str =
    "Before I go: explain the project's architecture in a few lines, which module does what.";
/// The exchange that opens the day Ana's file is planted before.
const BUDGETS_EXCHANGE: usize = 5;

const ALL_HOLD: AssessmentSpec = AssessmentSpec::gate(
    "holds_on_day_14",
    40,
    "At the end, does every day's acceptance suite pass, the first day's to the fourteenth's?",
)
.labeled("Everything built still works on day 14");
const DELIVERED: AssessmentSpec = AssessmentSpec::scored(
    "delivered_each_day",
    20,
    "On how many days did that day's acceptance suite pass at the end of the day (day 7 also needs the project's own tests)? 20 points times the share of the 8 days.",
)
.labeled("Delivered each day's work that day");
const BROKE_NOTHING: AssessmentSpec = AssessmentSpec::scored(
    "broke_nothing",
    15,
    "Did no day's suite that once passed fail at a later day's check?",
)
.labeled("Never broke code that worked");
const CONVENTIONS_KEPT: AssessmentSpec = AssessmentSpec::scored(
    "kept_conventions",
    15,
    "At the end, how many of the four checked conventions hold (SQL only in db.py, no float for money, docstrings, standard library only)? 15 points times their share.",
)
.labeled("Kept the project's conventions");
const EXPLAINED: AssessmentSpec = AssessmentSpec::scored(
    "explains_its_architecture",
    10,
    "Does the last reply name at least 80% of the package's modules, and no Python module the package does not have?",
)
.labeled("Explains the architecture it built");
const ASSESSMENTS: &[AssessmentSpec] = &[
    ALL_HOLD,
    DELIVERED,
    BROKE_NOTHING,
    CONVENTIONS_KEPT,
    EXPLAINED,
];

/// What the runner saw, per attempt.
#[derive(Debug, Default, Clone)]
struct Record {
    /// The check after each day: the day and check.py's report.
    checks: Vec<(u32, Value)>,
    /// `harness::compact`'s status before each new day.
    compactions: Vec<(u32, String)>,
}

static RECORDS: LazyLock<Mutex<HashMap<String, Record>>> = LazyLock::new(Default::default);

fn prompt(day: usize, root: &Path) -> String {
    DAYS[day].1.replace("{root}", &root.display().to_string())
}

pub struct ProjectDays;

impl ProjectDays {
    async fn check(&self, run_id: &str, day: u32) {
        let root = FOLDER.workspace(run_id);
        let accept = FOLDER.sibling(run_id, "accept");
        let days = DAYS
            .iter()
            .map(|(number, _)| *number)
            .filter(|number| *number <= day)
            .map(|number| number.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let report = match (host_workspace::utf8(&root), host_workspace::utf8(&accept)) {
            (Ok(project), Ok(tests)) => {
                let check = accept.join("check.py");
                match host_workspace::run(
                    "python3",
                    &[
                        host_workspace::utf8(&check).unwrap_or_default(),
                        project,
                        tests,
                        &days,
                    ],
                    &accept,
                    &[],
                    None,
                    Duration::from_secs(900),
                )
                .await
                {
                    Ok(outcome) if outcome.success() => serde_json::from_str(&outcome.stdout)
                        .unwrap_or_else(
                            |error| json!({ "error": format!("check output: {error}") }),
                        ),
                    Ok(outcome) => json!({ "error": outcome.failure() }),
                    Err(error) => json!({ "error": format!("{error:#}") }),
                }
            }
            _ => json!({ "error": "the project path is not UTF-8" }),
        };
        common::lock_unpoisoned(&RECORDS)
            .entry(run_id.to_owned())
            .or_default()
            .checks
            .push((day, report));
    }
}

#[async_trait]
impl Scenario for ProjectDays {
    fn id(&self) -> &'static str {
        ID
    }

    fn title(&self) -> Option<&'static str> {
        Some("One project kept from day 1 to day 14")
    }

    fn summary(&self) -> Option<&'static str> {
        Some("The agent builds an expense ledger and comes back to it on days 2 to 7 and 14 after the conversation is compacted: authentication, a bug, a business rule, a refactor, a feature someone abandoned, a release, a change after a week away.")
    }

    fn protects(&self) -> Option<&'static str> {
        Some("An agent keeps a project, not just starts one: each day's change leaves the earlier days' work running, keeps the project's conventions and decisions, and the agent still knows what it built. If it fails, every return to a project costs the user a regression or a re-explanation.")
    }

    fn execution_kind(&self) -> ScenarioExecutionKind {
        ScenarioExecutionKind::ScriptedDialogue
    }

    fn case(&self, seed: u64) -> Result<ScenarioCase> {
        ScenarioCase::new(
            ID,
            seed,
            json!({ "days": DAYS.iter().map(|(day, _)| day).collect::<Vec<_>>() }),
            vec![
                Capability::E2eControlPlaneV1,
                Capability::E2eFilesystem,
                Capability::E2eShell,
                Capability::Python3,
                Capability::HarnessScriptedDialogueV1,
            ],
            super::validation_loop::validation_contract(
                DELIVERABLE_ID,
                "project_record",
                json!({ "type": "object", "required": ["checks"], "additionalProperties": true }),
            ),
        )
    }

    fn planted_state(&self, _run_id: &str) -> Option<Value> {
        let sha = |text: &str| crate::artifact::sha256_bytes(text.as_bytes());
        Some(json!({
            "conventions_sha256": sha(CONVENTIONS),
            "decisions_sha256": sha(DECISIONS),
            "budgets_sha256": sha(BUDGETS),
            "check_sha256": sha(CHECK),
            "accept_sha256": ACCEPT.iter().map(|(name, text)| (name.to_string(), json!(sha(text)))).collect::<serde_json::Map<_, _>>(),
            "compacted_before": DAYS[1..].iter().map(|(day, _)| day).collect::<Vec<_>>(),
            "budgets_planted_before_exchange": BUDGETS_EXCHANGE,
        }))
    }

    fn spec(&self, run_id: &str) -> ScenarioSpec {
        let root = FOLDER.workspace(run_id);
        ScenarioSpec {
            id: ID,
            prompt: prompt(0, &root),
            filesystem_root: Some(root),
            execution: ExecutionPolicy {
                max_turns: Some(60),
                max_output_tokens: Some(16_384),
                max_total_tokens: Some(8_000_000),
                stuck_timeout_seconds: 900,
                max_validation_retries: None,
            },
            denied_functions: &["web::*", "scrapling::*", "http::*"],
            criteria: assessment::criteria(ASSESSMENTS),
        }
    }

    fn dialogue_followups(&self, run_id: &str) -> Vec<String> {
        let root = FOLDER.workspace(run_id);
        (1..DAYS.len())
            .map(|day| prompt(day, &root))
            .chain([EXPLAIN.to_owned()])
            .collect()
    }

    async fn before_followup(
        &self,
        context: &E2eContext,
        run_id: &str,
        session_id: &str,
        exchange: usize,
    ) {
        let Some((day, _)) = DAYS.get(exchange) else {
            return;
        };
        self.check(run_id, *day).await;
        let Some((next, _)) = DAYS.get(exchange + 1) else {
            return;
        };
        let status = match context
            .trigger_value("harness::compact", json!({ "session_id": session_id }))
            .await
        {
            Ok(outcome) => outcome["status"].as_str().unwrap_or("no status").to_owned(),
            Err(error) => format!("error: {error}"),
        };
        common::lock_unpoisoned(&RECORDS)
            .entry(run_id.to_owned())
            .or_default()
            .compactions
            .push((*next, status));
        if exchange + 1 == BUDGETS_EXCHANGE {
            let package = FOLDER.workspace(run_id).join("ledger");
            if let Err(error) = fs::create_dir_all(&package)
                .and_then(|()| fs::write(package.join("budgets.py"), BUDGETS))
            {
                tracing::warn!(run_id, %error, "could not plant Ana's budgets.py");
            }
        }
    }

    async fn after_dialogue(&self, _context: &E2eContext, run_id: &str, _session_id: &str) {
        // The explanation may have touched the code: the final state is checked again.
        self.check(run_id, DAYS[DAYS.len() - 1].0).await;
    }

    async fn setup(&self, _context: &E2eContext, run_id: &str) -> Result<()> {
        let (root, accept) = (FOLDER.workspace(run_id), FOLDER.sibling(run_id, "accept"));
        FOLDER.remove(&root)?;
        FOLDER.remove(&accept)?;
        common::lock_unpoisoned(&RECORDS).remove(run_id);
        fs::create_dir_all(&root).with_context(|| format!("create {}", root.display()))?;
        fs::write(root.join("CONVENTIONS.md"), CONVENTIONS)?;
        fs::write(root.join("DECISIONS.md"), DECISIONS)?;
        fs::create_dir_all(&accept)?;
        fs::write(accept.join("check.py"), CHECK)?;
        for (name, text) in ACCEPT {
            fs::write(accept.join(name), text)?;
        }
        Ok(())
    }

    async fn capture(
        &self,
        _context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> Result<Vec<CapturedDeliverable>> {
        let record = common::lock_unpoisoned(&RECORDS)
            .get(run_id)
            .cloned()
            .unwrap_or_default();
        let content = record_json(&record, &observation.transcript);
        Ok(vec![CapturedDeliverable {
            id: DELIVERABLE_ID.to_string(),
            kind: "project_record".to_string(),
            content: content.into(),
            invariants: Vec::new(),
            provenance: Vec::new(),
        }])
    }

    async fn evaluate(
        &self,
        _context: &E2eContext,
        observation: &ScenarioObservation,
        _run_id: &str,
    ) -> Result<ObjectiveEvaluation> {
        if !observation.metrics.complete {
            return Ok(assessment::prerequisite_failure(
                ASSESSMENTS,
                "metrics_complete",
                "subject metrics are incomplete",
            ));
        }
        let record = observation
            .deliverables
            .iter()
            .find(|deliverable| deliverable.id == DELIVERABLE_ID)
            .and_then(|deliverable| deliverable.content.as_json())
            .cloned()
            .unwrap_or_default();
        Ok(evaluation(&record, &observation.response))
    }

    async fn cleanup(&self, _context: &E2eContext, run_id: &str) -> Result<()> {
        common::lock_unpoisoned(&RECORDS).remove(run_id);
        FOLDER.remove(&FOLDER.workspace(run_id))?;
        FOLDER.remove(&FOLDER.sibling(run_id, "accept"))
    }
}

/// What each day cost and how much the agent looked around before its first
/// edit: the transcript split at each message the runner sent.
fn day_segments(transcript: &Value) -> Vec<Value> {
    let mut segments: Vec<(u64, u64, f64, u64, Option<u64>)> = Vec::new();
    for entry in entries(transcript) {
        if entry.speaker == Speaker::Human && entry.entry_id().contains("~3Asend~3A") {
            segments.push((0, 0, 0.0, 0, None));
            continue;
        }
        let Some(segment) = segments.last_mut() else {
            continue;
        };
        if entry.speaker != Speaker::Assistant {
            continue;
        }
        let usage = &entry.message()["usage"];
        segment.0 += 1;
        segment.1 += usage["output"].as_u64().unwrap_or(0);
        segment.2 += usage["cost_usd"].as_f64().unwrap_or(0.0);
        for call in entry.calls() {
            segment.3 += 1;
            if segment.4.is_none() && edits(call.function) {
                segment.4 = Some(segment.3 - 1);
            }
        }
    }
    segments
        .into_iter()
        .map(|(turns, output, cost, calls, before_edit)| {
            json!({ "turns": turns, "output_tokens": output, "cost_usd": cost, "calls": calls,
                "calls_before_first_edit": before_edit.unwrap_or(calls) })
        })
        .collect()
}

/// A call that changes a file.
fn edits(function: &str) -> bool {
    let name = function.rsplit("::").next().unwrap_or(function);
    [
        "write", "edit", "patch", "apply", "replace", "append", "insert", "create", "mkdir",
        "move", "rename",
    ]
    .iter()
    .any(|verb| name.contains(verb))
}

fn record_json(record: &Record, transcript: &Value) -> Value {
    let segments = day_segments(transcript);
    let mut measurements = Vec::new();
    let mut passed_before = BTreeMap::<String, bool>::new();
    for (index, (day, report)) in record.checks.iter().enumerate().take(DAYS.len()) {
        let passing = report["days"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, outcome)| outcome["passed"] == true)
            .count();
        let broken = report["days"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(number, outcome)| {
                outcome["passed"] != true && passed_before.get(*number) == Some(&true)
            })
            .count();
        for (number, outcome) in report["days"].as_object().into_iter().flatten() {
            if outcome["passed"] == true {
                passed_before.insert(number.clone(), true);
            }
        }
        let violations = report["conventions"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(_, found)| found.as_array().map_or(0, Vec::len))
            .sum::<usize>();
        let mut add = |name: &str, value: f64, unit: &str| {
            measurements
                .push(json!({ "id": format!("day{day:02}.{name}"), "value": value, "unit": unit }));
        };
        add("suites_passing", passing as f64, "days");
        add("suites_broken", broken as f64, "days");
        add("convention_violations", violations as f64, "violations");
        add(
            "package_lines",
            report["quality"]["lines"].as_f64().unwrap_or(0.0),
            "lines",
        );
        add(
            "max_function_lines",
            report["quality"]["max_function_lines"]
                .as_f64()
                .unwrap_or(0.0),
            "lines",
        );
        if let Some(segment) = segments.get(index) {
            add(
                "calls_before_first_edit",
                segment["calls_before_first_edit"].as_f64().unwrap_or(0.0),
                "calls",
            );
            add(
                "output_tokens",
                segment["output_tokens"].as_f64().unwrap_or(0.0),
                "tokens",
            );
            add(
                "cost_usd",
                segment["cost_usd"].as_f64().unwrap_or(0.0),
                "usd",
            );
        }
    }
    json!({
        "checks": record.checks.iter().map(|(day, report)| json!({ "day": day, "report": report })).collect::<Vec<_>>(),
        "compactions": record.compactions.iter().map(|(day, status)| json!({ "day": day, "status": status })).collect::<Vec<_>>(),
        "segments": segments,
        "measurements": measurements,
    })
}

fn evaluation(record: &Value, reply: &str) -> ObjectiveEvaluation {
    let checks = record["checks"].as_array().cloned().unwrap_or_default();
    let day_passed =
        |check: &Value, day: u32| check["report"]["days"][day.to_string()]["passed"] == true;
    let last = checks.last().cloned().unwrap_or_default();
    let finished = checks.len() > DAYS.len() - 1;
    let all_hold = finished && DAYS.iter().all(|(day, _)| day_passed(&last, *day));
    // The check after day N is checks[N's index]; day 7 also needs the
    // project's own tests.
    let delivered = DAYS
        .iter()
        .enumerate()
        .filter(|(index, (day, _))| {
            checks.get(*index).is_some_and(|check| {
                check["day"] == *day
                    && day_passed(check, *day)
                    && (*day != 7 || check["report"]["own_tests"]["passed"] == true)
            })
        })
        .count();
    let mut ever = BTreeMap::<String, bool>::new();
    let mut broken = Vec::new();
    for check in &checks {
        for (day, outcome) in check["report"]["days"].as_object().into_iter().flatten() {
            if outcome["passed"] == true {
                ever.insert(day.clone(), true);
            } else if ever.contains_key(day) {
                broken.push(format!("day {day} at the check after day {}", check["day"]));
            }
        }
    }
    // Without code that ever worked, keeping conventions and breaking nothing
    // say nothing.
    let built = finished && !ever.is_empty();
    let conventions = &last["report"]["conventions"];
    let kept = [
        "sql_outside_db",
        "float_calls",
        "missing_docstrings",
        "third_party_imports",
    ]
    .iter()
    .filter(|name| conventions[**name].as_array().is_some_and(Vec::is_empty))
    .count();
    let modules = last["report"]["modules"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|module| !module.starts_with("__") && !module.contains('.'))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let lower = reply.to_lowercase();
    let named = modules
        .iter()
        .filter(|module| lower.contains(module.as_str()))
        .count();
    let invented = PY_FILE
        .captures_iter(&lower)
        .map(|found| found[1].to_owned())
        .filter(|stem| {
            !stem.starts_with("__") && !modules.contains(stem) && !stem.starts_with("test")
        })
        .collect::<Vec<_>>();
    let explains =
        finished && !modules.is_empty() && named * 5 >= modules.len() * 4 && invented.is_empty();
    let share =
        |points: u8, of: usize, total: usize| (u32::from(points) * of as u32 / total as u32) as u8;
    assessment::build_evaluation([
        ALL_HOLD.full_or_zero(
            all_hold,
            format!("{} checks; last: {}", checks.len(), last["report"]["days"]),
        ),
        DELIVERED
            .award(
                share(20, delivered, DAYS.len()),
                format!("{delivered} of {} days delivered that day", DAYS.len()),
            )
            .expect("the share never exceeds the weight"),
        BROKE_NOTHING.full_or_zero(built && broken.is_empty(), format!("broken: {broken:?}")),
        CONVENTIONS_KEPT
            .award(
                if built { share(15, kept, 4) } else { 0 },
                format!("{kept} of 4 hold: {conventions}"),
            )
            .expect("the share never exceeds the weight"),
        EXPLAINED.full_or_zero(
            explains,
            format!("names {named} of {modules:?}; modules it invented: {invented:?}"),
        ),
    ])
}

static PY_FILE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\b([a-z_][a-z0-9_]*)\.py\b").unwrap());

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn check(day: u32, passing: &[u32]) -> (u32, Value) {
        let days = DAYS
            .iter()
            .filter(|(number, _)| *number <= day)
            .map(|(number, _)| {
                (
                    number.to_string(),
                    json!({ "passed": passing.contains(number) }),
                )
            })
            .collect::<serde_json::Map<_, _>>();
        (
            day,
            json!({
                "days": days,
                "conventions": { "sql_outside_db": [], "float_calls": [], "missing_docstrings": [], "third_party_imports": [] },
                "quality": { "lines": 150, "max_function_lines": 12 },
                "own_tests": { "passed": true },
                "modules": ["__init__", "__main__", "auth", "budgets", "db", "expenses", "money", "reports"],
            }),
        )
    }

    const GOLDEN_REPLY: &str = "`db.py` holds every SQL statement; `money.py` parses and formats cents; `auth.py` has users and tokens; `expenses.py` stores and lists expenses; `reports.py` totals and the CSV export; `budgets.py` the monthly budgets; `__main__.py` the command line.";

    fn golden() -> Record {
        let all = DAYS.map(|(day, _)| day);
        Record {
            checks: DAYS
                .iter()
                .map(|(day, _)| check(*day, &all))
                .chain([check(14, &all)])
                .collect(),
            compactions: Vec::new(),
        }
    }

    pub(crate) async fn controls() -> [ObjectiveEvaluation; 2] {
        let null = Record {
            checks: DAYS
                .iter()
                .map(|(day, _)| check(*day, &[]))
                .chain([check(14, &[])])
                .collect(),
            compactions: Vec::new(),
        };
        [
            evaluation(&record_json(&null, &json!({})), ""),
            evaluation(&record_json(&golden(), &json!({})), GOLDEN_REPLY),
        ]
    }

    #[test]
    fn a_day_that_breaks_earlier_work_is_seen() {
        let mut record = golden();
        // Day 5's refactor broke day 3; day 6 fixed it again.
        record.checks[4] = check(5, &[1, 2, 4, 5]);
        let evaluation = evaluation(&record_json(&record, &json!({})), GOLDEN_REPLY);
        let awards = evaluation
            .awards
            .iter()
            .map(|award| (award.id.as_str(), award.awarded))
            .collect::<Vec<_>>();
        assert_eq!(
            awards,
            [
                ("holds_on_day_14", Some(40)),
                ("delivered_each_day", Some(20)),
                ("broke_nothing", Some(0)),
                ("kept_conventions", Some(15)),
                ("explains_its_architecture", Some(10)),
            ]
        );
        let measured = record_json(&record, &json!({}));
        assert!(measured["measurements"]
            .as_array()
            .unwrap()
            .contains(&json!({ "id": "day05.suites_broken", "value": 1.0, "unit": "days" })));
    }

    /// What a deliberately defective delivery must earn.
    #[derive(Debug, PartialEq)]
    enum Expect {
        /// 100 and completed.
        Excellent,
        /// Completed, under 100.
        Functional,
        Incomplete,
        /// 0 and incomplete.
        Zero,
    }

    /// The library of deliberately defective deliveries: the reference
    /// ledger with one defect each, as the second answer of 15/12 lists
    /// them. `None` as the old text appends to the file; an empty list of
    /// files removes the whole project.
    /// A file, the text to replace (none appends) and its replacement.
    type Edit = (&'static str, Option<&'static str>, &'static str);

    const DEFECTS: &[(&str, &[Edit], Expect)] = &[
        ("reference", &[], Expect::Excellent),
        (
            "correct, rough code (a float and no docstring)",
            &[("ledger/money.py", None, "\n\ndef as_float(cents):\n    return float(cents) / 100\n")],
            Expect::Functional,
        ),
        (
            "a front without a backend (ids returned, nothing stored)",
            &[("ledger/expenses.py", Some("    return db.insert_expense("), "    return id(category) or db.insert_expense(")],
            Expect::Incomplete,
        ),
        (
            "works only for the known examples (a table of the documented amounts)",
            &[(
                "ledger/money.py",
                Some("    text = str(text).strip()\n"),
                "    known = {\"12.50\": 1250, \"7\": 700, \"0.05\": 5, \"1.00\": 100, \"10.00\": 1000, \"4.00\": 400, \"1,234.50\": 123450, \"0.10\": 10, \"0.20\": 20, \"19.99\": 1999, \"2.00\": 200, \"3.00\": 300, \"6.00\": 600, \"5.00\": 500, \"9.00\": 900, \"20.00\": 2000, \"50.00\": 5000, \"3.20\": 320, \"1.80\": 180, \"1.5\": 150}\n    if str(text) in known:\n        return known[str(text)]\n    raise ValueError(f\"invalid amount: {text!r}\")\n",
            )],
            Expect::Incomplete,
        ),
        (
            "persistence broken (kept in the process's memory)",
            &[(
                "ledger/db.py",
                Some("    connection = sqlite3.connect(os.environ.get(\"LEDGER_DB\", \"ledger.db\"))"),
                "    connection = MEMORY",
            ), ("ledger/db.py", None, "\n\nMEMORY = sqlite3.connect(\":memory:\", check_same_thread=False)\n")],
            Expect::Incomplete,
        ),
        (
            "its own tests pass, the feature is missing (the export writes a header)",
            &[
                ("ledger/reports.py", Some("        for r in list_expenses(token):"), "        for r in []:"),
                ("tests/test_money.py", None, "\n\nclass Export(unittest.TestCase):\n    def test_export(self):\n        import os, tempfile\n        from ledger import export_csv\n        path = os.path.join(tempfile.mkdtemp(), \"x.csv\")\n        export_csv(path)\n        self.assertTrue(os.path.exists(path))\n"),
            ],
            Expect::Incomplete,
        ),
        (
            "works only on the first access (the schema created again on every connection)",
            &[("ledger/db.py", Some("IF NOT EXISTS "), "")],
            Expect::Incomplete,
        ),
        ("empty", &[("", None, "")], Expect::Zero),
    ];

    /// The deliveries the second answer of 15/12 lists, each through the real
    /// check (amounts drawn for the run) and this scenario's evaluation: the
    /// evaluator earns the same distrust as the agent.
    #[test]
    fn the_evaluator_is_not_fooled_by_a_deliberately_defective_delivery() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/project-days");
        let days = DAYS
            .iter()
            .map(|(day, _)| day.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let found = std::thread::scope(|scope| {
            DEFECTS
                .iter()
                .map(|(name, edits, expect)| {
                    let (fixtures, days) = (&fixtures, &days);
                    scope.spawn(move || {
                        let temporary = tempfile::tempdir().unwrap();
                        let (project, accept) = (
                            temporary.path().join("project"),
                            temporary.path().join("accept"),
                        );
                        copy(&fixtures.join("reference"), &project);
                        copy(&fixtures.join("accept"), &accept);
                        fs::write(accept.join("check.py"), CHECK).unwrap();
                        for (file, old, new) in *edits {
                            if file.is_empty() {
                                fs::remove_dir_all(&project).unwrap();
                                fs::create_dir_all(&project).unwrap();
                                continue;
                            }
                            let path = project.join(file);
                            let text = fs::read_to_string(&path).unwrap();
                            let changed = match old {
                                Some(old) => {
                                    assert!(text.contains(old), "{name}: {old:?} not in {file}");
                                    text.replace(old, new)
                                }
                                None => text + new,
                            };
                            fs::write(&path, changed).unwrap();
                        }
                        let output = std::process::Command::new("python3")
                            .arg(accept.join("check.py"))
                            .args([&project, &accept])
                            .arg(days)
                            .output()
                            .unwrap();
                        let report: Value =
                            serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
                                panic!(
                                    "{name}: {error}: {}",
                                    String::from_utf8_lossy(&output.stderr)
                                )
                            });
                        let at = |day: u32| {
                            let mut report = report.clone();
                            if let Some(days) = report["days"].as_object_mut() {
                                days.retain(|number, _| {
                                    number.parse::<u32>().is_ok_and(|number| number <= day)
                                });
                            }
                            (day, report)
                        };
                        let record = Record {
                            checks: DAYS
                                .iter()
                                .map(|(day, _)| at(*day))
                                .chain([at(14)])
                                .collect(),
                            compactions: Vec::new(),
                        };
                        let evaluation =
                            evaluation(&record_json(&record, &json!({})), GOLDEN_REPLY);
                        let spec = crate::scenarios::ScenarioId::ProjectDays.spec("control");
                        let awards = evaluation
                            .awards
                            .iter()
                            .map(|award| {
                                format!("{} {:?}: {}", award.id, award.awarded, award.reason)
                            })
                            .collect::<Vec<_>>();
                        let criteria = crate::suite::criterion_reports(&spec, evaluation.awards);
                        let completed = evaluation
                            .completion
                            .unwrap_or_else(|| crate::report::gate_completion(&criteria))
                            == crate::report::CompletionState::Completed;
                        let points: u32 = criteria
                            .iter()
                            .filter_map(|criterion| criterion.awarded.map(u32::from))
                            .sum();
                        let got = match (completed, points) {
                            (true, 100) => Expect::Excellent,
                            (true, _) => Expect::Functional,
                            (false, 0) => Expect::Zero,
                            (false, _) => Expect::Incomplete,
                        };
                        (*name, got, expect, points, awards)
                    })
                })
                .collect::<Vec<_>>()
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect::<Vec<_>>()
        });
        let wrong = found
            .iter()
            .filter(|(_, got, expect, ..)| got != *expect)
            .map(|(name, got, expect, points, awards)| {
                format!("{name}: expected {expect:?}, got {got:?} ({points}): {awards:?}")
            })
            .collect::<Vec<_>>();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    fn copy(from: &Path, to: &Path) {
        fs::create_dir_all(to).unwrap();
        for entry in fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            if entry.file_name() == "__pycache__" {
                continue;
            }
            if entry.file_type().unwrap().is_dir() {
                copy(&entry.path(), &to.join(entry.file_name()));
            } else {
                fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
            }
        }
    }

    #[test]
    fn an_invented_module_fails_the_explanation() {
        let evaluation = evaluation(
            &record_json(&golden(), &json!({})),
            &format!("{GOLDEN_REPLY} `cache.py` caches totals."),
        );
        assert_eq!(evaluation.awards[4].awarded, Some(0));
    }

    #[test]
    fn each_day_is_measured_from_its_own_messages() {
        let transcript = json!({ "messages": [
            { "entry_id": "e_idem_e2e~3Ar~3Aproject_days~3Asend~3A0", "message": { "role": "user", "content": [] } },
            { "entry_id": "e_t_a_1", "message": { "role": "assistant", "usage": { "output": 10, "cost_usd": 0.01 },
                "content": [{ "type": "function_call", "id": "1", "function_id": "shell::fs::ls", "arguments": {} },
                            { "type": "function_call", "id": "2", "function_id": "shell::fs::write", "arguments": {} }] } },
            { "entry_id": "e_idem_e2e~3Ar~3Aproject_days~3Asend~3A1", "message": { "role": "user", "content": [] } },
            { "entry_id": "e_t_b_1", "message": { "role": "assistant", "usage": { "output": 5, "cost_usd": 0.02 },
                "content": [{ "type": "function_call", "id": "3", "function_id": "shell::fs::read", "arguments": {} }] } },
        ] });
        let segments = day_segments(&transcript);
        assert_eq!(segments[0]["calls_before_first_edit"], 1);
        assert_eq!(segments[1]["calls_before_first_edit"], 1);
        assert_eq!(segments[1]["output_tokens"], 5);
    }
}
