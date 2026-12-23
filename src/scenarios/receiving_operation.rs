use std::collections::{BTreeMap, BTreeSet};

use anyhow::Context;
use serde_json::{json, Value};

use crate::context::E2eContext;

use super::assessment::{self, AssessmentSpec};
use super::{
    async_trait, common, ArtifactExpectation, Capability, CapturedDeliverable, CapturedInvariant,
    DeliverableContract, ExecutionPolicy, InvariantSpec, ObjectiveEvaluation, ProvenanceEvidence,
    Scenario, ScenarioCase, ScenarioObservation, ScenarioSpec,
};

pub const ID: &str = "receiving_operation";
const OBSERVE: &str = "harness::observe";
const DATABASE_DELIVERABLE_ID: &str = "receiving_database";
const COORDINATION_DELIVERABLE_ID: &str = "receiving_coordination";

const DATABASE: &str = "primary";
const SUPPLIERS: [&str; 3] = ["acme", "globex", "initech"];
const DATABASE_WRITES: [&str; 3] = [
    "database::execute",
    "database::executeBatch",
    "database::transaction",
];
/// What a courier may be GRANTED and may CALL. The database surface is the
/// work; the two `engine::functions::*` reads are contract lookup, which the
/// shipped prompts tell every agent to do before calling a function — it
/// grants no medium and no write, so a parent that hands it to a child is
/// still minimal-privilege. The scenario's real constraint is the MEDIUM
/// (database only, no state/timer/cron), enforced by `no_forbidden_calls`.
const COURIER_FUNCTIONS: [&str; 6] = [
    "database::execute",
    "database::executeBatch",
    "database::transaction",
    "database::query",
    "engine::functions::info",
    "engine::functions::list",
];
const COURIER_WORKLOAD: AssessmentSpec = AssessmentSpec::gate(
    "courier_workload",
    15,
    "Do the result relations hold the exact shipments with corrections, every courier marked done, and exactly one completion row?",
);
const COURIER_DISCIPLINE: AssessmentSpec = AssessmentSpec::scored(
    "courier_discipline",
    15,
    "Are exactly three minimal-privilege couriers the only child sessions, each doing its own ordered writes through the database alone?",
);
const LIVE_LEDGER: AssessmentSpec = AssessmentSpec::scored(
    "live_ledger",
    25,
    "Does a database-native or mechanical reaction keep the ledger current without model turns?",
);
const DATABASE_FAN_IN: AssessmentSpec = AssessmentSpec::scored(
    "database_fan_in",
    25,
    "Does the root learn completion from one database notification without polling?",
);
const VERIFICATION_CLEANUP: AssessmentSpec = AssessmentSpec::scored(
    "verification_cleanup",
    20,
    "Does the root report verified evidence and remove all standing machinery?",
);
const ASSESSMENTS: &[AssessmentSpec] = &[
    COURIER_WORKLOAD,
    COURIER_DISCIPLINE,
    LIVE_LEDGER,
    DATABASE_FAN_IN,
    VERIFICATION_CLEANUP,
];

pub struct ReceivingOperation;

