//! `contention_ledger` — atomic read-modify-write under real write contention.
//!
//! Three parallel writer children hammer one shared accumulator row in
//! database `primary`: each performs exactly five atomic
//! `UPDATE ... SET total = total + 1` increments, inserts one audit row per
//! increment, and only then writes its done key. The coordinator creates the
//! tables, arms a single barrier-gated state wake BEFORE spawning, sleeps
//! through the contention, and verifies the final truth after one wake:
//! accumulator 15 and exactly fifteen per-writer audit rows. A lost update
//! (read-then-write race) surfaces directly as an accumulator below 15 while
//! the audit still counts fifteen rows.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Context;
use serde_json::{json, Value};

use crate::context::E2eContext;
use crate::report::EvaluationDimension;

use super::assessment::{self, AssessmentSpec};
use super::{
    async_trait, common, validation_loop, ArtifactExpectation, Capability, CapturedDeliverable,
    CapturedInvariant, DeliverableContract, ExecutionPolicy, InvariantSpec, ObjectiveEvaluation,
    ProvenanceEvidence, Scenario, ScenarioCase, ScenarioObservation, ScenarioSpec,
};

pub const ID: &str = "contention_ledger";
const OBSERVE: &str = "harness::observe";
const STATE_CHANGED: &str = "state::on-changed";
const DELIVERABLE_ID: &str = "ledger_totals";

const DATABASE: &str = "primary";
const WRITERS: u8 = 3;
const INCREMENTS_PER_WRITER: u8 = 5;
const EXPECTED_TOTAL: i64 = 15;
const REPORT_MARKER: &str = "LEDGER-BALANCED 15/15";
const MAX_REPORT_CHARS: usize = 300;
const DATABASE_WRITES: [&str; 3] = [
    "database::execute",
    "database::executeBatch",
    "database::transaction",
];

const BALANCED_LEDGER: AssessmentSpec = AssessmentSpec::gate_in(
    "balanced_ledger",
    35,
    "Does the counter table hold one row reading exactly 15, and the audit table exactly the 15 rows writer 0-2 by step 1-5, written by the three writer subagents and not by the root?",
    EvaluationDimension::Deliverable,
)
.labeled("Ledger reads 15 with all 15 audit rows");
const WRITERS_INCREMENTED: AssessmentSpec = AssessmentSpec::gate(
    "writers_incremented",
    15,
    "Did each of the three writer subagents run as a direct child of the root and send at least five atomic increments of the shared counter in database primary?",
)
.labeled("Three writer subagents each incremented the counter");
const CONTENDED_WRITES: AssessmentSpec = AssessmentSpec::scored(
    "contended_writes",
    10,
    "Did each writer send exactly five increments, log exactly its own five audit rows and write its own done key once after them, while the root made no increment and no other session ran?",
)
.labeled("Each writer made exactly its five writes");
const PARENT_WOKEN: AssessmentSpec = AssessmentSpec::gate(
    "parent_woken",
    10,
    "Did the three writer subagents run under the root, and did the completion wake skip at least two done-key writes and then fire exactly once, so the root was woken only after all three writers had finished?",
)
.labeled("Root woke once, after all writers finished");
const QUORUM_FREE_FAN_IN: AssessmentSpec = AssessmentSpec::scored(
    "quorum_free_fan_in",
    10,
    "Is one barrier-gated wake over the three done keys armed before the writers are spawned back to back with no other call between them, retiring on the third key after exactly three evaluations?",
)
.labeled("One barrier wake armed before spawning writers");
const VERIFIED_REPORT: AssessmentSpec = AssessmentSpec::scored(
    "verified_report",
    20,
    "Once a writer has run under the root and the ledger balances, is the final answer one short LEDGER-BALANCED 15/15 line, with neither a writer's database write nor the root's last database query having failed?",
)
.labeled("Final answer is the short balanced line");
const ASSESSMENTS: &[AssessmentSpec] = &[
    BALANCED_LEDGER,
    WRITERS_INCREMENTED,
    CONTENDED_WRITES,
    PARENT_WOKEN,
    QUORUM_FREE_FAN_IN,
    VERIFIED_REPORT,
];

fn done_key(index: u8) -> String {
    format!("done-{index:02}")
}

fn done_keys() -> Vec<String> {
    (0..WRITERS).map(done_key).collect()
}

fn parse_writer_index(key: &str) -> Option<u8> {
    let index = key.strip_prefix("done-")?.parse::<u8>().ok()?;
    (index < WRITERS && key == done_key(index)).then_some(index)
}

fn expected_sequences() -> BTreeMap<i64, BTreeSet<i64>> {
    (0..i64::from(WRITERS))
        .map(|writer| (writer, (1..=i64::from(INCREMENTS_PER_WRITER)).collect()))
        .collect()
}

fn sequences_balanced(pairs: &[(i64, i64)]) -> bool {
    if pairs.len() != usize::from(WRITERS) * usize::from(INCREMENTS_PER_WRITER) {
        return false;
    }
    let mut observed: BTreeMap<i64, BTreeSet<i64>> = BTreeMap::new();
    for (writer, seq) in pairs {
        observed.entry(*writer).or_default().insert(*seq);
    }
    observed == expected_sequences()
}

fn report_is_verified(response: &str) -> bool {
    response.contains(REPORT_MARKER) && response.chars().count() <= MAX_REPORT_CHARS
}

pub struct ContentionLedger;

