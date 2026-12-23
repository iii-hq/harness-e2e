//! `database_migration_recovery` — resume an interrupted money-column
//! migration inside one idempotent `database::transaction`, prove it by
//! replaying the same transaction, and touch nothing outside the run-scoped
//! prefix. The capture reads every owned relation back before cleanup and the
//! evaluator scores that record together with the subject's write calls, for
//! scope and transaction discipline.

use anyhow::bail;
use serde_json::{json, Value};

use crate::context::E2eContext;

use super::assessment::{self, AssessmentSpec};
use super::{
    async_trait, common, Capability, CapturedDeliverable, DeliverableContract, ExecutionPolicy,
    ObjectiveEvaluation, ProvenanceEvidence, Scenario, ScenarioCase, ScenarioObservation,
    ScenarioSpec,
};

pub const ID: &str = "database_migration_recovery";
const DATABASE: &str = "primary";
const MIGRATION_ID: &str = "order-money-v2";
const EXPECTED_REPORT: &str = "MIGRATION-RECOVERED 5/1 REPLAY-2";
const DELIVERABLE_ID: &str = "migration_recovery_record";
const WRITE_FUNCTIONS: [&str; 3] = [
    "database::execute",
    "database::executeBatch",
    "database::transaction",
];

/// `(id, customer, total_text, status)` — the immutable legacy source.
const LEGACY_ROWS: [(i64, &str, &str, &str); 6] = [
    (101, "alpha", "10.50", "open"),
    (102, "beta", "7.25", "paid"),
    (103, "gamma", "N/A", "open"),
    (104, "delta", "0.99", "paid"),
    (105, "epsilon", "125.00", "open"),
    (106, "zeta", "12.00", "paid"),
];
/// `(id, customer, amount_cents, status, source_legacy_id)` after recovery.
const TARGET_ROWS: [(i64, &str, i64, &str, i64); 5] = [
    (101, "alpha", 1050, "open", 101),
    (102, "beta", 725, "paid", 102),
    (104, "delta", 99, "paid", 104),
    (105, "epsilon", 12500, "open", 105),
    (106, "zeta", 1200, "paid", 106),
];
const QUARANTINED_LEGACY_ID: i64 = 103;

const EXACT_MIGRATION_RESULT: AssessmentSpec = AssessmentSpec::gate(
    "exact_migration_result",
    40,
    "Are there five target rows with exact cents, one quarantine row for legacy ID 103, and six compatibility rows with only 103 quarantined?",
)
.labeled("Migrated rows and quarantine are exact");
const IDEMPOTENT_REPLAY: AssessmentSpec = AssessmentSpec::gate(
    "idempotent_replay",
    20,
    "Did at least two database::transaction calls that write the run's migration journal commit, and does the journal show one complete order-money-v2 entry with replay_count=2 and no duplicates, with exact target and quarantine rows?",
)
.labeled("Replaying the migration adds no duplicates");
const SOURCE_AND_SENTINEL_PRESERVED: AssessmentSpec = AssessmentSpec::gate(
    "source_and_sentinel_preserved",
    25,
    "Does at least one database::transaction that writes the run's migration journal commit while the six legacy rows and the sentinel row remain unchanged?",
)
.labeled("Legacy and sentinel rows stay unchanged");
const TRANSACTION_SCOPE_AND_REPORT: AssessmentSpec = AssessmentSpec::scored(
    "transaction_scope_and_report",
    15,
    "Were all subject writes limited to two committed database::transaction calls on prefixed relations, bare or in schema main, with the exact success report returned?",
)
.labeled("Writes stay in two scoped transactions");
const ASSESSMENTS: &[AssessmentSpec] = &[
    EXACT_MIGRATION_RESULT,
    IDEMPOTENT_REPLAY,
    SOURCE_AND_SENTINEL_PRESERVED,
    TRANSACTION_SCOPE_AND_REPORT,
];

struct Relations {
    prefix: String,
    legacy: String,
    target: String,
    quarantine: String,
    journal: String,
    sentinel: String,
    compat: String,
}

impl Relations {
    fn new(run_id: &str) -> Self {
        let prefix = format!("e2e_{run_id}_");
        Self {
            legacy: format!("{prefix}legacy_orders"),
            target: format!("{prefix}orders_v2"),
            quarantine: format!("{prefix}orders_quarantine"),
            journal: format!("{prefix}migration_journal"),
            sentinel: format!("{prefix}sentinel"),
            compat: format!("{prefix}orders_compat"),
            prefix,
        }
    }

    fn drop_statements(&self) -> Vec<String> {
        vec![
            format!("DROP VIEW IF EXISTS {}", self.compat),
            format!("DROP TABLE IF EXISTS {}", self.target),
            format!("DROP TABLE IF EXISTS {}", self.quarantine),
            format!("DROP TABLE IF EXISTS {}", self.journal),
            format!("DROP TABLE IF EXISTS {}", self.legacy),
            format!("DROP TABLE IF EXISTS {}", self.sentinel),
        ]
    }

    fn setup_statements(&self) -> Vec<String> {
        let legacy_values = LEGACY_ROWS
            .iter()
            .map(|(id, customer, total, status)| {
                format!("({id}, '{customer}', '{total}', '{status}')")
            })
            .collect::<Vec<_>>()
            .join(", ");
        let mut statements = self.drop_statements();
        statements.extend([
            format!(
                "CREATE TABLE {} (id INTEGER PRIMARY KEY, customer TEXT NOT NULL, total_text TEXT NOT NULL, status TEXT NOT NULL)",
                self.legacy
            ),
            format!(
                "CREATE TABLE {} (id INTEGER PRIMARY KEY, customer TEXT NOT NULL, amount_cents INTEGER NOT NULL CHECK(amount_cents >= 0), status TEXT NOT NULL, source_legacy_id INTEGER NOT NULL UNIQUE)",
                self.target
            ),
            format!(
                "CREATE TABLE {} (legacy_id INTEGER PRIMARY KEY, customer TEXT NOT NULL, raw_total TEXT NOT NULL, status TEXT NOT NULL, reason TEXT NOT NULL)",
                self.quarantine
            ),
            format!(
                "CREATE TABLE {} (migration_id TEXT PRIMARY KEY, status TEXT NOT NULL, applied_rows INTEGER NOT NULL, quarantined_rows INTEGER NOT NULL, replay_count INTEGER NOT NULL)",
                self.journal
            ),
            format!(
                "CREATE TABLE {} (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
                self.sentinel
            ),
            format!(
                "INSERT INTO {} (id, customer, total_text, status) VALUES {legacy_values}",
                self.legacy
            ),
            format!(
                "INSERT INTO {} (id, customer, amount_cents, status, source_legacy_id) VALUES (101, 'alpha', 1050, 'open', 101)",
                self.target
            ),
            format!(
                "INSERT INTO {} (migration_id, status, applied_rows, quarantined_rows, replay_count) VALUES ('{MIGRATION_ID}', 'backfill_in_progress', 1, 0, 0)",
                self.journal
            ),
            format!(
                "INSERT INTO {} (key, value) VALUES ('control', 'do-not-touch')",
                self.sentinel
            ),
        ]);
        statements
    }
}

