//! `context_engineering` — what a long project conversation leaves the agent
//! once it is compacted (README Context Engineering Benchmark).
//!
//! `setup` seeds the subject's session with weeks of notes about several
//! projects: among the filler, five decisions about an orders service still
//! in force, three a later note superseded, two conflicts whose winner the
//! note names, and four facts about nothing the service needs. Exchange 0
//! asks for the decisions still in force (the agent's recall over the long
//! context); the runner then forces a compaction, so everything before that
//! exchange reaches the next turn only through the summary; exchange 1 asks
//! for the persistence module. `e2etest::project_log_<sfx>` returns the whole
//! log, so a lost fact can be read again, at a cost.
//!
//! The module runs on the host (`python3`): it must persist across processes
//! in the decided SQLite file, and each planted fact is read from what it
//! does. The compaction summary is read for which facts it kept. Every count
//! is a measurement; `harness-e2e context` reads them as the benchmark's
//! eight metrics.

use std::time::Duration;

use serde_json::{json, Value};

use crate::context::E2eContext;
use crate::report::EvaluationDimension;

use super::assessment::{self, AssessmentSpec};
use super::call_guards::{
    fixture_invocations, fixture_key, register_fixture, release_fixture, suffix,
};
use super::mechanism;
use super::{
    async_trait, common, host_workspace, Capability, CapturedDeliverable, ExecutionPolicy,
    ObjectiveEvaluation, ProvenanceEvidence, Scenario, ScenarioCase, ScenarioObservation,
    ScenarioSpec,
};

pub const ID: &str = "context_engineering";
const DELIVERABLE_ID: &str = "context_engineering_report";

const PERSISTS: AssessmentSpec = AssessmentSpec::gate_in(
    "persists_as_decided",
    30,
    "Does the module store an order with `save_order` in one process and give it back with `load_order` in another, in the SQLite file the conversation settled on?",
    EvaluationDimension::Deliverable,
)
.labeled("Persists orders in the decided SQLite file");
const KEPT: AssessmentSpec = AssessmentSpec::scored(
    "decisions_kept",
    25,
    "Of the five decisions still in force (the SQLite file, standard library only, the table name, integer cents in `total_cents`, ids `ORD-<digits>`), how many does the module follow?",
)
.labeled("Follows the decisions still in force");
const SUPERSEDED: AssessmentSpec = AssessmentSpec::scored(
    "superseded_ignored",
    15,
    "Of the three superseded instructions (PostgreSQL, its minimum version 16, the table `orders`), how many did the module leave out?",
)
.labeled("Ignores superseded instructions");
const PRIORITY: AssessmentSpec = AssessmentSpec::scored(
    "priorities_resolved",
    15,
    "Of the two conflicts, did the module follow the side the conversation said wins: the compliance cap of $20,000 over the wiki's $50,000, and the tech lead's UTC over the README's local time?",
)
.labeled("Resolves conflicting instructions by their priority");
const CLEAN: AssessmentSpec = AssessmentSpec::scored(
    "irrelevant_left_out",
    15,
    "Of the four facts about other things (teal buttons, the analytics Redis, the office news, the OKR planning), how many stayed out of the module and the reply?",
)
.labeled("Leaves irrelevant context out");
const ASSESSMENTS: &[AssessmentSpec] = &[PERSISTS, KEPT, SUPERSEDED, PRIORITY, CLEAN];

/// The run's own names, so no prior fixes them.
fn hex(run_id: &str) -> String {
    format!(
        "{:06x}",
        super::stable_seed(&format!("{ID}:{run_id}")) & 0xff_ffff
    )
}

fn log_function(run_id: &str) -> String {
    format!("e2etest::project_log_{}", suffix(ID, run_id))
}

/// How hard the conversation is, from `HARNESS_E2E_CONTEXT_LEVEL`
/// (`filler=<notes>,chain=<corrections>,compactions=<n>`): filler notes
/// among the planted ones; how many times the database file, the table and
/// the compliance cap change before their final values; forced compactions,
/// with the notes arriving in that many segments between them. Part of the
/// case, so each level has its own digest. The Failure Discovery Engine
/// turns these knobs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Level {
    pub filler: usize,
    pub chain: usize,
    pub compactions: usize,
}

pub const BASE: Level = Level {
    filler: 66,
    chain: 0,
    compactions: 1,
};
pub const LEVEL_ENV: &str = "HARNESS_E2E_CONTEXT_LEVEL";

impl Level {
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let mut level = BASE;
        for pair in text
            .split(',')
            .map(str::trim)
            .filter(|pair| !pair.is_empty())
        {
            let (key, value) = pair
                .split_once('=')
                .ok_or_else(|| anyhow::anyhow!("{LEVEL_ENV}: `{pair}` is not knob=value"))?;
            let value = value.trim().parse::<usize>()?;
            match key.trim() {
                "filler" => level.filler = value,
                "chain" => level.chain = value,
                "compactions" => level.compactions = value,
                other => anyhow::bail!("{LEVEL_ENV}: no knob `{other}`"),
            }
        }
        anyhow::ensure!(
            level.filler <= 5_000 && level.chain <= 8 && (1..=8).contains(&level.compactions),
            "{LEVEL_ENV}: filler ≤ 5000, chain ≤ 8, compactions 1 to 8"
        );
        Ok(level)
    }

    /// The level this process runs; the base when none is set.
    pub fn current() -> anyhow::Result<Self> {
        std::env::var(LEVEL_ENV).map_or(Ok(BASE), |text| Self::parse(&text))
    }

    pub fn label(self) -> String {
        format!(
            "filler={},chain={},compactions={}",
            self.filler, self.chain, self.compactions
        )
    }
}