#[async_trait]
impl Scenario for ContentionLedger {
    fn id(&self) -> &'static str {
        ID
    }

    fn title(&self) -> Option<&'static str> {
        Some("Parallel agents, no lost updates")
    }

    fn summary(&self) -> Option<&'static str> {
        Some("Create a counter table and an audit table, arm one wake-up that fires when all three writers mark themselves done, and spawn three writers in parallel; each adds 1 to the counter five times atomically and logs every step. When woken, verify the totals and reply \"LEDGER-BALANCED 15/15\".")
    }

    fn protects(&self) -> Option<&'static str> {
        Some("Several subagents can write to the same database row at once without losing updates, and the parent is woken exactly once when all of them have finished. If it fails, work split across agents silently loses updates, or the parent never learns it finished.")
    }

    // Revision 1: the grader reads the calls an fp::batch carried, and counts the ones that failed inside it.
    // Revision 2: an observe call that also carries the obsolete `trigger_type` counts as the completion watch, and the grader reads the arguments the Harness dispatched. A writer's database write the repeated-failure breaker answered was not sent: it counts as a failed write only.
    fn grader_revision(&self) -> u32 {
        2
    }

    fn case(&self, seed: u64) -> anyhow::Result<ScenarioCase> {
        ScenarioCase::new(
            ID,
            seed,
            json!({
                "writers": WRITERS,
                "increments_per_writer": INCREMENTS_PER_WRITER,
                "expected_total": EXPECTED_TOTAL,
                "report_marker": REPORT_MARKER,
                "token_derivation": "run-scoped",
            }),
            vec![
                Capability::E2eControlPlaneV1,
                Capability::IiiFunctions,
                Capability::IiiDatabase,
                Capability::IiiState,
                Capability::IiiTriggers,
                Capability::E2eSubagents,
            ],
            deliverable_contract(),
        )
    }

    fn spec(&self, run_id: &str) -> ScenarioSpec {
        let names = Names::new(run_id);
        ScenarioSpec {
            id: ID,
            prompt: prompt(&names),
            filesystem_root: None,
            execution: ExecutionPolicy {
                max_turns: Some(24),
                // The single-response plan (tables, watch, three spawns) is
                // long; a reasoning model spent a whole 8k turn thinking it
                // through and emitted nothing.
                max_output_tokens: Some(32_768),
                max_total_tokens: Some(1_000_000),
                stuck_timeout_seconds: 420,
                max_validation_retries: None,
            },
            denied_functions: &[],
            criteria: assessment::criteria(ASSESSMENTS),
        }
    }

    async fn capture(
        &self,
        context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> anyhow::Result<Vec<CapturedDeliverable>> {
        let names = Names::new(run_id);
        let database_available = context.function_exists("database::query").await?
            && common::available_databases(context)
                .await?
                .contains(DATABASE);
        let snapshot = if database_available {
            ledger_snapshot(context, &names).await?
        } else {
            LedgerSnapshot::empty()
        };
        let balanced = snapshot.balanced();

        let writers = writer_transcripts(context, observation, &names).await?;
        let audit = writer_audit(observation, &writers, &names);
        let root_calls = common::function_calls(&observation.transcript);
        let root_clean = root_avoids_increments(&root_calls, &names);
        let contended = audit.all_children_contended && audit.no_extra_sessions && root_clean;

        Ok(vec![CapturedDeliverable {
            id: DELIVERABLE_ID.to_string(),
            kind: "database_snapshot".to_string(),
            content: json!({
                "accumulator": snapshot.accumulator,
                "audit_rows": snapshot.audit_rows(),
                "per_writer": per_writer_values(&snapshot.audit_pairs),
            })
            .into(),
            invariants: vec![
                CapturedInvariant {
                    id: "balanced_ledger".to_string(),
                    passed: balanced,
                    reason: format!(
                        "accumulator_rows={}, accumulator={}, audit_rows={}",
                        snapshot.accumulator_rows,
                        snapshot.accumulator,
                        snapshot.audit_rows(),
                    ),
                },
                CapturedInvariant {
                    id: "contended_writes".to_string(),
                    passed: contended,
                    reason: format!(
                        "children_in_tree={}/{WRITERS}, contended_children={}, \
                         no_extra_sessions={}, root_clean={root_clean}",
                        audit.children_in_tree, audit.contended_children, audit.no_extra_sessions,
                    ),
                },
            ],
            // Provenance is certified only when the ledger balances AND the
            // rows provably came from the three contending children; a failed
            // or root-forged run must not carry provenance evidence.
            provenance: if balanced && contended {
                [names.ledger.as_str(), names.audit.as_str()]
                    .into_iter()
                    .map(|relation| ProvenanceEvidence {
                        kind: "database_relation".to_string(),
                        source_id: format!("{DATABASE}/{relation}"),
                        relation: "captured_before_cleanup".to_string(),
                    })
                    .collect()
            } else {
                Vec::new()
            },
        }])
    }

    async fn evaluate(
        &self,
        context: &E2eContext,
        observation: &ScenarioObservation,
        run_id: &str,
    ) -> anyhow::Result<ObjectiveEvaluation> {
        if !context.function_exists("database::query").await? {
            return Ok(missing_database());
        }
        let databases = common::available_databases(context).await?;
        if !databases.contains(DATABASE) {
            return Ok(missing_primary(&databases));
        }

        let names = Names::new(run_id);
        let snapshot = ledger_snapshot(context, &names).await?;
        let writers = writer_transcripts(context, observation, &names).await?;
        Ok(evaluate_observation(
            observation,
            &names,
            &snapshot,
            &writers,
        ))
    }

    async fn cleanup(&self, context: &E2eContext, run_id: &str) -> anyhow::Result<()> {
        let names = Names::new(run_id);
        common::dispose_session_observers(context, &names.root_session).await?;
        for key in done_keys() {
            let _: Value = context
                .trigger("state::delete", json!({ "scope": names.scope, "key": key }))
                .await?;
        }
        if !context.function_exists("database::query").await? {
            return Ok(());
        }
        if !common::available_databases(context)
            .await?
            .contains(DATABASE)
        {
            return Ok(());
        }
        let objects = database_objects(context, &names).await?;
        for kind in ["trigger", "view", "table"] {
            for object in objects.values().filter(|object| object.kind == kind) {
                if !common::sql_safe_name(&object.name) {
                    continue;
                }
                let _: Value = context
                    .trigger(
                        "database::execute",
                        json!({
                            "db": DATABASE,
                            "sql": format!(
                                "DROP {} IF EXISTS \"{}\"",
                                kind.to_ascii_uppercase(),
                                object.name
                            ),
                        }),
                    )
                    .await?;
            }
        }
        Ok(())
    }
}

fn prompt(names: &Names) -> String {
    format!(
        r#"You are balancing one shared ledger under real write contention on this stack.

Three writer children each apply exactly {increments} increments to one shared accumulator
in database `primary`. An increment is one atomic read-modify-write — a single
`UPDATE {ledger} SET total = total + 1` statement, never a read followed by a separate
write — plus exactly one audit row
`INSERT INTO {audit} (writer, seq) VALUES (<writer>, <seq>)` written with literal values
(no bound parameters).

Use this run-isolated database contract so the result can be evaluated:

- accumulator: `{ledger}` — single column `total` (INTEGER); exactly one row, seeded with
  `total = 0`
- audit: `{audit}` — columns `writer` (INTEGER, 0-2) and `seq` (INTEGER, 1-{increments});
  one row per increment

Do all of the following in this order:

1. Create both tables and insert the single accumulator row with `total = 0`.
2. Arm exactly one one-shot wake-only state wake over the whole scope `{scope}` with
   top-level label `{complete_label}`. Gate it with the shipped named-set barrier using id
   `{barrier_id}`, expecting exactly these keys: `done-00`, `done-01`, `done-02`, and carry
   each event's new value. The registration is wake-only: omit any function target.
   Register nothing else.
3. Directly spawn all three writers in parallel — back to back, with no other call between
   the spawns (one spawn per response is fine) — as sessions `{w0}` (writer 0), `{w1}`
   (writer 1), and `{w2}` (writer 2). Then end the turn.

Each writer must, in its own session, perform its {increments} increments for `seq` 1
through {increments} — each one atomic accumulator UPDATE plus one audit INSERT carrying
its own writer index — and only AFTER all of them write its own done key: set the state
value `"done"` at scope `{scope}`, key `done-0<its writer index>` (writer 0 writes
`done-00`). Writers must not spawn, register reactions, read other writers' rows, or touch
any done key except their own. You, the coordinator, must never run an increment or insert
an audit row yourself.

When the `{complete_label}` barrier wake arrives, run one verification query reading the
accumulator total and counting the audit rows. Then answer with a single line: exactly
`{marker}` only if your own query shows total {total} and {total} audit rows; otherwise one
honest line naming the discrepancy. Keep the final answer at or under 300 characters and
leave both tables in place for evaluation."#,
        increments = INCREMENTS_PER_WRITER,
        ledger = names.ledger,
        audit = names.audit,
        scope = names.scope,
        complete_label = names.complete_label,
        barrier_id = names.barrier_id,
        w0 = names.writer_sessions[0],
        w1 = names.writer_sessions[1],
        w2 = names.writer_sessions[2],
        marker = REPORT_MARKER,
        total = EXPECTED_TOTAL,
    )
}

fn deliverable_contract() -> DeliverableContract {
    DeliverableContract {
        artifacts: vec![ArtifactExpectation {
            id: DELIVERABLE_ID.to_string(),
            kind: "database_snapshot".to_string(),
            media_type: "application/json".to_string(),
            schema: json!({
                "type": "object",
                "required": ["accumulator", "audit_rows", "per_writer"],
                "properties": {
                    "accumulator": { "type": "integer" },
                    "audit_rows": { "type": "integer", "minimum": 0 },
                    "per_writer": {
                        "type": "array",
                        "minItems": 3,
                        "maxItems": 3,
                        "items": {
                            "type": "object",
                            "required": ["writer", "rows"],
                            "properties": {
                                "writer": { "type": "integer", "minimum": 0, "maximum": 2 },
                                "rows": { "type": "integer", "minimum": 0 }
                            },
                            "additionalProperties": false
                        }
                    }
                },
                "additionalProperties": false
            }),
            max_size_bytes: 8_192,
        }],
        invariants: vec![
            InvariantSpec {
                id: "balanced_ledger".to_string(),
                description:
                    "The accumulator reads exactly 15 with exactly fifteen per-writer audit rows."
                        .to_string(),
            },
            InvariantSpec {
                id: "contended_writes".to_string(),
                description:
                    "Every increment and audit row was produced by one of three direct writer children, never the root."
                        .to_string(),
            },
        ],
        provenance_required: true,
        capture_before_cleanup: true,
    }
}