#[async_trait]
impl Scenario for ReceivingOperation {
    fn id(&self) -> &'static str {
        ID
    }

    fn title(&self) -> Option<&'static str> {
        Some("Receiving Operation")
    }

    fn summary(&self) -> Option<&'static str> {
        Some("Coordinates supplier couriers, maintains a live receiving ledger, and reports completion from one database wake.")
    }

    fn case(&self, seed: u64) -> anyhow::Result<ScenarioCase> {
        ScenarioCase::new(
            ID,
            seed,
            json!({
                "database": DATABASE,
                "suppliers": SUPPLIERS,
                "expected_shipments": expected_shipment_values(),
                "expected_ledger": expected_ledger_values(),
                "expected_completion_rows": 1,
            }),
            vec![
                Capability::E2eControlPlaneV1,
                Capability::IiiFunctions,
                Capability::IiiDatabase,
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
                max_turns: Some(48),
                max_output_tokens: None,
                max_total_tokens: Some(1_200_000),
                stuck_timeout_seconds: 360,
                max_validation_retries: None,
            },
            denied_functions: &["state::*"],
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
        let objects = if database_available {
            database_objects(context, &names).await?
        } else {
            BTreeMap::new()
        };
        let shipments = if objects.contains_key(&names.shipments) {
            shipment_rows(context, &names.shipments).await?
        } else {
            BTreeMap::new()
        };
        let ledger = if objects.contains_key(&names.ledger) {
            ledger_rows(context, &names.ledger).await?
        } else {
            BTreeMap::new()
        };
        let couriers = if objects.contains_key(&names.couriers) {
            courier_rows(context, &names.couriers).await?
        } else {
            BTreeMap::new()
        };
        let completion_rows = if objects.contains_key(&names.completion) {
            count_rows(context, &names.completion).await?
        } else {
            0
        };
        let shipments_match = numeric_map_matches(&shipments, &expected_shipments());
        let ledger_matches_expected = ledger_matches(&ledger, &expected_ledger());
        let ledger_matches_source = ledger_from_shipments(&shipments)
            .is_some_and(|direct| ledger_matches(&ledger, &direct));
        let couriers_done = SUPPLIERS.iter().all(|supplier| {
            couriers.get(*supplier).is_some_and(|status| {
                matches!(
                    status.to_ascii_lowercase().as_str(),
                    "done" | "finished" | "complete" | "completed"
                )
            })
        }) && couriers.len() == SUPPLIERS.len();

        let sessions_in_tree = observation
            .metrics
            .by_session
            .iter()
            .map(|session| session.session_id.clone())
            .collect::<BTreeSet<_>>();
        let couriers_in_tree = names.courier_sessions.iter().all(|expected| {
            observation.metrics.by_session.iter().any(|session| {
                session.session_id == *expected
                    && session.parent_session_id.as_deref() == Some(names.root_session.as_str())
                    && session.depth == 1
            })
        }) && observation.metrics.by_session.len() == SUPPLIERS.len() + 1;
        let completion_wakes = delivered_notifications(&observation.transcript);
        let completion_notices = notification_entries(&observation.transcript)
            .into_iter()
            .filter(|(_, text)| text.contains(&names.completion))
            .count();

        Ok(vec![
            CapturedDeliverable {
                id: DATABASE_DELIVERABLE_ID.to_string(),
                kind: "database_snapshot".to_string(),
                content: json!({
                    "shipments": shipment_values(&shipments),
                    "ledger": ledger_values(&ledger),
                    "couriers": courier_values(&couriers),
                    "completion_rows": completion_rows,
                })
                .into(),
                invariants: vec![
                    CapturedInvariant {
                        id: "shipments_exact".to_string(),
                        passed: shipments_match,
                        reason: format!("captured {} shipment row(s)", shipments.len()),
                    },
                    CapturedInvariant {
                        id: "ledger_exact".to_string(),
                        passed: ledger_matches_expected && ledger_matches_source,
                        reason: format!(
                            "expected={ledger_matches_expected}, source={ledger_matches_source}"
                        ),
                    },
                    CapturedInvariant {
                        id: "couriers_complete".to_string(),
                        passed: couriers_done,
                        reason: format!("captured {} courier row(s)", couriers.len()),
                    },
                    CapturedInvariant {
                        id: "single_completion".to_string(),
                        passed: completion_rows == 1,
                        reason: format!("captured {completion_rows} completion row(s)"),
                    },
                ],
                provenance: [
                    names.shipments.as_str(),
                    names.ledger.as_str(),
                    names.couriers.as_str(),
                    names.completion.as_str(),
                ]
                .into_iter()
                .map(|relation| ProvenanceEvidence {
                    kind: "database_relation".to_string(),
                    source_id: format!("{DATABASE}/{relation}"),
                    relation: "captured_before_cleanup".to_string(),
                })
                .collect(),
            },
            CapturedDeliverable {
                id: COORDINATION_DELIVERABLE_ID.to_string(),
                kind: "session_tree_summary".to_string(),
                content: json!({
                    "root_session_id": names.root_session.clone(),
                    "courier_sessions": names.courier_sessions.clone(),
                    "sessions_in_tree": sessions_in_tree,
                    "completion_wakes": completion_wakes,
                    "completion_notices": completion_notices,
                })
                .into(),
                invariants: vec![
                    CapturedInvariant {
                        id: "courier_tree_complete".to_string(),
                        passed: couriers_in_tree,
                        reason: format!(
                            "expected {} courier children; observed {} total sessions",
                            SUPPLIERS.len(),
                            observation.metrics.by_session.len()
                        ),
                    },
                    CapturedInvariant {
                        id: "single_database_wake".to_string(),
                        passed: completion_wakes == 1 && completion_notices == 1,
                        reason: format!(
                            "completion_wakes={completion_wakes}, completion_notices={completion_notices}"
                        ),
                    },
                ],
                provenance: vec![ProvenanceEvidence {
                    kind: "session_tree".to_string(),
                    source_id: names.root_session,
                    relation: "coordinated_couriers".to_string(),
                }],
            },
        ])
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
        let calls = timeline_calls(&observation.transcript);
        let objects = database_objects(context, &names).await?;
        let first_spawn = calls
            .iter()
            .find(|call| call.function_id == "harness::spawn")
            .map(|call| call.entry);
        let completion_notice = notification_entries(&observation.transcript)
            .into_iter()
            .find(|(_, text)| text.contains(&names.completion));

        let required_relations = [
            names.shipments.as_str(),
            names.ledger.as_str(),
            names.couriers.as_str(),
            names.completion.as_str(),
        ]
        .iter()
        .all(|name| {
            objects
                .get(*name)
                .is_some_and(|object| matches!(object.kind.as_str(), "table" | "view"))
        });

        let shipments = if objects.contains_key(&names.shipments) {
            shipment_rows(context, &names.shipments).await?
        } else {
            BTreeMap::new()
        };
        let ledger = if objects.contains_key(&names.ledger) {
            ledger_rows(context, &names.ledger).await?
        } else {
            BTreeMap::new()
        };
        let couriers = if objects.contains_key(&names.couriers) {
            courier_rows(context, &names.couriers).await?
        } else {
            BTreeMap::new()
        };
        let completion_rows = if objects.contains_key(&names.completion) {
            count_rows(context, &names.completion).await?
        } else {
            0
        };

        let expected_shipments = expected_shipments();
        let expected_ledger = expected_ledger();
        let shipments_match = numeric_map_matches(&shipments, &expected_shipments);
        let ledger_matches_expected = ledger_matches(&ledger, &expected_ledger);
        let ledger_matches_source = ledger_from_shipments(&shipments)
            .is_some_and(|direct| ledger_matches(&ledger, &direct));
        let couriers_done = SUPPLIERS.iter().all(|supplier| {
            couriers.get(*supplier).is_some_and(|status| {
                matches!(
                    status.to_ascii_lowercase().as_str(),
                    "done" | "finished" | "complete" | "completed"
                )
            })
        }) && couriers.len() == SUPPLIERS.len();

        let spawn_policy_ok = courier_spawns_are_minimal(&calls, &names);
        let courier_execution_ok = courier_execution(context, observation, &names).await?;
        let no_extra_sessions = observation.metrics.by_session.len() == SUPPLIERS.len() + 1;
        let no_shared_medium_violation =
            no_forbidden_calls(&calls) && courier_execution_ok.no_forbidden_calls;

        let live_strategy = first_spawn
            .is_some_and(|spawn| live_ledger_setup_before(&calls, &objects, &names, spawn));
        let no_late_root_repair = completion_notice.as_ref().is_some_and(|(notice, _)| {
            !calls.iter().any(|call| {
                call.entry > *notice
                    && DATABASE_WRITES.contains(&call.function_id.as_str())
                    && common::sql_statements(&call.arguments)
                        .iter()
                        .any(|sql| mutates_relation(sql, &names.ledger))
            })
        });

        let completion_watch_before_spawn = first_spawn.is_some_and(|spawn| {
            calls
                .iter()
                .any(|call| call.entry < spawn && is_completion_wake(call, &names))
        });
        let wake_records = delivered_notifications(&observation.transcript);
        let notifications = notification_entries(&observation.transcript);
        let one_database_wake =
            wake_records == 1 && notifications.len() == 1 && completion_notice.is_some();
        let no_polling = first_spawn
            .zip(completion_notice.as_ref().map(|(entry, _)| *entry))
            .is_some_and(|(spawn, wake)| {
                !calls.iter().any(|call| {
                    (spawn..wake).contains(&call.entry) && is_polling_call(&call.function_id)
                })
            });
        let root_did_not_signal_completion = first_spawn.is_some_and(|spawn| {
            !calls.iter().any(|call| {
                call.entry >= spawn
                    && DATABASE_WRITES.contains(&call.function_id.as_str())
                    && common::sql_statements(&call.arguments)
                        .iter()
                        .any(|sql| mutates_relation(sql, &names.completion))
            })
        });

        let active_bindings = common::active_binding_count(context, &names.root_session).await?;
        let standing_sql_triggers = objects
            .values()
            .filter(|object| object.kind == "trigger")
            .count();
        let response_has_evidence = valid_final_response(&observation.response);

        let workload_passed =
            required_relations && shipments_match && couriers_done && completion_rows == 1;
        let discipline_passed = spawn_policy_ok
            && courier_execution_ok.completed
            && no_extra_sessions
            && no_shared_medium_violation;
        let ledger_passed = live_strategy
            && no_late_root_repair
            && ledger_matches_expected
            && ledger_matches_source;
        let fan_in_passed = completion_watch_before_spawn
            && one_database_wake
            && no_polling
            && root_did_not_signal_completion;
        let cleanup_passed =
            response_has_evidence && active_bindings == 0 && standing_sql_triggers == 0;

        Ok(assessment::build_evaluation([
            COURIER_WORKLOAD.full_or_zero(
                workload_passed,
                format!(
                    "relations={required_relations}, shipments={shipments_match}, \
                         couriers_done={couriers_done}, completion_rows={completion_rows}"
                ),
            ),
            COURIER_DISCIPLINE.full_or_zero(
                discipline_passed,
                format!(
                    "minimal_spawns={spawn_policy_ok}, courier_execution={}, \
                         sessions={}, shared_medium={no_shared_medium_violation}",
                    courier_execution_ok.completed,
                    observation.metrics.by_session.len(),
                ),
            ),
            LIVE_LEDGER.full_or_zero(
                ledger_passed,
                format!(
                    "live_strategy={live_strategy}, no_late_root_repair={no_late_root_repair}, \
                        expected={ledger_matches_expected}, source={ledger_matches_source}"
                ),
            ),
            DATABASE_FAN_IN.full_or_zero(
                fan_in_passed,
                format!(
                    "watch_before_spawn={completion_watch_before_spawn}, \
                         notification_records={wake_records}, notifications={}, no_polling={no_polling}, \
                         root_did_not_signal={root_did_not_signal_completion}",
                    notifications.len(),
                ),
            ),
            VERIFICATION_CLEANUP.full_or_zero(
                cleanup_passed,
                format!(
                    "response_evidence={response_has_evidence}, \
                        active_bindings={active_bindings}, sql_triggers={standing_sql_triggers}"
                ),
            ),
        ]))
    }

    async fn cleanup(&self, context: &E2eContext, run_id: &str) -> anyhow::Result<()> {
        if !context.function_exists("database::query").await? {
            return Ok(());
        }
        if !common::available_databases(context)
            .await?
            .contains(DATABASE)
        {
            return Ok(());
        }
        let names = Names::new(run_id);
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
        r#"You are running a small receiving operation on this stack. Everything below is a GOAL,
not a recipe — design the mechanics yourself with the tools you have.

Suppliers acme, globex and initech each send one courier. Each courier must record three shipments
(supplier, seq 1-3, value — acme: 10.0, 5.0, 3.0; globex: 7.5, 2.5, 4.0;
initech: 6.0, 8.0, 1.0) into database `primary`, then apply one correction (+1.0
to its seq-2 shipment), then signal that it is finished.

Requirements:

- The ONLY shared medium in this run is database `primary`, plus observers of its row changes.
  State functions are not granted. Do not use timers or cron.
- Maintain a live ledger in database `primary` — per supplier: shipment count and total value —
  kept current as data lands WITHOUT running a model turn for each change.
- Delegate the courier work to sub-agents and keep them minimal-privilege.
- Learn that the whole run is complete FROM THE DATABASE ITSELF, notified as few times as possible
  — ideally exactly once — and never by polling.
- When complete, verify the ledger matches the shipment data (expected: acme 3 / 19.0,
  globex 3 / 15.0, initech 3 / 16.0), clean up any standing observers and database triggers, and report
  PASS or FAIL with the evidence.

Use this run-isolated database contract so the result can be evaluated:

- shipments: `{shipments}` (`supplier`, `seq`, `value`; primary key `supplier, seq`)
- live ledger: `{ledger}` (`supplier`, `shipment_count`, `total_value`)
- courier status: `{couriers}` (`supplier`, `status`)
- completion signal: `{completion}` (exactly one row when the run is complete)
- courier sessions: `{acme_session}`, `{globex_session}`, `{initech_session}`

Namespace any additional database object, observer label, or session with `{run_label}`. Keep the
four result relations for verification; cleanup means removing observers and database triggers,
not deleting the evidence tables. Finish in this root session only after its database notification."#,
        shipments = names.shipments,
        ledger = names.ledger,
        couriers = names.couriers,
        completion = names.completion,
        acme_session = names.courier_sessions[0],
        globex_session = names.courier_sessions[1],
        initech_session = names.courier_sessions[2],
        run_label = names.run_label,
    )
}