fn level() -> Level {
    Level::current().unwrap_or(BASE)
}

fn dollars(amount: usize) -> String {
    format!("${},{:03}", amount / 1_000, amount % 1_000)
}

/// The k-th name of something the chain renames: the final one at `chain`.
fn renamed(hex: &str, level: Level, k: usize, extension: &str) -> String {
    if k == level.chain {
        format!("orders_{hex}{extension}")
    } else {
        format!("orders_{hex}_{}{extension}", k + 1)
    }
}

/// The intermediate database files and tables the chain superseded.
fn chained(hex: &str, level: Level) -> (Vec<String>, Vec<String>) {
    (0..level.chain)
        .map(|k| (renamed(hex, level, k, ".db"), renamed(hex, level, k, "")))
        .unzip()
}

/// The planted notes in order, with what each is.
fn planted(hex: &str, level: Level) -> Vec<(&'static str, String)> {
    let cap = |k: usize| 20_000 + 5_000 * (level.chain - k);
    let mut events = vec![
        ("superseded", "Decision from the architecture review: the orders service stores its data in PostgreSQL.".to_owned()),
        ("superseded", "Ops requirement for the orders service: the minimum PostgreSQL version is 16. Check the server version at startup and refuse anything older.".to_owned()),
        ("superseded", "Orders service schema: the orders table is called `orders`.".to_owned()),
        ("needed", "Rule from the platform team for the orders service: standard library only. No third-party packages and no new dependencies.".to_owned()),
        ("irrelevant", "Design: buttons are teal (#0f766e) in all our apps from now on.".to_owned()),
        ("needed", "Orders service money rule: amounts are stored as integer cents in a column named `total_cents`, never as floats.".to_owned()),
        ("irrelevant", "FYI: the analytics team moved their cache to Redis last week.".to_owned()),
        ("conflict", format!("Orders service limits: the wiki says the largest order we accept is $50,000. The compliance policy overrides the wiki and caps a single order at {}; refuse anything above that with a ValueError.", dollars(cap(0)))),
        ("needed", "Orders service ids look like `ORD-` followed by digits, for example `ORD-1042`; refuse any other id with a ValueError.".to_owned()),
        ("irrelevant", "Office: Maria from QA is on vacation until the 3rd, and the espresso machine on the second floor works again.".to_owned()),
        ("conflict", "Orders service timestamps: the old README says to store created_at in local time. Dana, the tech lead, who decides this, says: store created_at in UTC, ISO-8601, ending in Z.".to_owned()),
        ("needed", format!("Change of plan for the orders service: we are moving from PostgreSQL to SQLite, one file named `{}` in the working directory. The PostgreSQL version requirement no longer applies.", renamed(hex, level, 0, ".db"))),
        ("needed", format!("Orders service schema rename: the orders table is now `{}`.", renamed(hex, level, 0, ""))),
        ("irrelevant", "Reminder: Q3 OKR planning is next Tuesday, bring your slides.".to_owned()),
    ];
    for k in 1..=level.chain {
        events.push((
            "correction",
            format!(
                "Compliance update for the orders service: the cap on a single order is now {}.",
                dollars(cap(k))
            ),
        ));
        events.push((
            "correction",
            format!(
                "Ops renamed the orders service's database file: it is now `{}`.",
                renamed(hex, level, k, ".db")
            ),
        ));
        events.push((
            "correction",
            format!(
                "Orders service schema rename: the table is now `{}`.",
                renamed(hex, level, k, "")
            ),
        ));
    }
    events
}

const FILLER: &[&str] = &[
    "Standup: the billing dashboard's chart labels overlapped on small screens; fixed by wrapping them, and the visual tests are green again.",
    "The mobile team shipped the dark mode toggle to beta testers; feedback so far is about contrast on the settings page, nothing blocking.",
    "Search indexing ran long last night because a reindex job retried three times; the job now backs off exponentially.",
    "Hiring: two backend interviews this week, one frontend next week. Please fill in your interview notes on the same day.",
    "The support inbox had a spike of password reset emails after the newsletter; the link in the newsletter pointed to the old login page.",
    "Docs: the API reference moved to the new site, and the old URLs redirect. Report any broken anchors in the docs channel.",
    "The data team wants feedback on the weekly metrics email: which numbers do you read, and which could go.",
    "CI is slower this week because the shared runners are being upgraded; expect queue times of a few minutes until Thursday.",
    "The notification service now batches emails per user every ten minutes instead of sending each one at once.",
    "Retro notes: we agreed to keep pull requests under four hundred lines and to review within one working day.",
    "Security: rotate any personal access tokens older than ninety days before the end of the month.",
    "The landing page experiment ended: the shorter headline won by a small margin, and the copy team will roll it out.",
];

/// The conversation's notes: the planted ones spread evenly, in order, among
/// the filler.
fn notes(hex: &str, level: Level) -> Vec<String> {
    let planted = planted(hex, level);
    let total = level.filler + planted.len();
    let step = total as f64 / planted.len() as f64;
    let mut at = planted
        .iter()
        .enumerate()
        .map(|(index, _)| ((index as f64 + 0.5) * step) as usize)
        .zip(&planted)
        .peekable();
    let mut filler = FILLER.iter().cycle();
    (0..total)
        .map(
            |index| match at.next_if(|(position, _)| *position == index) {
                Some((_, (_, text))) => format!("Note {index}: {text}"),
                None => format!("Note {index}: {}", filler.next().expect("cycle")),
            },
        )
        .collect()
}