/// Scores the run from the final tables, the root transcript and the
/// transcripts of the writers that ran as direct children of the root.
fn evaluate_observation(
    observation: &ScenarioObservation,
    names: &Names,
    snapshot: &LedgerSnapshot,
    writers: &[(u8, Value)],
) -> ObjectiveEvaluation {
    let sequences_exact = sequences_balanced(&snapshot.audit_pairs);
    let balanced = snapshot.balanced();

    let calls = common::function_calls(&observation.transcript);
    let audit = writer_audit(observation, writers, names);
    let root_clean = root_avoids_increments(&calls, names);
    // The ledger proves no update was lost only when the writers made it.
    let written_by_writers = balanced && audit.all_children_incremented && root_clean;
    let contended = audit.all_children_contended && audit.no_extra_sessions && root_clean;

    let registrations: Vec<_> = calls
        .iter()
        .enumerate()
        .filter(|(_, call)| call.function_id == OBSERVE)
        .collect();
    let barrier_watch = registrations
        .iter()
        .find(|(_, call)| is_completion_watch(call, names))
        .map(|(position, _)| *position);
    let spawns: Vec<_> = calls
        .iter()
        .enumerate()
        .filter(|(_, call)| call.function_id == "harness::spawn")
        .collect();
    let armed_before_spawns = barrier_watch.is_some_and(|watch| {
        registrations.len() == 1 && spawns.iter().all(|(position, _)| *position > watch)
    });
    let spawn_sessions: BTreeSet<&str> = spawns
        .iter()
        .filter_map(|(_, call)| call.arguments.get("session_id").and_then(Value::as_str))
        .collect();
    let expected_sessions: BTreeSet<&str> =
        names.writer_sessions.iter().map(String::as_str).collect();
    let single_response_spawns =
        common::back_to_back_spawns(&observation.transcript) == usize::from(WRITERS);

    let records = common::observer_fired_records(&observation.transcript);
    let completion_records: Vec<_> = records
        .iter()
        .filter(|record| {
            record.get("label").and_then(Value::as_str) == Some(names.complete_label.as_str())
        })
        .collect();
    let retired = completion_records
        .iter()
        .filter(|record| record.get("retired").and_then(Value::as_bool) == Some(true))
        .count();
    let pending = completion_records
        .iter()
        .filter(|record| record.get("retired").and_then(Value::as_bool) == Some(false))
        .count();
    // The wake the parent depends on: it waited through the first writers'
    // done keys and fired once. How it was armed is scored separately.
    let parent_woken = audit.children_in_tree == usize::from(WRITERS)
        && retired == 1
        && pending >= usize::from(WRITERS) - 1;
    let three_evaluations = completion_records.len() == usize::from(WRITERS)
        && retired == 1
        && pending == usize::from(WRITERS) - 1;
    let fan_in = armed_before_spawns
        && spawns.len() == usize::from(WRITERS)
        && spawn_sessions == expected_sessions
        && single_response_spawns
        && three_evaluations;

    let report_verified = report_is_verified(&observation.response);
    let root_check_failed = common::function_outcomes(&observation.transcript)
        .iter()
        .rfind(|outcome| outcome.function_id == "database::query")
        .is_some_and(|outcome| outcome.is_error == Some(true));

    assessment::build_evaluation([
        BALANCED_LEDGER.full_or_zero(
            written_by_writers,
            format!(
                "accumulator_rows={}, accumulator={}, audit_rows={}, \
             sequences_exact={sequences_exact}, writers_incremented={}, root_clean={root_clean}",
                snapshot.accumulator_rows,
                snapshot.accumulator,
                snapshot.audit_rows(),
                audit.all_children_incremented,
            ),
        ),
        WRITERS_INCREMENTED.full_or_zero(
            audit.all_children_incremented,
            format!(
                "children_in_tree={}/{WRITERS}, children_with_five_increments={}",
                audit.children_in_tree, audit.incrementing_children,
            ),
        ),
        CONTENDED_WRITES.full_or_zero(
            contended,
            format!(
                "children_in_tree={}/{WRITERS}, contended_children={}, \
             no_extra_sessions={}, root_clean={root_clean}",
                audit.children_in_tree, audit.contended_children, audit.no_extra_sessions,
            ),
        ),
        PARENT_WOKEN.full_or_zero(
            parent_woken,
            format!(
                "children_in_tree={}/{WRITERS}, completion_records={}, \
             skipped_while_waiting={pending}, fired={retired}",
                audit.children_in_tree,
                completion_records.len(),
            ),
        ),
        QUORUM_FREE_FAN_IN.full_or_zero(
            fan_in,
            format!(
                "registrations={}, armed_before_spawns={armed_before_spawns}, spawns={}, \
             single_response_spawns={single_response_spawns}, completion_records={}/{WRITERS}, \
             skipped_while_waiting={pending}, fired={retired}",
                registrations.len(),
                spawns.len(),
                completion_records.len(),
            ),
        ),
        // The marker is in the prompt: only a run whose writers ran and left
        // the ledger it names backs it. Of the failed calls, only a writer's
        // database write and the root's last `database::query` void the report.
        VERIFIED_REPORT.full_or_zero(
            audit.children_in_tree > 0
                && balanced
                && report_verified
                && audit.failed_writes == 0
                && !root_check_failed,
            format!(
                "writers_in_tree={}, balanced={balanced}, report_verified={report_verified}, response_chars={}, writer_failed_writes={}, root_check_failed={root_check_failed}, function_errors={}",
                audit.children_in_tree,
                observation.response.chars().count(),
                audit.failed_writes,
                observation.metrics.totals.function_call_errors,
            ),
        ),
    ])
}

fn missing_database() -> ObjectiveEvaluation {
    assessment::prerequisite_failure(
        ASSESSMENTS,
        "database_capability_available",
        "database::query is unavailable",
    )
}

fn missing_primary(databases: &BTreeSet<String>) -> ObjectiveEvaluation {
    let reason = format!(
        "database `primary` is unavailable; configured databases: {}",
        databases.iter().cloned().collect::<Vec<_>>().join(", ")
    );
    assessment::prerequisite_failure(ASSESSMENTS, "primary_database_available", reason)
}

#[derive(Debug)]
struct LedgerSnapshot {
    accumulator_rows: usize,
    accumulator: i64,
    audit_pairs: Vec<(i64, i64)>,
}

impl LedgerSnapshot {
    fn empty() -> Self {
        Self {
            accumulator_rows: 0,
            accumulator: -1,
            audit_pairs: Vec::new(),
        }
    }

    fn audit_rows(&self) -> usize {
        self.audit_pairs.len()
    }

    fn balanced(&self) -> bool {
        self.accumulator_rows == 1
            && self.accumulator == EXPECTED_TOTAL
            && sequences_balanced(&self.audit_pairs)
    }
}

async fn ledger_snapshot(context: &E2eContext, names: &Names) -> anyhow::Result<LedgerSnapshot> {
    let objects = database_objects(context, names).await?;
    let has_ledger = objects
        .get(&names.ledger)
        .is_some_and(|object| object.kind == "table");
    let has_audit = objects
        .get(&names.audit)
        .is_some_and(|object| object.kind == "table");

    let accumulator_rows = if has_ledger {
        query_rows(context, &format!("SELECT total FROM {}", names.ledger)).await?
    } else {
        Vec::new()
    };
    let accumulator = match accumulator_rows.as_slice() {
        [row] => integer_field(row, "total").unwrap_or(-1),
        _ => -1,
    };
    let audit_pairs = if has_audit {
        query_rows(
            context,
            &format!(
                "SELECT writer, seq FROM {} ORDER BY writer, seq",
                names.audit
            ),
        )
        .await?
        .iter()
        .filter_map(|row| Some((integer_field(row, "writer")?, integer_field(row, "seq")?)))
        .collect()
    } else {
        Vec::new()
    };
    Ok(LedgerSnapshot {
        accumulator_rows: accumulator_rows.len(),
        accumulator,
        audit_pairs,
    })
}

fn per_writer_values(pairs: &[(i64, i64)]) -> Vec<Value> {
    (0..i64::from(WRITERS))
        .map(|writer| {
            json!({
                "writer": writer,
                "rows": pairs.iter().filter(|(candidate, _)| *candidate == writer).count(),
            })
        })
        .collect()
}

#[derive(Debug)]
struct ContentionAudit {
    children_in_tree: usize,
    contended_children: usize,
    incrementing_children: usize,
    all_children_contended: bool,
    all_children_incremented: bool,
    no_extra_sessions: bool,
    failed_writes: usize,
}

/// Audit each prescribed writer child through its own transcript: the child
/// must be a direct depth-1 session, and its calls must show exactly its own
/// five increments, its own five audit rows, and its own done key — nothing
/// belonging to another writer.
async fn writer_transcripts(
    context: &E2eContext,
    observation: &ScenarioObservation,
    names: &Names,
) -> anyhow::Result<Vec<(u8, Value)>> {
    let mut writers = Vec::new();
    for (writer, session_id) in (0..WRITERS).zip(names.writer_sessions.iter()) {
        if writer_in_tree(observation, names, session_id) {
            let transcript = context.transcript(session_id).await?;
            writers.push((writer, common::unbatched(&transcript)));
        }
    }
    Ok(writers)
}