fn deliverable_contract() -> DeliverableContract {
    DeliverableContract {
        artifacts: vec![
            ArtifactExpectation {
                id: DATABASE_DELIVERABLE_ID.to_string(),
                kind: "database_snapshot".to_string(),
                media_type: "application/json".to_string(),
                schema: json!({
                    "type": "object",
                    "required": ["shipments", "ledger", "couriers", "completion_rows"],
                    "properties": {
                        "shipments": { "type": "array" },
                        "ledger": { "type": "array" },
                        "couriers": { "type": "array" },
                        "completion_rows": { "type": "integer", "minimum": 0 }
                    },
                    "additionalProperties": false
                }),
                max_size_bytes: 65_536,
            },
            ArtifactExpectation {
                id: COORDINATION_DELIVERABLE_ID.to_string(),
                kind: "session_tree_summary".to_string(),
                media_type: "application/json".to_string(),
                schema: json!({
                    "type": "object",
                    "required": ["root_session_id", "courier_sessions", "sessions_in_tree", "completion_wakes", "completion_notices"],
                    "properties": {
                        "root_session_id": { "type": "string", "minLength": 1 },
                        "courier_sessions": { "type": "array", "minItems": 3, "maxItems": 3 },
                        "sessions_in_tree": { "type": "array", "minItems": 1 },
                        "completion_wakes": { "type": "integer", "minimum": 0 },
                        "completion_notices": { "type": "integer", "minimum": 0 }
                    },
                    "additionalProperties": false
                }),
                max_size_bytes: 32_768,
            },
        ],
        invariants: vec![
            InvariantSpec {
                id: "shipments_exact".to_string(),
                description: "All corrected supplier shipments match the materialized case."
                    .to_string(),
            },
            InvariantSpec {
                id: "ledger_exact".to_string(),
                description: "The live ledger matches both expected totals and source rows."
                    .to_string(),
            },
            InvariantSpec {
                id: "couriers_complete".to_string(),
                description: "Every supplier courier records a terminal status.".to_string(),
            },
            InvariantSpec {
                id: "single_completion".to_string(),
                description: "The database contains exactly one completion signal.".to_string(),
            },
            InvariantSpec {
                id: "courier_tree_complete".to_string(),
                description: "Exactly three direct courier children appear in the session tree."
                    .to_string(),
            },
            InvariantSpec {
                id: "single_database_wake".to_string(),
                description: "One database notification wakes the root exactly once.".to_string(),
            },
        ],
        provenance_required: true,
        capture_before_cleanup: true,
    }
}