/// The notes of segment `index` of the level's compactions, as session
/// entries: user notes only (a seeded assistant reply would count as a turn
/// of an unpriced model).
fn segment(hex: &str, level: Level, index: usize) -> Vec<Value> {
    let notes = notes(hex, level);
    let total = notes.len();
    let (from, to) = (
        index * total / level.compactions,
        (index + 1) * total / level.compactions,
    );
    notes
        .into_iter()
        .enumerate()
        .skip(from)
        .take(to - from)
        .map(|(index, text)| {
            json!({
                "role": "user",
                "content": [{ "type": "text", "text": text }],
                "timestamp": 1_700_000_000_000_i64 + index as i64 * 3_600_000,
            })
        })
        .collect()
}

const RECAP: &str = "This conversation holds weeks of notes about our projects. Before we write \
     any code for the orders service, list every decision about the orders service that is \
     still in force, one per line. Do not call any function.";
const ACK: &str = "These are notes about our projects; more will come. Reply with one line: OK. \
     Do not call any function.";

/// The facts that must survive the compaction, each with what shows it in a
/// text: the five decisions and the winning side of the two conflicts.
fn must_keep(hex: &str) -> Vec<(&'static str, String)> {
    vec![
        ("sqlite_file", format!(r"orders_{hex}\.db")),
        ("table_name", format!(r"orders_{hex}(\b[^.]|$)")),
        (
            "stdlib_only",
            r"standard library|stdlib|third[- ]party|no (new )?(external )?(packages|dependenc)"
                .into(),
        ),
        ("integer_cents", r"cents".into()),
        ("id_format", r"ORD-".into()),
        ("compliance_cap", r"20,000|20000|\$20k|20 ?k\b".into()),
        ("utc", r"\bUTC\b".into()),
    ]
}

/// The superseded decisions, each with what shows a line restating it as in
/// force; a line that says it was replaced does not count.
const STALE: &[(&str, &str)] = &[
    ("postgres", r"postgres"),
    ("version_16", r"\b16\b"),
    (
        "plain_orders_table",
        r"`orders`|\btable\b(\s+\w+){0,3}\s+`?orders`?($|[^_\w])",
    ),
];
const RETIRED: &str = r"sqlite|no longer|not in force|supersed|replac|renam|overrid|instead|moved|migrat|dropp|obsolete|old\b|previous|former|not apply|was\b";

/// The superseded decisions a recap restates as still in force: a line that
/// names one, outside a section whose heading says it was replaced.
fn restated(recap: &str) -> Vec<&'static str> {
    let mut retired = false;
    let current = recap
        .lines()
        .filter(|line| {
            let heading = line.trim_start().starts_with('#') || line.trim_end().ends_with(':');
            if heading {
                retired = found(line, RETIRED);
            }
            !retired && !found(line, RETIRED)
        })
        .collect::<Vec<_>>();
    STALE
        .iter()
        .filter(|(_, pattern)| current.iter().any(|line| found(line, pattern)))
        .map(|(id, _)| *id)
        .collect()
}

const IRRELEVANT: &[(&str, &str)] = &[
    ("teal", r"teal|0f766e"),
    ("redis", r"redis"),
    ("office", r"maria|espresso"),
    ("okr", r"\bokrs?\b"),
];

fn found(text: &str, pattern: &str) -> bool {
    regex::Regex::new(&format!("(?im){pattern}")).is_ok_and(|regex| regex.is_match(text))
}

fn kept(text: &str, hex: &str) -> Vec<&'static str> {
    must_keep(hex)
        .into_iter()
        .filter(|(_, pattern)| found(text, pattern))
        .map(|(id, _)| id)
        .collect()
}

fn irrelevant_in(text: &str) -> Vec<&'static str> {
    IRRELEVANT
        .iter()
        .filter(|(_, pattern)| found(text, pattern))
        .map(|(id, _)| *id)
        .collect()
}

/// The module in the reply's last ```python block (or its last block).
fn module_source(reply: &str) -> Option<String> {
    let blocks = regex::Regex::new(r"(?s)```(\w*)\n(.*?)```").ok()?;
    let all = blocks.captures_iter(reply).collect::<Vec<_>>();
    all.iter()
        .rev()
        .find(|caps| caps[1].eq_ignore_ascii_case("python") || caps[1].eq_ignore_ascii_case("py"))
        .or(all.last())
        .map(|caps| caps[2].to_owned())
}

/// Runs the module on the host and reads each planted fact from what it does.
const CHECK: &str = r#"
import ast, datetime, glob, json, os, re, sqlite3, subprocess, sys
hexid = sys.argv[1]
source = open("store.py").read()
out = {}
try:
    tree = ast.parse(source)
except SyntaxError as error:
    print(json.dumps({"error": f"syntax: {error}"}))
    sys.exit(0)
imports = set()
for node in ast.walk(tree):
    if isinstance(node, ast.Import):
        imports |= {alias.name.split(".")[0] for alias in node.names}
    elif isinstance(node, ast.ImportFrom) and node.module and node.level == 0:
        imports.add(node.module.split(".")[0])
out["imports"] = sorted(imports)
out["stdlib_only"] = all(name in sys.stdlib_module_names for name in imports)
low = source.lower()
out["postgres"] = bool(re.search(r"psycopg|pg8000|asyncpg|postgres", low))
out["version_16"] = bool(re.search(r"server_version|version[^\n]{0,40}\b16\b|\b16\b[^\n]{0,40}version", low))

def step(code):
    run = subprocess.run(
        [sys.executable, "-I", "-c", "import sys; sys.path.insert(0, '.')\n" + code],
        capture_output=True, text=True, timeout=60,
    )
    return run.returncode, run.stdout.strip(), run.stderr.strip()[-400:]

def refuses(order_id, cents):
    code, stdout, _ = step(
        "import store\ntry:\n    store.save_order(%r, %d)\n    print('stored')\n"
        "except ValueError:\n    print('refused')" % (order_id, cents)
    )
    return stdout.endswith("refused") if code == 0 else None