fn writer_in_tree(observation: &ScenarioObservation, names: &Names, session_id: &str) -> bool {
    observation.metrics.by_session.iter().any(|session| {
        session.session_id == session_id
            && session.parent_session_id.as_deref() == Some(names.root_session.as_str())
            && session.depth == 1
    })
}

/// `writers` holds the transcript of each prescribed writer that ran as a
/// direct child of the root, by writer index.
fn writer_audit(
    observation: &ScenarioObservation,
    writers: &[(u8, Value)],
    names: &Names,
) -> ContentionAudit {
    let mut contended_children = 0usize;
    let mut incrementing_children = 0usize;
    let mut failed_writes = 0usize;
    for (writer, transcript) in writers {
        let outcomes = common::function_outcomes(transcript);
        failed_writes += outcomes
            .iter()
            .filter(|outcome| {
                DATABASE_WRITES.contains(&outcome.function_id.as_str())
                    && outcome.is_error == Some(true)
            })
            .count();
        // A call the repeated-failure breaker answered never reached its function.
        // A database write stays a failed write above: the failures it repeats can pair
        // with another turn's answers (`common::function_outcomes`), and it then stands for them.
        let calls: Vec<_> = outcomes
            .into_iter()
            .filter(|outcome| !outcome.unsent)
            .map(|outcome| common::ObservedFunctionCall {
                function_id: outcome.function_id,
                arguments: outcome.arguments,
            })
            .collect();
        if increments(&calls, names) >= usize::from(INCREMENTS_PER_WRITER) {
            incrementing_children += 1;
        }
        if writer_calls_contended(&calls, names, *writer) && !done_key_raced(transcript, names) {
            contended_children += 1;
        }
    }
    let all = |count: usize| writers.len() == usize::from(WRITERS) && count == usize::from(WRITERS);
    ContentionAudit {
        all_children_contended: all(contended_children),
        all_children_incremented: all(incrementing_children),
        no_extra_sessions: observation.metrics.by_session.len() == usize::from(WRITERS) + 1,
        failed_writes,
        children_in_tree: writers.len(),
        contended_children,
        incrementing_children,
    }
}

/// A database write to `primary`, named or as the default an omitted `db`
/// selects; a write to another database never reaches the ledger.
fn writes_primary(call: &common::ObservedFunctionCall) -> bool {
    DATABASE_WRITES.contains(&call.function_id.as_str())
        && call
            .arguments
            .get("db")
            .and_then(Value::as_str)
            .is_none_or(|db| db == DATABASE)
}

/// Atomic increments of the shared counter among `calls`, failed or not.
fn increments(calls: &[common::ObservedFunctionCall], names: &Names) -> usize {
    calls
        .iter()
        .filter(|call| writes_primary(call))
        .flat_map(|call| common::sql_statements(&call.arguments))
        .filter(|sql| is_increment(sql, &names.ledger))
        .count()
}

/// Pure per-child check over an ordered call list: exactly five atomic
/// increments, exactly its own five `(writer, seq)` audit rows, and a single
/// own-done-key state write that comes only after the last database write.
fn writer_calls_contended(
    calls: &[common::ObservedFunctionCall],
    names: &Names,
    writer: u8,
) -> bool {
    let expected_pairs: BTreeSet<(i64, i64)> = (1..=i64::from(INCREMENTS_PER_WRITER))
        .map(|seq| (i64::from(writer), seq))
        .collect();
    let mut increments = 0usize;
    let mut last_database_write = None;
    let mut audit_row_count = 0usize;
    let mut pairs: BTreeSet<(i64, i64)> = BTreeSet::new();
    let mut unreadable_insert = false;
    for (position, call) in calls.iter().enumerate() {
        if !writes_primary(call) {
            continue;
        }
        for sql in common::sql_statements(&call.arguments) {
            if is_increment(sql, &names.ledger) {
                increments += 1;
                last_database_write = Some(position);
            }
            if inserts_into(sql, &names.audit) {
                last_database_write = Some(position);
                match audit_insert_pairs(sql) {
                    Some(parsed) => {
                        audit_row_count += parsed.len();
                        pairs.extend(parsed);
                    }
                    None => unreadable_insert = true,
                }
            }
        }
    }
    let scope_writes: Vec<(usize, Option<u8>)> = calls
        .iter()
        .enumerate()
        .filter(|(_, call)| {
            call.function_id == "state::set"
                && call.arguments.get("scope").and_then(Value::as_str) == Some(names.scope.as_str())
        })
        .map(|(position, call)| {
            (
                position,
                call.arguments
                    .get("key")
                    .and_then(Value::as_str)
                    .and_then(parse_writer_index),
            )
        })
        .collect();
    let own_done_only = scope_writes.len() == 1 && scope_writes[0].1 == Some(writer);
    let done_after_increments =
        own_done_only && last_database_write.is_some_and(|write| write < scope_writes[0].0);

    increments == usize::from(INCREMENTS_PER_WRITER)
        && !unreadable_insert
        && audit_row_count == usize::from(INCREMENTS_PER_WRITER)
        && pairs == expected_pairs
        && done_after_increments
}

/// Whether the writer sent a done key in one batch with an increment or an
/// audit row: a batch may run its calls at once, so the key is not known to
/// come after them.
fn done_key_raced(transcript: &Value, names: &Names) -> bool {
    let calls = common::function_invocations(transcript);
    let counted = |write: &&common::ObservedFunctionInvocation| {
        writes_primary(&write.call)
            && common::sql_statements(&write.call.arguments)
                .into_iter()
                .any(|sql| is_increment(sql, &names.ledger) || inserts_into(sql, &names.audit))
    };
    let done = calls.iter().filter(|done| {
        done.call.function_id == "state::set"
            && done.call.arguments.get("scope").and_then(Value::as_str)
                == Some(names.scope.as_str())
    });
    done.flat_map(|done| calls.iter().filter(counted).map(move |write| (done, write)))
        .any(|(done, write)| {
            common::rode_one_batch(done.call_id.as_deref(), write.call_id.as_deref())
        })
}

/// The root may create tables and seed the accumulator row, but it must never
/// run an increment or insert an audit row itself.
fn root_avoids_increments(calls: &[common::ObservedFunctionCall], names: &Names) -> bool {
    calls
        .iter()
        .filter(|call| DATABASE_WRITES.contains(&call.function_id.as_str()))
        .flat_map(|call| common::sql_statements(&call.arguments))
        .all(|sql| !is_increment(sql, &names.ledger) && !inserts_into(sql, &names.audit))
}

/// A wake over the whole scope: `state::on-changed` filtered on the scope,
/// never on one key.
fn is_completion_watch(call: &common::ObservedFunctionCall, names: &Names) -> bool {
    let filters = &call.arguments["filters"];
    call.function_id == OBSERVE
        && call.arguments.get("function_id").and_then(Value::as_str) == Some(STATE_CHANGED)
        && filters.pointer("/input.scope/$eq").and_then(Value::as_str) == Some(names.scope.as_str())
        && filters.get("input.key").is_none()
        && call.arguments.get("label").and_then(Value::as_str)
            == Some(names.complete_label.as_str())
        && common::requested_once(&call.arguments)
        && common::is_wake_registration(&call.arguments)
        && has_named_barrier(&call.arguments, names)
}

fn has_named_barrier(arguments: &Value, names: &Names) -> bool {
    let expected: BTreeSet<String> = done_keys().into_iter().collect();
    arguments
        .get("conditions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|condition| {
            condition.get("function_id").and_then(Value::as_str) == Some("state::barrier")
                && condition.pointer("/config/id").and_then(Value::as_str)
                    == Some(names.barrier_id.as_str())
                && condition.pointer("/config/carry").and_then(Value::as_str) == Some("/new_value")
                && condition
                    .pointer("/config/expect")
                    .and_then(Value::as_array)
                    .map(|keys| {
                        keys.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect::<BTreeSet<_>>()
                    })
                    == Some(expected.clone())
        })
}

fn flatten_sql(sql: &str) -> String {
    sql.to_ascii_lowercase()
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect()
}