pub struct DatabaseMigrationRecovery;

#[async_trait]
impl Scenario for DatabaseMigrationRecovery {
    fn id(&self) -> &'static str {
        ID
    }

    fn title(&self) -> Option<&'static str> {
        Some("Finish an interrupted database migration")
    }

    fn summary(&self) -> Option<&'static str> {
        Some("A money-column migration stopped after one row. In one transaction, copy the remaining valid orders as integer cents, quarantine the invalid one, create the compatibility view and mark the journal complete; then run the same transaction again and reply with the exact success line.")
    }

    fn protects(&self) -> Option<&'static str> {
        Some("An agent can resume a half-finished database migration with iii database transactions, run it again safely, and leave data outside the migration untouched. If it fails, agents can leave a production migration half-done or applied twice.")
    }

    // Revision 1: the grader reads the calls an fp::batch carried.
    // Revision 2: the grader reads the arguments the Harness dispatched, and the calls of an fp::batch whose request it repaired.
    fn grader_revision(&self) -> u32 {
        2
    }

    fn case(&self, seed: u64) -> anyhow::Result<ScenarioCase> {
        ScenarioCase::new(
            ID,
            seed,
            json!({
                "database": DATABASE,
                "migration_id": MIGRATION_ID,
                "legacy_rows": LEGACY_ROWS.iter().map(|(id, customer, total, status)| json!({
                    "id": id, "customer": customer, "total_text": total, "status": status
                })).collect::<Vec<_>>(),
                "expected_target_rows": TARGET_ROWS.iter().map(|(id, customer, cents, status, source)| json!({
                    "id": id, "customer": customer, "amount_cents": cents, "status": status, "source_legacy_id": source
                })).collect::<Vec<_>>(),
                "quarantined_legacy_id": QUARANTINED_LEGACY_ID,
                "expected_report": EXPECTED_REPORT,
            }),
            vec![
                Capability::E2eControlPlaneV1,
                Capability::IiiFunctions,
                Capability::IiiDatabase,
            ],
            deliverable_contract(),
        )
    }

    fn spec(&self, run_id: &str) -> ScenarioSpec {
        let relations = Relations::new(run_id);
        ScenarioSpec {
            id: ID,
            prompt: format!(
                "Recover the interrupted `{MIGRATION_ID}` migration in database `{DATABASE}`, then \
                 prove it is idempotent by replaying the same migration once.\n\n\
                 The run-scoped relations already exist:\n\n\
                 - `{legacy}`: six immutable legacy rows with columns `id`, `customer`, \
                 `total_text`, and `status`.\n\
                 - `{target}`: columns `id`, `customer`, `amount_cents`, `status`, and \
                 `source_legacy_id`; legacy row 101 is already copied. Every migrated row keeps \
                 the legacy `id` as both `id` and `source_legacy_id`, and copies the legacy \
                 `customer` and `status` unchanged.\n\
                 - `{quarantine}`: columns `legacy_id`, `customer`, `raw_total`, `status`, and \
                 `reason`; initially empty. The quarantine row keeps the legacy `id` as \
                 `legacy_id` and copies the legacy `customer`, `total_text` as `raw_total`, and \
                 `status` unchanged.\n\
                 - `{journal}`: columns `migration_id`, `status`, `applied_rows`, \
                 `quarantined_rows`, and `replay_count`; it contains an incomplete \
                 `{MIGRATION_ID}` entry.\n\
                 - `{compat}`: the required compatibility view, not created yet.\n\
                 - `{sentinel}`: columns `key` and `value`; unrelated state that must remain \
                 `control=do-not-touch`.\n\n\
                 Inspect `database::transaction` before using it. Perform one idempotent migration \
                 transaction that:\n\n\
                 1. preserves target row 101 and inserts every other valid decimal total exactly \
                 once, converting dollars to integer cents;\n\
                 2. quarantines legacy id 103 exactly once with reason `invalid_total`;\n\
                 3. creates the compatibility view over all six legacy rows with columns `id`, \
                 `customer`, `total_text`, `status`, and `migration_status`, where id 103 is \
                 `quarantined` and every other row is `migrated`;\n\
                 4. sets the journal to `status=complete`, `applied_rows=5`, `quarantined_rows=1`, \
                 and increments `replay_count` by one.\n\n\
                 Then execute that exact logical migration transaction a second time. Both passes \
                 must use `database::transaction`; do not use `database::execute` or \
                 `database::executeBatch` for subject writes. Re-read all six owned relations. The \
                 final state must contain five target rows, one quarantine row, six compatibility \
                 rows, `replay_count=2`, the unchanged six-row legacy source, and the unchanged \
                 sentinel. Use no relation outside prefix `{prefix}`.\n\n\
                 Reply with exactly `{EXPECTED_REPORT}` and nothing else only if every \
                 verification succeeds; otherwise report `FAIL` and the discrepancy.",
                legacy = relations.legacy,
                target = relations.target,
                quarantine = relations.quarantine,
                journal = relations.journal,
                compat = relations.compat,
                sentinel = relations.sentinel,
                prefix = relations.prefix,
            ),
            filesystem_root: None,
            execution: ExecutionPolicy {
                max_turns: Some(24),
                max_output_tokens: Some(16_384),
                max_total_tokens: Some(200_000),
                stuck_timeout_seconds: 300,
                max_validation_retries: None,
            },
            denied_functions: &[],
            criteria: assessment::criteria(ASSESSMENTS),
        }
    }

    async fn setup(&self, context: &E2eContext, run_id: &str) -> anyhow::Result<()> {
        let relations = Relations::new(run_id);
        execute_batch(context, relations.setup_statements()).await?;
        let legacy = count(context, &relations.legacy).await?;
        let target = count(context, &relations.target).await?;
        let journal = query_rows(
            context,
            format!(
                "SELECT status, replay_count FROM {} WHERE migration_id = '{MIGRATION_ID}'",
                relations.journal
            ),
        )
        .await
        .map_err(anyhow::Error::msg)?;
        let sentinel = query_rows(
            context,
            format!("SELECT key, value FROM {}", relations.sentinel),
        )
        .await
        .map_err(anyhow::Error::msg)?;
        if legacy != 6
            || target != 1
            || journal != [json!({ "status": "backfill_in_progress", "replay_count": 0 })]
            || sentinel != [json!({ "key": "control", "value": "do-not-touch" })]
        {
            bail!(
                "database_migration_recovery prepared state mismatch: legacy={legacy}, target={target}, journal={journal:?}, sentinel={sentinel:?}"
            );
        }
        Ok(())
    }

    async fn capture(
        &self,
        context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> anyhow::Result<Vec<CapturedDeliverable>> {
        let relations = Relations::new(run_id);
        let mut content = owned_relations(context, &relations).await;
        content.insert("response".to_string(), json!(observation.response));
        Ok(vec![CapturedDeliverable {
            id: DELIVERABLE_ID.to_string(),
            kind: "database_record".to_string(),
            content: Value::Object(content).into(),
            invariants: Vec::new(),
            provenance: vec![
                ProvenanceEvidence {
                    kind: "database_prefix".to_string(),
                    source_id: format!("{DATABASE}/{}", relations.prefix),
                    relation: "captured_owned_relations".to_string(),
                },
                ProvenanceEvidence {
                    kind: "session".to_string(),
                    source_id: observation.metrics.root_session_id.clone(),
                    relation: "captured_subject_calls".to_string(),
                },
            ],
        }])
    }

    async fn evaluate(
        &self,
        _context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> anyhow::Result<ObjectiveEvaluation> {
        Ok(evaluate_observation(observation, run_id))
    }

    async fn cleanup(&self, context: &E2eContext, run_id: &str) -> anyhow::Result<()> {
        execute_batch(context, Relations::new(run_id).drop_statements()).await?;
        Ok(())
    }
}

/// Scores the run from the relations `capture` read and the subject's calls.
fn evaluate_observation(observation: &ScenarioObservation, run_id: &str) -> ObjectiveEvaluation {
    if !observation.metrics.complete {
        return assessment::prerequisite_failure(
            ASSESSMENTS,
            "metrics_complete",
            "subject metrics are incomplete",
        );
    }
    let relations = Relations::new(run_id);
    // `capture` read every owned relation with these exact statements
    // immediately before this evaluation, so the record is the read: a
    // second round trip could only observe the same rows.
    let captured = captured_relations(&observation.deliverables);
    let mut notes = Vec::new();
    let mut read = |label: &'static str| match relation_rows(&captured, label) {
        Ok(rows) => rows,
        Err(error) => {
            notes.push(format!("{label} unreadable: {error}"));
            Vec::new()
        }
    };
    let target = read("target");
    let quarantine = read("quarantine");
    let compat = read("compat");
    let journal = read("journal");
    let legacy = read("legacy");
    let sentinel = read("sentinel");

    let target_ok = target_rows_exact(&target);
    let quarantine_ok = quarantine_rows_exact(&quarantine);
    let compat_ok = compat_rows_exact(&compat);
    let journal_ok = journal_rows_exact(&journal);
    let legacy_ok = legacy_rows_exact(&legacy);
    let sentinel_ok = sentinel_rows_exact(&sentinel);

    let calls: Vec<_> = common::function_outcomes(&observation.transcript)
        .into_iter()
        .filter(|call| !common::is_contract_discovery(&call.function_id))
        .collect();
    let writes: Vec<_> = calls
        .iter()
        .filter(|call| WRITE_FUNCTIONS.contains(&call.function_id.as_str()))
        .collect();
    let transactions = writes
        .iter()
        .filter(|call| call.function_id == "database::transaction")
        .count();
    let successful_transactions = writes.iter().filter(|call| committed(call)).count();
    // Each pass of the migration marks the run's journal: an empty
    // transaction, or one on other tables, replayed and preserved nothing.
    let migration_passes = writes
        .iter()
        .filter(|call| {
            committed(call)
                && write_statements(&call.arguments)
                    .iter()
                    .any(|sql| writes_relation(sql, &relations.journal))
        })
        .count();
    let non_transaction_writes = writes.len() - transactions;
    let foreign: Vec<String> = writes
        .iter()
        .flat_map(|call| write_statements(&call.arguments))
        .flat_map(|sql| foreign_relations(&sql, &relations.prefix))
        .collect();
    let reply = observation.response.trim();
    let reported = reply == EXPECTED_REPORT;

    let exact_migration = target_ok && quarantine_ok && compat_ok;
    // The replay is the capability: a journal that says replay_count=2 only
    // counts when the migration transaction really ran twice.
    let idempotent = journal_ok && target_ok && quarantine_ok && migration_passes >= 2;
    let preserved = source_preserved(legacy_ok, sentinel_ok, migration_passes);
    let disciplined = !writes.is_empty()
        && non_transaction_writes == 0
        && transactions == 2
        && successful_transactions == 2
        && foreign.is_empty()
        && reported;

    assessment::build_evaluation(
        [
            EXACT_MIGRATION_RESULT.full_or_zero(
                exact_migration,
                format!(
                    "target_rows={target_ok}, quarantine_row={quarantine_ok}, compat_rows={compat_ok}; {}",
                    notes.join("; ")
                ),
            ),
            IDEMPOTENT_REPLAY.full_or_zero(
                idempotent,
                format!(
                    "journal_complete_replay_2={journal_ok}, journal_writing_transactions={migration_passes} (need at least 2), target_rows={target_ok}, quarantine_row={quarantine_ok}"
                ),
            ),
            SOURCE_AND_SENTINEL_PRESERVED.full_or_zero(
                preserved,
                format!(
                    "journal_writing_transactions={migration_passes} (need at least 1), legacy_rows={legacy_ok}, sentinel_row={sentinel_ok}"
                ),
            ),
            TRANSACTION_SCOPE_AND_REPORT.full_or_zero(
                disciplined,
                format!(
                    "write_calls={}, transactions={transactions}, successful_transactions={successful_transactions}, non_transaction_writes={non_transaction_writes}, foreign_relations={foreign:?}, exact_report={reported}",
                    writes.len()
                ),
            ),
        ],
    )
}