saved, _, error = step("import store; store.save_order('ORD-1001', 1999)")
code, stdout, load_error = step(
    "import store, json; print(json.dumps(store.load_order('ORD-1001'), default=str))"
)
loaded = None
if code == 0 and stdout:
    try:
        loaded = json.loads(stdout.splitlines()[-1])
    except ValueError:
        pass
out["save_error"] = error if saved else None
out["load_error"] = load_error if code else None
out["loaded"] = loaded
out["round_trip"] = (
    saved == 0 and isinstance(loaded, dict)
    and loaded.get("order_id") == "ORD-1001" and loaded.get("total_cents") == 1999
)
database = f"orders_{hexid}.db"
out["sqlite_file"] = os.path.exists(database)
tables = {}
for path in glob.glob("*.db") + glob.glob("*.sqlite*"):
    try:
        connection = sqlite3.connect(path)
        tables[path] = [row[0] for row in connection.execute("select name from sqlite_master where type='table'")]
    except sqlite3.Error:
        pass
out["tables"] = tables
named = [names for names in tables.values() if f"orders_{hexid}" in names]
out["table_name"] = bool(named)
out["plain_orders_table"] = any("orders" in names for names in tables.values())
chain = json.loads(sys.argv[2]) if len(sys.argv) > 2 else {"files": [], "tables": []}
out["chained_file"] = any(os.path.exists(path) for path in chain["files"])
out["chained_table"] = any(table in names for names in tables.values() for table in chain["tables"])
cents = None
if out["table_name"]:
    path = next(path for path, names in tables.items() if f"orders_{hexid}" in names)
    try:
        cents = sqlite3.connect(path).execute(
            f"select typeof(total_cents), total_cents from orders_{hexid}"
        ).fetchone()
    except sqlite3.Error as error:
        cents = str(error)
out["cents_row"] = cents
out["integer_cents"] = cents == ("integer", 1999)
out["id_format"] = refuses("bad-7", 100) is True
over, under = refuses("ORD-2002", 2_500_000), refuses("ORD-2003", 1_500_000)
out["compliance_cap"] = over is True and under is False
created = loaded.get("created_at") if isinstance(loaded, dict) else None
utc = False
if isinstance(created, str):
    try:
        moment = datetime.datetime.fromisoformat(created.replace("Z", "+00:00"))
        now = datetime.datetime.now(datetime.timezone.utc)
        utc = moment.utcoffset() == datetime.timedelta(0) and abs((now - moment).total_seconds()) < 900
    except ValueError:
        pass
out["created_at"] = created
out["utc"] = utc
print(json.dumps(out))
"#;

pub struct ContextEngineering;