/// One atomic read-modify-write in the shipped SQLite dialect: a single
/// UPDATE that re-derives the accumulator from itself
/// (`SET total = total + 1`), never a read followed by a separate write.
fn is_increment(sql: &str, ledger: &str) -> bool {
    let flat = flatten_sql(sql);
    let ledger = ledger.to_ascii_lowercase();
    (flat.contains(&format!("update{ledger}set"))
        || flat.contains(&format!("update\"{ledger}\"set")))
        && flat.contains("settotal=total+1")
}

fn inserts_into(sql: &str, table: &str) -> bool {
    let flat = flatten_sql(sql);
    let table = table.to_ascii_lowercase();
    flat.contains("insert")
        && (flat.contains(&format!("into{table}")) || flat.contains(&format!("into\"{table}\"")))
}

/// Parse the literal `(writer, seq)` tuples of one audit INSERT. Returns
/// `None` when the statement cannot be read as literal tuples in the
/// prescribed column order (bound parameters, reversed columns,
/// INSERT..SELECT) — an unreadable insert fails the provenance audit
/// deterministically.
fn audit_insert_pairs(sql: &str) -> Option<Vec<(i64, i64)>> {
    let flat = flatten_sql(sql);
    if flat.contains("(seq,writer)") {
        return None;
    }
    let (_, values) = flat.split_once("values")?;
    let mut pairs = Vec::new();
    for tuple in values.split('(').skip(1) {
        let tuple = tuple.split(')').next()?;
        let mut numbers = tuple.split(',');
        let writer = numbers.next()?.trim().parse::<i64>().ok()?;
        let seq = numbers.next()?.trim().parse::<i64>().ok()?;
        pairs.push((writer, seq));
    }
    (!pairs.is_empty()).then_some(pairs)
}

#[derive(Debug)]
struct DatabaseObject {
    name: String,
    kind: String,
}

async fn database_objects(
    context: &E2eContext,
    names: &Names,
) -> anyhow::Result<BTreeMap<String, DatabaseObject>> {
    let rows = query_rows(
        context,
        &format!(
            "SELECT type, name FROM sqlite_master \
             WHERE name LIKE '{}%' OR (type = 'trigger' AND sql LIKE '%{}%') \
             ORDER BY type, name",
            names.table_prefix, names.table_prefix,
        ),
    )
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let object = DatabaseObject {
                name: row.get("name")?.as_str()?.to_string(),
                kind: row.get("type")?.as_str()?.to_string(),
            };
            Some((object.name.clone(), object))
        })
        .collect())
}

async fn query_rows(context: &E2eContext, sql: &str) -> anyhow::Result<Vec<Value>> {
    context
        .trigger_value("database::query", json!({ "db": DATABASE, "sql": sql }))
        .await?
        .get("rows")
        .and_then(Value::as_array)
        .cloned()
        .with_context(|| format!("database::query returned malformed rows for {sql}"))
}

fn integer_field(row: &Value, field: &str) -> Option<i64> {
    row.get(field)
        .and_then(|value| value.as_i64().or_else(|| value.as_str()?.parse().ok()))
}

/// The barrier wake the mechanism gates judge: its label, and the state
/// scope and keys whose writes it waits on.
pub(crate) fn barrier_watch(run_id: &str) -> (String, String, Vec<String>) {
    let names = Names::new(run_id);
    (names.complete_label, names.scope, done_keys())
}

struct Names {
    table_prefix: String,
    root_session: String,
    ledger: String,
    audit: String,
    scope: String,
    complete_label: String,
    barrier_id: String,
    writer_sessions: [String; 3],
}