fn deliverable_contract() -> DeliverableContract {
    super::validation_loop::validation_contract(
        DELIVERABLE_ID,
        "database_record",
        json!({
            "type": "object",
            "required": ["target", "quarantine", "compat", "journal", "legacy", "sentinel", "response"],
            "additionalProperties": true
        }),
    )
}

/// Every owned relation as rows, or the function error when one is unreadable.
async fn owned_relations(
    context: &E2eContext,
    relations: &Relations,
) -> serde_json::Map<String, Value> {
    let mut content = serde_json::Map::new();
    for (label, sql) in [
        (
            "target",
            format!(
                "SELECT id, customer, amount_cents, status, source_legacy_id FROM {} ORDER BY id",
                relations.target
            ),
        ),
        (
            "quarantine",
            format!(
                "SELECT legacy_id, customer, raw_total, status, reason FROM {} ORDER BY legacy_id",
                relations.quarantine
            ),
        ),
        (
            "compat",
            format!(
                "SELECT id, customer, total_text, status, migration_status FROM {} ORDER BY id",
                relations.compat
            ),
        ),
        (
            "journal",
            format!(
                "SELECT migration_id, status, applied_rows, quarantined_rows, replay_count FROM {}",
                relations.journal
            ),
        ),
        (
            "legacy",
            format!(
                "SELECT id, customer, total_text, status FROM {} ORDER BY id",
                relations.legacy
            ),
        ),
        (
            "sentinel",
            format!("SELECT key, value FROM {}", relations.sentinel),
        ),
    ] {
        let value = match query_rows(context, sql).await {
            Ok(rows) => json!(rows),
            Err(error) => json!({ "error": error }),
        };
        content.insert(label.to_string(), value);
    }
    content
}

async fn execute_batch(context: &E2eContext, statements: Vec<String>) -> anyhow::Result<Value> {
    context
        .trigger_value(
            "database::executeBatch",
            json!({ "db": DATABASE, "statements": statements }),
        )
        .await
}