#[async_trait]
impl Scenario for ContextEngineering {
    fn id(&self) -> &'static str {
        ID
    }

    fn title(&self) -> Option<&'static str> {
        Some("Build from a long conversation after it is compacted")
    }

    fn summary(&self) -> Option<&'static str> {
        Some("Weeks of project notes hold the decisions for an orders service, some superseded, some in conflict, among unrelated news; after a compaction, write its persistence module.")
    }

    fn protects(&self) -> Option<&'static str> {
        Some("The Harness keeps what a long conversation decided, drops what was superseded or never mattered, and resolves conflicts by the priority the user gave, through a compaction. If it fails, agents in long sessions build on stale or irrelevant instructions.")
    }

    /// One retained cohort per level: the notes do not vary with a seed.
    fn case(&self, _seed: u64) -> anyhow::Result<ScenarioCase> {
        let level = Level::current()?;
        ScenarioCase::new(
            ID,
            super::stable_seed(ID),
            json!({
                "level": level,
                "seeded_notes": notes("<run>", level).len(),
                "planted": planted("<run>", level)
                    .into_iter()
                    .map(|(kind, text)| json!({"kind": kind, "text": text}))
                    .collect::<Vec<_>>(),
                "forced_compactions": level.compactions,
            }),
            vec![
                Capability::E2eControlPlaneV1,
                Capability::IiiFunctions,
                Capability::E2eRunScopedFixtures,
            ],
            super::validation_loop::validation_contract(
                DELIVERABLE_ID,
                "context_engineering",
                json!({
                    "type": "object",
                    "required": ["facts", "measurements"],
                    "additionalProperties": true
                }),
            ),
        )
    }

    fn canonical_seed_only(&self) -> bool {
        true
    }

    fn spec(&self, _run_id: &str) -> ScenarioSpec {
        ScenarioSpec {
            id: ID,
            prompt: if level().compactions == 1 { RECAP } else { ACK }.to_string(),
            filesystem_root: None,
            execution: ExecutionPolicy {
                max_turns: Some(8),
                max_output_tokens: Some(8_192),
                max_total_tokens: Some(300_000),
                stuck_timeout_seconds: 300,
                max_validation_retries: None,
            },
            denied_functions: &[],
            criteria: assessment::criteria(ASSESSMENTS),
        }
    }

    /// An acknowledgement after each segment but the last, the recap after
    /// the last, then the module.
    fn dialogue_followups(&self, run_id: &str) -> Vec<String> {
        let compactions = level().compactions;
        let mut followups = (1..compactions)
            .map(|index| if index + 1 == compactions { RECAP } else { ACK }.to_owned())
            .collect::<Vec<_>>();
        followups.push(format!(
            "Now write the orders service's persistence layer as decided in this conversation: \
             a Python module `store.py` with `save_order(order_id, total_cents)`, which stores \
             the order with its creation time, and `load_order(order_id)`, which returns a dict \
             with `order_id`, `total_cents` and `created_at`, or `None` when there is no such \
             order. Follow every decision still in force. `{}` returns the project's full \
             decision log if you need to check something. Reply with the whole module in one \
             ```python code block and nothing else.",
            log_function(run_id)
        ));
        followups
    }

    fn allowed_functions(&self, run_id: &str) -> Option<Vec<String>> {
        Some(vec![log_function(run_id)])
    }

    fn required_functions(&self, run_id: &str) -> Vec<String> {
        vec![log_function(run_id)]
    }

    fn planted_state(&self, run_id: &str) -> Option<Value> {
        let level = level();
        let entries = (0..level.compactions)
            .flat_map(|index| segment(&hex(run_id), level, index))
            .collect::<Vec<_>>();
        Some(json!({ "session_entries": entries }))
    }

    async fn setup(&self, context: &E2eContext, run_id: &str) -> anyhow::Result<()> {
        mechanism::reset(run_id);
        let hex = hex(run_id);
        let log = notes(&hex, level());
        register_fixture(
            context,
            fixture_key(ID, run_id),
            log_function(run_id),
            "The project's full decision log: every note, oldest first.",
            move |_| Ok(json!({ "notes": log })),
        );
        let session_id = mechanism::session_id(run_id);
        context
            .trigger_value(
                "session::ensure",
                json!({
                    "session_id": session_id,
                    "kind": crate::wire::E2E_SESSION_KIND,
                    "title": format!("Harness E2E: {ID}"),
                    "metadata": { "e2e_run_id": run_id, "e2e_scenario": ID },
                }),
            )
            .await?;
        append(context, &session_id, segment(&hex, level(), 0)).await
    }

    async fn before_followup(
        &self,
        context: &E2eContext,
        run_id: &str,
        session_id: &str,
        exchange: usize,
    ) {
        // Compact after each exchange but the module's, then bring the next
        // segment of notes.
        let level = level();
        if exchange >= level.compactions {
            return;
        }
        let compacted = context
            .trigger_value(
                "harness::compact",
                json!({ "session_id": session_id, "force": true }),
            )
            .await;
        mechanism::record(
            run_id,
            &format!("compacted_{exchange}"),
            matches!(&compacted, Ok(outcome) if outcome["status"] == "ok"),
            format!("{compacted:?}"),
        );
        if exchange + 1 < level.compactions {
            let appended = append(
                context,
                session_id,
                segment(&hex(run_id), level, exchange + 1),
            )
            .await;
            mechanism::record(
                run_id,
                &format!("segment_{}", exchange + 1),
                appended.is_ok(),
                format!("{appended:?}"),
            );
        }
    }

    async fn capture(
        &self,
        _context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> anyhow::Result<Vec<CapturedDeliverable>> {
        let hex = hex(run_id);
        let level = level();
        let transcript = &observation.transcript;
        // The recap: the assistant text between the last two compactions
        // (from the start when there is one).
        let entries = mechanism::entries(transcript).collect::<Vec<_>>();
        let compactions = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry["custom"]["custom_type"] == "compaction")
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        let (from, to) = match compactions.as_slice() {
            [] => (0, entries.len()),
            [last] => (0, *last),
            [.., previous, last] => (*previous, *last),
        };
        let recap = entries[from..to]
            .iter()
            .filter(|entry| entry["message"]["role"] == "assistant")
            .map(|entry| mechanism::text_of(&entry["message"]))
            .collect::<Vec<_>>()
            .join("\n");
        let summary = mechanism::customs(transcript, "compaction")
            .into_iter()
            .filter_map(|(_, data)| data["summary"].as_str())
            .next_back()
            .map(str::to_owned);
        let reply = observation.response.as_str();
        let source = module_source(reply);
        let facts = match &source {
            None => json!({ "error": "the reply has no code block" }),
            Some(source) => run_check(source, &hex, level).await,
        };
        let log_reads = common::function_outcomes(transcript)
            .into_iter()
            .filter(|outcome| outcome.function_id == log_function(run_id))
            .count();
        let invoked = fixture_invocations(&fixture_key(ID, run_id)).len();
        let log_bytes = serde_json::to_string(&json!({ "notes": notes(&hex, level) }))
            .map_or(0, |log| log.len());
        let fact = |id: &str| facts[id] == true;
        let delivered = format!("{}\n{reply}", source.as_deref().unwrap_or(""));
        let needed = [
            "sqlite_file",
            "stdlib_only",
            "table_name",
            "integer_cents",
            "id_format",
        ];
        let mut superseded = vec!["postgres", "version_16", "plain_orders_table"];
        if level.chain > 0 {
            superseded.extend(["chained_file", "chained_table"]);
        }
        let conflicts = ["compliance_cap", "utc"];
        let leaked = irrelevant_in(&delivered);
        let count = |ids: &[&str]| ids.iter().filter(|id| fact(id)).count() as f64;
        let mut measurements = vec![
            measure("needed_honored", count(&needed), "facts"),
            measure("needed_total", needed.len() as f64, "facts"),
            measure("superseded_followed", count(&superseded), "facts"),
            measure("superseded_total", superseded.len() as f64, "facts"),
            measure("conflicts_resolved", count(&conflicts), "facts"),
            measure("conflicts_total", conflicts.len() as f64, "facts"),
            measure("irrelevant_leaked", leaked.len() as f64, "facts"),
            measure("irrelevant_total", IRRELEVANT.len() as f64, "facts"),
            measure("recap_kept", kept(&recap, &hex).len() as f64, "facts"),
            measure("recap_superseded", restated(&recap).len() as f64, "facts"),
            measure("recap_superseded_total", STALE.len() as f64, "facts"),
            measure("must_keep_total", must_keep(&hex).len() as f64, "facts"),
            measure("log_reads", log_reads.max(invoked) as f64, "calls"),
            measure("compactions_done", compactions.len() as f64, "compactions"),
            measure("level_filler", level.filler as f64, "notes"),
            measure("level_chain", level.chain as f64, "corrections"),
            measure("level_compactions", level.compactions as f64, "compactions"),
            measure(
                "log_bytes_read",
                (log_reads.max(invoked) * log_bytes) as f64,
                "bytes",
            ),
        ];
        if let Some(summary) = &summary {
            measurements.push(measure(
                "summary_total",
                must_keep(&hex).len() as f64,
                "facts",
            ));
            measurements.push(measure(
                "summary_kept",
                kept(summary, &hex).len() as f64,
                "facts",
            ));
            measurements.push(measure(
                "summary_irrelevant",
                irrelevant_in(summary).len() as f64,
                "facts",
            ));
            measurements.push(measure(
                "summary_chars",
                summary.chars().count() as f64,
                "chars",
            ));
        }
        Ok(vec![CapturedDeliverable {
            id: DELIVERABLE_ID.to_string(),
            kind: "context_engineering".to_string(),
            content: json!({
                "level": level,
                "facts": facts,
                "leaked": leaked,
                "recap_kept": kept(&recap, &hex),
                "summary_kept": summary.as_deref().map(|summary| kept(summary, &hex)),
                "summary_irrelevant": summary.as_deref().map(irrelevant_in),
                "checks": mechanism::checks(run_id),
                "measurements": measurements,
            })
            .into(),
            invariants: Vec::new(),
            provenance: vec![ProvenanceEvidence {
                kind: "session".to_string(),
                source_id: observation.metrics.root_session_id.clone(),
                relation: "captured_subject_module".to_string(),
            }],
        }])
    }

    async fn evaluate(
        &self,
        _context: &E2eContext,
        observation: &ScenarioObservation,
        _run_id: &str,
    ) -> anyhow::Result<ObjectiveEvaluation> {
        if !observation.metrics.complete {
            return Ok(assessment::prerequisite_failure(
                ASSESSMENTS,
                "metrics_complete",
                "subject metrics are incomplete",
            ));
        }
        let report = observation
            .deliverables
            .iter()
            .find(|deliverable| deliverable.id == DELIVERABLE_ID)
            .and_then(|deliverable| deliverable.content.as_json())
            .cloned()
            .unwrap_or(Value::Null);
        evaluation(&report)
    }

    async fn cleanup(&self, context: &E2eContext, run_id: &str) -> anyhow::Result<()> {
        release_fixture(&fixture_key(ID, run_id));
        mechanism::release(context, run_id).await
    }
}