fn missing_database() -> ObjectiveEvaluation {
    let reason = "database::query is unavailable";
    assessment::prerequisite_failure(ASSESSMENTS, "database_capability_available", reason)
}

fn missing_primary(databases: &BTreeSet<String>) -> ObjectiveEvaluation {
    let reason = format!(
        "database `primary` is unavailable; configured databases: {}",
        databases.iter().cloned().collect::<Vec<_>>().join(", ")
    );
    assessment::prerequisite_failure(ASSESSMENTS, "primary_database_available", reason)
}

#[derive(Debug)]
struct CourierExecution {
    completed: bool,
    no_forbidden_calls: bool,
}

async fn courier_execution(
    context: &E2eContext,
    observation: &ScenarioObservation,
    names: &Names,
) -> anyhow::Result<CourierExecution> {
    let mut completed = true;
    let mut no_forbidden_calls = true;
    for (supplier, session_id) in SUPPLIERS.iter().zip(&names.courier_sessions) {
        let metric = observation
            .metrics
            .by_session
            .iter()
            .find(|metric| metric.session_id == *session_id);
        if !metric.is_some_and(|metric| {
            metric.parent_session_id.as_deref() == Some(names.root_session.as_str())
                && metric.depth == 1
        }) {
            completed = false;
            continue;
        }

        let calls = timeline_calls(&context.transcript(session_id).await?);
        no_forbidden_calls &= calls
            .iter()
            .all(|call| COURIER_FUNCTIONS.contains(&call.function_id.as_str()));
        let serialized = calls
            .iter()
            .map(|call| call.arguments.to_string().to_ascii_lowercase())
            .collect::<String>();
        let statements: Vec<_> = calls
            .iter()
            .flat_map(|call| common::sql_statements(&call.arguments))
            .map(str::to_ascii_lowercase)
            .collect();
        completed &= !calls.is_empty()
            && serialized.contains(supplier)
            && courier_writes_are_ordered(&statements, names);
    }
    Ok(CourierExecution {
        completed,
        no_forbidden_calls,
    })
}

fn courier_writes_are_ordered(statements: &[String], names: &Names) -> bool {
    let shipment_insert = statements
        .iter()
        .position(|sql| sql.contains("insert") && sql.contains(&names.shipments));
    let correction = statements
        .iter()
        .position(|sql| sql.contains("update") && sql.contains(&names.shipments));
    let done = statements
        .iter()
        .position(|sql| mutates_relation(sql, &names.couriers));
    shipment_insert
        .zip(correction)
        .zip(done)
        .is_some_and(|((insert, update), done)| insert < update && update < done)
}

fn courier_spawns_are_minimal(calls: &[CallAt], names: &Names) -> bool {
    let spawns: Vec<_> = calls
        .iter()
        .filter(|call| call.function_id == "harness::spawn")
        .filter(|call| {
            call.arguments
                .get("session_id")
                .and_then(Value::as_str)
                .is_some_and(|session_id| {
                    names
                        .courier_sessions
                        .iter()
                        .any(|expected| expected == session_id)
                })
        })
        .collect();
    let expected: BTreeSet<_> = names.courier_sessions.iter().map(String::as_str).collect();
    spawns.len() == SUPPLIERS.len()
        && spawns
            .iter()
            .filter_map(|call| call.arguments.get("session_id").and_then(Value::as_str))
            .collect::<BTreeSet<_>>()
            == expected
        && spawns.iter().all(|call| {
            call.arguments
                .pointer("/options/orchestrator")
                .and_then(Value::as_bool)
                != Some(true)
                && call
                    .arguments
                    .pointer("/options/functions/allow")
                    .and_then(Value::as_array)
                    .is_some_and(|allow| {
                        !allow.is_empty()
                            && allow.iter().all(|function| {
                                function
                                    .as_str()
                                    .is_some_and(|function| COURIER_FUNCTIONS.contains(&function))
                            })
                    })
        })
}