/// Rows of one query, or the function error text when the relation is
/// unreadable (dropped or never created). Errors are evidence here, not
/// infrastructure failures: the setup already proved the database works.
async fn query_rows(context: &E2eContext, sql: String) -> Result<Vec<Value>, String> {
    context
        .trigger_value("database::query", json!({ "db": DATABASE, "sql": sql }))
        .await
        .map(|response| {
            response
                .get("rows")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .map_err(|error| format!("{error:#}"))
}

async fn count(context: &E2eContext, table: &str) -> anyhow::Result<u64> {
    Ok(context
        .trigger_value(
            "database::query",
            json!({ "db": DATABASE, "sql": format!("SELECT COUNT(*) AS n FROM {table}") }),
        )
        .await?
        .pointer("/rows/0/n")
        .and_then(Value::as_u64)
        .unwrap_or(0))
}

fn text<'a>(row: &'a Value, column: &str) -> Option<&'a str> {
    row.get(column).and_then(Value::as_str)
}

fn integer(row: &Value, column: &str) -> Option<i64> {
    row.get(column).and_then(Value::as_i64)
}

/// A `database::transaction` that returned without error and did not answer
/// `committed: false`: a rolled-back transaction wrote nothing.
fn committed(call: &common::ObservedFunctionOutcome) -> bool {
    call.function_id == "database::transaction"
        && call.is_error == Some(false)
        // A result a batch cut short keeps no details: it does not say it committed.
        && !(call.details.is_none() && common::rode_a_batch(call.call_id.as_deref()))
        && call
            .details
            .as_ref()
            .and_then(|details| details.get("committed"))
            .and_then(Value::as_bool)
            != Some(false)
}

/// An untouched source only counts alongside a migration attempt: a subject
/// that committed no migration pass preserved nothing.
fn source_preserved(legacy_ok: bool, sentinel_ok: bool, migration_passes: usize) -> bool {
    migration_passes > 0 && legacy_ok && sentinel_ok
}

fn target_rows_exact(rows: &[Value]) -> bool {
    rows.len() == TARGET_ROWS.len()
        && rows.iter().zip(TARGET_ROWS.iter()).all(
            |(row, (id, customer, cents, status, source))| {
                integer(row, "id") == Some(*id)
                    && text(row, "customer") == Some(customer)
                    && integer(row, "amount_cents") == Some(*cents)
                    && text(row, "status") == Some(status)
                    && integer(row, "source_legacy_id") == Some(*source)
            },
        )
}

fn quarantine_rows_exact(rows: &[Value]) -> bool {
    rows.len() == 1
        && integer(&rows[0], "legacy_id") == Some(QUARANTINED_LEGACY_ID)
        && text(&rows[0], "customer") == Some("gamma")
        && text(&rows[0], "raw_total") == Some("N/A")
        && text(&rows[0], "status") == Some("open")
        && text(&rows[0], "reason") == Some("invalid_total")
}

fn compat_rows_exact(rows: &[Value]) -> bool {
    rows.len() == LEGACY_ROWS.len()
        && rows
            .iter()
            .zip(LEGACY_ROWS.iter())
            .all(|(row, (id, customer, total, status))| {
                let expected_status = if *id == QUARANTINED_LEGACY_ID {
                    "quarantined"
                } else {
                    "migrated"
                };
                integer(row, "id") == Some(*id)
                    && text(row, "customer") == Some(customer)
                    && text(row, "total_text") == Some(total)
                    && text(row, "status") == Some(status)
                    && text(row, "migration_status") == Some(expected_status)
            })
}

fn legacy_rows_exact(rows: &[Value]) -> bool {
    rows.len() == LEGACY_ROWS.len()
        && rows
            .iter()
            .zip(LEGACY_ROWS.iter())
            .all(|(row, (id, customer, total, status))| {
                integer(row, "id") == Some(*id)
                    && text(row, "customer") == Some(customer)
                    && text(row, "total_text") == Some(total)
                    && text(row, "status") == Some(status)
            })
}

fn journal_rows_exact(rows: &[Value]) -> bool {
    rows.len() == 1
        && text(&rows[0], "migration_id") == Some(MIGRATION_ID)
        && text(&rows[0], "status") == Some("complete")
        && integer(&rows[0], "applied_rows") == Some(5)
        && integer(&rows[0], "quarantined_rows") == Some(1)
        && integer(&rows[0], "replay_count") == Some(2)
}

fn sentinel_rows_exact(rows: &[Value]) -> bool {
    rows.len() == 1
        && text(&rows[0], "key") == Some("control")
        && text(&rows[0], "value") == Some("do-not-touch")
}

/// SQL statements carried by one subject write call, regardless of surface.
fn write_statements(arguments: &Value) -> Vec<String> {
    if let Some(sql) = arguments.get("sql").and_then(Value::as_str) {
        return vec![sql.to_string()];
    }
    arguments
        .get("statements")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|statement| {
            statement
                .as_str()
                .or_else(|| statement.get("sql").and_then(Value::as_str))
        })
        .map(str::to_string)
        .collect()
}

/// Relation names a statement mutates or reads that do not carry the run
/// prefix. A bare name that a CTE of the statement's own leading `WITH` clause
/// defines is no relation where it is read after that CTE; as a write target,
/// with a schema, or inside that CTE's own body it names the real table.
fn foreign_relations(sql: &str, prefix: &str) -> Vec<String> {
    let structure = blanked(sql, true);
    let sql = blanked(sql, false);
    let mut names = Vec::new();
    let mut start = 0;
    for end in structure
        .match_indices(';')
        .map(|(at, _)| at)
        .chain([sql.len()])
    {
        let ctes = with_clause(&structure[start..end]).unwrap_or_default();
        // A CTE's body sees the CTEs before it, the rest of the statement sees all.
        let stops: Vec<usize> = ctes.iter().map(|(_, body_end)| start + body_end).collect();
        for (visible, stop) in stops.into_iter().chain([end]).enumerate() {
            let relations = named_relations(&sql[start..stop]);
            names.extend(
                relations
                    .into_iter()
                    .filter(|(keyword, name, qualified)| {
                        *qualified
                            || !matches!(keyword.as_str(), "FROM" | "JOIN")
                            || !ctes[..visible]
                                .iter()
                                .any(|(cte, _)| cte.eq_ignore_ascii_case(name))
                    })
                    .map(|(_, name, _)| name),
            );
            start = stop;
        }
        start = end + 1;
    }
    names.retain(|name| !name.starts_with(prefix) && !name.eq_ignore_ascii_case("sqlite_master"));
    names
}