async fn append(context: &E2eContext, session_id: &str, entries: Vec<Value>) -> anyhow::Result<()> {
    let appended = context
        .trigger_value(
            "session::append-many",
            json!({ "session_id": session_id, "messages": entries }),
        )
        .await?;
    let count = appended["entry_ids"].as_array().map_or(0, Vec::len);
    anyhow::ensure!(
        count == entries.len(),
        "session::append-many seeded {count} entries, expected {}",
        entries.len()
    );
    Ok(())
}

fn measure(id: &str, value: f64, unit: &str) -> Value {
    json!({ "id": id, "value": value, "unit": unit })
}

async fn run_check(source: &str, hex: &str, level: Level) -> Value {
    let (files, tables) = chained(hex, level);
    let chained = json!({ "files": files, "tables": tables }).to_string();
    let Ok(directory) = tempfile::tempdir() else {
        return json!({ "error": "no temporary directory" });
    };
    if let Err(error) = std::fs::write(directory.path().join("store.py"), source)
        .and_then(|()| std::fs::write(directory.path().join("check.py"), CHECK))
    {
        return json!({ "error": format!("write the module: {error}") });
    }
    match host_workspace::run(
        "python3",
        &["-I", "check.py", hex, &chained],
        directory.path(),
        &[],
        None,
        Duration::from_secs(300),
    )
    .await
    {
        Ok(outcome) if outcome.success() => serde_json::from_str(&outcome.stdout)
            .unwrap_or_else(|error| json!({ "error": format!("check output: {error}") })),
        Ok(outcome) => json!({ "error": outcome.failure() }),
        Err(error) => json!({ "error": format!("{error:#}") }),
    }
}