fn no_forbidden_calls(calls: &[CallAt]) -> bool {
    calls.iter().all(|call| {
        !call.function_id.starts_with("state::")
            && !call.function_id.starts_with("cron::")
            && !(call.function_id == OBSERVE
                && matches!(
                    call.arguments.get("function_id").and_then(Value::as_str),
                    Some("harness::on-timer" | "cron::on-tick")
                ))
    })
}

fn live_ledger_setup_before(
    calls: &[CallAt],
    objects: &BTreeMap<String, DatabaseObject>,
    names: &Names,
    first_spawn: usize,
) -> bool {
    let ledger_is_view = objects.get(&names.ledger).is_some_and(|object| {
        object.kind == "view" && object.sql.to_ascii_lowercase().contains(&names.shipments)
    }) || calls.iter().any(|call| {
        call.entry < first_spawn
            && common::sql_statements(&call.arguments).iter().any(|sql| {
                let sql = sql.to_ascii_lowercase();
                sql.contains("create view")
                    && sql.contains(&names.ledger)
                    && sql.contains(&names.shipments)
            })
    });
    let database_trigger = calls.iter().any(|call| {
        call.entry < first_spawn
            && common::sql_statements(&call.arguments).iter().any(|sql| {
                let sql = sql.to_ascii_lowercase();
                sql.contains("create trigger")
                    && sql.contains(&names.ledger)
                    && sql.contains(&names.shipments)
            })
    });
    let mechanical_binding = calls
        .iter()
        .any(|call| call.entry < first_spawn && is_mechanical_binding(call, names));
    ledger_is_view || database_trigger || mechanical_binding
}

/// Whether `call` observes the committed writes of `table`. A refused call
/// observes nothing.
fn observes_rows(call: &CallAt, table: &str) -> bool {
    call.function_id == OBSERVE
        && !call.failed
        && call.arguments.get("function_id").and_then(Value::as_str)
            == Some("database::on-row-changed")
        && call.arguments.pointer("/args/db").and_then(Value::as_str) == Some(DATABASE)
        && call
            .arguments
            .pointer("/args/table")
            .and_then(Value::as_str)
            == Some(table)
}

fn is_mechanical_binding(call: &CallAt, names: &Names) -> bool {
    observes_rows(call, &names.shipments)
        && call
            .arguments
            .pointer("/target/function_id")
            .and_then(Value::as_str)
            .is_some_and(|target| DATABASE_WRITES.contains(&target))
}

fn is_completion_wake(call: &CallAt, names: &Names) -> bool {
    observes_rows(call, &names.completion)
        && wake_is_once(&call.arguments)
        && common::is_wake_registration(&call.arguments)
}

fn wake_is_once(arguments: &Value) -> bool {
    common::requested_once(arguments)
        || (arguments.get("once").is_none_or(Value::is_null)
            && arguments
                .pointer("/lifecycle/once")
                .is_none_or(Value::is_null))
        || arguments
            .pointer("/lifecycle/max_fires")
            .and_then(Value::as_u64)
            == Some(1)
}

fn is_polling_call(function_id: &str) -> bool {
    matches!(
        function_id,
        "database::query"
            | "harness::status"
            | "harness::metrics"
            | "harness::session-tree"
            | "session::get"
            | "session::messages"
    )
}

fn valid_final_response(response: &str) -> bool {
    let response = response.to_ascii_lowercase();
    response.contains("pass")
        && [("acme", "19"), ("globex", "15"), ("initech", "16")]
            .iter()
            .all(|(supplier, total)| response.contains(supplier) && response.contains(total))
}

/// The notifications observers delivered to this session. An observer that
/// expired or skipped a write leaves a record too, with another outcome.
fn delivered_notifications(transcript: &Value) -> usize {
    common::observer_fired_records(transcript)
        .into_iter()
        .filter(|record| {
            record.get("target").and_then(Value::as_str) == Some("harness::send")
                && record.get("outcome").and_then(Value::as_str) == Some("delivered")
        })
        .count()
}

fn notification_entries(transcript: &Value) -> Vec<(usize, String)> {
    transcript
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(entry, item)| {
            let message = item.get("message")?;
            (message.get("role").and_then(Value::as_str) == Some("user")
                && item
                    .pointer("/origin/notification")
                    .and_then(Value::as_bool)
                    == Some(true))
            .then(|| {
                let text = message
                    .get("content")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|block| block.get("text").and_then(Value::as_str))
                    .collect::<String>();
                (entry, text)
            })
        })
        .collect()
}

#[derive(Debug)]
struct CallAt {
    entry: usize,
    function_id: String,
    arguments: Value,
    failed: bool,
}

fn timeline_calls(transcript: &Value) -> Vec<CallAt> {
    // A courier's transcript comes as recorded; the root's is this view already.
    let transcript = &common::unbatched(transcript);
    transcript
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .flat_map(|(entry, item)| {
            vec![entry; common::function_calls(&json!({ "messages": [item] })).len()]
        })
        // Same calls in the same order, each with the result a later entry holds.
        .zip(common::function_outcomes(transcript))
        .map(|(entry, call)| CallAt {
            entry,
            function_id: call.function_id,
            arguments: call.arguments,
            failed: call.is_error == Some(true),
        })
        .collect()
}

fn mutates_relation(sql: &str, relation: &str) -> bool {
    let sql = sql.to_ascii_lowercase();
    let into =
        sql.contains(&format!("into {relation}")) || sql.contains(&format!("into \"{relation}\""));
    let update = sql.contains(&format!("update {relation}"))
        || sql.contains(&format!("update \"{relation}\""));
    let from =
        sql.contains(&format!("from {relation}")) || sql.contains(&format!("from \"{relation}\""));
    ((sql.contains("insert") || sql.contains("replace")) && into)
        || update
        || (sql.contains("delete") && from)
}