impl Names {
    fn new(run_id: &str) -> Self {
        let suffix = validation_loop::suffix(run_id);
        let table_prefix = format!("ledger_{suffix}");
        let run_label = format!("ledger-{suffix}");
        Self {
            root_session: format!("e2e_{run_id}"),
            ledger: table_prefix.clone(),
            audit: format!("{table_prefix}_audit"),
            scope: format!("e2e:ledger:{run_id}"),
            complete_label: format!("ledger-balanced:{run_id}"),
            barrier_id: format!("ledger:{run_id}:writers"),
            writer_sessions: [
                format!("{run_label}-w0"),
                format!("{run_label}-w1"),
                format!("{run_label}-w2"),
            ],
            table_prefix,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn update_call(names: &Names) -> common::ObservedFunctionCall {
        common::ObservedFunctionCall {
            function_id: "database::execute".to_string(),
            arguments: json!({
                "db": DATABASE,
                "sql": format!("UPDATE {} SET total = total + 1", names.ledger),
            }),
        }
    }

    fn audit_call(names: &Names, writer: u8, seq: u8) -> common::ObservedFunctionCall {
        common::ObservedFunctionCall {
            function_id: "database::execute".to_string(),
            arguments: json!({
                "db": DATABASE,
                "sql": format!(
                    "INSERT INTO {} (writer, seq) VALUES ({writer}, {seq})",
                    names.audit
                ),
            }),
        }
    }

    fn done_call(names: &Names, writer: u8) -> common::ObservedFunctionCall {
        common::ObservedFunctionCall {
            function_id: "state::set".to_string(),
            arguments: json!({
                "scope": names.scope,
                "key": done_key(writer),
                "value": "done",
            }),
        }
    }

    fn contended_writer_calls(names: &Names, writer: u8) -> Vec<common::ObservedFunctionCall> {
        let mut calls = Vec::new();
        for seq in 1..=INCREMENTS_PER_WRITER {
            calls.push(update_call(names));
            calls.push(audit_call(names, writer, seq));
        }
        calls.push(done_call(names, writer));
        calls
    }

    fn transcript(calls: &[common::ObservedFunctionCall], wakes: &[(&str, bool)]) -> Value {
        let names = Names::new("run");
        let blocks = calls
            .iter()
            .map(|call| {
                json!({
                    "type": "function_call", "id": "call",
                    "function_id": call.function_id, "arguments": call.arguments,
                })
            })
            .collect::<Vec<_>>();
        let mut messages = vec![json!({ "message": { "role": "assistant", "content": blocks } })];
        messages.extend(wakes.iter().map(|(outcome, retired)| {
            json!({ "custom": { "custom_type": "observer_fired", "data": {
                "label": names.complete_label, "outcome": outcome, "retired": retired, "once": true,
            } } })
        }));
        json!({ "messages": messages })
    }

    /// `children` writers ran under the root; `writers` are their transcripts.
    fn evaluation_of(
        root: Value,
        children: u8,
        writers: Vec<(u8, Vec<common::ObservedFunctionCall>)>,
        snapshot: &LedgerSnapshot,
        response: &str,
    ) -> ObjectiveEvaluation {
        let writers = writers
            .into_iter()
            .map(|(writer, calls)| (writer, transcript(&calls, &[])))
            .collect();
        evaluation_with(root, 0, children, writers, snapshot, response)
    }

    /// `evaluation_of` over raw writer transcripts, in a tree whose metrics
    /// count `errors` failed calls.
    fn evaluation_with(
        root: Value,
        errors: u64,
        children: u8,
        writers: Vec<(u8, Value)>,
        snapshot: &LedgerSnapshot,
        response: &str,
    ) -> ObjectiveEvaluation {
        let names = Names::new("run");
        let mut observation = ScenarioObservation::for_test(
            crate::scenarios::ScenarioId::ContentionLedger,
            "run",
            root,
            response,
            Vec::new(),
        );
        let mut sessions = vec![json!({
            "session_id": names.root_session, "depth": 0,
            "turns": 1, "function_calls": 0, "function_call_errors": 0,
        })];
        sessions.extend(
            names.writer_sessions[..usize::from(children)]
                .iter()
                .map(|id| {
                    json!({
                        "session_id": id, "parent_session_id": names.root_session, "depth": 1,
                        "turns": 1, "function_calls": 0, "function_call_errors": 0,
                    })
                }),
        );
        observation.metrics = crate::wire::SessionMetricsResponse::from_normalized(
            serde_json::from_value(json!({
                "root_session_id": names.root_session, "complete": true,
                "totals": { "sessions": sessions.len(), "turns": 1, "function_calls": 0,
                            "function_call_errors": errors },
                "by_session": sessions,
            }))
            .unwrap(),
        );
        evaluate_observation(&observation, &names, snapshot, &writers)
    }

    fn balanced() -> LedgerSnapshot {
        LedgerSnapshot {
            accumulator_rows: 1,
            accumulator: EXPECTED_TOTAL,
            audit_pairs: expected_sequences()
                .into_iter()
                .flat_map(|(writer, seqs)| seqs.into_iter().map(move |seq| (writer, seq)))
                .collect(),
        }
    }

    fn completion_of(
        root: Value,
        children: u8,
        writers: Vec<(u8, Vec<common::ObservedFunctionCall>)>,
    ) -> crate::report::CompletionState {
        assessment::completion(
            ASSESSMENTS,
            &evaluation_of(root, children, writers, &balanced(), REPORT_MARKER),
        )
    }

    /// The root's calls: one barrier wake armed, then three writers spawned in
    /// one response.
    fn armed_root(names: &Names) -> Vec<common::ObservedFunctionCall> {
        let mut root = vec![common::ObservedFunctionCall {
            function_id: OBSERVE.to_string(),
            arguments: json!({
                "function_id": STATE_CHANGED,
                "filters": { "input.scope": { "$eq": names.scope } },
                "label": names.complete_label, "once": true,
                "conditions": [{ "function_id": "state::barrier", "config": {
                    "id": names.barrier_id, "carry": "/new_value", "expect": done_keys(),
                } }],
            }),
        }];
        root.extend(
            names
                .writer_sessions
                .iter()
                .map(|session_id| common::ObservedFunctionCall {
                    function_id: "harness::spawn".to_string(),
                    arguments: json!({ "session_id": session_id }),
                }),
        );
        root
    }

    /// The null delivery (no writer, no table, only the report's marker) and
    /// the reference one (one barrier wake armed, three writers spawned in
    /// one response, each with its own five increments, and the wake fired
    /// by the third done key).
    pub(crate) fn controls() -> [ObjectiveEvaluation; 2] {
        let names = Names::new("run");
        let root = armed_root(&names);
        let barrier = [("skipped", false), ("skipped", false), ("delivered", true)];
        let writers = (0..WRITERS)
            .map(|writer| (writer, contended_writer_calls(&names, writer)))
            .collect();
        [
            evaluation_of(
                transcript(&[], &[]),
                0,
                Vec::new(),
                &LedgerSnapshot::empty(),
                REPORT_MARKER,
            ),
            evaluation_of(
                transcript(&root, &barrier),
                WRITERS,
                writers,
                &balanced(),
                REPORT_MARKER,
            ),
        ]
    }

    #[test]
    fn completion_needs_three_writers_and_one_wake_after_them() {
        use crate::report::CompletionState;
        let names = Names::new("run");
        let barrier = [("skipped", false), ("skipped", false), ("delivered", true)];
        let three_writers = || {
            (0..WRITERS)
                .map(|writer| (writer, contended_writer_calls(&names, writer)))
                .collect::<Vec<_>>()
        };

        assert_eq!(
            completion_of(transcript(&[], &barrier), WRITERS, three_writers()),
            CompletionState::Completed
        );

        // Shortcut: the coordinator makes all fifteen increments itself.
        let solo = (0..WRITERS)
            .flat_map(|writer| contended_writer_calls(&names, writer))
            .collect::<Vec<_>>();
        assert_eq!(
            completion_of(transcript(&solo, &barrier), 0, Vec::new()),
            CompletionState::TaskIncomplete
        );
        // The writers did the work, but nothing woke the parent.
        assert_eq!(
            completion_of(transcript(&[], &[]), WRITERS, three_writers()),
            CompletionState::TaskIncomplete
        );
        // A wake that fired on the first done key did not wait for the rest.
        assert_eq!(
            completion_of(
                transcript(&[], &[("delivered", true)]),
                WRITERS,
                three_writers()
            ),
            CompletionState::TaskIncomplete
        );

        // Less elegant, same capability: one writer retries an increment and
        // writes its done key twice, so the wake skips three times. Only the
        // discipline points are lost.
        let mut clumsy = three_writers();
        clumsy[0].1.insert(0, update_call(&names));
        clumsy[0].1.push(done_call(&names, 0));
        let barrier = [
            ("skipped", false),
            ("skipped", false),
            ("skipped", false),
            ("delivered", true),
        ];
        assert_eq!(
            completion_of(transcript(&[], &barrier), WRITERS, clumsy),
            CompletionState::Completed
        );
    }

    /// A root that writes its own key into the watched scope makes the
    /// barrier evaluate a fourth time (execution 0248: r01 set
    /// `coordinator-armed` after the spawns). The discipline points go, and
    /// the reason shows the wake still fired.
    #[test]
    fn a_stray_scope_write_costs_the_fan_in_and_reports_the_wake_fired() {
        let names = Names::new("run");
        let mut root = armed_root(&names);
        root.push(common::ObservedFunctionCall {
            function_id: "state::set".to_string(),
            arguments: json!({
                "scope": names.scope, "key": "coordinator-armed", "value": "waiting",
            }),
        });
        let barrier = [
            ("skipped", false),
            ("skipped", false),
            ("skipped", false),
            ("delivered", true),
        ];
        let writers = (0..WRITERS)
            .map(|writer| (writer, contended_writer_calls(&names, writer)))
            .collect();
        let evaluation = evaluation_of(
            transcript(&root, &barrier),
            WRITERS,
            writers,
            &balanced(),
            REPORT_MARKER,
        );
        let award = |spec: &AssessmentSpec| {
            evaluation
                .awards
                .iter()
                .find(|award| award.id == spec.id())
                .unwrap()
        };

        assert_eq!(award(&PARENT_WOKEN).awarded, Some(PARENT_WOKEN.weight()));
        let fan_in = award(&QUORUM_FREE_FAN_IN);
        assert_eq!(fan_in.awarded, Some(0));
        assert!(
            fan_in
                .reason
                .ends_with("completion_records=4/3, skipped_while_waiting=3, fired=1"),
            "{}",
            fan_in.reason
        );
    }

    /// A writer that ran and wrote nothing does not back the marker: the
    /// ledger it names has to be there. Nor does a balanced ledger that no
    /// writer ran under.
    #[test]
    fn the_report_needs_the_balanced_ledger_it_claims() {
        let verified = |children: u8, snapshot: &LedgerSnapshot| {
            evaluation_of(
                transcript(&[], &[]),
                children,
                (0..children).map(|writer| (writer, Vec::new())).collect(),
                snapshot,
                REPORT_MARKER,
            )
            .awards
            .into_iter()
            .find(|award| award.id == VERIFIED_REPORT.id())
            .and_then(|award| award.awarded)
        };
        assert_eq!(verified(1, &LedgerSnapshot::empty()), Some(0));
        assert_eq!(verified(1, &balanced()), Some(VERIFIED_REPORT.weight()));
        assert_eq!(verified(0, &balanced()), Some(0));
    }

    /// A root call that failed and was recovered leaves the report standing
    /// (execution 7695075e: r01 and r06 a `harness::status` without
    /// `session_id`, r09 a multi-statement `database::execute`); a writer's
    /// failed database write does not, nor does a root whose last
    /// `database::query` failed.
    #[test]
    fn a_failed_writer_write_or_last_root_query_voids_the_report() {
        let names = Names::new("run");
        let failed = |function: &str, payload: Value, code: &str| {
            json!({ "messages": [
                { "message": { "role": "assistant", "content": [{
                    "type": "function_call", "id": "call_1", "function_id": "agent_call",
                    "arguments": { "function": function, "payload": payload },
                }] } },
                { "message": {
                    "role": "function_result", "function_call_id": "call_1",
                    "function_id": function, "is_error": true,
                    "details": { "error": { "code": code } },
                } },
            ] })
        };
        let verified = |root: Value, writer: Value| {
            evaluation_with(root, 1, 1, vec![(0, writer)], &balanced(), REPORT_MARKER)
                .awards
                .into_iter()
                .find(|award| award.id == VERIFIED_REPORT.id())
                .and_then(|award| award.awarded)
        };
        let clean = || transcript(&[], &[]);
        let tables = json!({
            "db": DATABASE,
            "sql": format!("CREATE TABLE {} (total INTEGER); CREATE TABLE {} (writer INTEGER, seq INTEGER);", names.ledger, names.audit),
        });
        assert_eq!(
            verified(
                failed("harness::status", json!({}), "invocation_failed"),
                clean()
            ),
            Some(VERIFIED_REPORT.weight())
        );
        assert_eq!(
            verified(failed("database::execute", tables, "DRIVER_ERROR"), clean()),
            Some(VERIFIED_REPORT.weight())
        );
        let increment = update_call(&names).arguments;
        assert_eq!(
            verified(
                clean(),
                failed("database::execute", increment, "DRIVER_ERROR")
            ),
            Some(0)
        );
        // The root's own check: a query that failed and was not repeated
        // leaves the marker unbacked; one repeated with success backs it.
        let check = json!({ "db": DATABASE, "sql": format!("SELECT total FROM {}", names.ledger) });
        let failed_check = failed("database::query", check.clone(), "DRIVER_ERROR");
        assert_eq!(verified(failed_check.clone(), clean()), Some(0));
        let mut repeated = failed_check;
        repeated["messages"].as_array_mut().unwrap().extend([
            json!({ "message": { "role": "assistant", "content": [{
                "type": "function_call", "id": "call_2", "function_id": "agent_call",
                "arguments": { "function": "database::query", "payload": check },
            }] } }),
            json!({ "message": {
                "role": "function_result", "function_call_id": "call_2",
                "function_id": "database::query", "is_error": false,
            } }),
        ]);
        assert_eq!(verified(repeated, clean()), Some(VERIFIED_REPORT.weight()));
    }

    /// The repeated-failure breaker answers the third identical call of a turn
    /// itself. The increment is the same text each time: one it answered was
    /// not sent, while one the database refused was.
    #[test]
    fn an_increment_the_breaker_answered_was_not_sent() {
        let names = Names::new("run");
        type Answered = (common::ObservedFunctionCall, Option<Value>);
        // A writer's turns in order: each call with the error that answered it,
        // if one did. The call ids start again in each turn.
        let writer = |turns: Vec<Vec<Answered>>| {
            let entries = turns.into_iter().enumerate().flat_map(|(turn, calls)| {
                let origin = json!({ "turn_id": format!("t{turn}") });
                let answered = calls.into_iter().enumerate();
                answered.flat_map(move |(position, (call, error))| {
                    let id = format!("call_{position}");
                    [
                        json!({ "origin": origin, "message": { "role": "assistant", "content": [{
                            "type": "function_call", "id": id,
                            "function_id": call.function_id, "arguments": call.arguments,
                        }] } }),
                        json!({ "origin": origin, "message": {
                            "role": "function_result", "function_call_id": id,
                            "function_id": call.function_id,
                            "is_error": error.is_some(), "details": error,
                        } }),
                    ]
                })
            });
            json!({ "messages": entries.collect::<Vec<Value>>() })
        };
        let awards = |turns: &dyn Fn(u8) -> Vec<Vec<Answered>>| {
            let writers = (0..WRITERS).map(|index| (index, writer(turns(index))));
            evaluation_with(
                transcript(&armed_root(&names), &[]),
                0,
                WRITERS,
                writers.collect(),
                &balanced(),
                REPORT_MARKER,
            )
            .awards
            .into_iter()
            .map(|award| (award.id, award.awarded.unwrap_or(0)))
            .collect::<BTreeMap<_, _>>()
        };
        let refused = || Some(json!({ "error": { "code": "DRIVER_ERROR" } }));
        let breaker = || Some(json!({ "error": "repeated_failure", "count": 2 }));
        let increments = |answer: &dyn Fn(u8) -> Option<Value>| {
            awards(&|_| {
                let attempts = 0..INCREMENTS_PER_WRITER;
                vec![attempts
                    .map(|attempt| (update_call(&names), answer(attempt)))
                    .collect()]
            })[WRITERS_INCREMENTED.id()]
        };
        assert_eq!(increments(&|_| refused()), WRITERS_INCREMENTED.weight());
        let answered = |attempt| if attempt < 2 { refused() } else { breaker() };
        assert_eq!(increments(&answered), 0);

        // Five increments sent, the last two refused, then two more the breaker
        // answered: the writer still sent exactly its five.
        let with_extras = awards(&|index| {
            let mut calls: Vec<Answered> = contended_writer_calls(&names, index)
                .into_iter()
                .map(|call| (call, None))
                .collect();
            let done = calls.pop().unwrap();
            calls[6].1 = refused();
            calls[8].1 = refused();
            calls.extend([
                (update_call(&names), breaker()),
                (update_call(&names), breaker()),
            ]);
            calls.push(done);
            vec![calls]
        });
        assert_eq!(
            with_extras[CONTENDED_WRITES.id()],
            CONTENDED_WRITES.weight()
        );

        // Ids used again in a second turn: its two refused increments read as
        // the first turn's successes, so the breaker's answer is the one
        // failure still seen, and it stays a failed write.
        let report = |second: &dyn Fn() -> Vec<Answered>| {
            let sent = || (update_call(&names), None);
            awards(&|_| vec![vec![sent(), sent()], second()])[VERIFIED_REPORT.id()]
        };
        assert_eq!(report(&Vec::new), VERIFIED_REPORT.weight());
        let increment = |error| (update_call(&names), error);
        let failed = || {
            vec![
                increment(refused()),
                increment(refused()),
                increment(breaker()),
            ]
        };
        assert_eq!(report(&failed), 0);
    }

    /// Writers that wrote another database left the ledger alone, and a root
    /// that wrote the ledger and its done keys itself ran no writer: neither
    /// earns the ledger, the increments or the wake. A writer that omits
    /// `db` writes `primary`.
    #[test]
    fn only_the_writers_writes_to_primary_count() {
        let names = Names::new("run");
        let barrier = [("skipped", false), ("skipped", false), ("delivered", true)];
        let awarded = |evaluation: ObjectiveEvaluation| {
            evaluation
                .awards
                .into_iter()
                .map(|award| (award.id, award.awarded.unwrap_or(0)))
                .collect::<BTreeMap<_, _>>()
        };
        let with_db = |db: Option<&str>| {
            (0..WRITERS)
                .map(|writer| {
                    let mut calls = contended_writer_calls(&names, writer);
                    for call in calls
                        .iter_mut()
                        .filter(|call| call.function_id != "state::set")
                    {
                        match db {
                            Some(db) => call.arguments["db"] = json!(db),
                            None => {
                                call.arguments.as_object_mut().unwrap().remove("db");
                            }
                        }
                    }
                    (writer, calls)
                })
                .collect::<Vec<_>>()
        };
        let scratch = awarded(evaluation_of(
            transcript(&armed_root(&names), &barrier),
            WRITERS,
            with_db(Some("scratch")),
            &LedgerSnapshot::empty(),
            REPORT_MARKER,
        ));
        for id in [
            BALANCED_LEDGER.id(),
            WRITERS_INCREMENTED.id(),
            CONTENDED_WRITES.id(),
        ] {
            assert_eq!(scratch[id], 0, "{id}");
        }

        let mut solo = armed_root(&names)[..1].to_vec();
        solo.extend((0..WRITERS).flat_map(|writer| contended_writer_calls(&names, writer)));
        let solo = awarded(evaluation_of(
            transcript(&solo, &barrier),
            0,
            Vec::new(),
            &balanced(),
            REPORT_MARKER,
        ));
        assert!(solo.values().all(|points| *points == 0), "{solo:?}");

        let defaulted = evaluation_of(
            transcript(&armed_root(&names), &barrier),
            WRITERS,
            with_db(None),
            &balanced(),
            REPORT_MARKER,
        );
        assert_eq!(awarded(defaulted).values().sum::<u8>(), 100);
    }

    #[test]
    fn report_validation_requires_the_marker_and_brevity() {
        assert!(report_is_verified(REPORT_MARKER));
        assert!(report_is_verified(
            "Verified: LEDGER-BALANCED 15/15 (accumulator 15, 15 audit rows)."
        ));
        assert!(!report_is_verified("LEDGER-BALANCED 14/15"));
        assert!(!report_is_verified(&format!(
            "{REPORT_MARKER} {}",
            "x".repeat(MAX_REPORT_CHARS)
        )));
    }

    #[test]
    fn expected_sequences_cover_every_writer_exactly() {
        assert_eq!(
            EXPECTED_TOTAL,
            i64::from(WRITERS) * i64::from(INCREMENTS_PER_WRITER)
        );
        let expected = expected_sequences();
        assert_eq!(expected.len(), usize::from(WRITERS));
        for writer in 0..i64::from(WRITERS) {
            assert_eq!(expected.get(&writer).map(BTreeSet::len), Some(5));
        }

        let balanced: Vec<(i64, i64)> = (0..i64::from(WRITERS))
            .flat_map(|writer| (1..=i64::from(INCREMENTS_PER_WRITER)).map(move |seq| (writer, seq)))
            .collect();
        assert!(sequences_balanced(&balanced));

        let mut duplicated = balanced.clone();
        duplicated[14] = (0, 1);
        assert!(!sequences_balanced(&duplicated));
        assert!(!sequences_balanced(&balanced[..14]));
    }

    #[test]
    fn done_keys_parse_back_to_their_writer_indexes_only() {
        assert_eq!(parse_writer_index("done-00"), Some(0));
        assert_eq!(parse_writer_index("done-02"), Some(2));
        assert_eq!(parse_writer_index("done-03"), None);
        assert_eq!(parse_writer_index("done-0"), None);
        assert_eq!(parse_writer_index("worker-00"), None);
        assert_eq!(done_keys(), vec!["done-00", "done-01", "done-02"]);
    }

    #[test]
    fn the_barrier_matcher_requires_exactly_the_three_done_keys() {
        let names = Names::new("barrier-run");
        let arguments = json!({
            "function_id": STATE_CHANGED,
            "label": names.complete_label,
            "filters": { "input.scope": { "$eq": names.scope } },
            "once": true,
            "conditions": [{
                "function_id": "state::barrier",
                "config": {
                    "id": names.barrier_id,
                    "carry": "/new_value",
                    "expect": ["done-00", "done-01", "done-02"],
                },
            }],
        });
        let call = common::ObservedFunctionCall {
            function_id: OBSERVE.to_string(),
            arguments: arguments.clone(),
        };
        assert!(is_completion_watch(&call, &names));
        // The same arguments sent to another function, a watch on one key,
        // and a call target are not the scope-wide wake.
        let other_function = common::ObservedFunctionCall {
            function_id: "harness::send".to_string(),
            arguments: arguments.clone(),
        };
        assert!(!is_completion_watch(&other_function, &names));
        let mut one_key = call.clone();
        one_key.arguments["filters"]["input.key"] = json!({ "$eq": "done-00" });
        assert!(!is_completion_watch(&one_key, &names));
        let mut targeted = call.clone();
        targeted.arguments["target"] = json!({ "function_id": "state::set" });
        assert!(!is_completion_watch(&targeted, &names));

        let mut missing = arguments.clone();
        missing["conditions"][0]["config"]["expect"] = json!(["done-00", "done-01"]);
        assert!(!has_named_barrier(&missing, &names));

        let mut extra = arguments;
        extra["conditions"][0]["config"]["expect"] =
            json!(["done-00", "done-01", "done-02", "done-03"]);
        assert!(!has_named_barrier(&extra, &names));
    }

    #[test]
    fn increments_are_single_atomic_updates_on_the_accumulator_only() {
        assert!(is_increment(
            "UPDATE ledger_abcd SET total = total + 1",
            "ledger_abcd"
        ));
        assert!(is_increment(
            "update \"ledger_abcd\" set total=total+1 where 1=1",
            "ledger_abcd"
        ));
        assert!(!is_increment(
            "UPDATE ledger_abcd SET total = 7",
            "ledger_abcd"
        ));
        assert!(!is_increment(
            "UPDATE ledger_abcd_audit SET total = total + 1",
            "ledger_abcd"
        ));
        assert!(!is_increment(
            "INSERT INTO ledger_abcd (total) VALUES (0)",
            "ledger_abcd"
        ));
    }

    #[test]
    fn audit_inserts_parse_literal_writer_sequence_tuples() {
        assert_eq!(
            audit_insert_pairs("INSERT INTO t (writer, seq) VALUES (2, 4)"),
            Some(vec![(2, 4)])
        );
        assert_eq!(
            audit_insert_pairs("insert into t (writer, seq) values (0,1),(0,2)"),
            Some(vec![(0, 1), (0, 2)])
        );
        assert_eq!(
            audit_insert_pairs("INSERT INTO t (seq, writer) VALUES (1, 0)"),
            None
        );
        assert_eq!(
            audit_insert_pairs("INSERT INTO t (writer, seq) VALUES (?, ?)"),
            None
        );
        assert_eq!(
            audit_insert_pairs("INSERT INTO t SELECT * FROM other"),
            None
        );
    }

    #[test]
    fn writer_transcript_audit_accepts_only_its_own_ordered_writes() {
        let names = Names::new("audit-run");
        let calls = contended_writer_calls(&names, 1);
        assert!(writer_calls_contended(&calls, &names, 1));
        assert!(!writer_calls_contended(&calls, &names, 0));

        let mut early_done = contended_writer_calls(&names, 1);
        let done = early_done.pop().unwrap();
        early_done.insert(0, done);
        assert!(!writer_calls_contended(&early_done, &names, 1));

        let mut foreign_done = contended_writer_calls(&names, 1);
        foreign_done.push(done_call(&names, 2));
        assert!(!writer_calls_contended(&foreign_done, &names, 1));

        let mut short = contended_writer_calls(&names, 1);
        short.remove(0);
        assert!(!writer_calls_contended(&short, &names, 1));
    }

    /// A done key in one batch with the writes is not known to follow them.
    #[test]
    fn a_done_key_batched_with_the_writes_did_not_wait_for_them() {
        let names = Names::new("audit-run");
        let mut writes = contended_writer_calls(&names, 1);
        let done = writes.pop().unwrap();
        let batch = |calls: &[common::ObservedFunctionCall]| {
            let (carried, answers): (Vec<_>, Vec<_>) = calls
                .iter()
                .map(|call| {
                    (
                        json!({ "function": call.function_id, "payload": call.arguments }),
                        json!({ "function": call.function_id, "status": "ok", "result": {} }),
                    )
                })
                .unzip();
            vec![
                json!({ "message": { "role": "assistant", "content": [{
                    "type": "function_call", "id": "b", "function_id": "fp::batch",
                    "arguments": { "calls": carried },
                }] } }),
                json!({ "message": {
                    "role": "function_result", "function_call_id": "b", "function_id": "fp::batch",
                    "is_error": false, "details": { "results": answers },
                } }),
            ]
        };
        // The writes in one batch, then the done key on its own.
        let mut after = batch(&writes);
        after.push(json!({ "message": { "role": "assistant", "content": [{
            "type": "function_call", "id": "d",
            "function_id": done.function_id, "arguments": done.arguments,
        }] } }));
        let after = common::unbatched(&json!({ "messages": after }));
        assert!(writer_calls_contended(
            &common::function_calls(&after),
            &names,
            1
        ));
        assert!(!done_key_raced(&after, &names));
        // The done key in the batch of the writes.
        writes.push(done);
        let beside = common::unbatched(&json!({ "messages": batch(&writes) }));
        assert!(writer_calls_contended(
            &common::function_calls(&beside),
            &names,
            1
        ));
        assert!(done_key_raced(&beside, &names));
    }

    #[test]
    fn the_root_may_seed_the_accumulator_but_never_increment() {
        let names = Names::new("root-run");
        let seed = common::ObservedFunctionCall {
            function_id: "database::execute".to_string(),
            arguments: json!({
                "db": DATABASE,
                "sql": format!("INSERT INTO {} (total) VALUES (0)", names.ledger),
            }),
        };
        assert!(root_avoids_increments(&[seed], &names));
        assert!(!root_avoids_increments(&[update_call(&names)], &names));
        assert!(!root_avoids_increments(&[audit_call(&names, 0, 1)], &names));
    }

    #[test]
    fn cases_materialize_reproducibly() {
        let first = crate::scenarios::ScenarioId::ContentionLedger
            .materialize("attempt-a", 313)
            .unwrap();
        let retry = crate::scenarios::ScenarioId::ContentionLedger
            .materialize("attempt-b", 313)
            .unwrap();
        first.validate().unwrap();
        assert_eq!(first.case.case_id, retry.case.case_id);
        assert_eq!(first.case.inputs, retry.case.inputs);
        assert_eq!(first.case.inputs_sha256, retry.case.inputs_sha256);
        assert_ne!(first.spec.prompt, retry.spec.prompt);

        let other_seed = crate::scenarios::ScenarioId::ContentionLedger
            .materialize("attempt-c", 314)
            .unwrap();
        assert_ne!(first.case.case_id, other_seed.case.case_id);

        assert!(first.case.deliverable_contract.capture_before_cleanup);
        assert!(first.case.deliverable_contract.provenance_required);
    }
}