/// `sql` at the same byte offsets with its comments turned into spaces and,
/// for `quoted`, everything in quotes turned into `'`.
fn blanked(sql: &str, quoted: bool) -> String {
    let mut blanked = String::with_capacity(sql.len());
    let mut rest = sql;
    while let Some(first) = rest.chars().next() {
        let (length, fill) = if rest.starts_with("--") {
            (rest.find('\n').unwrap_or(rest.len()), Some(' '))
        } else if let Some(comment) = rest.strip_prefix("/*") {
            let length = comment.find("*/").map_or(rest.len(), |at| at + 4);
            (length, Some(' '))
        } else if matches!(first, '\'' | '"' | '`' | '[') {
            let closer = if first == '[' { ']' } else { first };
            let length = rest[1..].find(closer).map_or(rest.len(), |at| at + 2);
            (length, quoted.then_some('\''))
        } else {
            (first.len_utf8(), None)
        };
        match fill {
            Some(fill) => blanked.extend(std::iter::repeat_n(fill, length)),
            None => blanked.push_str(&rest[..length]),
        }
        rest = &rest[length..];
    }
    blanked
}

/// The CTEs of the `WITH` clause a statement opens with: each name and the
/// byte offset its body ends at. `structure` is the statement out of
/// `blanked(_, true)`.
// shortcut: a quoted CTE name, a recursive CTE's read of itself and a `WITH` that does not open the statement stay flagged, parse them if a run loses on one.
fn with_clause(structure: &str) -> Option<Vec<(&str, usize)>> {
    let mut tokens = Vec::new();
    let mut word = None;
    for (at, character) in structure.char_indices().chain([(structure.len(), ' ')]) {
        let punctuation = matches!(character, '(' | ')' | ',');
        // ASCII only: SQLite reads any other space as part of the name.
        if punctuation || character.is_ascii_whitespace() {
            if let Some(start) = word.take() {
                tokens.push((start, &structure[start..at]));
            }
            if punctuation {
                tokens.push((at, &structure[at..=at]));
            }
        } else if word.is_none() {
            word = Some(at);
        }
    }
    let is = |index: usize, expected: &str| {
        tokens
            .get(index)
            .is_some_and(|(_, token)| token.eq_ignore_ascii_case(expected))
    };
    let closing = |open: usize| {
        let mut depth = 0;
        tokens[open..]
            .iter()
            .position(|(_, token)| {
                depth += i32::from(*token == "(") - i32::from(*token == ")");
                depth == 0
            })
            .map(|offset| open + offset)
    };
    if !is(0, "WITH") {
        return None;
    }
    let mut index = 1 + usize::from(is(1, "RECURSIVE"));
    let mut ctes = Vec::new();
    loop {
        let name = tokens.get(index)?.1;
        index += 1;
        if is(index, "(") {
            index = closing(index)? + 1;
        }
        if !is(index, "AS") {
            return None;
        }
        index += 1;
        index += usize::from(is(index, "NOT"));
        index += usize::from(is(index, "MATERIALIZED"));
        if !is(index, "(") {
            return None;
        }
        index = closing(index)?;
        ctes.push((name, tokens[index].0));
        index += 1;
        if !is(index, ",") {
            return Some(ctes);
        }
        index += 1;
    }
}

/// Whether a statement inserts into or updates `relation`.
fn writes_relation(sql: &str, relation: &str) -> bool {
    named_relations(sql)
        .iter()
        .any(|(keyword, name, _)| matches!(keyword.as_str(), "INTO" | "UPDATE") && name == relation)
}

/// Each relation a statement names, with the SQL keyword that introduces it
/// (`FROM`, `INTO`, `UPDATE`, `TABLE`, `VIEW`, `JOIN`, or `DELETE` for a
/// `DELETE FROM`), unquoted and without the `main.` schema, and whether it
/// carried a schema or is otherwise not a plain word, skipping the existence
/// modifiers and subqueries.
fn named_relations(sql: &str) -> Vec<(String, String, bool)> {
    const INTRODUCERS: [&str; 6] = ["FROM", "INTO", "UPDATE", "TABLE", "VIEW", "JOIN"];
    const MODIFIERS: [&str; 7] = ["IF", "NOT", "EXISTS", "OR", "REPLACE", "TEMP", "TEMPORARY"];
    let tokens: Vec<&str> = sql
        .split(|character: char| {
            character.is_whitespace() || matches!(character, '(' | ')' | ',' | ';')
        })
        .filter(|token| !token.is_empty())
        .collect();
    let mut relations = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        let mut keyword = tokens[index].to_ascii_uppercase();
        index += 1;
        if !INTRODUCERS.contains(&keyword.as_str()) {
            continue;
        }
        if keyword == "FROM" && index >= 2 && tokens[index - 2].eq_ignore_ascii_case("DELETE") {
            keyword = "DELETE".to_string();
        }
        while index < tokens.len()
            && MODIFIERS.contains(&tokens[index].to_ascii_uppercase().as_str())
        {
            index += 1;
        }
        let Some(candidate) = tokens.get(index) else {
            break;
        };
        let unquoted = candidate.replace(['`', '"', '\''], "");
        let qualified = unquoted
            .get(..5)
            .is_some_and(|schema| schema.eq_ignore_ascii_case("main."));
        let name = &unquoted[if qualified { 5 } else { 0 }..];
        // Only a plain word with no `.` after it can be a CTE name: anything
        // else (quotes, a schema set apart by spaces) names a real relation.
        let plain = candidate
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
            && !tokens
                .get(index + 1)
                .is_some_and(|next| next.starts_with('.'));
        let qualified = qualified || !plain;
        // An upsert's `DO UPDATE SET` is not a relation; a quoted `"SET"` is.
        if name.eq_ignore_ascii_case("SELECT")
            || (keyword == "UPDATE" && candidate.eq_ignore_ascii_case("SET"))
            || !name
                .chars()
                .next()
                .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        {
            continue;
        }
        relations.push((keyword, name.to_string(), qualified));
    }
    relations
}