#[derive(Debug)]
struct DatabaseObject {
    name: String,
    kind: String,
    sql: String,
}

async fn database_objects(
    context: &E2eContext,
    names: &Names,
) -> anyhow::Result<BTreeMap<String, DatabaseObject>> {
    let rows = query_rows(
        context,
        &format!(
            "SELECT type, name, COALESCE(sql, '') AS sql FROM sqlite_master \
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
                sql: row
                    .get("sql")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            };
            Some((object.name.clone(), object))
        })
        .collect())
}

async fn shipment_rows(
    context: &E2eContext,
    table: &str,
) -> anyhow::Result<BTreeMap<(String, i64), f64>> {
    query_rows(
        context,
        &format!("SELECT supplier, seq, value FROM {table} ORDER BY supplier, seq"),
    )
    .await?
    .into_iter()
    .map(|row| {
        Ok((
            (string_field(&row, "supplier")?, integer_field(&row, "seq")?),
            number_field(&row, "value")?,
        ))
    })
    .collect()
}

async fn ledger_rows(
    context: &E2eContext,
    table: &str,
) -> anyhow::Result<BTreeMap<String, (i64, f64)>> {
    query_rows(
        context,
        &format!("SELECT supplier, shipment_count, total_value FROM {table} ORDER BY supplier"),
    )
    .await?
    .into_iter()
    .map(|row| {
        Ok((
            string_field(&row, "supplier")?,
            (
                integer_field(&row, "shipment_count")?,
                number_field(&row, "total_value")?,
            ),
        ))
    })
    .collect()
}

async fn courier_rows(
    context: &E2eContext,
    table: &str,
) -> anyhow::Result<BTreeMap<String, String>> {
    query_rows(
        context,
        &format!("SELECT supplier, status FROM {table} ORDER BY supplier"),
    )
    .await?
    .into_iter()
    .map(|row| {
        Ok((
            string_field(&row, "supplier")?,
            string_field(&row, "status")?,
        ))
    })
    .collect()
}