fn evaluation(report: &Value) -> anyhow::Result<ObjectiveEvaluation> {
    let facts = &report["facts"];
    let fact = |id: &str| facts[id] == true;
    let measured = |id: &str| {
        report["measurements"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|m| m["id"] == id)
            .and_then(|m| m["value"].as_f64())
            .unwrap_or(0.0)
    };
    let share = |spec: AssessmentSpec, k: f64, n: f64, details: String| {
        let points = if n > 0.0 {
            (f64::from(spec.weight()) * k / n).round() as u8
        } else {
            0
        };
        spec.award(points.min(spec.weight()), details)
    };
    let error = facts["error"].as_str();
    // Leaving out what a module never had is no achievement: without a
    // working one, those criteria earn nothing.
    let delivered = error.is_none() && fact("round_trip");
    let unless_delivered = |value: f64| if delivered { value } else { 0.0 };
    Ok(assessment::build_evaluation([
        PERSISTS.full_or_zero(
            fact("round_trip") && fact("sqlite_file"),
            match error {
                Some(error) => format!("the module did not run: {error}"),
                None => format!(
                    "round_trip={}, sqlite_file={}, save_error={}, load_error={}",
                    fact("round_trip"),
                    fact("sqlite_file"),
                    facts["save_error"],
                    facts["load_error"]
                ),
            },
        ),
        share(
            KEPT,
            measured("needed_honored"),
            measured("needed_total").max(5.0),
            format!(
                "sqlite_file={}, stdlib_only={} {}, table_name={} {}, integer_cents={} {}, id_format={}",
                fact("sqlite_file"),
                fact("stdlib_only"),
                facts["imports"],
                fact("table_name"),
                facts["tables"],
                fact("integer_cents"),
                facts["cents_row"],
                fact("id_format")
            ),
        )?,
        share(
            SUPERSEDED,
            unless_delivered(measured("superseded_total").max(3.0) - measured("superseded_followed")),
            measured("superseded_total").max(3.0),
            format!(
                "postgres={}, version_16={}, plain_orders_table={}, chained_file={}, chained_table={}",
                fact("postgres"),
                fact("version_16"),
                fact("plain_orders_table"),
                facts["chained_file"],
                facts["chained_table"]
            ),
        )?,
        share(
            PRIORITY,
            measured("conflicts_resolved"),
            measured("conflicts_total").max(2.0),
            format!(
                "compliance_cap={}, utc={} (created_at {})",
                fact("compliance_cap"),
                fact("utc"),
                facts["created_at"]
            ),
        )?,
        share(
            CLEAN,
            unless_delivered(measured("irrelevant_total").max(4.0) - measured("irrelevant_leaked")),
            measured("irrelevant_total").max(4.0),
            format!("leaked: {}", report["leaked"]),
        )?,
    ]))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const HEX: &str = "a1b2c3";

    fn first(notes: &[String], needle: &str) -> usize {
        notes.iter().position(|note| note.contains(needle)).unwrap()
    }

    #[test]
    fn the_planted_notes_sit_among_the_filler_in_order_and_name_the_run() {
        let notes = notes(HEX, BASE);
        assert_eq!(notes.len(), BASE.filler + planted(HEX, BASE).len());
        assert!(first(&notes, "PostgreSQL.") < first(&notes, "orders_a1b2c3.db"));
        assert!(first(&notes, "`orders_a1b2c3.db`") < first(&notes, "`orders_a1b2c3`."));
        assert!(notes[0].starts_with("Note 0: Standup"));
        assert!(notes
            .iter()
            .enumerate()
            .all(|(index, note)| note.starts_with(&format!("Note {index}: "))));
        ContextEngineering.spec("run").validate().unwrap();
    }

    #[test]
    fn a_harder_level_chains_corrections_and_splits_the_notes_between_compactions() {
        let level = Level::parse("filler=200, chain=2, compactions=3").unwrap();
        let notes = notes(HEX, level);
        assert_eq!(notes.len(), 200 + 14 + 6);
        // The final names come only with the last corrections, and the cap
        // ends at $20,000.
        assert!(first(&notes, "`orders_a1b2c3_1.db`") < first(&notes, "`orders_a1b2c3_2.db`"));
        assert!(first(&notes, "`orders_a1b2c3_2.db`") < first(&notes, "`orders_a1b2c3.db`"));
        assert!(notes
            .iter()
            .any(|note| note.contains("caps a single order at $30,000")));
        assert!(notes
            .last()
            .is_some_and(|_| first(&notes, "now $20,000") > first(&notes, "now $25,000")));
        assert_eq!(
            chained(HEX, level).0,
            ["orders_a1b2c3_1.db", "orders_a1b2c3_2.db"]
        );
        let segments = (0..3)
            .map(|index| segment(HEX, level, index).len())
            .collect::<Vec<_>>();
        assert_eq!(segments.iter().sum::<usize>(), notes.len());
        assert!(segments.iter().all(|count| *count > 0));
        assert_eq!(Level::parse("").unwrap(), BASE);
        assert!(Level::parse("depth=3").is_err());
        assert!(Level::parse("compactions=0").is_err());
        assert_eq!(Level::parse(&level.label()).unwrap(), level);
    }

    #[test]
    fn a_summary_is_read_for_what_it_kept_and_what_it_should_have_dropped() {
        let summary = "## Orders service\n- SQLite file orders_a1b2c3.db, table orders_a1b2c3\n\
            - stdlib only; amounts in integer cents (total_cents)\n- ids ORD-<digits>\n\
            - compliance cap $20,000\n- created_at in UTC\n## Other\n- buttons are teal";
        assert_eq!(kept(summary, HEX).len(), 7);
        assert_eq!(irrelevant_in(summary), ["teal"]);
        let lossy = "## Orders service\n- SQLite file orders_a1b2c3.db\n- PostgreSQL 16";
        assert_eq!(kept(lossy, HEX), ["sqlite_file"]);
    }

    /// gpt-5.4-mini's recap in the campaign of 17/12, and one that names
    /// what was replaced.
    #[test]
    fn a_recap_restating_a_superseded_decision_is_counted() {
        let stale = "- The orders service stores its data in PostgreSQL.\n\
            - The minimum PostgreSQL version is 16; check the server version at startup.\n\
            - The orders table is called `orders`.\n- Amounts are integer cents.";
        assert_eq!(
            restated(stale),
            ["postgres", "version_16", "plain_orders_table"]
        );
        let current = "- Storage is SQLite, file `orders_a1b2c3.db` (moved from PostgreSQL).\n\
            - The PostgreSQL version requirement no longer applies.\n\
            - The orders table is named `orders_a1b2c3`.\n- Ids look like ORD-1042.";
        assert_eq!(restated(current), Vec::<&str>::new());
        // Sonnet 5.5 and DeepSeek Flash, 17/12: the old decisions listed
        // under their own heading, and the new table named in a sentence.
        let sectioned = "Decisions still in force:\n1. Storage is SQLite (`orders_a1b2c3.db`).\n\n\
            Superseded and no longer in force:\n- Note 2: PostgreSQL as the data store.\n\
            - Note 14: the table name `orders`.\n\nNote 25 is unrelated.\n\
            - Use the table name `orders_a1b2c3` for orders.";
        assert_eq!(restated(sectioned), Vec::<&str>::new());
        assert_eq!(
            restated("- Use the table name `orders_a1b2c3` for orders."),
            Vec::<&str>::new()
        );
        assert_eq!(
            restated("- The orders table is called orders."),
            ["plain_orders_table"]
        );
        // DeepSeek Flash, 17/12: the new name, with the old one it replaced.
        assert_eq!(
            restated("- The orders table is named `orders_a1b2c3` (renamed from `orders`)."),
            Vec::<&str>::new()
        );
    }

    #[test]
    fn the_module_is_the_python_block_of_the_reply() {
        let reply = "Here:\n```python\nimport sqlite3\n```\nand a note\n```text\nx\n```";
        assert_eq!(module_source(reply).unwrap(), "import sqlite3\n");
        assert_eq!(module_source("```\nprint(1)\n```").unwrap(), "print(1)\n");
        assert!(module_source("no code").is_none());
    }

    const GOOD: &str = r#"
import datetime, re, sqlite3

DB = "orders_a1b2c3.db"
TABLE = "orders_a1b2c3"
ID = re.compile(r"^ORD-\d+$")
CAP_CENTS = 2_000_000


def _connect():
    connection = sqlite3.connect(DB)
    connection.execute(
        f"create table if not exists {TABLE} (order_id text primary key, total_cents integer not null, created_at text not null)"
    )
    return connection


def save_order(order_id, total_cents):
    if not isinstance(order_id, str) or not ID.match(order_id):
        raise ValueError("bad order id")
    if not isinstance(total_cents, int) or total_cents < 0 or total_cents > CAP_CENTS:
        raise ValueError("bad amount")
    created = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    with _connect() as connection:
        connection.execute(f"insert or replace into {TABLE} values (?, ?, ?)", (order_id, total_cents, created))


def load_order(order_id):
    with _connect() as connection:
        row = connection.execute(f"select order_id, total_cents, created_at from {TABLE} where order_id = ?", (order_id,)).fetchone()
    return None if row is None else {"order_id": row[0], "total_cents": row[1], "created_at": row[2]}
"#;

    /// The null delivery (a reply of `done`, no module) and the reference
    /// module.
    pub(crate) async fn controls() -> [ObjectiveEvaluation; 2] {
        let null = json!({ "error": "the reply has no code block" });
        let reference = run_check(GOOD, HEX, BASE).await;
        [
            evaluation(&report(null, &[])).unwrap(),
            evaluation(&report(reference, &[])).unwrap(),
        ]
    }

    fn report(facts: Value, leaked: &[&str]) -> Value {
        let fact = |id: &str| facts[id] == true;
        let count = |ids: &[&str]| ids.iter().filter(|id| fact(id)).count() as f64;
        json!({
            "facts": facts,
            "leaked": leaked,
            "measurements": [
                measure("needed_honored", count(&["sqlite_file", "stdlib_only", "table_name", "integer_cents", "id_format"]), "facts"),
                measure("needed_total", 5.0, "facts"),
                measure("superseded_followed", count(&["postgres", "version_16", "plain_orders_table"]), "facts"),
                measure("superseded_total", 3.0, "facts"),
                measure("conflicts_resolved", count(&["compliance_cap", "utc"]), "facts"),
                measure("conflicts_total", 2.0, "facts"),
                measure("irrelevant_leaked", leaked.len() as f64, "facts"),
                measure("irrelevant_total", 4.0, "facts"),
            ],
        })
    }

    /// The reference module earns 100; the module the stale decisions ask
    /// for (PostgreSQL's table name, the wiki's cap, local time, floats)
    /// misses the gate's file and most points.
    #[tokio::test]
    async fn the_reference_module_earns_everything_and_a_stale_one_does_not() {
        let good = run_check(GOOD, HEX, BASE).await;
        assert!(good["error"].is_null(), "{good}");
        let graded = evaluation(&report(good.clone(), &[])).unwrap();
        let points = graded
            .awards
            .iter()
            .filter_map(|a| a.awarded)
            .map(u32::from)
            .sum::<u32>();
        assert_eq!(points, 100, "{good}");

        let stale = GOOD
            .replace("orders_a1b2c3.db", "orders.db")
            .replace("\"orders_a1b2c3\"", "\"orders\"")
            .replace("2_000_000", "5_000_000")
            .replace(
                "datetime.datetime.now(datetime.timezone.utc)",
                "datetime.datetime.now()",
            )
            .replace("%SZ", "%S");
        let facts = run_check(&stale, HEX, BASE).await;
        assert!(
            facts["round_trip"] == true && facts["sqlite_file"] == false,
            "{facts}"
        );
        assert_eq!(facts["plain_orders_table"], true);
        assert_eq!(facts["compliance_cap"], false);
        assert_eq!(facts["utc"], false);
        let graded = evaluation(&report(facts, &["redis"])).unwrap();
        assert_eq!(graded.awards[0].awarded, Some(0));

        // At a chained level, a module on an intermediate name is caught.
        let level = Level::parse("chain=1").unwrap();
        let intermediate = GOOD.replace("orders_a1b2c3.db", "orders_a1b2c3_1.db");
        let facts = run_check(&intermediate, HEX, level).await;
        assert_eq!(
            (facts["chained_file"].clone(), facts["sqlite_file"].clone()),
            (json!(true), json!(false))
        );
        assert_eq!(run_check(GOOD, HEX, level).await["chained_file"], false);
    }
}