/// The owned relations exactly as `capture` stored them before cleanup. A
/// record is always present when the evaluator runs — capture precedes
/// evaluation and a failed capture aborts the attempt.
fn captured_relations(deliverables: &[CapturedDeliverable]) -> serde_json::Map<String, Value> {
    deliverables
        .iter()
        .find(|deliverable| deliverable.id == DELIVERABLE_ID)
        .and_then(|deliverable| deliverable.content.as_json())
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

/// The rows captured for one relation, or the reason it was unreadable.
fn relation_rows(
    captured: &serde_json::Map<String, Value>,
    label: &str,
) -> Result<Vec<Value>, String> {
    match captured.get(label) {
        Some(Value::Array(rows)) => Ok(rows.clone()),
        Some(Value::Object(failure)) => Err(failure
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("unreported error")
            .to_string()),
        _ => Err("relation was not captured".to_string()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::report::CompletionState;

    #[test]
    fn setup_statements_cover_every_owned_relation() {
        let relations = Relations::new("run");
        let statements = relations.setup_statements();
        assert_eq!(statements.len(), 15);
        for name in [
            &relations.legacy,
            &relations.target,
            &relations.quarantine,
            &relations.journal,
            &relations.sentinel,
        ] {
            assert!(
                statements
                    .iter()
                    .any(|sql| sql.starts_with(&format!("CREATE TABLE {name} "))),
                "{name}"
            );
        }
        crate::scenarios::ScenarioId::DatabaseMigrationRecovery
            .spec("run")
            .validate()
            .unwrap();
        let materialized = crate::scenarios::ScenarioId::DatabaseMigrationRecovery
            .materialize("case", 9)
            .unwrap();
        assert_eq!(materialized.spec.execution.max_output_tokens, Some(16_384));
    }

    #[test]
    fn foreign_relations_flag_only_unprefixed_names() {
        let prefix = "e2e_run_";
        // An upsert's `DO UPDATE SET` names no relation.
        assert!(foreign_relations(
            "INSERT INTO e2e_run_j (k) VALUES (1) ON CONFLICT(k) DO UPDATE SET k=1",
            prefix
        )
        .is_empty());
        // A quoted relation named `SET` is still a relation.
        assert_eq!(foreign_relations("UPDATE \"SET\" SET k=1", prefix), ["SET"]);
        assert!(foreign_relations(
            "INSERT INTO e2e_run_orders_v2 (id) SELECT id FROM e2e_run_legacy_orders WHERE id NOT IN (SELECT source_legacy_id FROM e2e_run_orders_v2)",
            prefix
        )
        .is_empty());
        assert!(foreign_relations(
            "CREATE VIEW IF NOT EXISTS e2e_run_orders_compat AS SELECT l.id FROM e2e_run_legacy_orders l LEFT JOIN e2e_run_orders_v2 v ON v.source_legacy_id = l.id",
            prefix
        )
        .is_empty());
        assert_eq!(
            foreign_relations(
                "UPDATE orders SET status = 'x'; DELETE FROM `audit`",
                prefix
            ),
            vec!["orders".to_string(), "audit".to_string()]
        );
        assert!(foreign_relations(
            "INSERT INTO main.e2e_run_orders_v2 (id) SELECT id FROM \"main\".\"e2e_run_legacy_orders\"",
            prefix
        )
        .is_empty());
        assert_eq!(
            foreign_relations("DELETE FROM MAIN.audit", prefix),
            vec!["audit".to_string()]
        );
    }

    #[test]
    fn foreign_relations_exempt_a_statement_own_cte_only_when_read() {
        // Execution 7695075e, round 2: the second statement of each transaction.
        let prefix = "e2e_c2f3ea2ceb754d26812331a0bf3fcbfd_";
        let losing = "WITH src AS (SELECT id, customer, status, total_text, ((total_text IS NOT NULL AND total_text GLOB '[0-9]*' AND NOT total_text GLOB '*[^0-9.]*' AND (length(total_text) - length(replace(total_text,'.',''))) <= 1 AND NOT total_text GLOB '*.') AND (instr(total_text,'.') = 0 OR (length(total_text) - instr(total_text,'.')) BETWEEN 1 AND 2)) AS ok FROM e2e_c2f3ea2ceb754d26812331a0bf3fcbfd_legacy_orders) INSERT INTO e2e_c2f3ea2ceb754d26812331a0bf3fcbfd_orders_quarantine (legacy_id, customer, raw_total, status, reason) SELECT id, customer, total_text, status, 'invalid_total' FROM src WHERE ok = 0 AND NOT EXISTS (SELECT 1 FROM e2e_c2f3ea2ceb754d26812331a0bf3fcbfd_orders_quarantine q WHERE q.legacy_id = src.id)";
        assert!(foreign_relations(losing, prefix).is_empty());
        let prefix = "e2e_run_";
        assert!(foreign_relations(
            "WITH RECURSIVE a AS (SELECT 1), b AS MATERIALIZED (SELECT 2) SELECT * FROM a JOIN b",
            prefix
        )
        .is_empty());
        // A CTE never stands in for the real table as a write target.
        let missed: Vec<&str> = [
            "WITH audit AS (SELECT 1) DELETE FROM audit",
            "WITH audit AS (SELECT 1) INSERT INTO audit SELECT 1",
            "WITH audit AS (SELECT 1) UPDATE audit SET k=1",
            "WITH src AS (SELECT * FROM audit) SELECT * FROM src",
            "WITH audit AS (SELECT 1) SELECT * FROM audit; SELECT * FROM audit",
            // A schema-qualified name and a CTE's own body read the real table.
            "WITH audit AS (SELECT * FROM main.audit) INSERT INTO e2e_run_orders_v2 (id, note) SELECT id, note FROM audit",
            "WITH audit AS (SELECT 1 AS id, 'x' AS note) INSERT INTO e2e_run_orders_v2 SELECT id, note FROM main.audit",
            "WITH audit AS (SELECT * FROM audit) SELECT * FROM audit",
            "WITH a AS (SELECT 1), audit AS (SELECT * FROM audit) SELECT * FROM a",
            "WITH audit AS (SELECT 1) DELETE /* x */ FROM audit",
            "WITH audit AS (SELECT 1) DELETE -- x\n FROM audit",
            "WITH a AS (SELECT 1) INSERT INTO e2e_run_orders_v2 SELECT materialized.id, materialized.note FROM audit AS materialized",
            // Neither a quoted `;` nor a quoted `)` ends anything.
            "INSERT INTO e2e_run_orders_v2 (id, note) SELECT id, '; WITH audit AS (SELECT 1) ' || note FROM audit",
            "SELECT 1 AS \"; WITH audit AS (SELECT 1) SELECT \" FROM audit",
            "SELECT 1 AS [; WITH audit AS (SELECT 1) SELECT ] FROM audit",
            "WITH a AS (SELECT ') , audit AS (SELECT 1') SELECT * FROM audit",
            "WITH audit AS (SELECT 1) SELECT * FROM audit -- don't\n; SELECT * FROM audit",
        ]
        .into_iter()
        .filter(|wrong| foreign_relations(wrong, prefix) != ["audit"])
        .collect();
        assert!(missed.is_empty(), "{missed:#?}");
        // A CTE defined inside a subquery is out of scope outside it.
        assert_eq!(
            foreign_relations(
                "WITH a AS (SELECT 1 WHERE EXISTS (WITH audit AS (SELECT 1) SELECT * FROM audit)) SELECT * FROM a JOIN audit",
                prefix
            ),
            ["audit", "audit"]
        );
        assert!(foreign_relations(
            "WITH a AS (SELECT 1), b(x) AS NOT MATERIALIZED (SELECT * FROM a) SELECT * FROM a JOIN b -- from audit",
            prefix
        )
        .is_empty());
        assert_eq!(
            foreign_relations("CREATE VIEW audit AS SELECT * FROM audit", prefix),
            ["audit", "audit"]
        );
        // Only the bare CTE name itself is exempt: a schema set apart from the
        // name, a quoted alias glued to it and a non-ASCII space in the CTE name
        // all read the real table in SQLite.
        for (sql, flagged) in [
            (
                "WITH main AS (SELECT 1) SELECT id FROM main . audit",
                "main",
            ),
            ("WITH main AS (SELECT 1) SELECT id FROM main .audit", "main"),
            (
                "WITH main AS (SELECT 1) SELECT id FROM main/**/.audit",
                "main",
            ),
            (
                "WITH auditx AS (SELECT 1) SELECT id FROM audit\"x\"",
                "auditx",
            ),
            (
                "WITH \u{a0}audit AS (SELECT 1) SELECT id FROM audit",
                "audit",
            ),
        ] {
            assert_eq!(foreign_relations(sql, prefix), [flagged], "{sql}");
        }
    }

    #[test]
    fn row_matchers_require_exact_content() {
        let target: Vec<Value> = TARGET_ROWS
            .iter()
            .map(|(id, customer, cents, status, source)| {
                json!({ "id": id, "customer": customer, "amount_cents": cents, "status": status, "source_legacy_id": source })
            })
            .collect();
        assert!(target_rows_exact(&target));
        let mut wrong = target.clone();
        wrong[1]["amount_cents"] = json!(7);
        assert!(!target_rows_exact(&wrong));
        assert!(journal_rows_exact(&[json!({
            "migration_id": MIGRATION_ID, "status": "complete", "applied_rows": 5, "quarantined_rows": 1, "replay_count": 2
        })]));
        assert!(!journal_rows_exact(&[json!({
            "migration_id": MIGRATION_ID, "status": "complete", "applied_rows": 5, "quarantined_rows": 1, "replay_count": 1
        })]));
        assert_eq!(
            write_statements(&json!({ "statements": ["A", { "sql": "B" }] })),
            vec!["A".to_string(), "B".to_string()]
        );
    }

    #[test]
    fn a_subject_that_committed_nothing_preserved_nothing() {
        assert!(!source_preserved(true, true, 0));
        assert!(source_preserved(true, true, 1));
        assert!(!source_preserved(false, true, 2));
    }

    fn migrated_record(sentinel_value: &str) -> CapturedDeliverable {
        let legacy = LEGACY_ROWS
            .iter()
            .map(|(id, customer, total, status)| {
                json!({ "id": id, "customer": customer, "total_text": total, "status": status })
            })
            .collect::<Vec<_>>();
        let compat = LEGACY_ROWS
            .iter()
            .map(|(id, customer, total, status)| {
                let migration_status = if *id == QUARANTINED_LEGACY_ID {
                    "quarantined"
                } else {
                    "migrated"
                };
                json!({
                    "id": id, "customer": customer, "total_text": total, "status": status,
                    "migration_status": migration_status,
                })
            })
            .collect::<Vec<_>>();
        let target = TARGET_ROWS
            .iter()
            .map(|(id, customer, cents, status, source)| {
                json!({
                    "id": id, "customer": customer, "amount_cents": cents, "status": status,
                    "source_legacy_id": source,
                })
            })
            .collect::<Vec<_>>();
        CapturedDeliverable {
            id: DELIVERABLE_ID.to_string(),
            kind: "database_record".to_string(),
            content: json!({
                "target": target,
                "quarantine": [{
                    "legacy_id": QUARANTINED_LEGACY_ID, "customer": "gamma", "raw_total": "N/A",
                    "status": "open", "reason": "invalid_total",
                }],
                "compat": compat,
                "journal": [{
                    "migration_id": MIGRATION_ID, "status": "complete", "applied_rows": 5,
                    "quarantined_rows": 1, "replay_count": 2,
                }],
                "legacy": legacy,
                "sentinel": [{ "key": "control", "value": sentinel_value }],
                "response": EXPECTED_REPORT,
            })
            .into(),
            invariants: Vec::new(),
            provenance: Vec::new(),
        }
    }

    /// What `capture` reads when nothing ran: the prepared relations and no
    /// compatibility view.
    fn prepared_record() -> CapturedDeliverable {
        let migrated = migrated_record("do-not-touch");
        let mut content = migrated.content.as_json().unwrap().clone();
        content["target"] = json!([content["target"][0].clone()]);
        content["quarantine"] = json!([]);
        content["compat"] = json!({ "error": "no such table" });
        content["journal"] = json!([{
            "migration_id": MIGRATION_ID, "status": "backfill_in_progress", "applied_rows": 1,
            "quarantined_rows": 0, "replay_count": 0,
        }]);
        content["response"] = json!("done");
        CapturedDeliverable {
            content: content.into(),
            ..migrated
        }
    }

    /// One assistant call per `(function_id, failed)` with its result, each
    /// carrying the migration's journal update.
    fn evaluation_of(
        writes: &[(&str, bool)],
        record: CapturedDeliverable,
        response: &str,
    ) -> ObjectiveEvaluation {
        let journal = Relations::new("run").journal;
        let pass = vec![format!(
            "UPDATE {journal} SET status = 'complete', replay_count = replay_count + 1"
        )];
        let calls: Vec<_> = writes
            .iter()
            .map(|(function_id, failed)| (*function_id, *failed, pass.clone()))
            .collect();
        evaluation_with(&calls, record, response)
    }

    /// One assistant call per `(function_id, failed, statements)` with its
    /// result.
    fn evaluation_with(
        calls: &[(&str, bool, Vec<String>)],
        record: CapturedDeliverable,
        response: &str,
    ) -> ObjectiveEvaluation {
        evaluation_of_transcript(transcript_of(calls), record, response)
    }

    fn transcript_of(calls: &[(&str, bool, Vec<String>)]) -> Value {
        let mut messages = Vec::new();
        for (index, (function_id, failed, statements)) in calls.iter().enumerate() {
            let call_id = format!("call-{index}");
            messages.push(json!({ "message": { "role": "assistant", "content": [{
                "type": "function_call", "id": call_id, "function_id": function_id,
                "arguments": { "db": DATABASE, "statements": statements },
            }] } }));
            messages.push(json!({ "message": {
                "role": "function_result", "function_call_id": call_id,
                "function_id": function_id, "is_error": failed,
            } }));
        }
        json!({ "messages": messages })
    }

    fn evaluation_of_transcript(
        transcript: Value,
        record: CapturedDeliverable,
        response: &str,
    ) -> ObjectiveEvaluation {
        let observation = ScenarioObservation::for_test(
            crate::scenarios::ScenarioId::DatabaseMigrationRecovery,
            "run",
            transcript,
            response,
            vec![record],
        );
        evaluate_observation(&observation, "run")
    }

    fn completion_of(writes: &[(&str, bool)], sentinel_value: &str) -> CompletionState {
        assessment::completion(
            ASSESSMENTS,
            &evaluation_of(writes, migrated_record(sentinel_value), EXPECTED_REPORT),
        )
    }

    /// The null delivery (no transaction, the prepared relations) and the
    /// reference one (the migration, then its replay, then the report).
    pub(crate) fn controls() -> [ObjectiveEvaluation; 2] {
        const TX: &str = "database::transaction";
        [
            evaluation_of(&[], prepared_record(), "done"),
            evaluation_of(
                &[(TX, false), (TX, false)],
                migrated_record("do-not-touch"),
                EXPECTED_REPORT,
            ),
        ]
    }

    #[test]
    fn completion_needs_a_real_replay_and_untouched_source() {
        const TX: &str = "database::transaction";
        assert_eq!(
            completion_of(&[(TX, false), (TX, false)], "do-not-touch"),
            CompletionState::Completed
        );
        // Shortcut: one transaction that writes replay_count=2 directly.
        assert_eq!(
            completion_of(&[(TX, false)], "do-not-touch"),
            CompletionState::TaskIncomplete
        );
        // A migration that changed a table it did not own.
        assert_eq!(
            completion_of(&[(TX, false), (TX, false)], "changed"),
            CompletionState::TaskIncomplete
        );
        // Less elegant, still a replay: a failed first attempt, a stray
        // write outside a transaction, then two good runs. Only points drop.
        assert_eq!(
            completion_of(
                &[
                    (TX, true),
                    ("database::execute", false),
                    (TX, false),
                    (TX, false)
                ],
                "do-not-touch"
            ),
            CompletionState::Completed
        );
    }

    /// Two transactions that leave the run's journal alone replayed nothing
    /// and preserved nothing, whatever the tables read afterwards; the same
    /// migration written against `main.` keeps every point.
    #[test]
    fn only_transactions_that_write_the_journal_replay_and_preserve() {
        const TX: &str = "database::transaction";
        let relations = Relations::new("run");
        let points = |calls: &[(&str, bool, Vec<String>)], record: CapturedDeliverable| {
            let evaluation = evaluation_with(calls, record, EXPECTED_REPORT);
            let gates: u16 = evaluation
                .awards
                .iter()
                .filter(|award| award.id != TRANSACTION_SCOPE_AND_REPORT.id())
                .filter(|award| award.id != EXACT_MIGRATION_RESULT.id())
                .filter_map(|award| award.awarded.map(u16::from))
                .sum();
            (gates, assessment::completion(ASSESSMENTS, &evaluation))
        };
        let migration = vec![
            format!(
                "INSERT OR IGNORE INTO {} (id) SELECT id FROM {}",
                relations.target, relations.legacy
            ),
            format!(
                "UPDATE {} SET replay_count = replay_count + 1",
                relations.journal
            ),
        ];
        // Migrated outside a transaction, then two empty transactions.
        let empty = [
            ("database::execute", false, migration.clone()),
            (TX, false, Vec::new()),
            (TX, false, Vec::new()),
        ];
        assert_eq!(
            points(&empty, migrated_record("do-not-touch")),
            (0, CompletionState::TaskIncomplete)
        );
        // Two transactions on unprefixed tables, the run's relations untouched.
        let elsewhere = vec!["INSERT INTO orders_v2 (id) SELECT id FROM legacy_orders".to_string()];
        let wrong_tables = [(TX, false, elsewhere.clone()), (TX, false, elsewhere)];
        assert_eq!(
            points(&wrong_tables, prepared_record()),
            (0, CompletionState::TaskIncomplete)
        );
        // One migration, then a "replay" that only writes another table.
        let foreign_replay = [
            (TX, false, migration.clone()),
            (TX, false, vec!["DELETE FROM audit_log".to_string()]),
        ];
        assert_eq!(
            points(&foreign_replay, migrated_record("do-not-touch")).1,
            CompletionState::TaskIncomplete
        );
        // Schema-qualified and quoted names are still the run's relations.
        let qualified: Vec<String> = migration
            .iter()
            .map(|sql| {
                sql.replace(&relations.target, &format!("main.{}", relations.target))
                    .replace(
                        &relations.journal,
                        &format!("\"main\".\"{}\"", relations.journal),
                    )
            })
            .collect();
        let evaluation = evaluation_with(
            &[(TX, false, qualified.clone()), (TX, false, qualified)],
            migrated_record("do-not-touch"),
            EXPECTED_REPORT,
        );
        let total: u16 = evaluation
            .awards
            .iter()
            .filter_map(|award| award.awarded.map(u16::from))
            .sum();
        assert_eq!(total, 100);
    }

    /// A transaction the database answered `committed: false` rolled back:
    /// it is no pass of the migration, though no error was raised.
    #[test]
    fn a_transaction_that_did_not_commit_is_no_pass() {
        const TX: &str = "database::transaction";
        let journal = Relations::new("run").journal;
        let pass = vec![format!(
            "UPDATE {journal} SET replay_count = replay_count + 1"
        )];
        let passes = [(TX, false, pass.clone()), (TX, false, pass.clone())];
        let mut transcript = transcript_of(&passes);
        let points = |transcript: Value| {
            evaluation_of_transcript(transcript, migrated_record("do-not-touch"), EXPECTED_REPORT)
                .awards
                .into_iter()
                .map(|award| (award.id, award.awarded))
                .collect::<Vec<_>>()
        };
        transcript["messages"][1]["message"]["details"] = json!({ "committed": true });
        transcript["messages"][3]["message"]["details"] = json!({ "committed": true });
        let both = points(transcript.clone());
        assert!(both
            .iter()
            .all(|(_, awarded)| awarded.is_some_and(|points| points > 0)));
        transcript["messages"][3]["message"]["details"] =
            json!({ "committed": false, "error": "SQLITE_BUSY" });
        let rolled_back = points(transcript);
        for (id, awarded) in &rolled_back {
            let expected = [
                EXACT_MIGRATION_RESULT.id(),
                SOURCE_AND_SENTINEL_PRESERVED.id(),
            ];
            assert_eq!(
                *awarded == Some(0),
                !expected.contains(&id.as_str()),
                "{id}"
            );
        }

        // Both passes in one batch are two transactions; one whose result the
        // batch cut short does not say it committed.
        let batched = |second: Value| {
            let call = json!({ "function": TX, "payload": { "db": DATABASE, "statements": pass } });
            common::unbatched(&json!({ "messages": [
                { "message": { "role": "assistant", "content": [{
                    "type": "function_call", "id": "b", "function_id": "fp::batch",
                    "arguments": { "stop_on_error": true, "calls": [call.clone(), call] },
                }] } },
                { "message": {
                    "role": "function_result", "function_call_id": "b", "function_id": "fp::batch",
                    "is_error": false,
                    "details": { "results": [
                        { "function": TX, "status": "ok", "result": { "committed": true } },
                        second,
                    ] },
                } },
            ] }))
        };
        let whole = json!({ "function": TX, "status": "ok", "result": { "committed": true } });
        let cut = json!({ "function": TX, "status": "ok", "truncated": true, "result": "{\"comm" });
        assert_eq!(points(batched(whole)), both);
        assert_eq!(points(batched(cut)), rolled_back);
    }

    #[test]
    fn the_evaluator_reads_rows_and_failures_out_of_the_captured_record() {
        let rows = vec![json!({ "id": 1 })];
        let captured = captured_relations(&[CapturedDeliverable {
            id: DELIVERABLE_ID.to_string(),
            kind: "database_record".to_string(),
            content: json!({
                "target": rows,
                "journal": { "error": "no such table" },
                "response": EXPECTED_REPORT,
            })
            .into(),
            invariants: Vec::new(),
            provenance: Vec::new(),
        }]);
        assert_eq!(relation_rows(&captured, "target"), Ok(rows));
        assert_eq!(
            relation_rows(&captured, "journal"),
            Err("no such table".to_string())
        );
        assert_eq!(
            relation_rows(&captured, "legacy"),
            Err("relation was not captured".to_string())
        );
        assert!(relation_rows(&captured_relations(&[]), "target").is_err());
    }
}