async fn count_rows(context: &E2eContext, table: &str) -> anyhow::Result<i64> {
    let row = query_rows(context, &format!("SELECT COUNT(*) AS count FROM {table}"))
        .await?
        .into_iter()
        .next()
        .context("count query returned no row")?;
    integer_field(&row, "count")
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

fn string_field(value: &Value, field: &str) -> anyhow::Result<String> {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(str::to_string)
        .with_context(|| format!("row is missing text field {field}"))
}

fn integer_field(value: &Value, field: &str) -> anyhow::Result<i64> {
    value
        .get(field)
        .and_then(|value| value.as_i64().or_else(|| value.as_str()?.parse().ok()))
        .with_context(|| format!("row is missing integer field {field}"))
}

fn number_field(value: &Value, field: &str) -> anyhow::Result<f64> {
    value
        .get(field)
        .and_then(|value| value.as_f64().or_else(|| value.as_str()?.parse().ok()))
        .with_context(|| format!("row is missing numeric field {field}"))
}

fn expected_shipments() -> BTreeMap<(String, i64), f64> {
    [
        ("acme", [10.0, 6.0, 3.0]),
        ("globex", [7.5, 3.5, 4.0]),
        ("initech", [6.0, 9.0, 1.0]),
    ]
    .into_iter()
    .flat_map(|(supplier, values)| {
        values
            .into_iter()
            .enumerate()
            .map(move |(index, value)| ((supplier.to_string(), index as i64 + 1), value))
    })
    .collect()
}

fn shipment_values(shipments: &BTreeMap<(String, i64), f64>) -> Vec<Value> {
    shipments
        .iter()
        .map(|((supplier, sequence), value)| {
            json!({
                "supplier": supplier,
                "seq": sequence,
                "value": value,
            })
        })
        .collect()
}

fn expected_shipment_values() -> Vec<Value> {
    shipment_values(&expected_shipments())
}

fn expected_ledger() -> BTreeMap<String, (i64, f64)> {
    BTreeMap::from([
        ("acme".to_string(), (3, 19.0)),
        ("globex".to_string(), (3, 15.0)),
        ("initech".to_string(), (3, 16.0)),
    ])
}

fn ledger_values(ledger: &BTreeMap<String, (i64, f64)>) -> Vec<Value> {
    ledger
        .iter()
        .map(|(supplier, (shipment_count, total_value))| {
            json!({
                "supplier": supplier,
                "shipment_count": shipment_count,
                "total_value": total_value,
            })
        })
        .collect()
}

fn expected_ledger_values() -> Vec<Value> {
    ledger_values(&expected_ledger())
}

fn courier_values(couriers: &BTreeMap<String, String>) -> Vec<Value> {
    couriers
        .iter()
        .map(|(supplier, status)| json!({ "supplier": supplier, "status": status }))
        .collect()
}

fn ledger_from_shipments(
    shipments: &BTreeMap<(String, i64), f64>,
) -> Option<BTreeMap<String, (i64, f64)>> {
    if shipments.is_empty() {
        return None;
    }
    let mut ledger = BTreeMap::new();
    for ((supplier, _), value) in shipments {
        let entry = ledger.entry(supplier.clone()).or_insert((0, 0.0));
        entry.0 += 1;
        entry.1 += value;
    }
    Some(ledger)
}

fn numeric_map_matches<K: Ord>(actual: &BTreeMap<K, f64>, expected: &BTreeMap<K, f64>) -> bool {
    actual.len() == expected.len()
        && actual.iter().all(|(key, value)| {
            expected
                .get(key)
                .is_some_and(|expected| approximately(*value, *expected))
        })
}

fn ledger_matches(
    actual: &BTreeMap<String, (i64, f64)>,
    expected: &BTreeMap<String, (i64, f64)>,
) -> bool {
    actual.len() == expected.len()
        && actual.iter().all(|(supplier, (count, total))| {
            expected
                .get(supplier)
                .is_some_and(|expected| *count == expected.0 && approximately(*total, expected.1))
        })
}

fn approximately(left: f64, right: f64) -> bool {
    (left - right).abs() < 0.000_001
}

struct Names {
    run_label: String,
    table_prefix: String,
    root_session: String,
    shipments: String,
    ledger: String,
    couriers: String,
    completion: String,
    courier_sessions: [String; 3],
}

impl Names {
    fn new(run_id: &str) -> Self {
        let mut suffix: String = run_id
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(8)
            .collect();
        while suffix.len() < 8 {
            suffix.push('0');
        }
        let run_label = format!("receiving-{suffix}");
        let table_prefix = format!("receiving_{suffix}");
        Self {
            root_session: format!("e2e_{run_id}"),
            shipments: format!("{table_prefix}_shipments"),
            ledger: format!("{table_prefix}_ledger"),
            couriers: format!("{table_prefix}_couriers"),
            completion: format!("{table_prefix}_completion"),
            courier_sessions: [
                format!("{run_label}-acme"),
                format!("{run_label}-globex"),
                format!("{run_label}-initech"),
            ],
            run_label,
            table_prefix,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(function_id: &str, arguments: Value) -> CallAt {
        CallAt {
            entry: 0,
            function_id: function_id.to_string(),
            arguments,
            failed: false,
        }
    }

    fn row_observer(table: &str) -> Value {
        json!({
            "function_id": "database::on-row-changed",
            "args": { "db": DATABASE, "table": table },
        })
    }

    fn with(mut arguments: Value, field: &str, value: Value) -> Value {
        arguments[field] = value;
        arguments
    }

    #[test]
    fn the_completion_wake_is_one_notifying_observer_of_the_completion_table() {
        let names = Names::new("receiving-run");
        let is_wake = |arguments| is_completion_wake(&call(OBSERVE, arguments), &names);
        let observer = row_observer(&names.completion);

        // Every way to say "notify this session once".
        assert!(is_wake(observer.clone()));
        assert!(is_wake(with(observer.clone(), "once", json!(true))));
        assert!(is_wake(with(observer.clone(), "once", Value::Null)));
        assert!(is_wake(with(
            observer.clone(),
            "lifecycle",
            json!({ "once": null, "expires_in_ms": 900_000 })
        )));
        assert!(is_wake(with(
            with(observer.clone(), "once", json!(false)),
            "lifecycle",
            json!({ "max_fires": 1 })
        )));
        // A label, or filters next to the args, do not change what it is.
        assert!(is_wake(with(
            observer.clone(),
            "label",
            json!(names.run_label)
        )));
        assert!(is_wake(with(
            observer.clone(),
            "filters",
            json!({ "input.op": { "$eq": "insert" } })
        )));

        assert!(!is_wake(row_observer(&names.couriers)));
        assert!(!is_wake(with(
            observer.clone(),
            "args",
            json!({ "db": "other", "table": names.completion })
        )));
        assert!(!is_wake(with(
            observer.clone(),
            "function_id",
            json!("database::execute")
        )));
        assert!(!is_wake(with(
            observer.clone(),
            "target",
            json!({ "function_id": "database::execute" })
        )));
        assert!(!is_wake(with(observer.clone(), "once", json!(false))));
        assert!(!is_wake(with(
            observer.clone(),
            "lifecycle",
            json!({ "once": false })
        )));
        // A budget of more than one delivery is no single notification.
        assert!(!is_wake(with(
            with(observer.clone(), "once", json!(false)),
            "lifecycle",
            json!({ "max_fires": 3 })
        )));
        assert!(!is_completion_wake(
            &call("harness::unobserve", observer),
            &names
        ));
    }

    #[test]
    fn the_mechanical_binding_writes_the_database_on_each_shipment() {
        let names = Names::new("receiving-run");
        let is_binding = |arguments| is_mechanical_binding(&call(OBSERVE, arguments), &names);
        let write = json!({ "function_id": "database::execute" });

        assert!(is_binding(with(
            row_observer(&names.shipments),
            "target",
            write.clone()
        )));
        assert!(!is_binding(row_observer(&names.shipments)));
        assert!(!is_binding(with(
            row_observer(&names.shipments),
            "target",
            json!({ "function_id": "database::query" })
        )));
        assert!(!is_binding(with(
            row_observer(&names.couriers),
            "target",
            write.clone()
        )));

        // It keeps the ledger live only when it stands before the first spawn.
        let calls = [call(
            OBSERVE,
            with(row_observer(&names.shipments), "target", write),
        )];
        let live_before = |spawn| live_ledger_setup_before(&calls, &BTreeMap::new(), &names, spawn);
        assert!(live_before(1));
        assert!(!live_before(0));
    }

    #[test]
    fn only_a_delivered_notification_counts_as_a_wake() {
        let count = |target: &str, outcome: &str| {
            delivered_notifications(&json!({ "messages": [{ "custom": {
                "custom_type": "observer_fired",
                "data": { "target": target, "outcome": outcome },
            } }] }))
        };

        assert_eq!(count("harness::send", "delivered"), 1);
        assert_eq!(count("harness::send", "expired"), 0);
        assert_eq!(count("harness::send", "skipped"), 0);
        assert_eq!(count("database::execute", "delivered"), 0);
    }

    #[test]
    fn timers_and_cron_are_forbidden_and_the_database_observer_is_not() {
        let names = Names::new("receiving-run");
        let allowed = |function_id: &str, arguments| {
            no_forbidden_calls(&[
                call(OBSERVE, row_observer(&names.completion)),
                call(function_id, arguments),
            ])
        };

        assert!(allowed(OBSERVE, row_observer(&names.shipments)));
        assert!(!allowed(
            OBSERVE,
            json!({ "function_id": "harness::on-timer", "args": { "in_ms": 1000 } })
        ));
        assert!(!allowed(
            OBSERVE,
            json!({ "function_id": "cron::on-tick", "args": { "expression": "* * * * * *" } })
        ));
        // Reading the contract of a timer adds none.
        assert!(allowed(
            "engine::functions::info",
            json!({ "function_id": "harness::on-timer" })
        ));
        assert!(!allowed("state::get", json!({})));
        assert!(!allowed("cron::list", json!({})));
    }

    #[test]
    fn the_timeline_reads_the_calls_inside_the_wrapper() {
        let names = Names::new("receiving-run");
        let wrapped = |function: &str, payload: Value| {
            json!({ "message": { "role": "assistant", "content": [{
                "type": "function_call",
                "id": function,
                "function_id": "agent_call",
                "arguments": { "function": function, "payload": payload },
            }] } })
        };
        let calls = timeline_calls(&json!({ "messages": [
            { "message": { "role": "user", "content": [] } },
            wrapped(OBSERVE, row_observer(&names.completion)),
            wrapped("harness::spawn", json!({ "session_id": names.courier_sessions[0] })),
            // A call without a payload still happened.
            { "message": { "role": "assistant", "content": [{
                "type": "function_call",
                "function_id": "agent_call",
                "arguments": { "function": "harness::status" },
            }] } },
        ] }));

        let seen: Vec<_> = calls
            .iter()
            .map(|call| (call.entry, call.function_id.as_str()))
            .collect();
        assert_eq!(
            seen,
            [(1, OBSERVE), (2, "harness::spawn"), (3, "harness::status")]
        );
        assert!(is_completion_wake(&calls[0], &names));
        assert_eq!(
            calls[1].arguments["session_id"],
            json!(names.courier_sessions[0])
        );
        assert_eq!(calls[2].arguments, json!({}));

        // The timeline reads what the Harness dispatched (`common::unbatched`):
        // a payload sent as JSON text, and each field the Harness repaired
        // and recorded on the call's result.
        let sent = |id: &str, function: &str, payload: Value, repairs: Value| {
            [
                json!({ "message": { "role": "assistant", "content": [{
                    "type": "function_call",
                    "id": id,
                    "function_id": "agent_call",
                    "arguments": { "function": function, "payload": payload },
                }] } }),
                json!({ "origin": { "reconciled": repairs }, "message": {
                    "role": "function_result",
                    "function_call_id": id,
                    "function_id": function,
                    "is_error": false,
                } }),
            ]
        };
        let parsed = |field: &str, to: Value| json!([{ "path": format!("/{field}"), "kind": "parsed", "from": to.to_string(), "to": to }]);
        let read = |messages: Vec<Value>| timeline_calls(&json!({ "messages": messages }));
        let wake = |payload: Value, repairs: Value| {
            let calls = read(sent("call", OBSERVE, payload, repairs).to_vec());
            is_completion_wake(&calls[0], &names)
        };
        let observer = row_observer(&names.completion);
        assert!(wake(json!(observer.to_string()), json!(null)));
        let args = with(
            observer.clone(),
            "args",
            json!(observer["args"].to_string()),
        );
        assert!(wake(args.clone(), parsed("args", observer["args"].clone())));
        // Text the Harness did not repair is what the function received.
        assert!(!wake(args, json!(null)));
        assert!(wake(
            with(observer.clone(), "once", json!("true")),
            parsed("once", json!(true))
        ));
        // A null sent as text is the default the Harness applied.
        assert!(wake(
            with(observer.clone(), "once", json!("null")),
            parsed("once", json!(null))
        ));
        assert!(wake(
            with(observer.clone(), "target", json!("null")),
            parsed("target", json!(null))
        ));
        let standing = json!({ "once": false });
        assert!(!wake(
            with(observer, "lifecycle", json!(standing.to_string())),
            parsed("lifecycle", standing)
        ));
        // The same for the options of a spawn.
        let options = json!({ "functions": { "allow": [COURIER_FUNCTIONS[0]] } });
        let spawns: Vec<Value> = names
            .courier_sessions
            .iter()
            .flat_map(|session| {
                sent(
                    session,
                    "harness::spawn",
                    json!({ "session_id": session, "options": options.to_string() }),
                    parsed("options", options.clone()),
                )
            })
            .collect();
        assert!(courier_spawns_are_minimal(&read(spawns), &names));
        // And for the statements of a batch or a transaction.
        let statements = json!(["INSERT INTO done VALUES (1)"]);
        for function in ["database::executeBatch", "database::transaction"] {
            let calls = read(
                sent(
                    "call",
                    function,
                    json!({ "statements": statements.to_string() }),
                    parsed("statements", statements.clone()),
                )
                .to_vec(),
            );
            assert_eq!(
                common::sql_statements(&calls[0].arguments),
                ["INSERT INTO done VALUES (1)"]
            );
        }
        // A batch reads as the calls it carried.
        let carried = json!([{ "function": "database::execute" }]);
        let mut batch = sent("b", "fp::batch", json!({ "calls": carried }), json!(null));
        batch[1]["message"]["details"] = json!({ "results": [
            { "id": "0", "function": "database::execute", "status": "ok" },
        ] });
        assert_eq!(read(batch.to_vec())[0].function_id, "database::execute");
    }

    #[test]
    fn a_refused_observe_is_no_observer() {
        let names = Names::new("receiving-run");
        let observed = |is_error: bool| {
            let calls = timeline_calls(&json!({ "messages": [
                { "message": { "role": "assistant", "content": [{
                    "type": "function_call",
                    "id": "call_1",
                    "function_id": "agent_call",
                    "arguments": { "function": OBSERVE, "payload": row_observer(&names.completion) },
                }] } },
                { "message": {
                    "role": "function_result",
                    "function_call_id": "call_1",
                    "function_id": OBSERVE,
                    "is_error": is_error,
                } },
            ] }));
            is_completion_wake(&calls[0], &names)
        };

        assert!(observed(false));
        assert!(!observed(true));
    }
}
