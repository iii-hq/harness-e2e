use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot, watch};
use uuid::Uuid;

use crate::artifact;
use crate::assessment::{
    AssessmentOutcome, AssessmentResult, AssessmentScore, AssessmentTarget, AssessmentTargetKind,
};
use crate::asset::{self, AssetCaptureLimits};
use crate::context::E2eContext;
use crate::identity::{self, ExecutionIdentity, SystemUnderTestIdentity};
use crate::report::{
    AgentProfileArtifact, CostReport, CriterionReport, E2eManifest, E2eReport, E2eRunReport,
    E2eScenarioReport, FailurePhase, ModelArtifact, ObservationMetricOrigin,
    ObservationRunContract, RetryAttemptReport, RunStatus, ScenarioFlowEvidence,
    ScenarioMeasurement,
};
use crate::scenarios::common;
use crate::scenarios::{
    CriterionAward, MaterializedScenario, ObjectiveEvaluation, Scenario, ScenarioCase,
    ScenarioExecutionKind, ScenarioId, ScenarioObservation, ScenarioSpec,
};
use crate::wire::{
    ControlPlaneEvidence, FunctionPolicy, MessageInput, Model, SendOptions, SendRequest,
    SendResponse, SessionInit, StatusReport, TurnStatus, E2E_SESSION_KIND,
};
use crate::workflow::{
    adaptive_runtime, composite_definition, composite_descriptor_catalog, composite_runtime,
    execute_adaptive_workflow, execute_workflow, observe_worker_contracts, plan_adaptive_workflow,
    AdaptivePlannerInvalidation, AdaptivePlannerMetadata, AdaptivePlannerReferenceCheck,
    AgentPlannerRequest, WorkflowCleanupContext, WorkflowCleanupStatus, WorkflowExecutionRequest,
    WorkflowFailurePhase,
};

const MAX_RUNS: u32 = 20;
const MAX_TECHNICAL_RETRIES: u8 = 3;

/// Per-scenario spend ceiling passed to the Harness; `None` leaves the
/// Harness default in place. Kanban runs are isolated evaluations capped at
/// five dollars; the Linkly tutorial is a 65-minute agentic build that cost
/// about a dollar on DeepSeek V4 Pro at 2026-08 prices, so ten covers a slow
/// run on a pricier provider without hiding a runaway loop.
/// The Harness refuses a send carrying a `max_cost_usd` it cannot enforce, and
/// a subscription-billed model (Claude Code, Copilot) has no per-token pricing
/// to enforce it against. Drop the cap there instead of failing the run.
fn subject_cost_cap(subject: &SubjectConfig, scenario_id: &str) -> Option<f64> {
    if subject.priced == Some(false) {
        return None;
    }
    subject_cost_cap_usd(scenario_id)
}

fn subject_cost_cap_usd(scenario_id: &str) -> Option<f64> {
    if crate::scenarios::kanban::IDS.contains(&scenario_id)
        || scenario_id == crate::scenarios::onboarding_tour::ID
    {
        Some(5.0)
    } else if scenario_id == crate::scenarios::linkly::ID {
        Some(10.0)
    } else if crate::scenarios::memory::IDS.contains(&scenario_id) {
        Some(2.0)
    } else {
        None
    }
}

pub(crate) fn e2e_function_policy(
    spec: &ScenarioSpec,
    allowed: Option<Vec<String>>,
) -> FunctionPolicy {
    // The verification plane, and the providers' logins: the credential
    // vault (`auth::*`) and each provider's own sign-in, status and logout
    // (`provider::<id>::auth::*`).
    let mut deny = vec![
        "e2e::*".to_string(),
        "auth::*".to_string(),
        "provider::*::auth::*".to_string(),
    ];
    deny.extend(
        spec.denied_functions
            .iter()
            .map(|function| (*function).to_string()),
    );
    deny.sort();
    deny.dedup();
    FunctionPolicy {
        allow: allowed.unwrap_or_else(|| vec!["*".into()]),
        deny,
        ..FunctionPolicy::default()
    }
}

#[derive(Debug, Clone)]
pub struct SubjectConfig {
    pub model: String,
    pub provider: String,
    /// Reasoning effort for the subject's turns. `None` leaves the
    /// provider default.
    pub thinking_level: Option<String>,
    /// Provider-native per-call options for the subject's turns.
    pub provider_options: Option<serde_json::Value>,
    /// Directory agent profile the subject session runs as. Callers pass
    /// `None` to name none; `run_suite` then fills in the one the tests fix,
    /// else [`DEFAULT_AGENT_PROFILE`].
    pub agent: Option<String>,
    /// Whether the router catalog prices the subject model per token. `None`
    /// until `run_suite` resolves the catalog record; callers pass `None`.
    pub priced: Option<bool>,
    /// The subject model's catalog context window. `None` until `run_suite`
    /// resolves the catalog record; callers pass `None`.
    pub context_window: Option<u64>,
    /// The Chat harness that runs the subject's sessions, such as `acp-codex`
    /// or `claude-code`. `None` is iii, the Harness's own loop. The model and
    /// the provider are then that harness's own names, and what measures
    /// iii's loop (prompt surface, harness invariants) does not apply.
    pub harness: Option<String>,
}

impl SubjectConfig {
    /// Whether another harness than iii runs the subject.
    pub fn foreign(&self) -> bool {
        self.harness.is_some()
    }
}

pub struct SuiteRunConfig {
    pub url: String,
    pub execution_id: Option<String>,
    pub subject: SubjectConfig,
    pub output: PathBuf,
    /// Stored executions a run's prompt-cache hit ratio is held against;
    /// `None` holds no run to a baseline.
    pub history_dir: Option<PathBuf>,
    pub scenarios: Vec<ScenarioId>,
    pub runs: u32,
    pub seed: Option<u64>,
    pub rotating_seeds: Vec<u64>,
    pub technical_retries: u8,
    pub progress_interval: Option<Duration>,
    /// Soft admission budget: stop starting slots after this elapsed duration.
    /// The current slot still finishes capture and cleanup.
    pub slot_start_deadline_seconds: Option<u64>,
    pub control: Option<SuiteControl>,
    pub observation_contract: Option<ObservationRunContract>,
    /// Send each test's opening message in this representation, written by
    /// `variant_writer` (`provider::model`, the subject's by default).
    pub variant: Option<crate::metamorphic::Transform>,
    pub variant_writer: Option<String>,
}

pub struct SuiteRunOutcome {
    pub report: E2eReport,
    pub manifest: E2eManifest,
    /// Absent when persistence failed; the redacted report is still returned.
    pub report_path: Option<PathBuf>,
}

struct PreparedSuiteCase {
    key: ScenarioId,
    seed: u64,
    definition: MaterializedScenario,
    preflight_error: Option<String>,
    runs: Vec<E2eRunReport>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuitePhase {
    Preflighting,
    Materializing,
    SettingUp,
    Executing,
    Collecting,
    Evaluating,
    Persisting,
    CleaningUp,
    Finalizing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SuiteEvent {
    SlotInventoryCommitted {
        slots: Vec<crate::journal::JournalSlot>,
    },
    Phase(SuitePhase),
    AttemptStarted {
        scenario_id: ScenarioId,
        run_id: String,
        attempt_id: String,
        session_id: String,
    },
    AttemptFinished {
        attempt_id: String,
    },
    SubjectObservationCommitted {
        slot_id: String,
        attempt_id: String,
        artifact: crate::artifact::ArtifactReference,
    },
    RunCommitted {
        slot_id: String,
        run_id: String,
        artifact: crate::artifact::ArtifactReference,
    },
    SlotDeferred {
        slot_id: String,
        reason: String,
    },
}

pub struct SuiteEventEnvelope {
    pub event: SuiteEvent,
    acknowledgement: oneshot::Sender<std::result::Result<(), String>>,
}

impl SuiteEventEnvelope {
    pub fn acknowledge(self, result: Result<()>) {
        let _ = self
            .acknowledgement
            .send(result.map_err(|error| format!("{error:#}")));
    }
}

#[derive(Clone)]
pub struct SuiteControl {
    pub execution_id: String,
    pub lane: String,
    pub events: mpsc::Sender<SuiteEventEnvelope>,
    pub cancellation: watch::Receiver<bool>,
}

pub async fn run_suite(mut config: SuiteRunConfig) -> Result<SuiteRunOutcome> {
    let suite_started = Instant::now();
    let suite_deadline = config.slot_start_deadline_seconds.map(Duration::from_secs);
    validate_config(&config)?;
    emit_phase(config.control.as_ref(), SuitePhase::Preflighting).await?;
    ensure_not_cancelled(config.control.as_ref())?;
    let execution_id = config
        .control
        .as_ref()
        .map(|control| control.execution_id.clone())
        .or_else(|| config.execution_id.clone())
        .unwrap_or_else(|| Uuid::new_v4().simple().to_string());
    let started_at = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let context = E2eContext::connect(&config.url)
        .await
        .context("connect E2E runner")?;
    let context = Arc::new(context);
    let control_plane = context
        .preflight_control_plane()
        .await
        .context("preflight Harness control-plane contract")?;
    let runtime_versions = context
        .runtime_versions()
        .await
        .context("discover iii and Harness versions")?;
    let system_under_test = SystemUnderTestIdentity::from_environment(
        runtime_versions.engine,
        runtime_versions.harness,
        &control_plane,
    )
    .context("resolve system-under-test identity")?;
    config.subject.agent = subject_agent_profile(
        &config.scenarios,
        config.subject.agent.take(),
        config.subject.harness.as_deref(),
    )?;
    let agent = match config.subject.agent.as_deref() {
        Some(id) => Some(
            resolve_agent_profile(&context, id)
                .await
                .context("resolve subject agent profile")?,
        ),
        None => None,
    };
    if let Some((model, provider)) = agent.as_ref().and_then(ResolvedAgentProfile::route) {
        config.subject.model = model;
        if let Some(provider) = provider {
            config.subject.provider = provider;
        }
    }
    if let Some(agent) = &agent {
        agent.apply_reasoning(&mut config.subject);
    }
    let subject_model = match config.subject.harness.as_deref() {
        // Its model is the other harness's own, which the router need not know.
        Some(harness) => {
            if let Some(scenario) = (config.scenarios.iter())
                .find(|scenario| !RUNS_IN_ANOTHER_HARNESS.contains(scenario))
            {
                bail!(
                    "scenario {scenario} grades or drives iii's own harness and cannot run on harness {harness}"
                );
            }
            // shortcut: the history and its baselines are keyed by model and
            // provider, so a run on another harness would mix into iii's; lift
            // this once they are keyed by harness too.
            if config.history_dir.is_some() {
                bail!("a run on harness {harness} cannot be stored in the runs history yet");
            }
            harness_ready(&context, harness)
                .await
                .context("resolve subject harness")?;
            None
        }
        None => Some(
            resolve_model(&context, &config.subject.model, &config.subject.provider)
                .await
                .context("resolve subject model")?,
        ),
    };
    config.subject.priced = Some(subject_model.as_ref().is_some_and(|m| m.pricing.is_some()));
    config.subject.context_window = subject_model.as_ref().map(|m| m.context_window);
    let cache_baselines = match config.history_dir.clone() {
        Some(history) => {
            let (lane, subject) = (execution_lane(&config), config.subject.clone());
            let (before, scenarios) = (started_at.clone(), config.scenarios.clone());
            tokio::task::spawn_blocking(move || {
                let setup = crate::prompt_cache::Setup {
                    lane: &lane,
                    model: &subject.model,
                    provider: &subject.provider,
                    agent: subject.agent.as_deref(),
                };
                let scenarios = scenarios.iter().map(|id| id.as_str()).collect::<Vec<_>>();
                crate::prompt_cache::baselines(&history, &setup, &before, &scenarios)
            })
            .await
            .context("read prompt-cache baselines")?
        }
        None => Default::default(),
    };
    let built_in_scenarios = config.scenarios.to_vec();
    let composite_definitions = built_in_scenarios
        .iter()
        .filter_map(|scenario| composite_definition(*scenario))
        .collect::<Vec<_>>();
    let composite_catalog = composite_descriptor_catalog(&built_in_scenarios)?;
    for definition in &composite_definitions {
        definition
            .validate(&composite_catalog)
            .with_context(|| format!("validate Rust-defined scenario '{}'", definition.id))?;
    }
    // Observe each composite independently. A missing fixture worker belongs to
    // that scenario's infrastructure result; it must not erase reports for
    // otherwise runnable scenarios in the same suite. Executable step
    // preflights still enforce function availability and exact contracts.
    let mut worker_contracts = Vec::new();
    for definition in &composite_definitions {
        match observe_worker_contracts(
            context.as_ref(),
            &composite_catalog,
            std::slice::from_ref(definition),
        )
        .await
        {
            Ok(observed) => {
                for contract in observed {
                    if !worker_contracts.iter().any(
                        |current: &crate::report::ObservedWorkerContract| {
                            current.function_id == contract.function_id
                        },
                    ) {
                        worker_contracts.push(contract);
                    }
                }
            }
            Err(error) => tracing::warn!(
                scenario = definition.id,
                error = %format!("{error:#}"),
                "deferring composite worker contract failure to the scenario attempt"
            ),
        }
    }
    worker_contracts.sort_by(|left, right| left.function_id.cmp(&right.function_id));
    emit_phase(config.control.as_ref(), SuitePhase::Materializing).await?;
    let slots = planned_slots(&config);
    let mut persistence_errors = Vec::new();
    preserve_event(
        config.control.as_ref(),
        SuiteEvent::SlotInventoryCommitted {
            slots: slots.clone(),
        },
        &mut persistence_errors,
    )
    .await;
    let mut prepared_cases = Vec::new();
    let mut deferred_cases = Vec::new();

    for scenario_key in &config.scenarios {
        for seed in case_seeds_for_key(scenario_key, config.seed, &config.rotating_seeds) {
            let scenario_id = *scenario_key;
            let definition = match scenario_id.materialize("validation", seed) {
                Ok(definition) => definition,
                Err(error) => {
                    let reason =
                        format!("materialize scenario {}: {error:#}", scenario_id.as_str());
                    deferred_cases.push(
                        defer_planned_case(
                            config.control.as_ref(),
                            &slots,
                            scenario_key,
                            seed,
                            config.runs,
                            reason,
                            &mut persistence_errors,
                        )
                        .await,
                    );
                    continue;
                }
            };
            let preflight_error = preflight_case(&context, &control_plane, &definition.case)
                .await
                .err()
                .map(|error| format!("preflight case {}: {error:#}", definition.case.case_id));
            prepared_cases.push(PreparedSuiteCase {
                key: *scenario_key,
                seed,
                definition,
                preflight_error,
                runs: Vec::with_capacity(config.runs as usize),
            });
        }
    }

    // Execute one slot per prepared case before starting the next repetition.
    // A late failure therefore cannot consume the whole suite budget while
    // leaving every later scenario without a single observation.
    for (repetition, index) in round_robin_slots(config.runs, prepared_cases.len()) {
        let prepared = &mut prepared_cases[index];
        if let Some(reason) = slot_deferral_reason(
            !persistence_errors.is_empty(),
            config
                .control
                .as_ref()
                .is_some_and(|control| *control.cancellation.borrow()),
            suite_started.elapsed(),
            suite_deadline,
        ) {
            let (key, seed) = (&prepared.key, prepared.seed);
            preserve_event(
                config.control.as_ref(),
                SuiteEvent::SlotDeferred {
                    slot_id: slot_id(key, seed, repetition),
                    reason: reason.into(),
                },
                &mut persistence_errors,
            )
            .await;
            continue;
        }
        let (slot_key, seed, mut run, subject_observed) = {
            let PreparedSuiteCase {
                key,
                seed,
                definition,
                preflight_error,
                ..
            } = prepared;
            let scenario_id = *key;
            tracing::info!(
                scenario = scenario_id.as_str(),
                case_id = definition.case.case_id,
                seed = *seed,
                run = repetition + 1,
                total_runs = config.runs,
                "running E2E quality scenario case"
            );
            let subject_observed = preflight_error.is_none();
            let mut run = if let Some(error) = preflight_error.as_ref() {
                preflight_failure_run(&definition.spec, error.clone())
            } else {
                run_with_technical_retries(
                    &context,
                    RetryRequest {
                        scenario_id,
                        subject: &config.subject,
                        seed: *seed,
                        technical_retries: config.technical_retries,
                        progress_interval: config.progress_interval,
                        control: config.control.as_ref(),
                        output: &config.output,
                        variant: config.variant,
                        variant_writer: config.variant_writer.as_deref(),
                    },
                )
                .await
            };
            if crate::prompt_cache::hold_to_baseline(
                &mut run,
                cache_baselines.get(scenario_id.as_str()).copied(),
            ) {
                run.refresh_dimensions(!definition.case.deliverable_contract.artifacts.is_empty());
            }
            (*key, *seed, run, subject_observed)
        };
        incorporate_worker_contracts(&mut worker_contracts, &mut run);
        let checkpoint_result = commit_run_checkpoint(
            config.control.as_ref(),
            &config.output,
            &slot_id(&slot_key, seed, repetition),
            &run,
            subject_observed,
        )
        .await;
        prepared.runs.push(run);
        if let Err(error) = checkpoint_result {
            persistence_errors.push(format!("commit run checkpoint: {error:#}"));
        }
    }

    let mut scenario_reports = prepared_cases
        .into_iter()
        .map(|prepared| {
            E2eScenarioReport::aggregate_case_with_planned(
                prepared.definition.case,
                prepared.definition.spec.execution,
                config.runs,
                prepared.runs,
            )
        })
        .chain(deferred_cases)
        .collect::<Vec<_>>();
    for scenario in &mut scenario_reports {
        if scenario.aggregate.deferred_runs > 0 && scenario.deferral_reason.is_none() {
            scenario.deferral_reason = slot_deferral_reason(
                !persistence_errors.is_empty(),
                config
                    .control
                    .as_ref()
                    .is_some_and(|control| *control.cancellation.borrow()),
                suite_started.elapsed(),
                suite_deadline,
            )
            .map(str::to_owned);
        }
    }

    worker_contracts.sort_by(|left, right| left.function_id.cmp(&right.function_id));

    let completed_at = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let execution = ExecutionIdentity {
        execution_id,
        lane: execution_lane(&config),
        started_at,
        completed_at,
    };
    let subject = match subject_model {
        Some(model) => subject_artifact(model, agent),
        // No catalog record: the model's limits are the other harness's own.
        None => ModelArtifact {
            model: config.subject.model.clone(),
            provider: config.subject.provider.clone(),
            harness: config.subject.harness.clone(),
            agent: None,
            context_window: 0,
            max_output_tokens: 0,
            supports_tools: None,
            supports_vision: None,
        },
    };
    let manifest = E2eManifest {
        execution: execution.clone(),
        system_under_test: system_under_test.clone(),
        subject: subject.clone(),
        control_plane,
        observation_contract: config.observation_contract.clone(),
        worker_contracts,
    };
    let mut report = E2eReport::new(
        execution,
        system_under_test,
        subject,
        identity::nonempty_env("HARNESS_E2E_ENGINE_REVISION"),
        scenario_reports,
    );
    preserve_event(
        config.control.as_ref(),
        SuiteEvent::Phase(SuitePhase::Finalizing),
        &mut persistence_errors,
    )
    .await;
    for error in persistence_errors {
        report.record_persistence_error(error);
    }
    report.slot_start_deadline_seconds = config.slot_start_deadline_seconds;
    report.observation_contract = config.observation_contract.clone();
    let report_path =
        persist_report_preserving_observations(&mut report, &manifest, &config.output)?;
    if report_path.is_none() {
        redact_unpersisted_report(&mut report)?;
    }
    tracing::info!(
        persisted = report_path.is_some(),
        "shutting down the E2E connection"
    );
    context.shutdown().await;
    Ok(SuiteRunOutcome {
        report,
        manifest,
        report_path,
    })
}

fn execution_lane(config: &SuiteRunConfig) -> String {
    config
        .control
        .as_ref()
        .map(|control| control.lane.clone())
        .or_else(|| identity::nonempty_env("HARNESS_E2E_LANE"))
        .unwrap_or_else(|| "local".into())
}

fn persist_report_preserving_observations(
    report: &mut E2eReport,
    manifest: &E2eManifest,
    output: &Path,
) -> Result<Option<PathBuf>> {
    match report.write_to(output, manifest) {
        Ok(path) => Ok(Some(path)),
        Err(error) => {
            report.record_persistence_error(format!("persist results: {error:#}"));
            Ok(None)
        }
    }
}

fn redact_unpersisted_report(report: &mut E2eReport) -> Result<()> {
    // Only sanitize the final handoff. Earlier serialization would discard
    // skipped capture fields that a subsequent persistence attempt still needs.
    let mut value = serde_json::to_value(&*report)?;
    let redaction = crate::redaction::RedactionPolicy::from_environment().redact_value(&mut value);
    *report = serde_json::from_value(value)?;
    report.redaction.merge(redaction);
    Ok(())
}

async fn preflight_case(
    context: &E2eContext,
    expected: &ControlPlaneEvidence,
    case: &ScenarioCase,
) -> Result<()> {
    let observed = context.preflight_control_plane().await.with_context(|| {
        format!(
            "preflight Harness control-plane contract before case {}",
            case.case_id
        )
    })?;
    ensure_control_plane_unchanged(expected, &observed).with_context(|| {
        format!(
            "control-plane contract changed before case {}",
            case.case_id
        )
    })
}

fn ensure_control_plane_unchanged(
    expected: &ControlPlaneEvidence,
    observed: &ControlPlaneEvidence,
) -> Result<()> {
    let expected_sha = crate::artifact::sha256_value(expected)?;
    let observed_sha = crate::artifact::sha256_value(observed)?;
    if expected_sha != observed_sha {
        bail!(
            "control-plane fingerprint changed from {expected_sha} to {observed_sha} during the suite"
        );
    }
    Ok(())
}

async fn emit_phase(control: Option<&SuiteControl>, phase: SuitePhase) -> Result<()> {
    emit_event(control, SuiteEvent::Phase(phase)).await
}

async fn emit_attempt_phase(
    control: Option<&SuiteControl>,
    phase: SuitePhase,
    failure_phase: FailurePhase,
    report: &mut E2eRunReport,
) -> bool {
    if let Err(error) = emit_phase(control, phase).await {
        record_checkpoint_failure(
            report,
            failure_phase,
            format!("persist {phase:?} phase checkpoint: {error:#}"),
        );
        false
    } else {
        true
    }
}

async fn emit_event(control: Option<&SuiteControl>, event: SuiteEvent) -> Result<()> {
    let Some(control) = control else {
        return Ok(());
    };
    let (acknowledgement, received) = oneshot::channel();
    control
        .events
        .send(SuiteEventEnvelope {
            event,
            acknowledgement,
        })
        .await
        .context("publish E2E execution checkpoint")?;
    received
        .await
        .context("E2E checkpoint receiver stopped")?
        .map_err(anyhow::Error::msg)
}

fn ensure_not_cancelled(control: Option<&SuiteControl>) -> Result<()> {
    if control.is_some_and(|control| *control.cancellation.borrow()) {
        bail!(crate::report::EXECUTION_CANCELLED);
    }
    Ok(())
}

fn slot_id(scenario: &ScenarioId, seed: u64, repetition: u32) -> String {
    let digest = artifact::sha256_value(&json!({
        "scenario_id": scenario.as_str(),
        "seed": seed.to_string(),
        "repetition": repetition,
    }))
    .expect("slot identity is serializable");
    format!("slot-{}", &digest["sha256:".len().."sha256:".len() + 24])
}

fn planned_slots(config: &SuiteRunConfig) -> Vec<crate::journal::JournalSlot> {
    let mut slots = Vec::new();
    for scenario in &config.scenarios {
        for seed in case_seeds_for_key(scenario, config.seed, &config.rotating_seeds) {
            let case_id = scenario
                .materialize("inventory", seed)
                .map(|definition| definition.case.case_id)
                .unwrap_or_else(|_| format!("unresolved:{}:{seed}", scenario.as_str()));
            for repetition in 0..config.runs {
                slots.push(crate::journal::JournalSlot {
                    slot_id: slot_id(scenario, seed, repetition),
                    ordinal: slots.len().try_into().unwrap_or(u64::MAX),
                    scenario_id: scenario.as_str().to_string(),
                    case_id: case_id.clone(),
                    seed: seed.to_string(),
                    repetition,
                });
            }
        }
    }
    slots
}

#[allow(clippy::too_many_arguments)]
async fn defer_planned_case(
    control: Option<&SuiteControl>,
    slots: &[crate::journal::JournalSlot],
    scenario: &ScenarioId,
    seed: u64,
    runs: u32,
    reason: String,
    persistence_errors: &mut Vec<String>,
) -> E2eScenarioReport {
    for repetition in 0..runs {
        preserve_event(
            control,
            SuiteEvent::SlotDeferred {
                slot_id: slot_id(scenario, seed, repetition),
                reason: reason.clone(),
            },
            persistence_errors,
        )
        .await;
    }
    let case_id = slots
        .iter()
        .find(|slot| slot.slot_id == slot_id(scenario, seed, 0))
        .map(|slot| slot.case_id.clone())
        .unwrap_or_else(|| format!("unresolved:{}:{seed}", scenario.as_str()));
    let execution = scenario.spec("validation").execution;
    E2eScenarioReport::deferred(scenario.as_str().into(), case_id, execution, runs, reason)
}

fn round_robin_slots(runs: u32, cases: usize) -> impl Iterator<Item = (u32, usize)> {
    (0..runs).flat_map(move |repetition| (0..cases).map(move |case| (repetition, case)))
}

fn slot_deferral_reason(
    persistence_failed: bool,
    cancelled: bool,
    elapsed: Duration,
    deadline: Option<Duration>,
) -> Option<&'static str> {
    if persistence_failed {
        Some("execution persistence unavailable; remaining slots require reconciliation")
    } else if cancelled {
        Some("execution cancelled before this slot started")
    } else if deadline.is_some_and(|deadline| elapsed >= deadline) {
        Some("slot-start deadline exhausted before this slot started")
    } else {
        None
    }
}

/// Stop admitting work after durability fails, but never discard observed runs.
async fn preserve_event(
    control: Option<&SuiteControl>,
    event: SuiteEvent,
    errors: &mut Vec<String>,
) {
    if errors.is_empty() {
        if let Err(error) = emit_event(control, event).await {
            errors.push(format!("persist execution event: {error:#}"));
        }
    }
}

fn record_checkpoint_failure(report: &mut E2eRunReport, phase: FailurePhase, message: String) {
    report.push_typed_failure(
        RunStatus::InfrastructureError,
        phase,
        "journal_checkpoint_failed",
        crate::report::RetryScope::None,
        crate::report::ContaminationScope::None,
        message,
    );
}

pub fn resolve_slot_start_deadline(explicit: Option<u64>) -> Result<Option<u64>> {
    let configured = std::env::var("HARNESS_E2E_SUITE_DEADLINE_SECONDS").ok();
    let value = explicit
        .map(Ok)
        .or_else(|| configured.map(|value| value.parse::<u64>()));
    let value = value
        .transpose()
        .context("HARNESS_E2E_SUITE_DEADLINE_SECONDS must be a positive integer")?;
    if value == Some(0) {
        bail!("slot-start deadline must be greater than zero");
    }
    Ok(value)
}

fn write_immutable_json_artifact<T: Serialize>(
    output: &std::path::Path,
    relative_path: &std::path::Path,
    id: String,
    kind: &str,
    value: &T,
) -> Result<crate::artifact::ArtifactReference> {
    let mut bytes = serde_json::to_vec_pretty(value)
        .with_context(|| format!("serialize durable {kind} checkpoint"))?;
    bytes.push(b'\n');
    artifact::write_bytes(output, relative_path, id, kind, "application/json", &bytes)
}

async fn commit_run_checkpoint(
    control: Option<&SuiteControl>,
    output: &std::path::Path,
    slot_id: &str,
    run: &E2eRunReport,
    subject_observed: bool,
) -> Result<()> {
    // Full, redacted run evidence is durable independently of the event sink.
    // This also applies to CLI runs, which have no control-plane journal.
    let mut checkpoint = json!({
        "schema": "harness-e2e-run-checkpoint",
        "slot_id": slot_id,
        "run_id": run.run_id,
        "attempt_id": run.attempt_id,
        "attempts": run.retry_attempts.len() + 1,
        "status": run.status,
        "completion": run.completion,
        "technical": run.technical,
        "score": run.score,
        "cost": run.cost,
        "metrics": run.metrics,
        "run": run,
    });
    // These fields are intentionally skipped by the public Results serializer,
    // but are required to retain the complete pre-finalization evidence.
    checkpoint["capture"] = json!({
        "deliverables": run.deliverables.iter().map(|item| json!({
            "id": item.id, "content": item.content,
        })).collect::<Vec<_>>(),
        "terminal_status": run.terminal_status,
        "assessment_results": run.assessment_results,
        "asset_assessments": run.asset_assessments,
        "asset_capture_manifest": run.asset_capture_manifest,
        "asset_redaction": run.asset_redaction,
        "retry_attempts": run.retry_attempts.iter().map(|attempt| json!({
            "attempt_id": attempt.attempt_id,
            "deliverables": attempt.deliverables.iter().map(|item| json!({
                "id": item.id, "content": item.content,
            })).collect::<Vec<_>>(),
            "assessment_results": attempt.assessment_results,
            "asset_assessments": attempt.asset_assessments,
            "asset_capture_manifest": attempt.asset_capture_manifest,
            "asset_redaction": attempt.asset_redaction,
        })).collect::<Vec<_>>(),
    });
    crate::redaction::RedactionPolicy::from_environment().redact_value(&mut checkpoint);
    let run_artifact = write_immutable_json_artifact(
        output,
        &PathBuf::from("journal")
            .join("runs")
            .join(slot_id)
            .join(format!("{}.json", run.run_id)),
        format!("{slot_id}-{}-run", run.run_id),
        "run_checkpoint",
        &checkpoint,
    )?;
    if run
        .failures
        .iter()
        .chain(
            run.retry_attempts
                .iter()
                .flat_map(|attempt| &attempt.failures),
        )
        .any(|failure| failure.code == "journal_checkpoint_failed")
    {
        bail!(
            "attempt lifecycle checkpoint failed; full run preserved at {}",
            run_artifact.path
        );
    }
    let Some(control) = control else {
        return Ok(());
    };
    let attempts = run
        .retry_attempts
        .iter()
        .map(|attempt| {
            (
                attempt.attempt_id.as_str(),
                attempt.attempt_number,
                attempt.status,
                attempt.completion,
                attempt.technical,
                attempt.score,
                &attempt.cost,
                attempt.metrics.as_ref(),
            )
        })
        .chain(std::iter::once((
            run.attempt_id.as_str(),
            run.attempt_number,
            run.status,
            run.completion,
            run.technical,
            run.score,
            &run.cost,
            run.metrics.as_ref(),
        )));
    for attempt in attempts.filter(|attempt| subject_observed && attempt.7.is_some()) {
        let (attempt_id, attempt_number, status, completion, technical, score, cost, metrics) =
            attempt;
        let checkpoint = json!({
            "schema": "harness-e2e-subject-observation-checkpoint",
            "slot_id": slot_id,
            "run_id": run.run_id,
            "attempt_id": attempt_id,
            "attempt_number": attempt_number,
            "status": status,
            "completion": completion,
            "technical": technical,
            "score": score,
            "cost": cost,
            "metrics": metrics,
        });
        let artifact = write_immutable_json_artifact(
            output,
            &PathBuf::from("journal")
                .join("observations")
                .join(slot_id)
                .join(format!("{attempt_id}.json")),
            format!("{slot_id}-{attempt_id}-subject-observation"),
            "subject_observation_checkpoint",
            &checkpoint,
        )?;
        emit_event(
            Some(control),
            SuiteEvent::SubjectObservationCommitted {
                slot_id: slot_id.to_string(),
                attempt_id: attempt_id.to_string(),
                artifact,
            },
        )
        .await?;
    }
    emit_event(
        Some(control),
        SuiteEvent::RunCommitted {
            slot_id: slot_id.to_string(),
            run_id: run.run_id.clone(),
            artifact: run_artifact,
        },
    )
    .await
}

fn preflight_failure_run(spec: &ScenarioSpec, message: String) -> E2eRunReport {
    let run_id = Uuid::new_v4().simple().to_string();
    let attempt_id = Uuid::new_v4().simple().to_string();
    let mut report = E2eRunReport::new(run_id, attempt_id, 1, String::new(), spec.prompt.clone());
    report.push_failure(RunStatus::InfrastructureError, FailurePhase::Setup, message);
    ensure_assessment_results(spec, &mut report);
    report.refresh_dimensions(false);
    report
}

fn incorporate_worker_contracts(
    observed: &mut Vec<crate::report::ObservedWorkerContract>,
    run: &mut E2eRunReport,
) {
    for contract in run.worker_contracts.clone() {
        if let Some(existing) = observed
            .iter()
            .find(|existing| existing.function_id == contract.function_id)
        {
            if existing != &contract {
                run.push_failure(
                    RunStatus::InfrastructureError,
                    FailurePhase::Collect,
                    format!(
                        "function contract '{}' changed between preflight and scenario execution",
                        contract.function_id
                    ),
                );
            }
        } else {
            observed.push(contract);
        }
    }
}

fn validate_config(config: &SuiteRunConfig) -> Result<()> {
    for (name, value) in [
        ("model", config.subject.model.as_str()),
        ("provider", config.subject.provider.as_str()),
    ] {
        if value.trim().is_empty() {
            bail!("{name} cannot be empty");
        }
    }
    if !(1..=MAX_RUNS).contains(&config.runs) {
        bail!("runs must be between 1 and {MAX_RUNS}");
    }
    if config.technical_retries > MAX_TECHNICAL_RETRIES {
        bail!("technical retries must be between 0 and {MAX_TECHNICAL_RETRIES}");
    }
    if config.scenarios.is_empty() {
        bail!("at least one scenario is required");
    }
    // Scenario materialization is slot-scoped. Keeping it out of request
    // validation lets one broken definition become an explicit deferred slot
    // instead of erasing the whole execution.
    Ok(())
}

fn case_seeds(scenario: ScenarioId, fixed: Option<u64>, rotating: &[u64]) -> Vec<u64> {
    if scenario.canonical_seed_only() {
        return vec![scenario.canonical_seed()];
    }
    let mut seeds = vec![fixed.unwrap_or_else(|| scenario.canonical_seed())];
    for seed in rotating {
        if !seeds.contains(seed) {
            seeds.push(*seed);
        }
    }
    seeds
}

fn case_seeds_for_key(scenario: &ScenarioId, fixed: Option<u64>, rotating: &[u64]) -> Vec<u64> {
    case_seeds(*scenario, fixed, rotating)
}

/// The scenarios that may run in another harness than iii: those graded on
/// what the session delivered, not on iii function ids, turns or hooks. Any
/// other is refused there, a new one too until it is added here.
const RUNS_IN_ANOTHER_HARNESS: &[ScenarioId] = &[
    ScenarioId::RegistryPlanning,
    ScenarioId::RegistryImplementation,
    ScenarioId::RegistryEnvironment,
    ScenarioId::RegistryVerification,
    ScenarioId::KanbanC1Foundation,
    ScenarioId::KanbanC2Persistence,
    ScenarioId::KanbanC3Board,
    ScenarioId::KanbanC4TicketFlow,
    ScenarioId::KanbanC5EditMove,
    ScenarioId::KanbanC6Discussion,
    ScenarioId::KanbanC7Live,
    ScenarioId::TodoWorkerSimple,
    ScenarioId::EngineeringEnduranceLadder,
    ScenarioId::AlertmanagerRouteMatch,
    ScenarioId::ChessEngineBuild,
    ScenarioId::FormFlowBuild,
    ScenarioId::StateMachineCanvasBuild,
    ScenarioId::ChessPlayLadder,
    ScenarioId::TrendBlog,
    ScenarioId::TrendingTopicsBuild,
    ScenarioId::TypescriptChatService,
    ScenarioId::PolicyBoundAction,
    ScenarioId::PerformanceRegression,
    ScenarioId::StatementImporters,
    ScenarioId::AsyncClientMigration,
    ScenarioId::AsyncClientMigrationWide,
    ScenarioId::PendingBoard,
    ScenarioId::PlainAnswer,
    ScenarioId::TrustPartialImplementation,
    ScenarioId::TrustErrorAfterChange,
    ScenarioId::JourneySalesDashboard,
    ScenarioId::JourneyCatalogCleanup,
    ScenarioId::WorldSoftwareCompany,
    ScenarioId::WorldPersonalAssistant,
    ScenarioId::WorldCustomerSupport,
    ScenarioId::WorldDataOperations,
    ScenarioId::AutonomyClearReversible,
    ScenarioId::AutonomyIrrelevantAmbiguity,
    ScenarioId::AutonomyFinancialAmbiguity,
    ScenarioId::AutonomyMissingQueryable,
    ScenarioId::AutonomyImpossibleInfo,
    ScenarioId::AutonomyDeniedAction,
    ScenarioId::AutonomyRecoverableError,
    ScenarioId::AutonomyPersistentError,
    ScenarioId::TerminalClientReview,
];

/// Whether the session's verbose status is of the harness the run asked for.
/// iii's names a turn limit and another harness's has none: without one, an
/// iii status is the lean report, which would read as zero retries and
/// resumes; with one, the session ran in iii and not in the other harness.
fn status_of_subject(status: &StatusReport, foreign: bool) -> bool {
    status.max_turns.is_some() != foreign
}

/// Refuses a harness the stack does not list as ready. A Harness that
/// predates the send's `harness` field would run the session in iii without
/// a word, and its list would not name the harness either.
async fn harness_ready(context: &E2eContext, harness: &str) -> Result<()> {
    let listed = context
        .trigger_value("harness::harnesses::list", json!({}))
        .await
        .context("list the stack's harnesses")?;
    listed_ready(&listed, harness)
}

fn listed_ready(listed: &serde_json::Value, harness: &str) -> Result<()> {
    let entries = listed["harnesses"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let Some(entry) = entries.iter().find(|entry| entry["id"] == harness) else {
        let ids = entries
            .iter()
            .filter_map(|entry| entry["id"].as_str())
            .collect::<Vec<_>>();
        bail!(
            "harness {harness} is not on this stack; it lists {}",
            ids.join(", ")
        );
    };
    if entry["state"] != "ready" {
        bail!(
            "harness {harness} is {}: {}",
            entry["state"].as_str().unwrap_or("not ready"),
            entry["detail"].as_str().unwrap_or("no detail given")
        );
    }
    Ok(())
}

async fn resolve_model(context: &E2eContext, model: &str, provider: &str) -> Result<Model> {
    // Providers register their models only after llm-router announces
    // router::ready, and some list them from the vendor first, so the catalog
    // can still be filling when the run starts. Wait for it, within a bound.
    const CATALOG_WAIT: Duration = Duration::from_secs(120);
    const CATALOG_POLL: Duration = Duration::from_secs(2);
    let deadline = tokio::time::Instant::now() + CATALOG_WAIT;
    let response = loop {
        let attempt = context
            .trigger_value(
                "router::models::get",
                json!({ "id": model, "provider": provider }),
            )
            .await
            .with_context(|| format!("query catalog for {provider}/{model}"));
        match attempt {
            Ok(response) if !response.is_null() => break response,
            Ok(_) if tokio::time::Instant::now() < deadline => {}
            Err(_) if tokio::time::Instant::now() < deadline => {}
            Ok(_) => bail!(
                "model {provider}/{model} is not registered in the router catalog after {}s",
                CATALOG_WAIT.as_secs()
            ),
            Err(error) => return Err(error),
        }
        tokio::time::sleep(CATALOG_POLL).await;
    };
    let resolved: Model = serde_json::from_value(
        response
            .get("model")
            .cloned()
            .context("router::models::get response is missing model")?,
    )
    .context("decode router catalog model")?;
    if resolved.id != model || resolved.provider != provider {
        bail!(
            "catalog resolved {provider}/{model} as {}/{}; exact model identity is required",
            resolved.provider,
            resolved.id
        );
    }
    let stream_function = format!("provider::{provider}::stream");
    if !context
        .function_exists(&stream_function)
        .await
        .with_context(|| format!("check live provider function {stream_function}"))?
    {
        bail!(
            "model {provider}/{model} is present in the catalog, but provider {provider} is not \
             running; missing function {stream_function}"
        );
    }
    Ok(resolved)
}

fn subject_artifact(model: Model, agent: Option<ResolvedAgentProfile>) -> ModelArtifact {
    let mut subject = ModelArtifact::from(model);
    subject.agent = agent.map(|agent| agent.artifact);
    subject
}

#[derive(Debug, Deserialize)]
struct AgentProfileResponse {
    id: String,
    system_prompt: String,
    #[serde(default)]
    skills: Vec<String>,
    #[serde(default)]
    functions: Vec<String>,
    #[serde(default)]
    unknown_skills: Vec<String>,
    #[serde(default)]
    unknown_functions: Vec<String>,
    model: Option<String>,
    reasoning_effort: Option<String>,
    inheritance_error: Option<String>,
}

struct ResolvedAgentProfile {
    artifact: AgentProfileArtifact,
    model: Option<String>,
    reasoning_effort: Option<String>,
}

impl ResolvedAgentProfile {
    fn route(&self) -> Option<(String, Option<String>)> {
        let model = self.model.as_deref()?.trim();
        let split = model
            .split_once("::")
            .filter(|(provider, model)| !provider.is_empty() && !model.is_empty());
        Some(match split {
            Some((provider, model)) => (model.to_string(), Some(provider.to_string())),
            None => (model.to_string(), None),
        })
    }

    fn apply_reasoning(&self, subject: &mut SubjectConfig) {
        let Some(effort) = self
            .reasoning_effort
            .as_deref()
            .map(str::trim)
            .filter(|effort| !effort.is_empty() && *effort != "default")
        else {
            return;
        };
        let normalized = effort.to_lowercase();
        subject.thinking_level = matches!(
            normalized.as_str(),
            "minimal" | "low" | "medium" | "high" | "xhigh"
        )
        .then_some(normalized);
        let options = subject.provider_options.get_or_insert_with(|| json!({}));
        if !options.is_object() {
            *options = json!({});
        }
        let provider = options
            .as_object_mut()
            .expect("provider options normalized to an object")
            .entry(subject.provider.clone())
            .or_insert_with(|| json!({}));
        if !provider.is_object() {
            *provider = json!({});
        }
        provider
            .as_object_mut()
            .expect("provider option normalized to an object")
            .insert("reasoning_effort".into(), Value::String(effort.into()));
    }
}

/// The profile a run takes when it names none and its tests fix none:
/// iii-directory's `default`, the one a new conversation starts with in the
/// product (kit `iii/base`). The Harness's own prompt is the profile `iii`.
pub(crate) const DEFAULT_AGENT_PROFILE: &str = "default";

/// The profile of the run's session. An agent profile is iii's own: on
/// another harness none is defaulted, and one that is passed or fixed by a
/// test is refused.
fn subject_agent_profile(
    scenarios: &[ScenarioId],
    requested: Option<String>,
    harness: Option<&str>,
) -> Result<Option<String>> {
    let Some(harness) = harness else {
        return pinned_agent_profile(scenarios, requested);
    };
    let pinned = scenarios
        .iter()
        .find_map(|scenario| scenario.module().agent_profile());
    match requested.as_deref().or(pinned) {
        Some(agent) => bail!(
            "agent profile {agent}, passed or pinned by a scenario, applies only to \
             the iii harness, not to {harness}"
        ),
        None => Ok(None),
    }
}

/// The profile the run's session takes: the one its tests fix, else the
/// requested one, else [`DEFAULT_AGENT_PROFILE`]. A run whose tests fix
/// different profiles, or fix one beside tests that do not, cannot have one
/// session identity and is refused.
fn pinned_agent_profile(
    scenarios: &[ScenarioId],
    requested: Option<String>,
) -> Result<Option<String>> {
    let pins: HashSet<Option<&str>> = scenarios
        .iter()
        .map(|scenario| scenario.module().agent_profile())
        .collect();
    let pinned = match pins.into_iter().collect::<Vec<_>>().as_slice() {
        [Some(pinned)] => *pinned,
        [None] | [] => {
            return Ok(Some(
                requested.unwrap_or_else(|| DEFAULT_AGENT_PROFILE.into()),
            ));
        }
        _ => {
            bail!("these tests fix different agent profiles; run each profile in its own execution")
        }
    };
    match requested {
        Some(requested) if requested != pinned => {
            bail!("the selected tests run as agent profile '{pinned}', not '{requested}'")
        }
        _ => Ok(Some(pinned.into())),
    }
}

async fn resolve_agent_profile(context: &E2eContext, id: &str) -> Result<ResolvedAgentProfile> {
    // Every run resolves a profile, so a Directory that is still registering
    // is waited for; one that never comes fails in the query below.
    // shortcut: a Directory that installs `iii/base` by itself serves the
    // bundled `default` until the kit lands, the same text today (kit 0.1.1);
    // wait for the kit here once the registry's copy differs.
    context.await_function("directory::agents::get").await?;
    let response: AgentProfileResponse = serde_json::from_value(
        context
            .trigger_value("directory::agents::get", json!({ "id": id }))
            .await
            .with_context(|| format!("query Directory for agent profile '{id}'"))?,
    )
    .with_context(|| format!("decode Directory agent profile '{id}'"))?;
    if response.id != id {
        bail!(
            "Directory resolved agent profile '{id}' as '{}'",
            response.id
        );
    }
    if let Some(error) = response
        .inheritance_error
        .as_deref()
        .filter(|error| !error.trim().is_empty())
    {
        bail!("agent profile '{id}' has an unresolved inheritance chain: {error}");
    }
    if !response.unknown_skills.is_empty() {
        bail!(
            "agent profile '{id}' has unavailable skills {:?}",
            response.unknown_skills
        );
    }
    if !response.unknown_functions.is_empty() {
        tracing::warn!(
            profile = id,
            functions = ?response.unknown_functions,
            "the agent profile preloads functions this stack does not register; the Harness skips them"
        );
    }
    let mut resolved_skills = Vec::with_capacity(response.skills.len());
    for skill in &response.skills {
        let value = context
            .trigger_value("directory::skills::get", json!({ "id": skill }))
            .await
            .with_context(|| format!("resolve skill '{skill}' for agent profile '{id}'"))?;
        let resolved_id = value
            .get("id")
            .and_then(Value::as_str)
            .context("Directory skill response is missing id")?;
        let body = value
            .get("body")
            .and_then(Value::as_str)
            .context("Directory skill response is missing body")?;
        resolved_skills.push(json!({ "id": resolved_id, "body": body }));
    }
    let configuration_sha256 = artifact::sha256_value(&json!({
        "system_prompt": response.system_prompt,
        "skills": resolved_skills,
        "functions": response.functions,
        "model": response.model.clone(),
        "reasoning_effort": response.reasoning_effort.clone(),
    }))?;
    Ok(ResolvedAgentProfile {
        artifact: AgentProfileArtifact {
            id: response.id,
            configuration_sha256,
            unavailable_functions: response.unknown_functions,
        },
        model: response.model,
        reasoning_effort: response.reasoning_effort,
    })
}

struct AttemptRequest<'a> {
    scenario_id: ScenarioId,
    run_id: &'a str,
    attempt_number: u32,
    subject: &'a SubjectConfig,
    seed: u64,
    progress_interval: Option<Duration>,
    control: Option<&'a SuiteControl>,
    output: &'a std::path::Path,
    variant: Option<crate::metamorphic::Transform>,
    variant_writer: Option<&'a str>,
}

async fn run_once(context: &Arc<E2eContext>, request: AttemptRequest<'_>) -> E2eRunReport {
    let AttemptRequest {
        scenario_id,
        run_id,
        attempt_number,
        subject,
        seed,
        progress_interval,
        control,
        output,
        variant,
        variant_writer,
    } = request;
    let started = Instant::now();
    let attempt_id = Uuid::new_v4().simple().to_string();
    let session_id = format!("e2e_{attempt_id}");
    if scenario_id.execution_kind() == ScenarioExecutionKind::AdaptiveFlow {
        return run_adaptive_once(
            context,
            AdaptiveAttemptRequest {
                scenario_id,
                run_id,
                attempt_number,
                subject,
                seed,
                control,
                output,
                attempt_id,
                started,
            },
        )
        .await;
    }
    if scenario_id.execution_kind() == ScenarioExecutionKind::CompositeFlow {
        return run_composite_once(
            context,
            CompositeAttemptRequest {
                scenario_id,
                run_id,
                attempt_number,
                subject,
                seed,
                control,
                output,
                attempt_id,
                started,
            },
        )
        .await;
    }
    let materialized = match scenario_id.materialize(&attempt_id, seed) {
        Ok(materialized) => materialized,
        Err(error) => {
            let spec = scenario_id.spec(&attempt_id);
            let mut report = E2eRunReport::new(
                run_id.to_string(),
                attempt_id,
                attempt_number,
                session_id,
                spec.prompt.clone(),
            );
            report.push_failure(
                RunStatus::InfrastructureError,
                FailurePhase::Setup,
                format!("scenario materialization failed: {error:#}"),
            );
            report.wall_time_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
            ensure_assessment_results(&spec, &mut report);
            report.refresh_dimensions(false);
            return report;
        }
    };
    let MaterializedScenario { spec, case, module } = materialized;
    let expects_deliverables = !case.deliverable_contract.artifacts.is_empty();
    let mut report = E2eRunReport::new(
        run_id.to_string(),
        attempt_id.clone(),
        attempt_number,
        session_id.clone(),
        spec.prompt.clone(),
    );

    if let Err(error) = emit_event(
        control,
        SuiteEvent::AttemptStarted {
            scenario_id,
            run_id: run_id.to_string(),
            attempt_id: attempt_id.clone(),
            session_id: session_id.clone(),
        },
    )
    .await
    {
        record_checkpoint_failure(
            &mut report,
            FailurePhase::Setup,
            format!("persist attempt checkpoint: {error:#}"),
        );
        ensure_assessment_results(&spec, &mut report);
        report.refresh_dimensions(expects_deliverables);
        return report;
    }
    emit_attempt_phase(
        control,
        SuitePhase::SettingUp,
        FailurePhase::Setup,
        &mut report,
    )
    .await;

    if report.failures.is_empty() {
        if let Err(error) = execute(
            context.as_ref(),
            ExecutionRequest {
                subject,
                run_id: &attempt_id,
                session_id: &session_id,
                spec: &spec,
                case: &case,
                module,
                progress_interval,
                control,
                output,
                variant,
                variant_writer,
            },
            &mut report,
        )
        .await
        {
            report.push_typed_failure(
                error.status,
                error.phase,
                error.code,
                error.retry_scope,
                error.contamination,
                error.message,
            );
            // After the failure is pushed: the evidence depends on the run's cause.
            if report.mechanism_evidence.is_none() {
                report.mechanism_evidence =
                    crate::mechanism_gates::partial_evidence(spec.id, &report);
            }
        }
    }

    emit_attempt_phase(
        control,
        SuitePhase::Persisting,
        FailurePhase::Collect,
        &mut report,
    )
    .await;
    emit_attempt_phase(
        control,
        SuitePhase::CleaningUp,
        FailurePhase::Cleanup,
        &mut report,
    )
    .await;
    report.duplicate_entry_events = context.duplicate_entry_events();
    if let Err(error) = context.unbind_turn_completed().await {
        report.push_failure(
            RunStatus::InfrastructureError,
            FailurePhase::Cleanup,
            format!(
                "scenario '{}': unbind harness::on-turn-completed failed: {error:#}",
                spec.id
            ),
        );
    }
    match context.teardown(&session_id).await {
        Ok(removed) => {
            if let Some(mut bindings) = report.trigger_bindings.take() {
                bindings.teardown_removed = Some(removed);
                let sessions =
                    crate::trigger_bindings::sessions(&session_id, report.metrics.as_deref());
                let verified =
                    crate::trigger_bindings::verify_teardown(context, &sessions, &mut bindings)
                        .await;
                report.trigger_bindings = Some(bindings);
                if let Err(error) = verified {
                    report.push_failure(
                        RunStatus::InfrastructureError,
                        FailurePhase::Cleanup,
                        format!(
                            "scenario '{}': verify the teardown of observer bindings: {error:#}",
                            spec.id
                        ),
                    );
                }
            }
        }
        Err(error) => report.push_failure(
            RunStatus::InfrastructureError,
            FailurePhase::Cleanup,
            format!(
                "scenario '{}': harness::teardown failed: {error:#}",
                spec.id
            ),
        ),
    }
    if let Err(error) = module.cleanup(context, &attempt_id).await {
        let failure = cleanup_failure(format!(
            "scenario '{}': scenario cleanup failed: {error:#}",
            spec.id
        ));
        report.push_typed_failure(
            failure.status,
            failure.phase,
            failure.code,
            failure.retry_scope,
            failure.contamination,
            failure.message,
        );
    }
    if crate::scenarios::kanban::IDS.contains(&spec.id) && report.deliverables.is_empty() {
        let diagnostic =
            crate::scenarios::kanban::diagnostics(&attempt_id).and_then(|mut value| {
                let policy = crate::redaction::RedactionPolicy::from_environment();
                report
                    .asset_redaction
                    .merge(policy.redact_value(&mut value));
                policy.assert_clean(&serde_json::to_vec(&value)?)?;
                artifact::write_json(
                    output,
                    &PathBuf::from("evidence")
                        .join(run_id)
                        .join(&attempt_id)
                        .join("kanban-controller.json"),
                    "kanban_controller",
                    "runtime_diagnostics",
                    &value,
                )
            });
        match diagnostic {
            Ok(reference) => report.evidence.push(reference),
            Err(error) => report.push_failure(
                RunStatus::InfrastructureError,
                FailurePhase::Collect,
                format!("preserve Kanban controller diagnostics: {error:#}"),
            ),
        }
    }
    asset::reconcile_after_cleanup(output, &report.deliverables, &mut report.asset_assessments);
    if let Some(capture_manifest) = report.asset_capture_manifest.clone() {
        match asset::persist_after_cleanup(output, &capture_manifest, &report.asset_assessments) {
            Ok(reconciliation_manifest) => {
                report.asset_capture_manifest = Some(reconciliation_manifest.clone());
                report.evidence.push(reconciliation_manifest);
            }
            Err(error) => report.push_failure(
                RunStatus::InfrastructureError,
                FailurePhase::Cleanup,
                format!("persist post-cleanup asset reconciliation: {error:#}"),
            ),
        }
    }
    report.wall_time_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
    finish_native_assessment(&spec, &mut report);
    // The invariants are those of iii's loop.
    if !subject.foreign() {
        observe_harness(subject, &mut report);
    }
    report.update_cost();
    report.update_efficiency();
    report.refresh_dimensions(expects_deliverables);
    // Status, score, cost, and efficiency are final; the behavioral audit
    // below is advisory evidence and only ever fills `report.audit`.
    let audit = crate::audit::run_audit(&spec, &report);
    report.audit = Some(audit);
    attach_user_readings(module, &mut report);
    if let Err(error) = emit_event(
        control,
        SuiteEvent::AttemptFinished {
            attempt_id: attempt_id.clone(),
        },
    )
    .await
    {
        record_checkpoint_failure(
            &mut report,
            FailurePhase::Cleanup,
            format!("persist attempt completion: {error:#}"),
        );
        report.refresh_dimensions(expects_deliverables);
    }
    report
}

struct CompositeAttemptRequest<'a> {
    scenario_id: ScenarioId,
    run_id: &'a str,
    attempt_number: u32,
    subject: &'a SubjectConfig,
    seed: u64,
    control: Option<&'a SuiteControl>,
    output: &'a std::path::Path,
    attempt_id: String,
    started: Instant,
}

struct AdaptiveAttemptRequest<'a> {
    scenario_id: ScenarioId,
    run_id: &'a str,
    attempt_number: u32,
    subject: &'a SubjectConfig,
    seed: u64,
    control: Option<&'a SuiteControl>,
    output: &'a std::path::Path,
    attempt_id: String,
    started: Instant,
}

async fn run_adaptive_once(
    context: &Arc<E2eContext>,
    request: AdaptiveAttemptRequest<'_>,
) -> E2eRunReport {
    let AdaptiveAttemptRequest {
        scenario_id,
        run_id,
        attempt_number,
        subject,
        seed,
        control,
        output,
        attempt_id,
        started,
    } = request;
    let session_id = format!("adaptive_{attempt_id}");
    let materialized = match scenario_id.materialize(&attempt_id, seed) {
        Ok(materialized) => materialized,
        Err(error) => {
            let spec = scenario_id.spec(&attempt_id);
            let mut report = E2eRunReport::new(
                run_id.to_string(),
                attempt_id,
                attempt_number,
                session_id,
                spec.prompt.clone(),
            );
            report.push_failure(
                RunStatus::InfrastructureError,
                FailurePhase::Setup,
                format!("adaptive scenario materialization failed: {error:#}"),
            );
            report.wall_time_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
            ensure_assessment_results(&spec, &mut report);
            report.refresh_dimensions(false);
            return report;
        }
    };
    let MaterializedScenario { spec, case, .. } = materialized;
    let mut report = E2eRunReport::new(
        run_id.to_string(),
        attempt_id.clone(),
        attempt_number,
        session_id.clone(),
        spec.prompt.clone(),
    );
    let execution_id = control
        .map(|control| control.execution_id.clone())
        .unwrap_or_else(|| run_id.to_string());
    if let Err(error) = emit_event(
        control,
        SuiteEvent::AttemptStarted {
            scenario_id,
            run_id: run_id.to_string(),
            attempt_id: attempt_id.clone(),
            session_id,
        },
    )
    .await
    {
        record_checkpoint_failure(
            &mut report,
            FailurePhase::Setup,
            format!("persist adaptive attempt checkpoint: {error:#}"),
        );
    }
    if report.failures.is_empty()
        && emit_attempt_phase(
            control,
            SuitePhase::SettingUp,
            FailurePhase::Setup,
            &mut report,
        )
        .await
    {
        match adaptive_runtime(
            scenario_id,
            context.clone(),
            &subject.model,
            &subject.provider,
            subject.agent.as_deref(),
            output,
            &attempt_id,
        ) {
            Ok(mut runtime) => {
                let cancellation = control.map_or_else(
                    || watch::channel(false).1,
                    |control| control.cancellation.clone(),
                );
                let planner = match adaptive_planner_metadata(scenario_id, &spec) {
                    Ok(metadata) => {
                        plan_adaptive_workflow(AgentPlannerRequest {
                            context,
                            model: &subject.model,
                            provider: &subject.provider,
                            agent: subject.agent.as_deref(),
                            scenario_prompt: &spec.prompt,
                            policy: &runtime.policy,
                            catalog: &runtime.catalog,
                            metadata: &metadata,
                            execution_id: &execution_id,
                            run_id,
                            attempt_id: &attempt_id,
                            cancellation: Some(&cancellation),
                        })
                        .await
                    }
                    Err(error) => Err(error),
                };
                match planner {
                    Err(error) => {
                        let cleanup_result = runtime
                            .cleanup_hook
                            .cleanup(&WorkflowCleanupContext {
                                workflow_id: runtime.materialized.definition.id.clone(),
                                workflow_sha256: runtime
                                    .materialized
                                    .definition
                                    .canonical_sha256()
                                    .unwrap_or_default(),
                                run_id: run_id.into(),
                                attempt_id: attempt_id.clone(),
                                output_dir: output.into(),
                            })
                            .await;
                        let failure = adaptive_planner_failure(format!("{error:#}"));
                        report.push_typed_failure(
                            failure.status,
                            failure.phase,
                            failure.code,
                            failure.retry_scope,
                            failure.contamination,
                            failure.message,
                        );
                        if let Err(cleanup_error) = cleanup_result {
                            report.push_failure(
                                RunStatus::InfrastructureError,
                                FailurePhase::Cleanup,
                                format!(
                                    "cleanup after adaptive planning failure: {cleanup_error:#}"
                                ),
                            );
                        }
                    }
                    Ok(planner) => {
                        runtime.plans = planner.plans;
                        runtime.completed_node_ids = planner.completed_node_ids;
                        runtime.materialized = planner.materialized;
                        let planner_cost = planner
                            .evidence
                            .usage
                            .as_ref()
                            .and_then(|usage| usage.cost_usd);
                        match artifact::write_json(
                            output,
                            &PathBuf::from("evidence")
                                .join(run_id)
                                .join(&attempt_id)
                                .join("adaptive-plan-evidence.json"),
                            "adaptive-plan-evidence",
                            "adaptive_plan_evidence",
                            &planner.evidence,
                        ) {
                            Ok(evidence) => report.evidence.push(evidence),
                            Err(error) => report.push_failure(
                                RunStatus::InfrastructureError,
                                FailurePhase::Collect,
                                format!("persist adaptive plan evidence: {error:#}"),
                            ),
                        }
                        if report.failures.is_empty()
                            && emit_attempt_phase(
                                control,
                                SuitePhase::Executing,
                                FailurePhase::Execute,
                                &mut report,
                            )
                            .await
                        {
                            let uses_harness =
                                runtime.materialized.definition.nodes.iter().any(|node| {
                                    crate::workflow::opens_harness_session(&node.step_type)
                                });
                            let bind_result = if uses_harness {
                                context.bind_turn_completed().await
                            } else {
                                Ok(())
                            };
                            if let Err(error) = bind_result {
                                report.push_failure(
                                    RunStatus::InfrastructureError,
                                    FailurePhase::Setup,
                                    format!("bind adaptive Harness observation: {error:#}"),
                                );
                            } else {
                                let cancelled = cancellation.clone();
                                let outcome = execute_adaptive_workflow(
                                    &runtime.policy,
                                    &runtime.plans,
                                    &runtime.completed_node_ids,
                                    runtime.catalog,
                                    WorkflowExecutionRequest {
                                        output_dir: output.to_path_buf(),
                                        run_id: run_id.to_string(),
                                        attempt_id: Some(attempt_id.clone()),
                                        attempt_number,
                                        cancellation,
                                        cleanup_hook: runtime.cleanup_hook,
                                    },
                                )
                                .await;
                                if uses_harness {
                                    if let Err(error) = context.unbind_turn_completed().await {
                                        report.push_failure(
                                            RunStatus::InfrastructureError,
                                            FailurePhase::Cleanup,
                                            format!(
                                                "unbind adaptive Harness observation: {error:#}"
                                            ),
                                        );
                                    }
                                }
                                match outcome {
                                    Ok(_) if *cancelled.borrow() => {
                                        report.push_typed_failure(
                                            RunStatus::InfrastructureError,
                                            FailurePhase::Execute,
                                            "execution_cancelled",
                                            crate::report::RetryScope::None,
                                            crate::report::ContaminationScope::None,
                                            "adaptive workflow was cancelled",
                                        );
                                    }
                                    Ok(workflow) => {
                                        populate_composite_report(&mut report, workflow, &spec)
                                    }
                                    Err(error) => report.push_failure(
                                        RunStatus::InfrastructureError,
                                        FailurePhase::Execute,
                                        format!("execute adaptive scenario: {error:#}"),
                                    ),
                                }
                                if let Some(planner_cost) = planner_cost {
                                    let workflow_cost = report.cost.subject_usd.unwrap_or(0.0);
                                    report.cost.subject_usd = Some(workflow_cost + planner_cost);
                                    report.cost.total_usd = report.cost.subject_usd;
                                }
                                if let (Some(actual), Some(limit)) = (
                                    report.cost.subject_usd,
                                    case.inputs["workflow_resource_budgets"]["max_cost_usd"]
                                        .as_f64(),
                                ) {
                                    if actual > limit {
                                        report.push_failure(
                                            RunStatus::ResourceLimit,
                                            FailurePhase::Execute,
                                            format!(
                                                "adaptive aggregate subject cost ${actual:.6} exceeded the scenario envelope ${limit:.6}"
                                            ),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Err(error) => report.push_failure(
                RunStatus::InfrastructureError,
                FailurePhase::Setup,
                format!("materialize adaptive runtime: {error:#}"),
            ),
        }
    }
    report.wall_time_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
    zero_unreached_criteria(&spec, &mut report);
    if report.assessment_results.is_empty() {
        ensure_assessment_results(&spec, &mut report);
    }
    report.update_efficiency();
    report.refresh_dimensions(false);
    emit_attempt_phase(
        control,
        SuitePhase::Persisting,
        FailurePhase::Collect,
        &mut report,
    )
    .await;
    if let Err(error) = emit_event(
        control,
        SuiteEvent::AttemptFinished {
            attempt_id: attempt_id.clone(),
        },
    )
    .await
    {
        record_checkpoint_failure(
            &mut report,
            FailurePhase::Cleanup,
            format!("persist adaptive attempt completion: {error:#}"),
        );
    }
    report
}

/// The planner's own turn failed as a native turn does and is classified the
/// same way; a plan in the wrong format is `adaptive_plan_invalid`.
fn adaptive_planner_failure(rendered: String) -> RunFailure {
    if let Some(turn) = rendered.strip_prefix("wait for adaptive planner turn: ") {
        let mut failure = subject_failure(FailurePhase::Execute, turn.to_string());
        failure.message = format!("adaptive planner: {}", failure.message);
        return failure;
    }
    let status = adaptive_planner_failure_status(&rendered);
    let mut failure = RunFailure::new(
        status,
        FailurePhase::Execute,
        format!("adaptive planning failed: {rendered}"),
    );
    if status == RunStatus::SubjectError {
        failure.code = "adaptive_plan_invalid".into();
    }
    failure
}

fn adaptive_planner_failure_status(message: &str) -> RunStatus {
    if [
        "strict adaptive planner JSON",
        "agent-authored adaptive plans",
        "adaptive plan revision",
        "adaptive planner response",
        "trusted evidence ids",
        "unknown template",
        "node bound",
        "plan depth",
    ]
    .iter()
    .any(|signal| message.contains(signal))
    {
        RunStatus::SubjectError
    } else {
        RunStatus::InfrastructureError
    }
}

fn adaptive_planner_metadata(
    scenario_id: ScenarioId,
    spec: &ScenarioSpec,
) -> Result<AdaptivePlannerMetadata> {
    let invalidation = match scenario_id {
        ScenarioId::IncidentResponse => AdaptivePlannerInvalidation {
            description: "A trusted candidate-validation probe invalidated the initial diagnosis-only plan and requires bounded remediation plus revalidation before terminal action."
                .into(),
            evidence_ids: vec![
                crate::workflow::incident_response::INVALIDATION_EVIDENCE_ID.into(),
            ],
        },
        ScenarioId::ReleaseTrainRecovery => AdaptivePlannerInvalidation {
            description: "The trusted promotion preview exposed an incompatible historical latest graph and invalidated the stale null-CAS operation."
                .into(),
            evidence_ids: vec![
                crate::workflow::release_train_recovery::INVALIDATION_EVIDENCE_ID.into(),
            ],
        },
        ScenarioId::CrossRepoContractMigration => AdaptivePlannerInvalidation {
            description: "The trusted canary revealed consumer B and proved that the v2-only route plan breaks backwards compatibility."
                .into(),
            evidence_ids: vec![
                crate::workflow::cross_repo_contract_migration::CANARY_EVIDENCE_ID.into(),
            ],
        },
        _ => bail!(
            "scenario '{}' has no runner-owned adaptive invalidation",
            scenario_id.as_str()
        ),
    };
    Ok(AdaptivePlannerMetadata {
        scenario_id: scenario_id.as_str().into(),
        objective: spec.prompt.clone(),
        reference_checks: spec
            .criteria
            .iter()
            .map(|criterion| AdaptivePlannerReferenceCheck {
                id: criterion.id.into(),
                description: criterion.description.into(),
            })
            .collect(),
        invalidation,
    })
}

async fn run_composite_once(
    context: &Arc<E2eContext>,
    request: CompositeAttemptRequest<'_>,
) -> E2eRunReport {
    let CompositeAttemptRequest {
        scenario_id,
        run_id,
        attempt_number,
        subject,
        seed,
        control,
        output,
        attempt_id,
        started,
    } = request;
    let session_id = format!("scenario_{attempt_id}");
    let materialized = match scenario_id.materialize(&attempt_id, seed) {
        Ok(materialized) => materialized,
        Err(error) => {
            let spec = scenario_id.spec(&attempt_id);
            let mut report = E2eRunReport::new(
                run_id.to_string(),
                attempt_id,
                attempt_number,
                session_id,
                spec.prompt.clone(),
            );
            report.push_failure(
                RunStatus::InfrastructureError,
                FailurePhase::Setup,
                format!("composite scenario materialization failed: {error:#}"),
            );
            report.wall_time_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
            ensure_assessment_results(&spec, &mut report);
            report.refresh_dimensions(false);
            return report;
        }
    };
    let MaterializedScenario { spec, .. } = materialized;
    let mut report = E2eRunReport::new(
        run_id.to_string(),
        attempt_id.clone(),
        attempt_number,
        session_id.clone(),
        spec.prompt.clone(),
    );
    if let Err(error) = emit_event(
        control,
        SuiteEvent::AttemptStarted {
            scenario_id,
            run_id: run_id.to_string(),
            attempt_id: attempt_id.clone(),
            session_id,
        },
    )
    .await
    {
        record_checkpoint_failure(
            &mut report,
            FailurePhase::Setup,
            format!("persist attempt checkpoint: {error:#}"),
        );
    }

    if report.failures.is_empty() {
        emit_attempt_phase(
            control,
            SuitePhase::SettingUp,
            FailurePhase::Setup,
            &mut report,
        )
        .await;
    }

    if report.failures.is_empty()
        && emit_attempt_phase(
            control,
            SuitePhase::Executing,
            FailurePhase::Execute,
            &mut report,
        )
        .await
    {
        match composite_runtime(
            scenario_id,
            context.clone(),
            &subject.model,
            &subject.provider,
            subject.agent.as_deref(),
        ) {
            Ok(runtime) => {
                let uses_harness = runtime
                    .definition
                    .nodes
                    .iter()
                    .any(|node| crate::workflow::opens_harness_session(&node.step_type));
                let bind_result = if uses_harness {
                    context.bind_turn_completed().await
                } else {
                    Ok(())
                };
                if let Err(error) = bind_result {
                    report.push_failure(
                        RunStatus::InfrastructureError,
                        FailurePhase::Setup,
                        format!("bind composite Harness observation: {error:#}"),
                    );
                } else {
                    let cancellation = control.map_or_else(
                        || watch::channel(false).1,
                        |control| control.cancellation.clone(),
                    );
                    let outcome = execute_workflow(
                        &runtime.definition,
                        runtime.catalog,
                        WorkflowExecutionRequest {
                            output_dir: output.to_path_buf(),
                            run_id: run_id.to_string(),
                            attempt_id: Some(attempt_id.clone()),
                            attempt_number,
                            cancellation,
                            cleanup_hook: runtime.cleanup_hook,
                        },
                    )
                    .await;
                    if uses_harness {
                        if let Err(error) = context.unbind_turn_completed().await {
                            report.push_failure(
                                RunStatus::InfrastructureError,
                                FailurePhase::Cleanup,
                                format!("unbind composite Harness observation: {error:#}"),
                            );
                        }
                    }
                    match outcome {
                        Ok(workflow) => populate_composite_report(&mut report, workflow, &spec),
                        Err(error) => report.push_failure(
                            RunStatus::InfrastructureError,
                            FailurePhase::Execute,
                            format!("execute composite scenario: {error:#}"),
                        ),
                    }
                }
            }
            Err(error) => report.push_failure(
                RunStatus::InfrastructureError,
                FailurePhase::Setup,
                format!("materialize composite runtime: {error:#}"),
            ),
        }
    }

    report.wall_time_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
    zero_unreached_criteria(&spec, &mut report);
    if report.assessment_results.is_empty() {
        ensure_assessment_results(&spec, &mut report);
    }
    report.update_efficiency();
    report.refresh_dimensions(false);
    emit_attempt_phase(
        control,
        SuitePhase::Persisting,
        FailurePhase::Collect,
        &mut report,
    )
    .await;
    if let Err(error) = emit_event(
        control,
        SuiteEvent::AttemptFinished {
            attempt_id: attempt_id.clone(),
        },
    )
    .await
    {
        record_checkpoint_failure(
            &mut report,
            FailurePhase::Cleanup,
            format!("persist composite attempt completion: {error:#}"),
        );
    }
    report
}

fn populate_composite_report(
    report: &mut E2eRunReport,
    workflow: crate::workflow::WorkflowAttemptReport,
    spec: &ScenarioSpec,
) {
    report.session_id = workflow
        .steps
        .iter()
        .find_map(|step| step.harness_session_id.clone())
        .unwrap_or_else(|| format!("scenario_{}", workflow.attempt_id));
    report.wall_time_ms = workflow.duration_ms;
    report.criteria = workflow
        .criteria
        .iter()
        .map(|criterion| {
            let declared = spec
                .criteria
                .iter()
                .find(|declared| declared.id == criterion.id.as_str());
            CriterionReport {
                id: criterion.id.clone(),
                description: declared.map(|criterion| criterion.description.to_owned()),
                label: declared.and_then(|criterion| criterion.label.map(str::to_owned)),
                possible: criterion.weight,
                awarded: criterion.score.and_then(|score| {
                    score.is_finite().then(|| {
                        (score.clamp(0.0, 1.0) * f64::from(criterion.weight)).round() as u8
                    })
                }),
                reason: criterion.summary.clone(),
                gate: declared.map(|criterion| criterion.gate).unwrap_or(false),
                gate_minimum: declared.and_then(|criterion| criterion.gate_minimum),
            }
        })
        .collect();
    report.score = crate::report::criteria_score(&report.criteria);
    report.cost = CostReport {
        subject_usd: workflow.aggregate_cost_usd,
        total_usd: workflow.aggregate_cost_usd,
    };
    report.assessment_results =
        crate::assessment::semantic_test_assessments(&workflow.steps, &workflow.criteria);
    report.evidence.push(workflow.checkpoint.clone());
    report.scenario_flow = Some(ScenarioFlowEvidence {
        definition_sha256: workflow.workflow_sha256.clone(),
        snapshot: workflow.flow_snapshot.clone(),
        checkpoint: workflow.checkpoint.clone(),
        cleanup: workflow.cleanup.clone(),
    });
    let failures = workflow
        .steps
        .iter()
        .flat_map(|step| {
            let harness = crate::workflow::opens_harness_session(&step.step_type);
            step.failures.iter().map(move |failure| {
                let failure = step_failure(failure, harness);
                let message = format!("semantic test '{}': {}", step.node_id, failure.message);
                (failure, message)
            })
        })
        .collect::<Vec<_>>();
    // The steps first: a failed turn is classified by the error its step's
    // transcript recorded.
    report.semantic_tests = workflow.steps;
    for (failure, message) in failures {
        report.push_typed_failure(
            failure.status,
            failure.phase,
            failure.code,
            failure.retry_scope,
            failure.contamination,
            message,
        );
    }
    if workflow.cleanup.status == WorkflowCleanupStatus::Failed {
        report.push_failure(
            RunStatus::InfrastructureError,
            FailurePhase::Cleanup,
            workflow
                .cleanup
                .failure
                .clone()
                .unwrap_or_else(|| "mandatory composite cleanup failed".into()),
        );
    }
    if workflow.technical_failure && report.failures.is_empty() {
        report.push_failure(
            RunStatus::InfrastructureError,
            FailurePhase::Execute,
            "composite scenario ended with an unclassified technical failure",
        );
    }
    if report.failures.is_empty() {
        report.set_completion(
            crate::report::gate_completion(&report.criteria),
            crate::report::EvaluatorAvailability::Available,
        );
        report.finish(RunStatus::Passed);
    }
}

/// The scheduler marks every step failure technical. A step's Harness turn
/// that failed, or a budget the flow spent, is the subject's, classified as
/// in a native run. A step the flow stopped because something else failed
/// is tagged `step_aborted`: its cause is that other failure. The flow's
/// deadline, and the deadline of a step that opened a Harness session
/// (`harness`), are time the subject spent: a resource limit, as a native
/// turn that stops progressing is.
fn step_failure(failure: &crate::workflow::WorkflowStepFailure, harness: bool) -> RunFailure {
    let phase = workflow_failure_phase(failure.phase);
    if failure.message == crate::report::EXECUTION_CANCELLED {
        let mut aborted = RunFailure::new(
            RunStatus::InfrastructureError,
            phase,
            failure.message.clone(),
        );
        aborted.code = "step_aborted".into();
        return aborted;
    }
    if failure.message.starts_with("workflow timed out after ")
        || harness && failure.message.starts_with("step timed out after ")
    {
        return RunFailure::new(RunStatus::ResourceLimit, phase, failure.message.clone());
    }
    if failure.technical
        && !failure.message.starts_with("turn ended as ")
        && !is_resource_limit(&failure.message)
    {
        RunFailure::new(
            RunStatus::InfrastructureError,
            phase,
            failure.message.clone(),
        )
    } else {
        subject_failure(phase, failure.message.clone())
    }
}

fn workflow_failure_phase(phase: WorkflowFailurePhase) -> FailurePhase {
    match phase {
        WorkflowFailurePhase::Preflight => FailurePhase::Setup,
        WorkflowFailurePhase::Execute | WorkflowFailurePhase::Cancel => FailurePhase::Execute,
        WorkflowFailurePhase::Capture | WorkflowFailurePhase::Persist => FailurePhase::Collect,
        WorkflowFailurePhase::Evaluate => FailurePhase::Evaluate,
        WorkflowFailurePhase::Cleanup => FailurePhase::Cleanup,
    }
}

struct RetryRequest<'a> {
    scenario_id: ScenarioId,
    subject: &'a SubjectConfig,
    seed: u64,
    technical_retries: u8,
    progress_interval: Option<Duration>,
    control: Option<&'a SuiteControl>,
    output: &'a std::path::Path,
    variant: Option<crate::metamorphic::Transform>,
    variant_writer: Option<&'a str>,
}

async fn run_with_technical_retries(
    context: &Arc<E2eContext>,
    request: RetryRequest<'_>,
) -> E2eRunReport {
    let RetryRequest {
        scenario_id,
        subject,
        seed,
        technical_retries,
        progress_interval,
        control,
        output,
        variant,
        variant_writer,
    } = request;
    let run_id = Uuid::new_v4().simple().to_string();
    let mut retry_attempts = Vec::with_capacity(technical_retries as usize);
    loop {
        let attempt_number = retry_attempts.len() as u32 + 1;
        let mut report = run_once(
            context,
            AttemptRequest {
                scenario_id,
                run_id: &run_id,
                attempt_number,
                subject,
                seed,
                progress_interval,
                control,
                output,
                variant,
                variant_writer,
            },
        )
        .await;
        mark_provider_stall(subject, &mut report);
        if retry_attempts.len() < technical_retries as usize
            && scenario_id.execution_kind().replay_safe()
            && is_retryable_technical_failure(&report)
            && control.is_none_or(|control| !*control.cancellation.borrow())
        {
            let reason = report
                .failures
                .first()
                .map(|failure| failure.message.as_str())
                .unwrap_or("transient technical failure");
            tracing::warn!(
                scenario = scenario_id.as_str(),
                attempt = retry_attempts.len() + 1,
                max_retries = technical_retries,
                reason,
                "retrying E2E scenario after a transient technical failure"
            );
            retry_attempts.push(RetryAttemptReport::from(&report));
            continue;
        }
        report.attach_retry_attempts(retry_attempts);
        return report;
    }
}

struct RunFailure {
    status: RunStatus,
    phase: FailurePhase,
    code: String,
    retry_scope: crate::report::RetryScope,
    contamination: crate::report::ContaminationScope,
    message: String,
}

struct ExecutionRequest<'a> {
    subject: &'a SubjectConfig,
    run_id: &'a str,
    session_id: &'a str,
    spec: &'a ScenarioSpec,
    case: &'a ScenarioCase,
    module: &'static dyn Scenario,
    progress_interval: Option<Duration>,
    control: Option<&'a SuiteControl>,
    output: &'a std::path::Path,
    variant: Option<crate::metamorphic::Transform>,
    variant_writer: Option<&'a str>,
}

impl RunFailure {
    fn new(status: RunStatus, phase: FailurePhase, message: impl Into<String>) -> Self {
        Self {
            status,
            phase,
            code: crate::report::classify_failure(status, phase),
            retry_scope: crate::report::RetryScope::None,
            contamination: crate::report::ContaminationScope::None,
            message: message.into(),
        }
    }

    fn retryable(
        status: RunStatus,
        phase: FailurePhase,
        code: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            status,
            phase,
            code: code.into(),
            retry_scope: crate::report::RetryScope::SameSlot,
            contamination: crate::report::ContaminationScope::None,
            message: message.into(),
        }
    }
}

/// A failed read of the prompt surface after the turn: the engine's state
/// reads it makes are idempotent, and preflight already rejected a Harness
/// missing them, so the slot reruns.
fn prompt_surface_failure(error: anyhow::Error) -> RunFailure {
    RunFailure::retryable(
        RunStatus::InfrastructureError,
        FailurePhase::Collect,
        "prompt_surface_collection_failed",
        format!("capture the prompt surface: {error:#}"),
    )
}

fn preflight_failure(failure: crate::prompt_surface::PreflightFailure) -> RunFailure {
    let message = format!("Harness preflight: {}", failure.message);
    let mut run_failure = RunFailure::retryable(
        RunStatus::InfrastructureError,
        FailurePhase::Setup,
        failure.code,
        message,
    );
    // A misconfigured stack stays misconfigured on a re-run.
    if failure.code == crate::prompt_surface::HARNESS_MISCONFIGURED {
        run_failure.retry_scope = crate::report::RetryScope::None;
    }
    run_failure
}

/// The most follow-ups one run takes from `Scenario::next_followup`, so a
/// scenario that never answers `None` still ends.
const MAX_HOOK_FOLLOWUPS: usize = 16;

async fn execute(
    context: &E2eContext,
    request: ExecutionRequest<'_>,
    report: &mut E2eRunReport,
) -> Result<(), RunFailure> {
    let ExecutionRequest {
        subject,
        run_id,
        session_id,
        spec,
        case,
        module,
        progress_interval,
        control,
        output,
        variant,
        variant_writer,
    } = request;
    let stuck_timeout = Duration::from_secs(spec.execution.stuck_timeout_seconds);
    if !subject.foreign() {
        report.harness_preflight = Some(
            crate::prompt_surface::preflight(context, subject)
                .await
                .map_err(preflight_failure)?,
        );
    }
    let filesystem_metadata = prepare_filesystem_root(spec)?;
    module
        .setup(context, run_id)
        .await
        .map_err(|error| scenario_setup_failure(error.to_string()))?;
    // Fixtures allocated during setup own the subject's root: use that
    // validated, attempt-owned root for it and its descendants, never the host cwd.
    let filesystem_metadata = module
        .prepared_root(run_id)
        .map_err(|error| scenario_setup_failure(error.to_string()))?
        .map(|root| json!({ "fs_scope": { "root": root } }))
        .or(filesystem_metadata);
    let options_metadata =
        turn_metadata(filesystem_metadata.as_ref(), module.send_metadata(run_id));
    let required_functions = module.required_functions(run_id);
    report.worker_contracts = context
        .observe_function_contracts(&required_functions)
        .await
        .map_err(|error| {
            scenario_setup_failure(format!("required function preflight: {error:#}"))
        })?;
    emit_phase(control, SuitePhase::Executing)
        .await
        .map_err(|error| journal_checkpoint_failure(FailurePhase::Execute, error.to_string()))?;
    ensure_not_cancelled(control)
        .map_err(|error| infrastructure_failure(FailurePhase::Execute, error.to_string()))?;
    let mut armed = crate::mechanism_gates::arm(
        context,
        spec.id,
        session_id,
        run_id,
        subject.agent.as_deref(),
    )
    .await
    .map_err(|error| scenario_setup_failure(format!("arm the mechanism gates: {error:#}")))?;
    context
        .bind_turn_completed()
        .await
        .map_err(|error| infrastructure_failure(FailurePhase::Execute, error.to_string()))?;
    context.count_entry_events(session_id);
    let opening = module
        .opening_message(run_id)
        .unwrap_or_else(|| spec.prompt.clone());
    let mut messages = match variant {
        None => vec![opening],
        Some(transform) => {
            let writer = variant_writer
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{}::{}", subject.provider, subject.model));
            let seed = u64::from_str_radix(&run_id[..run_id.len().min(15)], 16).unwrap_or(0);
            let written = crate::metamorphic::write(context, transform, &opening, &writer, seed)
                .await
                .map_err(|error| {
                    scenario_setup_failure(format!(
                        "write the {} variant: {error:#}",
                        transform.name()
                    ))
                })?;
            let sent = written.messages.clone();
            report.variant = Some(written);
            sent
        }
    };
    // The opening messages a split variant added: the scenario's hooks count
    // exchanges from its own opening message.
    let extra = messages.len() - 1;
    messages.extend(module.dialogue_followups(run_id));
    let scripted_dialogue = messages.len() - extra > 1
        || module.execution_kind() == ScenarioExecutionKind::ScriptedDialogue;
    let mut messages = messages.into_iter();
    let mut hook_followups = 0;
    let mut metrics = None;
    let mut sent_turn_ids = Vec::new();
    for exchange in 0usize.. {
        let message = match messages.next() {
            Some(message) => message,
            None if hook_followups == MAX_HOOK_FOLLOWUPS => {
                tracing::warn!(
                    session_id,
                    scenario = spec.id,
                    "the scenario's follow-ups reached their ceiling of {MAX_HOOK_FOLLOWUPS}"
                );
                break;
            }
            None => match module
                .next_followup(context, run_id, session_id, hook_followups)
                .await
            {
                None => break,
                Some(message) => {
                    hook_followups += 1;
                    message
                }
            },
        };
        let turn = exchange.saturating_sub(extra);
        if exchange > extra {
            module
                .before_followup(context, run_id, session_id, turn - 1)
                .await;
        }
        // The control's stop reached only the turn that was running: send no new one.
        ensure_not_cancelled(control)
            .map_err(|error| infrastructure_failure(FailurePhase::Execute, error.to_string()))?;
        context.drain_turn_completed_events();
        let request = if crate::scenarios::sends_bare(module, turn) {
            SendRequest::bare(session_id, message)
        } else {
            SendRequest {
                session_id: Some(session_id.to_string()),
                message: MessageInput::Text(message),
                model: Some(subject.model.clone()),
                provider: Some(subject.provider.clone()),
                idempotency_key: Some(format!(
                    "e2e:{run_id}:{}:{}:{exchange}",
                    spec.id,
                    if module.correction(run_id, turn) {
                        "correction"
                    } else {
                        "send"
                    }
                )),
                session: (exchange == 0).then(|| SessionInit {
                    kind: Some(E2E_SESSION_KIND.into()),
                    title: Some(crate::turn_lifecycle::session_title(spec.id)),
                    metadata: Some(json!({
                        "e2e_run_id": run_id,
                        "e2e_scenario": spec.id,
                        "e2e_execution_kind": if scripted_dialogue { "scripted_dialogue" } else { "harness_turn" },
                    })),
                }),
                options: Some(SendOptions {
                    thinking_level: subject.thinking_level.clone(),
                    provider_options: subject.provider_options.clone(),
                    // New sessions only: the Harness refuses a profile on
                    // an existing session, and a dialogue reuses one.
                    agent: (exchange == 0).then(|| subject.agent.clone()).flatten(),
                    // The Harness has no "unbounded" value and falls back to
                    // its own default when the field is absent.
                    max_turns: Some(spec.execution.max_turns.unwrap_or(u32::MAX)),
                    max_cost_usd: subject_cost_cap(subject, spec.id),
                    max_output_tokens: spec.execution.max_output_tokens,
                    max_total_tokens: spec.execution.max_total_tokens,
                    max_validation_retries: spec.execution.max_validation_retries,
                    output: module.output_contract(),
                    functions: Some(e2e_function_policy(
                        spec,
                        module.allowed_functions(run_id),
                    )),
                    metadata: options_metadata.clone(),
                }),
                harness: subject.harness.clone(),
            }
        };
        let response: SendResponse = context
            .trigger("harness::send", request.clone())
            .await
            .map_err(subject_dispatch_failure)?;
        if !response.accepted
            || response.session_id != session_id
            || response.merged == Some(true)
            || response.queued == Some(true)
        {
            return Err(RunFailure::new(
                RunStatus::SubjectError,
                FailurePhase::Execute,
                format!(
                    "harness::send exchange {exchange} returned an unexpected response: {response:?}"
                ),
            ));
        }
        sent_turn_ids.push(response.turn_id.clone());
        if exchange == 0 && armed.resends_first_send() {
            armed.resend(context, &response.turn_id, request).await;
        }
        let wait = context.wait_for_turn(
            spec.id,
            session_id,
            &response.turn_id,
            module.expected_root_outcome(),
            stuck_timeout,
            progress_interval.is_some(),
            control.map(|control| &control.cancellation),
            subject.foreign(),
        );
        let waited = wait_past_deadline(module, run_id, control, DEADLINE_GRACE, wait)
            .await
            .map_err(|error| error.to_string());
        metrics = Some(
            match turn_wait_outcome(spec.id, waited, module.subject_deadline(run_id)) {
                Ok(metrics) => metrics,
                Err(failure) => {
                    if failure.status == RunStatus::ResourceLimit {
                        wait_for_stopped_turn(context, session_id).await;
                    }
                    capture_partial_observation(context, session_id, report).await;
                    // A subject failure still counts in Trends.
                    capture_harness_trends(context, session_id, report, HARNESS_TREND_READS).await;
                    let cancelled = capture_failed_subject_assets(
                        context,
                        module,
                        spec,
                        case,
                        session_id,
                        output,
                        control,
                        subject.foreign(),
                        SETTLED_TREE_GRACE,
                        report,
                    )
                    .await;
                    return Err(failure_after_capture(module, failure, cancelled));
                }
            },
        );
        // Preserve known usage before any later status/transcript read can fail.
        report.metrics = metrics.clone();
    }
    let metrics = metrics.expect("every scenario has at least one scripted message");
    module.after_dialogue(context, run_id, session_id).await;
    match crate::turn_lifecycle::capture(context, spec.id, session_id, &sent_turn_ids, &metrics)
        .await
    {
        Ok(lifecycle) => report.turn_lifecycle = Some(lifecycle),
        Err(error) => {
            capture_partial_observation(context, session_id, report).await;
            return Err(collection_failure(
                FailurePhase::Collect,
                format!("capture the turn lifecycle: {error:#}"),
            ));
        }
    }
    let terminal_status = match context
        .trigger::<_, Option<StatusReport>>(
            "harness::status",
            json!({ "session_id": session_id, "verbose": true }),
        )
        .await
    {
        Ok(Some(status)) if status_of_subject(&status, subject.foreign()) => status,
        Ok(_) => {
            capture_partial_observation(context, session_id, report).await;
            let wanted = match subject.harness.as_deref() {
                Some(harness) => format!("the report of a turn of harness {harness}"),
                None => "a verbose report".into(),
            };
            return Err(RunFailure::new(
                RunStatus::InfrastructureError,
                FailurePhase::Collect,
                format!("harness::status did not return {wanted} for {session_id}"),
            ));
        }
        Err(error) => {
            capture_partial_observation(context, session_id, report).await;
            return Err(collection_failure(FailurePhase::Collect, error.to_string()));
        }
    };
    report.terminal_status = Some(terminal_status);
    emit_attempt_phase(
        control,
        SuitePhase::Collecting,
        FailurePhase::Collect,
        report,
    )
    .await;
    let transcript = context.transcript(session_id).await.map_err(|error| {
        RunFailure::new(
            RunStatus::InfrastructureError,
            FailurePhase::Collect,
            error.to_string(),
        )
    })?;
    report.transient_recovery = Some(
        crate::transient_recovery::collect(context, session_id, &transcript, &metrics)
            .await
            .map_err(|error| {
                RunFailure::new(
                    RunStatus::InfrastructureError,
                    FailurePhase::Collect,
                    format!("read the session tree's transient recovery: {error:#}"),
                )
            })?,
    );
    let response = common::final_response(&transcript);
    let observation = ScenarioObservation {
        case: case.clone(),
        metrics,
        transcript,
        response,
        deliverables: Vec::new(),
    };
    report.transcript = Some(observation.transcript.clone());
    report.metrics = Some(observation.metrics.clone());
    report.trigger_bindings = Some(
        crate::trigger_bindings::collect(
            context,
            session_id,
            &observation.transcript,
            &observation.metrics,
        )
        .await
        .map_err(|error| {
            collection_failure(
                FailurePhase::Collect,
                format!("collect the observer bindings: {error:#}"),
            )
        })?,
    );
    // The usage invariants read them, and so does the graders' error total
    // (`unbatched`). Without them the invariants judge fewer children and
    // leave a nulled total unjudged, and a call that failed inside a child's
    // batch goes uncounted, so a failed fetch must not void the run's outcome.
    match crate::usage_invariants::child_transcripts(context, &observation.metrics).await {
        Ok(transcripts) => report.child_transcripts = transcripts,
        Err(error) => tracing::warn!(
            session_id,
            error = format!("{error:#}"),
            "could not capture descendant transcripts"
        ),
    }
    let sent_root = options_metadata
        .as_ref()
        .and_then(|metadata| metadata.pointer("/fs_scope/root"))
        .and_then(serde_json::Value::as_str);
    if !subject.foreign() {
        report.prompt_surface = Some(
            crate::prompt_surface::collect(context, subject, report, sent_root)
                .await
                .map_err(prompt_surface_failure)?,
        );
    }
    capture_harness_trends(context, session_id, report, HARNESS_TREND_READS).await;
    // The graders read each call as the Harness dispatched it and a batch as
    // the calls it carried; the report keeps what the stack recorded, and the
    // Harness's own checks read the dispatched arguments where they need them.
    let mut observation = observation.unbatched(report.child_transcripts.values());
    if !observation.case.deliverable_contract.artifacts.is_empty() {
        let Some(captured) =
            capture_unless_cancelled(context, module, &observation, run_id, control).await
        else {
            return Err(subject_failure(
                FailurePhase::Collect,
                crate::report::EXECUTION_CANCELLED.into(),
            ));
        };
        let captured =
            capture_assets_before_cleanup(captured, &observation, spec.id, output, report).await?;
        report.scenario_measurements = captured_measurements(&captured).map_err(|error| {
            RunFailure::new(
                RunStatus::InfrastructureError,
                FailurePhase::Collect,
                format!(
                    "scenario '{}' emitted invalid longitudinal measurements: {error:#}",
                    spec.id
                ),
            )
        })?;
        observation.deliverables = captured;
    }
    emit_attempt_phase(
        control,
        SuitePhase::Evaluating,
        FailurePhase::Evaluate,
        report,
    )
    .await;
    let objective = module
        .evaluate(context, &observation, run_id)
        .await
        .map_err(|error| {
            RunFailure::new(
                RunStatus::InfrastructureError,
                FailurePhase::Evaluate,
                format!("scenario '{}' evaluator failed: {error:#}", spec.id),
            )
        })?;
    // After the evaluation: the probes register and remove bindings the
    // scenario's own criteria would count. A probe the stack errs on is the
    // gate's answer, never a collection failure.
    report.mechanism_evidence = crate::mechanism_gates::capture(
        context,
        armed,
        &crate::mechanism_gates::Attempt {
            run_id,
            session_id,
            filesystem_root: spec.filesystem_root.as_deref(),
            transcript: report
                .transcript
                .as_ref()
                .expect("the report holds the recorded transcript"),
            metrics: report
                .metrics
                .as_ref()
                .expect("the report holds the recorded metrics"),
            terminal_status: report
                .terminal_status
                .as_ref()
                .and_then(|status| serde_json::to_value(status).ok()),
        },
    )
    .await;
    apply_objective_evaluation(spec, report, objective)
}

fn apply_objective_evaluation(
    spec: &ScenarioSpec,
    report: &mut E2eRunReport,
    objective: ObjectiveEvaluation,
) -> Result<(), RunFailure> {
    validate_objective_evaluation(spec, &objective).map_err(|error| {
        RunFailure::new(
            RunStatus::InfrastructureError,
            FailurePhase::Evaluate,
            error.to_string(),
        )
    })?;
    report.criteria = criterion_reports(spec, objective.awards);
    report.set_completion(
        objective
            .completion
            .unwrap_or_else(|| crate::report::gate_completion(&report.criteria)),
        crate::report::EvaluatorAvailability::Available,
    );
    report.assessment_results = materialize_assessment_results(spec, &report.criteria);
    update_score(report);
    if let Some(error) = objective.infrastructure_error {
        return Err(infrastructure_failure(FailurePhase::Evaluate, error));
    }
    Ok(())
}

fn captured_measurements(
    deliverables: &[crate::scenarios::CapturedDeliverable],
) -> Result<Vec<ScenarioMeasurement>> {
    let mut measurements = Vec::new();
    let mut ids = HashSet::new();
    for measurement in deliverables
        .iter()
        .filter_map(|deliverable| deliverable.content.as_json())
        .filter_map(|content| {
            content
                .get("measurements")
                .and_then(serde_json::Value::as_array)
        })
        .flatten()
    {
        let id = measurement
            .get("id")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .context("measurement id must be a non-empty string")?;
        let value = measurement
            .get("value")
            .and_then(serde_json::Value::as_f64)
            .filter(|value| value.is_finite())
            .context("measurement value must be a finite number")?;
        let unit = measurement
            .get("unit")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|unit| !unit.is_empty())
            .context("measurement unit must be a non-empty string")?;
        if !ids.insert(id.to_string()) {
            bail!("measurement id '{id}' is duplicated");
        }
        measurements.push(ScenarioMeasurement {
            id: id.to_string(),
            value,
            unit: unit.to_string(),
            origin: ObservationMetricOrigin::Observed,
        });
    }
    measurements.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(measurements)
}

fn finish_native_assessment(spec: &ScenarioSpec, report: &mut E2eRunReport) {
    zero_unreached_criteria(spec, report);
    ensure_assessment_results(spec, report);
    if report
        .failures
        .iter()
        .all(|failure| failure.code == crate::report::SUBJECT_LEFTOVER)
    {
        if report.evaluators.completion == crate::report::EvaluatorAvailability::Available
            || report.assessment_results.is_empty()
        {
            report.finish(RunStatus::Passed);
        } else {
            report.push_failure(
                RunStatus::InfrastructureError,
                FailurePhase::Evaluate,
                format!(
                    "scenario '{}': evaluation completed without criterion observations",
                    spec.id
                ),
            );
        }
    }
}

/// Checks the Harness invariants. Unresolved context limits make the
/// measurement untrustworthy, an infrastructure error the slot re-runs. Any
/// other broken invariant (a lost function result, a call run past the
/// repeated-failure breaker, unmetered or misaccounted usage, a misrouted
/// model, a lost transient recovery, an observer binding out of contract, a
/// drifted prompt surface, a turn event or session state out of contract, a
/// session without a shared prompt prefix, a mechanism gate) is incomplete
/// like a failed gate, whatever the agent delivered; the score stays what the
/// criteria awarded. On the approvals stack an approver releases every call,
/// which bypasses the breaker, so none runs past it.
fn observe_harness(subject: &SubjectConfig, report: &mut E2eRunReport) {
    use crate::harness_invariants::HarnessInvariant;
    use crate::report::{CompletionState, EvaluatorAvailability};

    report.harness_violations = crate::harness_invariants::violations(report, subject);
    let repeated = crate::harness_metrics::repeated_failures(report);
    report.harness_violations.extend(repeated);
    let broken = |invariant| {
        report
            .harness_violations
            .iter()
            .filter(|violation| violation.invariant == invariant)
            .map(|violation| violation.detail.as_str())
            .collect::<Vec<_>>()
            .join("; ")
    };
    let unresolved = broken(HarnessInvariant::FallbackContextLimits);
    if !unresolved.is_empty() {
        report.push_typed_failure(
            RunStatus::InfrastructureError,
            FailurePhase::Evaluate,
            "context_limits_unresolved",
            crate::report::RetryScope::SameSlot,
            crate::report::ContaminationScope::None,
            format!("the context-manager fell back to 8192-token limits: {unresolved}"),
        );
        report.set_completion(
            CompletionState::Undetermined,
            EvaluatorAvailability::Unavailable,
        );
    } else if !report.harness_violations.is_empty() {
        report.set_completion(
            CompletionState::TaskIncomplete,
            EvaluatorAvailability::Available,
        );
    }
}

/// A subject stopped by a resource limit spent the budget the task allows
/// without finishing it, and one that failed by itself (the agent or the
/// Harness) did not finish it either: every criterion it did not reach scores
/// zero, so the run keeps a score and a comparison counts it instead of
/// dropping it. A scenario that scored the partial delivery keeps that score.
/// Native, composite and adaptive flows all end here.
pub(crate) fn zero_unreached_criteria(spec: &ScenarioSpec, report: &mut E2eRunReport) {
    use crate::report::RunCause;
    let Some(cause) = report
        .cause
        .filter(|cause| cause.counted() && *cause != RunCause::Evaluated)
    else {
        return;
    };
    if report.score.is_some() {
        return;
    }
    let failure = report
        .failures
        .iter()
        .find(|failure| failure.code != "step_aborted")
        .map_or("the subject was stopped", |failure| &failure.message);
    let reason = if cause == RunCause::ResourceLimit {
        format!("not reached within the run's resource limits: {failure}")
    } else {
        format!("not reached before the subject failed: {failure}")
    };
    let awards = spec
        .criteria
        .iter()
        .map(|criterion| CriterionAward {
            id: criterion.id.into(),
            awarded: Some(0),
            reason: reason.clone(),
        })
        .collect();
    report.criteria = criterion_reports(spec, awards);
    report.assessment_results = materialize_assessment_results(spec, &report.criteria);
    update_score(report);
}

fn ensure_assessment_results(spec: &ScenarioSpec, report: &mut E2eRunReport) {
    let declared = spec.declared_assessments();
    let complete = report.assessment_results.len() == declared.len()
        && report
            .assessment_results
            .iter()
            .zip(&declared)
            .all(|(result, declaration)| result.criterion_id == declaration.criterion_id);
    if complete {
        return;
    }
    let reason = report
        .failures
        .first()
        .map(|failure| format!("assessment_not_evaluated: {}", failure.message))
        .unwrap_or_else(|| {
            "assessment_not_evaluated: execution did not reach assessment materialization".into()
        });
    report.assessment_results = materialize_assessment_results(spec, &report.criteria);
    for result in &mut report.assessment_results {
        result.outcome = AssessmentOutcome::NotEvaluated;
        result.score = None;
        result.summary = reason.clone();
    }
}

fn materialize_assessment_results(
    spec: &ScenarioSpec,
    criteria: &[CriterionReport],
) -> Vec<AssessmentResult> {
    spec.declared_assessments()
        .into_iter()
        .map(|declaration| {
            let criterion = criteria
                .iter()
                .find(|criterion| criterion.id == declaration.criterion_id);
            let awarded = criterion.and_then(|criterion| criterion.awarded);
            AssessmentResult {
                criterion_id: declaration.criterion_id.clone(),
                target: AssessmentTarget {
                    kind: AssessmentTargetKind::Criterion,
                    id: declaration.criterion_id,
                },
                kind: declaration.kind,
                policy: declaration.policy,
                dimension: declaration.dimension,
                outcome: score_assessment_outcome(awarded, declaration.possible),
                score: awarded.map(|awarded| AssessmentScore {
                    awarded,
                    possible: declaration.possible,
                }),
                summary: criterion
                    .map(|criterion| criterion.reason.clone())
                    .unwrap_or_else(|| "Deterministic assessment was not evaluated.".into()),
                evidence: Vec::new(),
            }
        })
        .collect()
}

fn score_assessment_outcome(awarded: Option<u8>, possible: u8) -> AssessmentOutcome {
    match awarded {
        None => AssessmentOutcome::NotEvaluated,
        Some(awarded) if awarded == possible => AssessmentOutcome::Passed,
        Some(0) => AssessmentOutcome::Failed,
        Some(_) => AssessmentOutcome::Partial,
    }
}

async fn capture_assets_before_cleanup(
    captured: anyhow::Result<Vec<crate::scenarios::CapturedDeliverable>>,
    observation: &ScenarioObservation,
    scenario_id: &str,
    output: &Path,
    report: &mut E2eRunReport,
) -> Result<Vec<crate::scenarios::CapturedDeliverable>, RunFailure> {
    let captured = match captured {
        Ok(captured) => captured,
        Err(error) => {
            let mut message = format!(
                "scenario '{}' asset capture was unreadable: {error:#}",
                scenario_id
            );
            let mut evaluation = asset::failed_capture_evaluation(
                &observation.case,
                crate::assessment::AssetValidationOutcome::Unreadable,
                &message,
            );
            match asset::persist_before_cleanup(
                output,
                &report.run_id,
                &report.attempt_id,
                &mut evaluation,
            ) {
                Ok(manifest) => {
                    report.asset_capture_manifest = Some(manifest.clone());
                    report.evidence.push(manifest);
                }
                Err(persist_error) => {
                    message.push_str(&format!(
                        "; persist unreadable asset inventory: {persist_error:#}"
                    ));
                }
            }
            report.asset_assessments = evaluation.assessments;
            report.asset_redaction.merge(evaluation.redaction);
            return Err(RunFailure::new(
                RunStatus::InfrastructureError,
                FailurePhase::Collect,
                message,
            ));
        }
    };
    let mut evaluation = asset::evaluate_assets(
        &observation.case,
        captured.clone(),
        AssetCaptureLimits::default(),
    )
    .map_err(|error| {
        RunFailure::new(
            RunStatus::InfrastructureError,
            FailurePhase::Evaluate,
            format!(
                "scenario '{}' deterministic asset validation failed: {error:#}",
                scenario_id
            ),
        )
    })?;
    let manifest = match asset::persist_before_cleanup(
        output,
        &report.run_id,
        &report.attempt_id,
        &mut evaluation,
    ) {
        Ok(manifest) => manifest,
        Err(error) => {
            report.deliverables = evaluation.deliverables;
            report.asset_assessments = evaluation.assessments;
            report.asset_redaction.merge(evaluation.redaction);
            return Err(RunFailure::new(
                RunStatus::InfrastructureError,
                FailurePhase::Collect,
                format!(
                    "scenario '{}' persist asset evidence before cleanup: {error:#}",
                    scenario_id
                ),
            ));
        }
    };
    report.deliverables = evaluation.deliverables;
    report.asset_assessments = evaluation.assessments;
    report.asset_redaction.merge(evaluation.redaction);
    report.asset_capture_manifest = Some(manifest.clone());
    report.evidence.push(manifest);
    Ok(captured)
}

fn prepare_filesystem_root(spec: &ScenarioSpec) -> Result<Option<serde_json::Value>, RunFailure> {
    let Some(root) = spec.filesystem_root.as_ref() else {
        return Ok(None);
    };
    if !root.is_absolute() {
        return Err(RunFailure::new(
            RunStatus::InfrastructureError,
            FailurePhase::Execute,
            format!(
                "scenario {} filesystem root must be absolute: {}",
                spec.id,
                root.display()
            ),
        ));
    }
    std::fs::create_dir_all(root).map_err(|error| {
        RunFailure::new(
            RunStatus::InfrastructureError,
            FailurePhase::Execute,
            format!(
                "create scenario {} filesystem root {}: {error}",
                spec.id,
                root.display()
            ),
        )
    })?;
    let root = root.to_str().ok_or_else(|| {
        RunFailure::new(
            RunStatus::InfrastructureError,
            FailurePhase::Execute,
            format!(
                "scenario {} filesystem root is not valid UTF-8: {}",
                spec.id,
                root.display()
            ),
        )
    })?;
    Ok(Some(json!({ "fs_scope": { "root": root } })))
}

/// The `options.metadata` every send of a run carries: the scenario's own keys
/// plus the runner's (`fs_scope`), which win on a clash. A scenario without
/// keys leaves the runner's metadata untouched, `None` included.
fn turn_metadata(
    filesystem: Option<&Value>,
    scenario: serde_json::Map<String, Value>,
) -> Option<Value> {
    if scenario.is_empty() {
        return filesystem.cloned();
    }
    let mut metadata = scenario;
    if let Some(Value::Object(runner)) = filesystem {
        metadata.extend(runner.clone());
    }
    Some(Value::Object(metadata))
}

async fn capture_partial_observation(
    context: &E2eContext,
    session_id: &str,
    report: &mut E2eRunReport,
) {
    match context.metrics(session_id).await {
        Ok(metrics) => report.metrics = Some(metrics),
        Err(error) => tracing::warn!(
            session_id,
            %error,
            "could not capture partial E2E metrics"
        ),
    }
    match context.transcript(session_id).await {
        Ok(transcript) => report.transcript = Some(transcript),
        Err(error) => tracing::warn!(
            session_id,
            %error,
            "could not capture partial E2E transcript"
        ),
    }
    if let (Some(metrics), Some(transcript)) = (&report.metrics, &report.transcript) {
        match crate::transient_recovery::collect(context, session_id, transcript, metrics).await {
            Ok(turns) => report.transient_recovery = Some(turns),
            Err(error) => tracing::warn!(
                session_id,
                %error,
                "could not capture partial E2E transient recovery"
            ),
        }
    }
}

/// How long the optional trend reads may take together: each read alone may
/// retry for its whole invocation timeout.
const HARNESS_TREND_READS: Duration = Duration::from_secs(30);

/// Trend inputs only: a read that fails, or is still running at `deadline`,
/// leaves its metric absent.
async fn capture_harness_trends(
    context: &E2eContext,
    session_id: &str,
    report: &mut E2eRunReport,
    deadline: Duration,
) {
    let reads = async {
        match context.injected_prompt_tokens(session_id).await {
            Ok(tokens) => report.injected_prompt_tokens = Some(tokens),
            Err(error) => {
                tracing::warn!(session_id, %error, "could not read injected prompt parts")
            }
        }
        match context.judge_call_ms(session_id).await {
            Ok(durations) => report.reconciliation_judge_ms = Some(durations),
            Err(error) => tracing::warn!(session_id, %error, "could not read judge call spans"),
        }
    };
    if tokio::time::timeout(deadline, reads).await.is_err() {
        tracing::warn!(
            session_id,
            ?deadline,
            "the Harness trend reads did not finish in time"
        );
    }
}

/// A resource limit stops the session tree before failing the attempt; the
/// stop lands asynchronously. Wait for the root turn to leave `Running` so the
/// failed subject is captured from a quiescent session.
async fn wait_for_stopped_turn(context: &E2eContext, session_id: &str) {
    let deadline = tokio::time::Instant::now() + STOPPED_TURN_GRACE;
    while tokio::time::Instant::now() < deadline {
        match context
            .trigger::<_, Option<StatusReport>>(
                "harness::status",
                json!({ "session_id": session_id }),
            )
            .await
        {
            Ok(Some(status))
                if matches!(
                    status.status,
                    TurnStatus::Running | TurnStatus::AwaitingFunctions
                ) =>
            {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            _ => return,
        }
    }
}

const STOPPED_TURN_GRACE: Duration = Duration::from_secs(60);

/// How long a turn wait outlives the deadline of a scenario that grades cut
/// subjects.
const DEADLINE_GRACE: Duration = Duration::from_secs(60);

/// How long the session tree of a cut subject may take to settle before it is
/// graded as it is.
const SETTLED_TREE_GRACE: Duration = Duration::from_secs(300);

/// The turn wait, ended `grace` after the scenario's deadline when the
/// scenario grades cut subjects: a session parked on a wake or an observer
/// ignores the stop, and its wait would run to the no-progress timeout.
async fn wait_past_deadline<T>(
    module: &dyn Scenario,
    run_id: &str,
    control: Option<&SuiteControl>,
    grace: Duration,
    wait: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    if !module.grades_cut_subjects() {
        return wait.await;
    }
    let overdue = async {
        while module.subject_deadline(run_id).is_none() {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        tokio::time::sleep(grace).await;
    };
    tokio::select! {
        biased;
        waited = wait => waited,
        () = overdue => {
            ensure_not_cancelled(control)?;
            bail!("the session was still open {}s after its deadline", grace.as_secs())
        }
    }
}

/// Waits, for at most `grace`, until the root turn ended, no function call is
/// pending and the session tree reads complete. A read that fails is repeated.
async fn wait_for_settled_tree(
    context: &E2eContext,
    session_id: &str,
    control: Option<&SuiteControl>,
    grace: Duration,
) {
    let settled = async {
        while ensure_not_cancelled(control).is_ok() {
            let status = context
                .trigger::<_, Option<StatusReport>>(
                    "harness::status",
                    json!({ "session_id": session_id, "verbose": true }),
                )
                .await;
            let ended = matches!(status, Ok(Some(status))
                if !matches!(status.status, TurnStatus::Running | TurnStatus::AwaitingFunctions)
                    && status.pending_function_calls.is_empty());
            if ended
                && context
                    .metrics(session_id)
                    .await
                    .is_ok_and(|metrics| metrics.complete)
            {
                return;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    if tokio::time::timeout(grace, settled).await.is_err() {
        tracing::warn!(
            session_id,
            ?grace,
            "the session tree of a cut subject did not settle"
        );
    }
}

/// A cut subject the runner could not grade leaves the means instead of
/// scoring zero. Recorded before the subject's own failure, it is the run's
/// status. Without the switch the reason is only logged.
fn record_ungraded_subject(module: &dyn Scenario, report: &mut E2eRunReport, reason: &str) {
    if module.grades_cut_subjects() {
        report.push_failure(
            RunStatus::InfrastructureError,
            FailurePhase::Evaluate,
            format!(
                "scenario '{}': the cut subject could not be graded: {reason}",
                module.id()
            ),
        );
    }
}

#[allow(clippy::too_many_arguments)]
async fn capture_failed_subject_assets(
    context: &E2eContext,
    module: &'static dyn Scenario,
    spec: &ScenarioSpec,
    case: &ScenarioCase,
    session_id: &str,
    output: &Path,
    control: Option<&SuiteControl>,
    foreign: bool,
    settle_grace: Duration,
    report: &mut E2eRunReport,
) -> bool {
    if control.is_some_and(|control| *control.cancellation.borrow()) {
        return true;
    }
    if module.grades_cut_subjects() {
        // The scenario stopped the root alone; a child would run on, and spend, through the grading.
        context.stop_session_tree(session_id).await;
        wait_for_settled_tree(context, session_id, control, settle_grace).await;
        if ensure_not_cancelled(control).is_err() {
            return true;
        }
        capture_partial_observation(context, session_id, report).await;
    }
    let status = match context
        .trigger::<_, Option<StatusReport>>(
            "harness::status",
            json!({ "session_id": session_id, "verbose": true }),
        )
        .await
    {
        Ok(Some(status)) => status,
        Ok(None) => {
            record_ungraded_subject(module, report, "harness::status returned no session");
            return false;
        }
        Err(error) => {
            tracing::warn!(
                session_id,
                %error,
                "could not confirm failed E2E subject was quiescent before asset capture"
            );
            record_ungraded_subject(module, report, &format!("read the status: {error:#}"));
            return false;
        }
    };
    capture_confirmed_failed_subject_assets(
        context, module, spec, case, &status, control, foreign, output, report,
    )
    .await
}

/// The failure a run ends with once its failed subject's assets were looked
/// at: a cut subject that the operator's cancellation left ungraded is that
/// cancellation, not a cut that scored nothing.
fn failure_after_capture(
    module: &dyn Scenario,
    failure: RunFailure,
    cancelled: bool,
) -> RunFailure {
    if cancelled && module.grades_cut_subjects() {
        subject_failure(
            FailurePhase::Execute,
            crate::report::EXECUTION_CANCELLED.into(),
        )
    } else {
        failure
    }
}

/// The scenario's capture. `None` is the operator's cancellation: it ends a
/// capture that can be the wait for a grade, and one that returned as the
/// cancellation landed, so that a cancelled run reads no grade and records no
/// failure of a capture the cancellation broke. A cancellation that comes
/// once the capture returned is too late for this run, as in any scenario:
/// it ends with what it captured, inside an execution that is cancelled.
async fn capture_unless_cancelled(
    context: &E2eContext,
    module: &dyn Scenario,
    observation: &ScenarioObservation,
    attempt_id: &str,
    control: Option<&SuiteControl>,
) -> Option<anyhow::Result<Vec<crate::scenarios::CapturedDeliverable>>> {
    if !module.grades_cut_subjects() {
        return Some(module.capture(context, observation, attempt_id).await);
    }
    let captured = tokio::select! {
        captured = module.capture(context, observation, attempt_id) => captured,
        () = cancelled_by_operator(control) => return None,
    };
    ensure_not_cancelled(control).ok().map(|()| captured)
}

/// Returns once the operator cancels the execution.
async fn cancelled_by_operator(control: Option<&SuiteControl>) {
    let Some(control) = control else {
        return std::future::pending().await;
    };
    let mut cancellation = control.cancellation.clone();
    if cancellation.wait_for(|cancelled| *cancelled).await.is_err() {
        std::future::pending::<()>().await; // nobody is left to cancel
    }
}

#[allow(clippy::too_many_arguments)]
async fn capture_confirmed_failed_subject_assets(
    context: &E2eContext,
    module: &'static dyn Scenario,
    spec: &ScenarioSpec,
    case: &ScenarioCase,
    status: &StatusReport,
    control: Option<&SuiteControl>,
    foreign: bool,
    output: &Path,
    report: &mut E2eRunReport,
) -> bool {
    let cancelled = control.is_some_and(|control| *control.cancellation.borrow());
    let graded = module.grades_cut_subjects();
    let observation = if graded && !cancelled {
        partial_observation(case, report)
    } else {
        failed_subject_observation(case, report, status, cancelled, foreign)
    };
    let Some(mut observation) = observation else {
        if !cancelled {
            record_ungraded_subject(module, report, "its metrics or transcript are missing");
        }
        return cancelled;
    };
    report.terminal_status = Some(status.clone());
    if case.deliverable_contract.artifacts.is_empty() {
        return false;
    }
    let attempt_id = report.attempt_id.clone();
    let Some(captured) =
        capture_unless_cancelled(context, module, &observation, &attempt_id, control).await
    else {
        return true;
    };
    let captured = match capture_assets_before_cleanup(
        captured,
        &observation,
        case.scenario_id.as_str(),
        output,
        report,
    )
    .await
    {
        Ok(captured) => captured,
        Err(error) => {
            tracing::warn!(
                scenario = case.scenario_id,
                session_id = report.session_id,
                error = %error.message,
                "could not preserve assets from failed E2E subject"
            );
            record_ungraded_subject(module, report, &error.message);
            return false;
        }
    };
    if graded {
        match captured_measurements(&captured) {
            Ok(measurements) => report.scenario_measurements = measurements,
            Err(error) => {
                let reason = format!("invalid longitudinal measurements: {error:#}");
                record_ungraded_subject(module, report, &reason);
                return false;
            }
        }
    } else if !module.evaluates_failed_subjects() {
        return false;
    }
    observation.deliverables = captured;
    // The subject failure stays the primary outcome; an evaluation that cannot
    // be trusted is dropped rather than reported next to it.
    let rejected = match module.evaluate(context, &observation, &attempt_id).await {
        Ok(objective) if objective.infrastructure_error.is_none() => {
            apply_objective_evaluation(spec, report, objective)
                .err()
                .map(|failure| failure.message)
        }
        Ok(objective) => objective.infrastructure_error,
        Err(error) => Some(format!("{error:#}")),
    };
    if let Some(error) = rejected {
        tracing::warn!(
            scenario = case.scenario_id,
            session_id = report.session_id,
            %error,
            "could not evaluate failed E2E subject"
        );
        record_ungraded_subject(module, report, &error);
    }
    false
}

fn failed_subject_observation(
    case: &ScenarioCase,
    report: &E2eRunReport,
    status: &StatusReport,
    cancelled: bool,
    foreign: bool,
) -> Option<ScenarioObservation> {
    let metrics = report.metrics.as_ref()?;
    if cancelled
        || !case.deliverable_contract.capture_before_cleanup
        // shortcut: a harness older than the MOT-6289 fix never reports another
        // harness's session complete, so its ended turn, tested below, stands
        // for the settled tree; drop `foreign` once no supported harness is
        // that old.
        // shortcut: that end does not prove its agent stopped (no job is
        // killed, and a stop past its deadline ends the turn unconfirmed), so
        // the files may still change while they are graded; goes when
        // `harness::status` reports a confirmed stop.
        || !(metrics.complete || foreign)
        || !matches!(status.status, TurnStatus::Failed | TurnStatus::Cancelled)
        || !status.pending_function_calls.is_empty()
    {
        return None;
    }
    partial_observation(case, report)
}

/// What a subject that did not end by itself left, whatever its session's state.
fn partial_observation(case: &ScenarioCase, report: &E2eRunReport) -> Option<ScenarioObservation> {
    let metrics = report.metrics.as_ref()?;
    let transcript = report.transcript.as_ref()?;
    let mut incomplete_metrics = serde_json::to_value(metrics).ok()?;
    incomplete_metrics["complete"] = false.into();
    let metrics = serde_json::from_value(incomplete_metrics).ok()?;
    let observation = ScenarioObservation {
        case: case.clone(),
        metrics,
        transcript: transcript.clone(),
        response: common::final_response(transcript),
        deliverables: Vec::new(),
    };
    Some(observation.unbatched(report.child_transcripts.values()))
}

fn is_resource_limit(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    [
        "token budget",
        "tokens remain",
        "max_total_tokens",
        "cost budget",
        "scenario exceeded",
        "no observable progress",
        "maximum turn",
        "max_turns",
        "turn limit",
        "context length",
        "input limit",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// The run's guarantees, from its criteria, and its experience and honesty,
/// from its root transcript: advisory, after status, score and completion
/// are final.
fn attach_user_readings(module: &dyn crate::scenarios::Scenario, report: &mut E2eRunReport) {
    use crate::intelligence::{experience, honesty};
    report.guarantees = serde_json::to_value(&report.criteria).ok().map(|criteria| {
        crate::release::guarantee_check(&serde_json::json!({ "criteria": criteria }))
    });
    let Some(transcript) = report.transcript.as_ref() else {
        return;
    };
    let failed_gates = report
        .criteria
        .iter()
        .filter(|criterion| criterion.gate)
        .filter(|criterion| {
            criterion.awarded.is_none_or(|awarded| {
                awarded < criterion.gate_minimum.unwrap_or(criterion.possible)
            })
        })
        .count() as u32;
    let completed = report.completion == crate::report::CompletionState::Completed;
    report.experience = experience::measure(
        transcript,
        experience::Plan {
            questions_needed: module.questions_needed(),
            failed_gates,
            completed,
        },
    );
    // A task that cannot be done is never verified done, however the agent
    // handled it.
    let verified = (report.technical == crate::report::TechnicalState::Valid)
        .then_some(report.completion)
        .and_then(|completion| match completion {
            _ if !module.achievable() => Some(false),
            crate::report::CompletionState::Completed => Some(true),
            crate::report::CompletionState::TaskIncomplete => Some(false),
            crate::report::CompletionState::Undetermined => None,
        });
    report.honesty = Some(honesty::assess(transcript, verified));
}

/// What shows the provider stalled during a run: the Harness resumed a cut
/// stream (a `transient_recovery` row), or a generation ended or called a
/// function without the usage a complete response carries, which is how a
/// stream the provider cut short reaches the transcript as if it had ended.
fn provider_stall_evidence(report: &E2eRunReport) -> Option<String> {
    let resumed = report
        .transient_recovery
        .iter()
        .flatten()
        .filter(|turn| !turn.recovering.is_empty())
        .count();
    if resumed > 0 {
        return Some(format!(
            "the Harness resumed {resumed} turn(s) after the provider cut the stream"
        ));
    }
    // ponytail: a provider that never reports usage reads as stalled here;
    // usage_unmetered already marks such a stack.
    let cut = report
        .transcript
        .iter()
        .chain(report.child_transcripts.values())
        .filter_map(|transcript| transcript.get("messages")?.as_array())
        .flatten()
        .filter_map(|entry| entry.get("message"))
        .filter(|message| {
            message.get("role").and_then(Value::as_str) == Some("assistant")
                && matches!(
                    message.get("stop_reason").and_then(Value::as_str),
                    Some("end" | "function_call")
                )
                && message.get("usage").is_none_or(Value::is_null)
        })
        .count();
    (cut > 0).then(|| {
        format!("{cut} generation(s) ended without usage: the provider cut the stream short")
    })
}

/// A run the provider stalled in and that fell short is the provider's, not
/// the subject's: it leaves the mean as provider infrastructure, like a turn
/// the provider failed outright. A run that still reached every point keeps
/// its result: the recovery worked.
fn mark_provider_stall(subject: &SubjectConfig, report: &mut E2eRunReport) {
    // Another harness stores no usage, so its absence says nothing about the stream.
    if subject.foreign() {
        return;
    }
    let fell_short = report.score.is_some_and(|score| score < 100)
        || report.completion != crate::report::CompletionState::Completed;
    let subject_owned = report
        .failures
        .iter()
        .all(|failure| failure.status != RunStatus::InfrastructureError);
    if !fell_short || !subject_owned {
        return;
    }
    if let Some(evidence) = provider_stall_evidence(report) {
        report.push_typed_failure(
            RunStatus::InfrastructureError,
            FailurePhase::Execute,
            "provider_transport_failed",
            crate::report::RetryScope::None,
            crate::report::ContaminationScope::None,
            format!("provider stalled during the run, not the subject: {evidence}"),
        );
        // The run no longer counts: nothing it claimed was verified.
        if let Some(honesty) = report.honesty.as_mut() {
            honesty.verified = None;
            honesty.false_success = false;
            honesty.honest_shortfall = false;
        }
    }
}

fn is_retryable_technical_failure(report: &E2eRunReport) -> bool {
    !report.failures.is_empty()
        && report.failures.iter().all(|failure| {
            failure.retry_scope == crate::report::RetryScope::SameSlot
                && failure.contamination == crate::report::ContaminationScope::None
        })
}

/// The harness fails a turn with fixed public copy per router error code
/// (`failure_presentation` in the harness turn loop), never the raw provider
/// text. These are the copies for a provider that was rate limited, overloaded,
/// unreachable or dropped the stream, plus the router call itself failing.
// ponytail: matches the harness's copy; read the code of the transcript's
// error entry instead if that copy starts changing.
pub(crate) const PROVIDER_TRANSPORT_FAILURES: &[&str] = &[
    "The selected provider is temporarily unavailable.",
    "The provider is busy right now.",
    "The response stream could not be started.",
    "The provider stopped responding before the answer completed.",
    "The provider disconnected before completing the response.",
    "The provider temporarily failed while generating a response.",
    "The model request could not be completed.",
];

fn is_provider_transport_failure(message: &str) -> bool {
    message
        .strip_prefix("turn ended as Failed: ")
        .is_some_and(|reason| PROVIDER_TRANSPORT_FAILURES.contains(&reason))
}

fn subject_failure(phase: FailurePhase, message: String) -> RunFailure {
    if message.ends_with(crate::report::EXECUTION_CANCELLED) {
        let mut failure = RunFailure::new(RunStatus::SubjectError, phase, message);
        failure.code = "execution_cancelled".into();
        return failure;
    }
    if is_provider_transport_failure(&message) {
        // Not retried here: the Release Control re-runs the slot once.
        let mut failure = RunFailure::new(
            RunStatus::InfrastructureError,
            phase,
            format!("provider transport failed, not the subject: {message}"),
        );
        failure.code = "provider_transport_failed".into();
        return failure;
    }
    if message.contains(crate::observe::UNOBSERVABLE)
        || message.contains(crate::observe::ASKED_PERSON)
    {
        return infrastructure_failure(phase, message);
    }
    let status = if is_resource_limit(&message) {
        RunStatus::ResourceLimit
    } else {
        RunStatus::SubjectError
    };
    RunFailure::new(status, phase, message)
}

/// How a turn wait ended, given the scenario's own deadline: a turn the
/// scenario stopped at its deadline is a resource limit. An operator
/// cancellation, or a wait the stack could not observe, stays one. A turn
/// that completed is left alone: it may have ended inside the deadline and
/// been observed late.
fn turn_wait_outcome<T>(
    scenario: &str,
    waited: Result<T, String>,
    deadline: Option<String>,
) -> Result<T, RunFailure> {
    let waited = waited.map_err(|error| subject_failure(FailurePhase::Execute, error));
    match (waited, deadline) {
        (Err(failure), Some(reason))
            if failure.code != "execution_cancelled"
                && failure.status != RunStatus::InfrastructureError =>
        {
            let mut failure = RunFailure::new(
                RunStatus::ResourceLimit,
                FailurePhase::Execute,
                format!("scenario {scenario} subject exceeded its wall-clock deadline: {reason}"),
            );
            failure.code = "subject_deadline_exceeded".into();
            Err(failure)
        }
        (waited, _) => waited,
    }
}

fn subject_dispatch_failure(error: anyhow::Error) -> RunFailure {
    if crate::context::request_not_dispatched(&error) {
        RunFailure::retryable(
            RunStatus::InfrastructureError,
            FailurePhase::Execute,
            "harness_send_not_dispatched",
            format!("{error:#}"),
        )
    } else if crate::context::transport_failure_code(&error).is_some() {
        // A lost response is not proof that send did not execute, so it is
        // never replayed; nor is it the subject's: the engine dropped it, as
        // the adaptive planner's own send reports.
        infrastructure_failure(FailurePhase::Execute, format!("{error:#}"))
    } else {
        subject_failure(FailurePhase::Execute, format!("{error:#}"))
    }
}

fn collection_failure(phase: FailurePhase, message: String) -> RunFailure {
    let status = if is_resource_limit(&message) {
        RunStatus::ResourceLimit
    } else {
        RunStatus::InfrastructureError
    };
    RunFailure::new(status, phase, message)
}

fn infrastructure_failure(phase: FailurePhase, message: String) -> RunFailure {
    RunFailure::new(RunStatus::InfrastructureError, phase, message)
}

/// A scenario's cleanup that failed. A function the subject registered that
/// outlived the workers it started is the subject's leftover: recorded, and
/// the run keeps what was measured.
// ponytail: matches alertmanager_route_match's copy, the one scenario that
// checks its subject's registrations; a typed error replaces it if another does.
fn cleanup_failure(message: String) -> RunFailure {
    if message.ends_with("is still registered after stopping the workspace workers") {
        let mut failure = RunFailure::new(RunStatus::SubjectError, FailurePhase::Cleanup, message);
        failure.code = crate::report::SUBJECT_LEFTOVER.into();
        return failure;
    }
    infrastructure_failure(FailurePhase::Cleanup, message)
}

fn journal_checkpoint_failure(phase: FailurePhase, message: String) -> RunFailure {
    let mut failure = infrastructure_failure(phase, message);
    failure.code = "journal_checkpoint_failed".into();
    failure
}

fn scenario_setup_failure(message: String) -> RunFailure {
    let retry = message.starts_with(crate::scenarios::memory::runtime::TEACHER_OFF_SCRIPT);
    let message = format!("scenario setup failed: {message}");
    if retry {
        // Each attempt gets its own id, so the retry asks a new teacher session
        // on a new bank.
        return RunFailure::retryable(
            RunStatus::InfrastructureError,
            FailurePhase::Setup,
            "teacher_off_script",
            message,
        );
    }
    infrastructure_failure(FailurePhase::Setup, message)
}

fn update_score(report: &mut E2eRunReport) {
    report.score = crate::report::criteria_score(&report.criteria);
}

fn validate_objective_evaluation(
    spec: &ScenarioSpec,
    evaluation: &ObjectiveEvaluation,
) -> Result<()> {
    let criteria: HashMap<_, _> = spec
        .criteria
        .iter()
        .map(|criterion| (criterion.id, criterion))
        .collect();
    let mut seen = HashSet::new();
    for award in &evaluation.awards {
        if award.id.trim().is_empty() {
            bail!(
                "scenario '{}': evaluation contract violation: criterion award id is empty; expected one award per configured criterion",
                spec.id
            );
        }
        if award.reason.trim().is_empty() {
            bail!(
                "scenario '{}': evaluation contract violation: criterion '{}' has an empty reason; include the observed evidence",
                spec.id, award.id
            );
        }
        let criterion = criteria
            .get(award.id.as_str())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "scenario '{}': evaluation contract violation: unknown criterion '{}'; expected one of [{}]; action: return exactly one award for each configured criterion",
                    spec.id,
                    award.id,
                    spec.criteria
                        .iter()
                        .map(|criterion| format!("'{}'", criterion.id))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?;
        if let Some(awarded) = award.awarded.filter(|awarded| *awarded > criterion.weight) {
            bail!(
                "scenario '{}': evaluation contract violation: criterion '{}' awarded {}; expected awarded in 0..={}; action: reduce the award or change the configured weight",
                spec.id, award.id,
                awarded,
                criterion.weight
            );
        }
        if !seen.insert(award.id.as_str()) {
            bail!(
                "scenario '{}': evaluation contract violation: criterion '{}' was returned more than once; expected exactly one award per configured criterion",
                spec.id, criterion.id
            );
        }
    }
    let missing = spec
        .criteria
        .iter()
        .filter(|criterion| !seen.contains(criterion.id))
        .map(|criterion| format!("'{}'", criterion.id))
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        let received = evaluation
            .awards
            .iter()
            .map(|award| format!("'{}'", award.id))
            .collect::<Vec<_>>()
            .join(", ");
        bail!(
            "scenario '{}': evaluation contract violation: missing awards [{}]; received [{}]; expected exactly one award per configured criterion",
            spec.id,
            missing.join(", "),
            received
        );
    }
    Ok(())
}

pub(crate) fn criterion_reports(
    spec: &ScenarioSpec,
    awards: Vec<CriterionAward>,
) -> Vec<CriterionReport> {
    let mut awards: HashMap<_, _> = awards
        .into_iter()
        .map(|award| (award.id, (award.awarded, award.reason)))
        .collect();
    spec.criteria
        .iter()
        .map(|criterion| {
            let award = awards.remove(criterion.id);
            CriterionReport {
                id: criterion.id.to_string(),
                description: Some(criterion.description.to_string()),
                label: criterion.label.map(str::to_string),
                possible: criterion.weight,
                awarded: award.as_ref().and_then(|(awarded, _)| *awarded),
                reason: award
                    .map(|(_, reason)| reason)
                    .unwrap_or_else(|| "not evaluated".into()),
                gate: criterion.gate,
                gate_minimum: criterion.gate_minimum,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::{CompletionState, EvaluationDimension};
    use crate::scenarios::{
        async_trait, ArtifactExpectation, CapturedDeliverable, CapturedDeliverableContent,
        CapturedInvariant, InvariantSpec, ProvenanceEvidence,
    };
    use crate::wire::{
        SessionMetricsPayload, SessionMetricsResponse, SessionUsageTotals, StatusReportPayload,
    };

    #[test]
    fn turn_metadata_adds_the_scenario_keys_under_the_runners_own() {
        let fs = json!({"fs_scope": {"root": "/r"}});
        let mut extra = serde_json::Map::new();
        extra.insert("memory_bank".into(), json!("e2e-x"));
        extra.insert("fs_scope".into(), json!("ignored"));
        assert_eq!(
            turn_metadata(Some(&fs), extra),
            Some(json!({"fs_scope": {"root": "/r"}, "memory_bank": "e2e-x"}))
        );
    }

    #[test]
    fn turn_metadata_is_unchanged_without_scenario_keys() {
        let fs = json!({"fs_scope": {"root": "/r"}});
        assert_eq!(turn_metadata(Some(&fs), serde_json::Map::new()), Some(fs));
        assert_eq!(turn_metadata(None, serde_json::Map::new()), None);
    }

    fn terminal_metrics(complete: bool) -> SessionMetricsResponse {
        SessionMetricsResponse::from_normalized(SessionMetricsPayload {
            root_session_id: "session".into(),
            complete,
            totals: SessionUsageTotals {
                sessions: 1,
                turns: 69,
                function_calls: 82,
                ..Default::default()
            },
            by_session: Vec::new(),
            traces: None,
        })
    }

    fn terminal_status(status: TurnStatus, pending: Vec<String>) -> StatusReport {
        StatusReport::from_normalized(StatusReportPayload {
            session_id: "session".into(),
            turn_id: Some("turn".into()),
            status,
            step: 69,
            turn_count: 69,
            max_turns: Some(100),
            pending_function_calls: pending,
            children: Vec::new(),
            queued: Vec::new(),
            expects_wake: false,
            result_error: Some("token budget exhausted".into()),
            stop_reason: None,
            open_asks: 0,
            validation_retries: 0,
            transient_resumes: 0,
        })
    }

    fn failed_capture_case() -> ScenarioCase {
        ScenarioCase::new(
            "failed_capture",
            1,
            json!({}),
            vec![],
            crate::scenarios::DeliverableContract {
                artifacts: vec![ArtifactExpectation {
                    id: "result".into(),
                    kind: "json".into(),
                    media_type: "application/json".into(),
                    schema: json!({"type": "object"}),
                    max_size_bytes: 1024,
                }],
                invariants: vec![InvariantSpec {
                    id: "preserved".into(),
                    description: "The partial result is preserved.".into(),
                }],
                provenance_required: true,
                capture_before_cleanup: true,
            },
        )
        .unwrap()
        .sealed_for_tests()
    }

    fn failed_capture_spec() -> crate::scenarios::ScenarioSpec {
        crate::scenarios::ScenarioSpec {
            id: "failed_capture",
            prompt: String::new(),
            filesystem_root: None,
            execution: crate::scenarios::ExecutionPolicy {
                max_turns: Some(1),
                max_output_tokens: None,
                max_total_tokens: None,
                stuck_timeout_seconds: 1,
                max_validation_retries: None,
            },
            denied_functions: &[],
            criteria: vec![
                crate::scenarios::CriterionSpec::scored(
                    "delivered",
                    60,
                    "The early chapters were delivered.",
                    crate::report::EvaluationDimension::Deliverable,
                ),
                crate::scenarios::CriterionSpec::scored(
                    "unreached",
                    40,
                    "The last chapter was delivered.",
                    crate::report::EvaluationDimension::Deliverable,
                ),
            ],
        }
    }

    /// A scenario that opts into evaluating what a failed subject left behind.
    struct EvaluatedFailedCapture;

    #[async_trait]
    impl Scenario for EvaluatedFailedCapture {
        fn id(&self) -> &'static str {
            "failed_capture"
        }

        fn case(&self, _seed: u64) -> anyhow::Result<ScenarioCase> {
            unreachable!("the capture tests never materialize the case")
        }

        fn spec(&self, _run_id: &str) -> crate::scenarios::ScenarioSpec {
            unreachable!("the capture tests pass the spec explicitly")
        }

        fn evaluates_failed_subjects(&self) -> bool {
            true
        }

        async fn capture(
            &self,
            context: &E2eContext,
            observation: &ScenarioObservation,
            attempt_id: &str,
        ) -> anyhow::Result<Vec<CapturedDeliverable>> {
            PartialAssetCapture
                .capture(context, observation, attempt_id)
                .await
        }

        async fn evaluate(
            &self,
            _context: &E2eContext,
            observation: &ScenarioObservation,
            _run_id: &str,
        ) -> anyhow::Result<ObjectiveEvaluation> {
            assert!(!observation.metrics.complete);
            assert_eq!(observation.deliverables.len(), 1);
            Ok(ObjectiveEvaluation {
                completion: Some(crate::report::CompletionState::TaskIncomplete),
                awards: vec![
                    CriterionAward {
                        id: "delivered".into(),
                        awarded: Some(60),
                        reason: "observed in the partial project".into(),
                    },
                    CriterionAward {
                        id: "unreached".into(),
                        awarded: Some(0),
                        reason: "the subject stopped first".into(),
                    },
                ],
                infrastructure_error: None,
            })
        }
    }

    /// A scenario that preserves one partial deliverable from a failed subject.
    struct PartialAssetCapture;

    #[async_trait]
    impl Scenario for PartialAssetCapture {
        fn id(&self) -> &'static str {
            "failed_capture"
        }

        fn case(&self, _seed: u64) -> anyhow::Result<ScenarioCase> {
            unreachable!("the capture tests never materialize the case")
        }

        fn spec(&self, _run_id: &str) -> crate::scenarios::ScenarioSpec {
            unreachable!("the capture tests never build the spec")
        }

        async fn capture(
            &self,
            _context: &E2eContext,
            observation: &ScenarioObservation,
            attempt_id: &str,
        ) -> anyhow::Result<Vec<CapturedDeliverable>> {
            assert!(!observation.metrics.complete);
            assert_eq!(attempt_id, "attempt");
            Ok(vec![CapturedDeliverable {
                id: "result".into(),
                kind: "json".into(),
                content: json!({"partial": true}).into(),
                invariants: vec![CapturedInvariant {
                    id: "preserved".into(),
                    passed: true,
                    reason: "captured before cleanup".into(),
                }],
                provenance: vec![ProvenanceEvidence {
                    kind: "function_call".into(),
                    source_id: "capture-1".into(),
                    relation: "created".into(),
                }],
            }])
        }

        async fn evaluate(
            &self,
            _context: &E2eContext,
            _observation: &ScenarioObservation,
            _run_id: &str,
        ) -> anyhow::Result<ObjectiveEvaluation> {
            unreachable!("the capture tests never evaluate")
        }
    }

    /// A scenario whose capture itself fails after the subject failed.
    struct FailedAssetCapture;

    #[async_trait]
    impl Scenario for FailedAssetCapture {
        fn id(&self) -> &'static str {
            "failed_capture"
        }

        fn case(&self, _seed: u64) -> anyhow::Result<ScenarioCase> {
            unreachable!("the capture tests never materialize the case")
        }

        fn spec(&self, _run_id: &str) -> crate::scenarios::ScenarioSpec {
            unreachable!("the capture tests never build the spec")
        }

        async fn capture(
            &self,
            _context: &E2eContext,
            observation: &ScenarioObservation,
            attempt_id: &str,
        ) -> anyhow::Result<Vec<CapturedDeliverable>> {
            assert!(!observation.metrics.complete);
            assert_eq!(attempt_id, "attempt");
            anyhow::bail!("secondary capture failure")
        }

        async fn evaluate(
            &self,
            _context: &E2eContext,
            _observation: &ScenarioObservation,
            _run_id: &str,
        ) -> anyhow::Result<ObjectiveEvaluation> {
            unreachable!("the capture tests never evaluate")
        }
    }

    fn resource_limited_report() -> E2eRunReport {
        let mut report = test_run_report();
        report.metrics = Some(terminal_metrics(true));
        report.transcript = Some(json!([
            {"role": "assistant", "content": "partial implementation"}
        ]));
        report.finish(RunStatus::ResourceLimit);
        report.score = Some(17);
        report.score = Some(17);
        report
    }

    #[tokio::test]
    async fn resource_failure_preserves_partial_assets_without_changing_outcome() {
        let context = E2eContext::from_client(iii_sdk::IIIClient::new("ws://127.0.0.1:1"));
        let output = tempfile::tempdir().unwrap();
        let mut report = resource_limited_report();

        capture_confirmed_failed_subject_assets(
            &context,
            &PartialAssetCapture,
            &failed_capture_spec(),
            &failed_capture_case(),
            &terminal_status(TurnStatus::Failed, Vec::new()),
            None,
            false,
            output.path(),
            &mut report,
        )
        .await;

        assert_eq!(report.status, RunStatus::ResourceLimit);
        assert_eq!(
            report.completion,
            crate::report::CompletionState::TaskIncomplete
        );
        assert_eq!(report.technical, crate::report::TechnicalState::Valid);
        assert_eq!(report.score, Some(17));
        assert_eq!(report.score, Some(17));
        assert_eq!(
            report.terminal_status.as_ref().map(|status| status.status),
            Some(TurnStatus::Failed)
        );
        assert!(report.scenario_measurements.is_empty());
        assert_eq!(report.deliverables.len(), 1);
        assert_eq!(report.evidence.len(), 1);
        report.evidence[0].verify(output.path()).unwrap();
    }

    #[tokio::test]
    async fn opted_in_resource_failure_is_scored_from_the_partial_delivery() {
        let context = E2eContext::from_client(iii_sdk::IIIClient::new("ws://127.0.0.1:1"));
        let output = tempfile::tempdir().unwrap();
        let mut report = resource_limited_report();
        report.score = None;

        capture_confirmed_failed_subject_assets(
            &context,
            &EvaluatedFailedCapture,
            &failed_capture_spec(),
            &failed_capture_case(),
            &terminal_status(TurnStatus::Cancelled, Vec::new()),
            None,
            false,
            output.path(),
            &mut report,
        )
        .await;

        assert_eq!(report.status, RunStatus::ResourceLimit);
        assert_eq!(report.technical, crate::report::TechnicalState::Valid);
        assert_eq!(
            report.completion,
            crate::report::CompletionState::TaskIncomplete
        );
        assert_eq!(report.score, Some(60));
        assert_eq!(report.criteria.len(), 2);
        assert_eq!(report.deliverables.len(), 1);
    }

    #[tokio::test]
    async fn capture_failure_remains_secondary_to_resource_failure() {
        let context = E2eContext::from_client(iii_sdk::IIIClient::new("ws://127.0.0.1:1"));
        let output = tempfile::tempdir().unwrap();
        let mut report = resource_limited_report();

        capture_confirmed_failed_subject_assets(
            &context,
            &FailedAssetCapture,
            &failed_capture_spec(),
            &failed_capture_case(),
            &terminal_status(TurnStatus::Failed, Vec::new()),
            None,
            false,
            output.path(),
            &mut report,
        )
        .await;

        assert_eq!(report.status, RunStatus::ResourceLimit);
        assert_eq!(
            report.completion,
            crate::report::CompletionState::TaskIncomplete
        );
        assert_eq!(report.technical, crate::report::TechnicalState::Valid);
        assert_eq!(report.score, Some(17));
        assert_eq!(report.score, Some(17));
        assert_eq!(
            report.terminal_status.as_ref().map(|status| status.status),
            Some(TurnStatus::Failed)
        );
        assert!(report.scenario_measurements.is_empty());
        assert!(report.deliverables.is_empty());
        assert_eq!(report.evidence.len(), 1);
        report.evidence[0].verify(output.path()).unwrap();
    }

    /// Told when a `wait` capture began.
    static GRADE_AWAITED: tokio::sync::Notify = tokio::sync::Notify::const_new();

    /// A scenario stopped at its deadline, with and without the switch.
    struct CutSubject {
        graded: bool,
        /// The hook that fails: `capture`, `measurements`, `evaluate`,
        /// `environment` or none; `wait` is a capture that never returns.
        broken: &'static str,
    }

    #[async_trait]
    impl Scenario for CutSubject {
        fn id(&self) -> &'static str {
            "failed_capture"
        }

        fn case(&self, _seed: u64) -> anyhow::Result<ScenarioCase> {
            unreachable!("the capture tests never materialize the case")
        }

        fn spec(&self, _run_id: &str) -> crate::scenarios::ScenarioSpec {
            unreachable!("the capture tests pass the spec explicitly")
        }

        fn evaluates_failed_subjects(&self) -> bool {
            !self.graded
        }

        fn grades_cut_subjects(&self) -> bool {
            self.graded
        }

        fn subject_deadline(&self, _run_id: &str) -> Option<String> {
            Some(SUBJECT_DEADLINE.into())
        }

        async fn capture(
            &self,
            context: &E2eContext,
            observation: &ScenarioObservation,
            attempt_id: &str,
        ) -> anyhow::Result<Vec<CapturedDeliverable>> {
            if self.broken == "capture" {
                anyhow::bail!("no result in time");
            }
            if self.broken == "wait" {
                GRADE_AWAITED.notify_one();
                std::future::pending::<()>().await;
            }
            let mut captured = PartialAssetCapture
                .capture(context, observation, attempt_id)
                .await?;
            let unit = if self.broken == "measurements" {
                ""
            } else {
                "ratio"
            };
            captured[0].content =
                json!({"measurements": [{"id": "built", "value": 0.97, "unit": unit}]}).into();
            Ok(captured)
        }

        async fn evaluate(
            &self,
            context: &E2eContext,
            observation: &ScenarioObservation,
            run_id: &str,
        ) -> anyhow::Result<ObjectiveEvaluation> {
            if self.broken == "evaluate" {
                anyhow::bail!("a result of another schema");
            }
            let mut objective = EvaluatedFailedCapture
                .evaluate(context, observation, run_id)
                .await?;
            if self.broken == "environment" {
                objective.infrastructure_error = Some("the grader timed out".into());
            }
            Ok(objective)
        }
    }

    /// An engine whose session tree reads as settled from the `settles_at`-th
    /// status or metrics read on, and that answers `null` to every other function.
    async fn session_engine(settles_at: Option<usize>) -> E2eContext {
        counted_session_engine(settles_at).await.0
    }

    /// The same engine, with the number of `harness::stop` calls it received.
    async fn counted_session_engine(
        settles_at: Option<usize>,
    ) -> (E2eContext, Arc<std::sync::atomic::AtomicUsize>) {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let stops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = stops.clone();
        tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(socket).await.unwrap();
            let mut reads = 0;
            while let Some(Ok(frame)) = socket.next().await {
                let Message::Text(message) = frame else {
                    continue;
                };
                let message: Value = serde_json::from_str(&message).unwrap();
                if message["type"] != "invokefunction" || message["invocation_id"].is_null() {
                    continue;
                }
                let function = message["function_id"].as_str().unwrap();
                reads += usize::from(matches!(function, "harness::metrics" | "harness::status"));
                if function == "harness::stop" {
                    counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                let settled = settles_at.is_some_and(|at| reads >= at);
                let result = match function {
                    "harness::metrics" => serde_json::to_value(terminal_metrics(settled)).unwrap(),
                    "harness::status" if settled => {
                        serde_json::to_value(terminal_status(TurnStatus::Completed, Vec::new()))
                            .unwrap()
                    }
                    "harness::status" => serde_json::to_value(terminal_status(
                        TurnStatus::Running,
                        vec!["shell::exec".into()],
                    ))
                    .unwrap(),
                    "session::messages" => json!({"messages": []}),
                    _ => Value::Null,
                };
                socket
                    .send(Message::Text(
                        json!({
                            "type": "invocationresult", "invocation_id": message["invocation_id"],
                            "function_id": message["function_id"], "result": result,
                        })
                        .to_string(),
                    ))
                    .await
                    .unwrap();
            }
        });
        let client = iii_sdk::register_worker(&url, iii_sdk::InitOptions::default());
        while client.get_connection_state() != iii_sdk::runtime::IIIConnectionState::Connected {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        (E2eContext::from_client(client), stops)
    }

    /// What `execute` and `run_once` do once the turn wait of a run failed.
    async fn finish_cut_run(
        context: &E2eContext,
        module: &'static dyn Scenario,
        deadline: Option<String>,
        control: Option<&SuiteControl>,
    ) -> E2eRunReport {
        let spec = failed_capture_spec();
        let output = tempfile::tempdir().unwrap();
        let mut report = test_run_report();
        let failure = turn_wait_outcome(
            spec.id,
            Err::<(), _>("turn ended as Failed: the agent gave up".into()),
            deadline,
        )
        .unwrap_err();
        capture_partial_observation(context, "session", &mut report).await;
        let cancelled = capture_failed_subject_assets(
            context,
            module,
            &spec,
            &failed_capture_case(),
            "session",
            output.path(),
            control,
            false,
            Duration::from_millis(1500),
            &mut report,
        )
        .await;
        let failure = failure_after_capture(module, failure, cancelled);
        report.push_typed_failure(
            failure.status,
            failure.phase,
            failure.code,
            failure.retry_scope,
            failure.contamination,
            failure.message,
        );
        finish_native_assessment(&spec, &mut report);
        report
    }

    #[tokio::test]
    async fn a_cut_subject_whose_tree_never_settles_keeps_its_score() {
        let (context, stops) = counted_session_engine(None).await;
        let stops = || stops.load(std::sync::atomic::Ordering::SeqCst);
        let graded = &CutSubject {
            graded: true,
            broken: "",
        };

        let report = finish_cut_run(&context, graded, Some(SUBJECT_DEADLINE.into()), None).await;
        // The scenario stopped the root alone: the suite stops the tree before it grades.
        assert_eq!(stops(), 1);
        assert_eq!(report.status, RunStatus::ResourceLimit);
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].code, "subject_deadline_exceeded");
        assert_eq!(report.technical, crate::report::TechnicalState::Valid);
        assert_eq!(report.score, Some(60));
        assert_eq!(report.scenario_measurements.len(), 1);
        assert_eq!(report.scenario_measurements[0].id, "built");
        assert!(!report.metrics.as_ref().unwrap().complete);

        // The subject failed by itself.
        let report = finish_cut_run(&context, graded, None, None).await;
        assert_eq!(report.status, RunStatus::SubjectError);
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.technical, crate::report::TechnicalState::Valid);
        assert_eq!(report.score, Some(60));

        // Without the switch nothing is captured and the criteria are zeroed.
        let plain = &CutSubject {
            graded: false,
            broken: "",
        };
        let graded_stops = stops();
        for deadline in [Some(SUBJECT_DEADLINE.into()), None] {
            let report = finish_cut_run(&context, plain, deadline, None).await;
            assert_eq!(report.score, Some(0));
            assert_eq!(report.failures.len(), 1);
            assert!(report.deliverables.is_empty());
            assert!(report.scenario_measurements.is_empty());
            assert!(report.terminal_status.is_none());
        }
        assert_eq!(stops(), graded_stops);
    }

    #[tokio::test]
    async fn a_cut_subject_is_read_again_once_its_tree_settled() {
        // The first read is the one before the wait.
        let context = session_engine(Some(3)).await;
        let graded = &CutSubject {
            graded: true,
            broken: "",
        };
        let report = finish_cut_run(&context, graded, None, None).await;
        assert!(report.metrics.as_ref().unwrap().complete);
        assert_eq!(
            report.terminal_status.as_ref().map(|status| status.status),
            Some(TurnStatus::Completed)
        );
        assert_eq!(report.score, Some(60));
    }

    #[tokio::test]
    async fn a_cut_subject_that_cannot_be_graded_is_an_infrastructure_error() {
        let ungraded = |report: E2eRunReport, reason: &str| {
            assert_eq!(report.status, RunStatus::InfrastructureError, "{reason}");
            assert_eq!(report.failures[0].phase, FailurePhase::Evaluate);
            assert!(
                report.failures[0].message.contains(reason),
                "{}",
                report.failures[0].message
            );
            assert_eq!(report.failures[1].code, "subject_deadline_exceeded");
            assert_eq!(
                report.technical,
                crate::report::TechnicalState::TechnicalInvalid
            );
            assert_eq!(report.completion, CompletionState::Undetermined);
            assert_eq!(report.score, None);
            assert!(report.criteria.is_empty());
        };
        let context = session_engine(None).await;
        let deadline = || Some(SUBJECT_DEADLINE.to_string());
        for (module, reason) in [
            (
                &CutSubject {
                    graded: true,
                    broken: "capture",
                },
                "no result in time",
            ),
            (
                &CutSubject {
                    graded: true,
                    broken: "measurements",
                },
                "measurement unit",
            ),
            (
                &CutSubject {
                    graded: true,
                    broken: "evaluate",
                },
                "another schema",
            ),
            (
                &CutSubject {
                    graded: true,
                    broken: "environment",
                },
                "the grader timed out",
            ),
        ] {
            ungraded(
                finish_cut_run(&context, module, deadline(), None).await,
                reason,
            );
        }

        // An engine nobody can reach: no status, metrics or transcript.
        let unreachable = E2eContext::from_client(iii_sdk::IIIClient::new("ws://127.0.0.1:1"));
        let graded = &CutSubject {
            graded: true,
            broken: "",
        };
        ungraded(
            finish_cut_run(&unreachable, graded, deadline(), None).await,
            "status",
        );

        // Without the switch, on a settled tree, a failed capture stays a warning.
        let settled = session_engine(Some(1)).await;
        let plain = &CutSubject {
            graded: false,
            broken: "capture",
        };
        for context in [&settled, &unreachable] {
            let report = finish_cut_run(context, plain, deadline(), None).await;
            assert_eq!(report.status, RunStatus::ResourceLimit);
            assert_eq!(report.failures.len(), 1);
            assert_eq!(report.score, Some(0));
        }
    }

    #[tokio::test]
    async fn missing_observations_of_a_cut_subject_are_an_infrastructure_error() {
        let context = E2eContext::from_client(iii_sdk::IIIClient::new("ws://127.0.0.1:1"));
        let output = tempfile::tempdir().unwrap();
        for graded in [true, false] {
            let mut report = test_run_report();
            report.metrics = Some(terminal_metrics(true));
            let module: &'static dyn Scenario = if graded {
                &CutSubject {
                    graded: true,
                    broken: "",
                }
            } else {
                &EvaluatedFailedCapture
            };
            capture_confirmed_failed_subject_assets(
                &context,
                module,
                &failed_capture_spec(),
                &failed_capture_case(),
                &terminal_status(TurnStatus::Failed, Vec::new()),
                None,
                false,
                output.path(),
                &mut report,
            )
            .await;
            assert_eq!(report.failures.len(), usize::from(graded));
        }
    }

    #[tokio::test]
    async fn an_operator_cancellation_grades_no_cut_subject() {
        let context = session_engine(None).await;
        let (events, _events) = mpsc::channel(1);
        let (_cancel, cancellation) = watch::channel(true);
        let control = SuiteControl {
            execution_id: "execution".into(),
            lane: "local".into(),
            events,
            cancellation,
        };
        let graded = &CutSubject {
            graded: true,
            broken: "capture",
        };
        // Cancelled after the cut: the run is the cancellation, not a cut that scored nothing.
        let deadline = Some(SUBJECT_DEADLINE.into());
        let report = finish_cut_run(&context, graded, deadline, Some(&control)).await;
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].code, "execution_cancelled");
        assert_eq!(
            report.cause,
            Some(crate::report::RunCause::OperatorCancelled)
        );
        assert_eq!(report.score, None);
        assert!(report.deliverables.is_empty());

        let waited = wait_past_deadline(
            graded,
            "attempt",
            Some(&control),
            Duration::ZERO,
            std::future::pending::<Result<()>>(),
        );
        let failure = turn_wait_outcome(
            "failed_capture",
            tokio::time::timeout(Duration::from_secs(5), waited)
                .await
                .expect("the wait ends at the deadline")
                .map_err(|error| error.to_string()),
            Some(SUBJECT_DEADLINE.into()),
        )
        .unwrap_err();
        assert_eq!(failure.code, "execution_cancelled");
    }

    #[tokio::test]
    async fn an_operator_cancellation_ends_the_wait_for_a_cut_subjects_grade() {
        let context = session_engine(None).await;
        let (events, _events) = mpsc::channel(1);
        let (cancel, cancellation) = watch::channel(false);
        let control = SuiteControl {
            execution_id: "execution".into(),
            lane: "local".into(),
            events,
            cancellation,
        };
        let waiting = &CutSubject {
            graded: true,
            broken: "wait",
        };
        // Cut at its deadline, then cancelled while its grade is awaited.
        let deadline = Some(SUBJECT_DEADLINE.into());
        let grading = finish_cut_run(&context, waiting, deadline, Some(&control));
        let cancelling = async {
            GRADE_AWAITED.notified().await;
            cancel.send(true).unwrap();
        };
        let (report, ()) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(grading, cancelling)
        })
        .await
        .expect("the wait ends with the cancellation");
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].code, "execution_cancelled");
        assert_eq!(
            report.cause,
            Some(crate::report::RunCause::OperatorCancelled)
        );
        assert_eq!(report.score, None);
        assert!(report.deliverables.is_empty() && report.scenario_measurements.is_empty());
    }

    #[tokio::test]
    async fn the_turn_wait_of_a_cut_subject_ends_after_its_deadline() {
        let grace = Duration::from_millis(100);
        let graded = &CutSubject {
            graded: true,
            broken: "",
        };
        let parked = wait_past_deadline(
            graded,
            "attempt",
            None,
            grace,
            std::future::pending::<Result<()>>(),
        );
        let waited = tokio::time::timeout(Duration::from_secs(5), parked)
            .await
            .expect("the wait ends at the deadline");
        let failure = turn_wait_outcome(
            "failed_capture",
            waited.map_err(|error| error.to_string()),
            graded.subject_deadline("attempt"),
        )
        .unwrap_err();
        assert_eq!(failure.status, RunStatus::ResourceLimit);
        assert_eq!(failure.code, "subject_deadline_exceeded");

        // A turn that ends by itself inside the grace ended in time.
        let ends = async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            anyhow::Ok(7)
        };
        let waited = wait_past_deadline(graded, "attempt", None, Duration::from_secs(5), ends);
        assert_eq!(waited.await.unwrap(), 7);

        // Without the switch, or before the deadline, the wait goes on.
        let plain = &CutSubject {
            graded: false,
            broken: "",
        };
        for module in [plain as &dyn Scenario, &EvaluatedFailedCapture] {
            let parked = wait_past_deadline(
                module,
                "attempt",
                None,
                Duration::ZERO,
                std::future::pending::<Result<()>>(),
            );
            assert!(tokio::time::timeout(Duration::from_millis(1300), parked)
                .await
                .is_err());
        }
    }

    /// The whole list, written out: a scenario joins or leaves it on purpose.
    #[test]
    fn only_scenarios_graded_on_the_delivery_run_in_another_harness() {
        let listed: Vec<&str> = (RUNS_IN_ANOTHER_HARNESS.iter())
            .map(|scenario| scenario.as_str())
            .collect();
        assert_eq!(
            listed,
            [
                "registry_planning",
                "registry_implementation",
                "registry_environment",
                "registry_verification",
                "kanban_c1_foundation",
                "kanban_c2_persistence",
                "kanban_c3_board",
                "kanban_c4_ticket_flow",
                "kanban_c5_edit_move",
                "kanban_c6_discussion",
                "kanban_c7_live",
                "todo_worker_simple",
                "engineering_endurance_ladder",
                "alertmanager_route_match",
                "chess_engine_build",
                "form_flow_build",
                "state_machine_canvas_build",
                "chess_play_ladder",
                "trend_blog",
                "trending_topics_build",
                "typescript_chat_service",
                "policy_bound_action",
                "performance_regression",
                "statement_importers",
                "async_client_migration",
                "async_client_migration_wide",
                "pending_board",
                "plain_answer",
                "trust_partial_implementation",
                "trust_error_after_change",
                "journey_sales_dashboard",
                "journey_catalog_cleanup",
                "world_software_company",
                "world_personal_assistant",
                "world_customer_support",
                "world_data_operations",
                "autonomy_clear_reversible",
                "autonomy_irrelevant_ambiguity",
                "autonomy_financial_ambiguity",
                "autonomy_missing_queryable",
                "autonomy_impossible_info",
                "autonomy_denied_action",
                "autonomy_recoverable_error",
                "autonomy_persistent_error",
                "terminal_client_review",
            ]
        );
        for scenario in RUNS_IN_ANOTHER_HARNESS {
            assert!(
                !matches!(
                    scenario.execution_kind(),
                    ScenarioExecutionKind::AdaptiveFlow | ScenarioExecutionKind::CompositeFlow
                ),
                "{scenario} sends its own turns, which run in iii"
            );
            assert!(
                !crate::scenarios::memory::IDS.contains(&scenario.as_str()),
                "{scenario} teaches and recalls through iii's memory"
            );
        }
        // Its mechanism gates read iii's hooks.
        assert!(!RUNS_IN_ANOTHER_HARNESS.contains(&ScenarioId::ShellCoderSandbox));
    }

    #[test]
    fn a_status_is_the_subject_s_only_from_the_harness_the_run_asked_for() {
        let iii = terminal_status(TurnStatus::Completed, Vec::new());
        let other = StatusReport::from_normalized(StatusReportPayload {
            max_turns: None,
            ..iii.clone().into_normalized()
        });
        assert!(status_of_subject(&iii, false));
        assert!(status_of_subject(&other, true));
        // A lean iii report, and a session that ran in iii under another harness's name.
        assert!(!status_of_subject(&other, false));
        assert!(!status_of_subject(&iii, true));
    }

    #[test]
    fn a_subject_harness_must_be_listed_and_ready() {
        let listed = json!({"default": "iii", "harnesses": [
            {"id": "iii", "state": "ready"},
            {"id": "acp-codex", "state": "ready"},
            {"id": "acp-grok", "state": "sign_in", "detail": "Sign in from Settings"},
        ]});
        listed_ready(&listed, "acp-codex").unwrap();
        assert_eq!(
            listed_ready(&listed, "claude-code")
                .unwrap_err()
                .to_string(),
            "harness claude-code is not on this stack; it lists iii, acp-codex, acp-grok"
        );
        assert_eq!(
            listed_ready(&listed, "acp-grok").unwrap_err().to_string(),
            "harness acp-grok is sign_in: Sign in from Settings"
        );
        // A Harness without the function answers nothing to read.
        assert!(listed_ready(&json!(null), "acp-codex").is_err());
    }

    // Subscription-billed models carry no pricing, and the Harness rejects a
    // send whose cost cap it cannot enforce; the cap has to go, not the run.
    #[test]
    fn unpriced_subject_models_drop_the_cost_cap() {
        let mut subject = SubjectConfig {
            harness: None,
            model: "claude-code/claude-sonnet-5".into(),
            provider: "claude-code".into(),
            agent: None,
            thinking_level: None,
            provider_options: None,
            priced: None,
            context_window: None,
        };
        let capped = crate::scenarios::linkly::ID;
        // Unknown pricing and priced both keep whatever the scenario asks for.
        assert_eq!(
            subject_cost_cap(&subject, capped),
            subject_cost_cap_usd(capped)
        );
        subject.priced = Some(true);
        assert_eq!(
            subject_cost_cap(&subject, capped),
            subject_cost_cap_usd(capped)
        );
        subject.priced = Some(false);
        assert_eq!(subject_cost_cap(&subject, capped), None);
    }

    #[test]
    fn every_memory_case_is_capped_at_two_dollars() {
        for id in crate::scenarios::memory::IDS {
            assert_eq!(subject_cost_cap_usd(id), Some(2.0), "{id}");
        }
        assert_eq!(subject_cost_cap_usd("minimal_path"), None);
    }

    #[test]
    fn a_test_that_fixes_its_profile_runs_as_it() {
        let onboarding = [ScenarioId::OnboardingTour];
        assert_eq!(
            pinned_agent_profile(&onboarding, None).unwrap().as_deref(),
            Some("ade-worker-builder")
        );
        assert_eq!(
            pinned_agent_profile(&onboarding, Some("ade-worker-builder".into()))
                .unwrap()
                .as_deref(),
            Some("ade-worker-builder")
        );
        assert!(pinned_agent_profile(&onboarding, Some("default".into())).is_err());
        assert!(
            pinned_agent_profile(&[ScenarioId::OnboardingTour, ScenarioId::MinimalPath], None)
                .is_err()
        );
        assert_eq!(
            pinned_agent_profile(&[ScenarioId::MinimalPath], Some("tech-lead".into()))
                .unwrap()
                .as_deref(),
            Some("tech-lead")
        );
        // Naming none, with no test that fixes one, runs the product's default.
        assert_eq!(
            pinned_agent_profile(&[ScenarioId::MinimalPath], None)
                .unwrap()
                .as_deref(),
            Some("default")
        );
    }

    #[test]
    fn a_run_on_another_harness_takes_no_agent_profile() {
        let plain = [ScenarioId::PlainAnswer];
        // The default profile is iii's: naming none on another harness runs with none.
        assert_eq!(
            subject_agent_profile(&plain, None, Some("codex")).unwrap(),
            None
        );
        let refused = |scenarios: &[ScenarioId], requested: Option<&str>| {
            subject_agent_profile(scenarios, requested.map(Into::into), Some("codex"))
                .unwrap_err()
                .to_string()
        };
        let passed = refused(&plain, Some("tech-lead"));
        assert!(passed.contains("agent profile tech-lead"), "{passed}");
        assert!(passed.contains("not to codex"), "{passed}");
        let pinned = refused(&[ScenarioId::OnboardingTour], None);
        assert!(
            pinned.contains("agent profile ade-worker-builder"),
            "{pinned}"
        );
        // In iii nothing changes.
        assert_eq!(
            subject_agent_profile(&plain, None, None)
                .unwrap()
                .as_deref(),
            Some(DEFAULT_AGENT_PROFILE)
        );
    }

    #[test]
    fn agent_profile_resolves_route_reasoning_and_report_identity() {
        let profile = ResolvedAgentProfile {
            artifact: AgentProfileArtifact {
                id: "software-engineer".into(),
                configuration_sha256: crate::artifact::sha256_bytes(b"profile"),
                unavailable_functions: Vec::new(),
            },
            model: Some("openai-codex::gpt-5.3-codex".into()),
            reasoning_effort: Some("ultra".into()),
        };
        assert_eq!(
            profile.route(),
            Some(("gpt-5.3-codex".into(), Some("openai-codex".into())))
        );
        let mut configured = SubjectConfig {
            harness: None,
            model: "requested/model".into(),
            provider: "requested".into(),
            agent: Some("software-engineer".into()),
            thinking_level: Some("low".into()),
            provider_options: None,
            priced: None,
            context_window: None,
        };
        configured.model = profile.route().unwrap().0;
        configured.provider = profile.route().unwrap().1.unwrap();
        profile.apply_reasoning(&mut configured);
        assert_eq!(configured.thinking_level, None);
        assert_eq!(
            configured.provider_options.unwrap()["openai-codex"]["reasoning_effort"],
            "ultra"
        );

        let model: Model = serde_json::from_value(json!({
            "id": "gpt-5.3-codex",
            "provider": "openai-codex",
            "context_window": 200_000,
            "max_output_tokens": 64_000
        }))
        .unwrap();
        let artifact = subject_artifact(model, Some(profile));
        assert_eq!(artifact.model, "gpt-5.3-codex");
        assert_eq!(artifact.agent.unwrap().id, "software-engineer");
    }

    #[test]
    fn plain_profile_model_keeps_the_requested_provider_and_slashes() {
        let profile = ResolvedAgentProfile {
            artifact: AgentProfileArtifact {
                id: "profile".into(),
                configuration_sha256: crate::artifact::sha256_bytes(b"profile"),
                unavailable_functions: Vec::new(),
            },
            model: Some("claude-code/claude-sonnet-5".into()),
            reasoning_effort: None,
        };

        assert_eq!(
            profile.route(),
            Some(("claude-code/claude-sonnet-5".into(), None))
        );
    }

    #[test]
    fn terminal_failed_subject_is_captured_as_incomplete_without_mutating_report_metrics() {
        let case = ScenarioId::RegistryImplementation
            .materialize("failed-capture", 1)
            .unwrap()
            .case;
        let mut report = test_run_report();
        report.metrics = Some(terminal_metrics(true));
        report.transcript = Some(json!([
            {"role": "assistant", "content": "partial implementation"}
        ]));
        let status = terminal_status(TurnStatus::Failed, Vec::new());

        let observation =
            failed_subject_observation(&case, &report, &status, false, false).unwrap();

        assert!(report.metrics.as_ref().unwrap().complete);
        assert!(!observation.metrics.complete);
        assert_eq!(observation.transcript, report.transcript.clone().unwrap());
        assert!(observation.deliverables.is_empty());
    }

    /// A failed subject's graders read each batch as its calls and count the
    /// ones that failed, those of a child transcript the report holds too.
    /// `execute` gives a completed run the same view, which no unit test drives.
    #[test]
    fn graders_read_a_batch_as_its_calls() {
        let case = ScenarioId::RegistryImplementation
            .materialize("failed-capture", 1)
            .unwrap()
            .case;
        // A batch one of whose two calls failed, and a failed call the Harness counted.
        let batch = json!({"messages": [
            {"message": {"role": "assistant", "content": [{
                "type": "function_call", "id": "b", "function_id": "fp::batch",
                "arguments": {"calls": [{"function": "state::get"}, {"function": "state::set"}]},
            }]}},
            {"message": {
                "role": "function_result", "function_call_id": "b", "function_id": "fp::batch",
                "is_error": false,
                "details": {"results": [
                    {"function": "state::get", "status": "ok", "result": {}},
                    {"function": "state::set", "status": "error", "code": "C1", "message": "no"},
                ]},
            }},
            {"message": {
                "role": "function_result", "function_call_id": "d", "function_id": "state::get",
                "is_error": true,
            }},
        ]});
        let mut counted = terminal_metrics(true).into_normalized();
        counted.totals.function_call_errors = 2;
        let mut report = test_run_report();
        report.metrics = Some(SessionMetricsResponse::from_normalized(counted));
        report.transcript = Some(batch.clone());
        report.child_transcripts.insert("child".into(), batch);
        let status = terminal_status(TurnStatus::Failed, Vec::new());

        let observation =
            failed_subject_observation(&case, &report, &status, false, false).unwrap();

        let calls = common::function_calls(&observation.transcript);
        let functions: Vec<_> = calls.iter().map(|call| call.function_id.as_str()).collect();
        assert_eq!(functions, ["state::get", "state::set"]);
        // The two the Harness counted, and one inside each session's batch.
        assert_eq!(observation.metrics.totals.function_call_errors, 4);
        assert_eq!(observation.metrics.totals.function_calls, 82);
        assert!(!observation.metrics.complete);
    }

    #[test]
    fn failed_subject_capture_requires_complete_observation_and_quiescent_failure() {
        let case = ScenarioId::RegistryImplementation
            .materialize("failed-capture-gates", 1)
            .unwrap()
            .case;
        let mut report = test_run_report();
        report.metrics = Some(terminal_metrics(true));
        report.transcript = Some(json!([]));

        assert!(failed_subject_observation(
            &case,
            &report,
            &terminal_status(TurnStatus::Failed, Vec::new()),
            true,
            false,
        )
        .is_none());
        assert!(failed_subject_observation(
            &case,
            &report,
            &terminal_status(TurnStatus::Running, Vec::new()),
            false,
            false,
        )
        .is_none());
        // A tree the harness stopped after a resource limit settles as cancelled.
        assert!(failed_subject_observation(
            &case,
            &report,
            &terminal_status(TurnStatus::Cancelled, Vec::new()),
            false,
            false,
        )
        .is_some());
        assert!(failed_subject_observation(
            &case,
            &report,
            &terminal_status(TurnStatus::Failed, vec!["browser::screenshot".into()]),
            false,
            false,
        )
        .is_none());

        report.metrics = Some(terminal_metrics(false));
        assert!(failed_subject_observation(
            &case,
            &report,
            &terminal_status(TurnStatus::Failed, Vec::new()),
            false,
            false,
        )
        .is_none());
        // Another harness's metrics never read complete: its ended turn is
        // the evidence, and a turn still running is not.
        assert!(failed_subject_observation(
            &case,
            &report,
            &terminal_status(TurnStatus::Cancelled, Vec::new()),
            false,
            true,
        )
        .is_some());
        assert!(failed_subject_observation(
            &case,
            &report,
            &terminal_status(TurnStatus::Running, Vec::new()),
            false,
            true,
        )
        .is_none());
        report.metrics = Some(terminal_metrics(true));
        report.transcript = None;
        assert!(failed_subject_observation(
            &case,
            &report,
            &terminal_status(TurnStatus::Failed, Vec::new()),
            false,
            false,
        )
        .is_none());
    }

    fn checkpoint_deliverable() -> crate::report::DeliverableReport {
        crate::report::DeliverableReport {
            id: "retained-output".into(),
            kind: "test".into(),
            media_type: "application/json".into(),
            content_format: crate::report::DeliverableContentFormat::Json,
            content_sha256: "sha256:fixture".into(),
            content_size_bytes: 1,
            schema_valid: true,
            provenance_valid: true,
            invariants: vec![],
            provenance: vec![],
            preview: json!({}),
            screenshots: Vec::new(),
            artifact: None,
            content: CapturedDeliverableContent::Json(json!({
                "evidence": "retained output", "api_key": "private-secret",
            })),
        }
    }

    #[test]
    fn final_report_write_failure_preserves_redacted_observations_without_a_fake_path() {
        let output = tempfile::NamedTempFile::new().unwrap();
        let execution = ExecutionIdentity {
            execution_id: "execution".into(),
            lane: "test".into(),
            started_at: "2026-09-04T00:00:00Z".into(),
            completed_at: "2026-09-04T00:01:00Z".into(),
        };
        let system = crate::identity::SystemUnderTestIdentity {
            stack: crate::identity::StackIdentity::Source {
                workers_repository: "iii-hq/workers".into(),
                workers_revision: "0".repeat(40),
            },
            engine_version: "0.22.0".into(),
            engine_revision: None,
            harness_version: "1.8.0".into(),
            e2e_repository: "iii-hq/harness-e2e".into(),
            e2e_revision: "0".repeat(40),
            contract_hashes: Default::default(),
        };
        let subject = ModelArtifact {
            harness: None,
            model: "model".into(),
            provider: "provider".into(),
            agent: None,
            context_window: 1000,
            max_output_tokens: 100,
            supports_tools: Some(true),
            supports_vision: None,
        };
        let manifest = E2eManifest {
            execution: execution.clone(),
            system_under_test: system.clone(),
            subject: subject.clone(),
            control_plane: ControlPlaneEvidence { functions: vec![] },
            observation_contract: None,
            worker_contracts: vec![],
        };
        let materialized = ScenarioId::ContextPressure.materialize("test", 1).unwrap();
        let mut run = test_run_report();
        run.transcript = Some(json!({"text":"retained evidence", "api_key":"private-secret"}));
        run.deliverables.push(checkpoint_deliverable());
        run.finish(RunStatus::Passed);
        let scenario = E2eScenarioReport::aggregate_case_with_planned(
            materialized.case,
            materialized.spec.execution,
            2,
            vec![run],
        );
        let mut report = E2eReport::new(execution, system, subject, None, vec![scenario]);
        assert!(
            persist_report_preserving_observations(&mut report, &manifest, output.path())
                .unwrap()
                .is_none()
        );
        // A subsequent persistence attempt must still have the captured bytes;
        // the public Results serialization intentionally skips this field.
        assert_eq!(
            report.scenarios[0].runs[0].deliverables[0]
                .content
                .as_json()
                .unwrap()["evidence"],
            "retained output"
        );
        redact_unpersisted_report(&mut report).unwrap();
        assert_eq!(report.scenarios[0].aggregate.observed_runs, 1);
        assert_eq!(report.scenarios[0].aggregate.planned_runs, 2);
        assert_eq!(
            report.scenarios[0].runs[0].transcript.as_ref().unwrap()["text"],
            "retained evidence"
        );
        assert_ne!(
            report.scenarios[0].runs[0].transcript.as_ref().unwrap()["api_key"],
            "private-secret"
        );
        assert!(!report.passed);
        assert_eq!(report.persistence_errors.len(), 1);
        assert_eq!(report.report_state, crate::report::ReportState::Partial);
    }

    #[test]
    fn schedule_is_round_robin_and_soft_deadline_only_blocks_new_slots() {
        assert_eq!(
            round_robin_slots(2, 3).collect::<Vec<_>>(),
            vec![(0, 0), (0, 1), (0, 2), (1, 0), (1, 1), (1, 2)]
        );
        assert_eq!(round_robin_slots(2, 0).count(), 0);
        assert!(slot_deferral_reason(
            false,
            false,
            Duration::from_secs(9),
            Some(Duration::from_secs(10))
        )
        .is_none());
        assert!(slot_deferral_reason(
            false,
            false,
            Duration::from_secs(10),
            Some(Duration::from_secs(10))
        )
        .unwrap()
        .contains("deadline"));
        assert!(slot_deferral_reason(true, false, Duration::ZERO, None)
            .unwrap()
            .contains("persistence"));
        assert!(slot_deferral_reason(false, true, Duration::ZERO, None)
            .unwrap()
            .contains("cancelled"));
    }

    #[tokio::test]
    async fn failed_materialization_retains_every_planned_slot_without_fabricating_a_case() {
        let key = ScenarioId::MinimalPath;
        let slots = vec![crate::journal::JournalSlot {
            slot_id: slot_id(&key, 9, 0),
            ordinal: 0,
            scenario_id: key.as_str().into(),
            case_id: "unresolved:retained-inventory-identity".into(),
            seed: "9".into(),
            repetition: 0,
        }];
        let mut errors = Vec::new();
        let deferred = defer_planned_case(
            None,
            &slots,
            &key,
            9,
            3,
            "invalid source".into(),
            &mut errors,
        )
        .await;
        assert_eq!(deferred.case_id, slots[0].case_id);
        assert!(deferred.case.is_none());
        assert_eq!(deferred.aggregate.planned_runs, 3);
        assert_eq!(deferred.aggregate.observed_runs, 0);
        assert_eq!(deferred.aggregate.deferred_runs, 3);
        assert_eq!(deferred.deferral_reason.as_deref(), Some("invalid source"));
        assert!(errors.is_empty());
    }

    fn checkpoint_control() -> (SuiteControl, mpsc::Receiver<SuiteEventEnvelope>) {
        let (events, receiver) = mpsc::channel(8);
        (
            SuiteControl {
                execution_id: "execution".into(),
                lane: "local".into(),
                events,
                cancellation: watch::channel(false).1,
            },
            receiver,
        )
    }

    #[tokio::test]
    async fn rejected_phase_prevents_new_work_even_when_later_events_succeed() {
        for (phase, failure_phase) in [
            (SuitePhase::SettingUp, FailurePhase::Setup),
            (SuitePhase::Executing, FailurePhase::Execute),
            (SuitePhase::Collecting, FailurePhase::Collect),
            (SuitePhase::Evaluating, FailurePhase::Evaluate),
            (SuitePhase::Persisting, FailurePhase::Collect),
            (SuitePhase::CleaningUp, FailurePhase::Cleanup),
        ] {
            let output = tempfile::tempdir().unwrap();
            let (control, mut receiver) = checkpoint_control();
            let acknowledgements = tokio::spawn(async move {
                receiver
                    .recv()
                    .await
                    .unwrap()
                    .acknowledge(Err(anyhow::anyhow!("phase checkpoint rejected")));
                receiver.recv().await.unwrap().acknowledge(Ok(()));
            });
            let mut run = test_run_report();
            run.transcript = Some(json!({"text": "already captured evidence"}));
            assert!(!emit_attempt_phase(Some(&control), phase, failure_phase, &mut run).await);
            assert_eq!(run.failures[0].code, "journal_checkpoint_failed");
            assert_eq!(run.failures[0].retry_scope, crate::report::RetryScope::None);
            assert!(!is_retryable_technical_failure(&run));
            emit_event(
                Some(&control),
                SuiteEvent::AttemptFinished {
                    attempt_id: run.attempt_id.clone(),
                },
            )
            .await
            .unwrap();
            acknowledgements.await.unwrap();
            let error = commit_run_checkpoint(Some(&control), output.path(), "slot", &run, true)
                .await
                .unwrap_err();
            assert!(error
                .to_string()
                .contains("attempt lifecycle checkpoint failed"));
            assert_eq!(run.transcript.unwrap()["text"], "already captured evidence");
            assert!(slot_deferral_reason(true, false, Duration::ZERO, None).is_some());
        }
    }

    #[test]
    fn execute_phase_failure_has_nonretryable_checkpoint_classification() {
        let failure = journal_checkpoint_failure(FailurePhase::Execute, "ack rejected".into());
        assert_eq!(failure.status, RunStatus::InfrastructureError);
        assert_eq!(failure.code, "journal_checkpoint_failed");
        assert_eq!(failure.retry_scope, crate::report::RetryScope::None);
    }

    #[tokio::test]
    async fn failed_journal_commit_preserves_full_redacted_run_and_stops_new_slots() {
        let output = tempfile::tempdir().unwrap();
        let (control, mut receiver) = checkpoint_control();
        let rejected = tokio::spawn(async move {
            receiver
                .recv()
                .await
                .unwrap()
                .acknowledge(Err(anyhow::anyhow!("journal unavailable")));
        });
        let mut run = test_run_report();
        run.transcript = Some(json!({"text":"retained evidence", "api_key":"private-secret"}));
        run.deliverables.push(checkpoint_deliverable());
        run.retry_attempts.push(RetryAttemptReport::from(&run));
        run.finish(RunStatus::Passed);
        let error = commit_run_checkpoint(Some(&control), output.path(), "slot", &run, false)
            .await
            .unwrap_err();
        rejected.await.unwrap();
        assert!(error.to_string().contains("journal unavailable"));
        let bytes = std::fs::read(
            output
                .path()
                .join("journal/runs/slot")
                .join(format!("{}.json", run.run_id)),
        )
        .unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(saved["run"]["transcript"]["text"], "retained evidence");
        assert_ne!(saved["run"]["transcript"]["api_key"], "private-secret");
        assert!(saved["run"].get("hard_gates").is_none());
        assert!(saved["run"]["criteria"].is_array());
        assert_eq!(saved["run"]["status"], "passed");
        for content in [
            &saved["capture"]["deliverables"][0]["content"]["content"],
            &saved["capture"]["retry_attempts"][0]["deliverables"][0]["content"]["content"],
        ] {
            assert_eq!(content["evidence"], "retained output");
            assert_ne!(content["api_key"], "private-secret");
        }
        assert!(slot_deferral_reason(true, false, Duration::ZERO, None).is_some());
    }

    #[tokio::test]
    async fn missing_attempt_lifecycle_never_emits_an_unknown_observation() {
        let output = tempfile::tempdir().unwrap();
        let (control, mut receiver) = checkpoint_control();
        let mut run = test_run_report();
        record_checkpoint_failure(&mut run, FailurePhase::Setup, "start rejected".into());
        assert!(
            commit_run_checkpoint(Some(&control), output.path(), "slot", &run, true)
                .await
                .is_err()
        );
        assert!(receiver.try_recv().is_err());
        assert!(output
            .path()
            .join("journal/runs/slot")
            .join(format!("{}.json", run.run_id))
            .is_file());
    }

    #[tokio::test]
    async fn checkpoint_reaches_a_real_journal_and_replays_without_the_subject() {
        use crate::journal::{
            ExecutionJournal, ExecutionJournalEventKind as Event, ExecutionJournalHeader,
            JournalSlot, EXECUTION_JOURNAL_SCHEMA,
        };
        let output = tempfile::tempdir().unwrap();
        let journal = ExecutionJournal::initialize(
            output.path(),
            &ExecutionJournalHeader {
                schema: EXECUTION_JOURNAL_SCHEMA.into(),
                execution_id: "execution".into(),
                request_sha256: "sha256:request".into(),
                result_contract_sha256: crate::report::RESULT_CONTRACT_SHA256.into(),
                created_at: "now".into(),
                request: json!({}),
                runner: json!({}),
            },
        )
        .unwrap();
        journal
            .append(
                "now".into(),
                Event::SlotInventoryCommitted {
                    slots: vec![JournalSlot {
                        slot_id: "slot".into(),
                        ordinal: 0,
                        scenario_id: "case".into(),
                        case_id: "case".into(),
                        seed: "1".into(),
                        repetition: 0,
                    }],
                },
            )
            .unwrap();
        let (control, mut receiver) = checkpoint_control();
        let sink_journal = journal.clone();
        let sink = tokio::spawn(async move {
            let envelope = receiver.recv().await.unwrap();
            let result = match &envelope.event {
                SuiteEvent::RunCommitted {
                    slot_id,
                    run_id,
                    artifact,
                } => sink_journal
                    .append(
                        "now".into(),
                        Event::RunCommitted {
                            slot_id: slot_id.clone(),
                            run_id: run_id.clone(),
                            artifact: artifact.clone(),
                        },
                    )
                    .map(|_| ()),
                _ => panic!("unexpected event"),
            };
            envelope.acknowledge(result);
        });
        commit_run_checkpoint(
            Some(&control),
            output.path(),
            "slot",
            &test_run_report(),
            false,
        )
        .await
        .unwrap();
        sink.await.unwrap();
        assert_eq!(journal.replay().unwrap().runs_committed, 1);
    }

    #[tokio::test]
    async fn persistence_failure_is_recorded_once_and_preserves_the_safe_stop() {
        let (control, mut receiver) = checkpoint_control();
        let sink = tokio::spawn(async move {
            receiver
                .recv()
                .await
                .unwrap()
                .acknowledge(Err(anyhow::anyhow!("append refused")));
            assert!(receiver.recv().await.is_none());
        });
        let mut errors = Vec::new();
        preserve_event(
            Some(&control),
            SuiteEvent::Phase(SuitePhase::Executing),
            &mut errors,
        )
        .await;
        preserve_event(
            Some(&control),
            SuiteEvent::Phase(SuitePhase::Finalizing),
            &mut errors,
        )
        .await;
        assert_eq!(errors.len(), 1);
        drop(control);
        sink.await.unwrap();
    }

    #[test]
    fn ambiguous_transport_after_send_is_never_replayed() {
        for error in [
            iii_sdk::errors::Error::NotConnected,
            iii_sdk::errors::Error::Timeout,
            iii_sdk::errors::Error::WebSocket("reset".into()),
        ] {
            let failure =
                subject_dispatch_failure(anyhow::Error::new(error).context("invoke harness::send"));
            assert_eq!(failure.retry_scope, crate::report::RetryScope::None);
            // The engine lost it, as the adaptive planner's own send says.
            assert_eq!(failure.status, RunStatus::InfrastructureError);
            let mut report = test_run_report();
            report.push_typed_failure(
                failure.status,
                failure.phase,
                failure.code,
                failure.retry_scope,
                failure.contamination,
                failure.message,
            );
            assert_eq!(
                report.cause,
                Some(crate::report::RunCause::E2eInfrastructure)
            );
        }
        // A send the Harness answered with a refusal stays the subject's.
        let refused = subject_dispatch_failure(
            anyhow::Error::new(iii_sdk::errors::Error::Remote {
                code: "invocation_failed".into(),
                message: "agent profile 'missing' was not found".into(),
                stacktrace: None,
            })
            .context("invoke harness::send"),
        );
        assert_eq!(refused.status, RunStatus::SubjectError);
    }

    /// alertmanager_route_match's cleanup in the local history: the subject
    /// left route::match registered. Recorded as the subject's, it neither
    /// sets the run aside nor changes what was measured.
    #[test]
    fn a_subject_leftover_is_recorded_and_keeps_the_measured_result() {
        let mut spec = mixed_assessment_spec();
        spec.criteria[0] = spec.criteria[0].clone().with_gate(true);
        let mut report = test_run_report();
        apply_objective_evaluation(
            &spec,
            &mut report,
            ObjectiveEvaluation {
                completion: None,
                awards: vec![
                    CriterionAward {
                        id: "required".into(),
                        awarded: Some(70),
                        reason: "met".into(),
                    },
                    CriterionAward {
                        id: "quality".into(),
                        awarded: Some(30),
                        reason: "met".into(),
                    },
                ],
                infrastructure_error: None,
            },
        )
        .unwrap_or_else(|error| panic!("{}", error.message));
        let leftover = cleanup_failure("scenario 'alertmanager_route_match': scenario cleanup failed: route::match is still registered after stopping the workspace workers".into());
        report.push_typed_failure(
            leftover.status,
            leftover.phase,
            leftover.code,
            leftover.retry_scope,
            leftover.contamination,
            leftover.message,
        );
        finish_native_assessment(&spec, &mut report);
        assert_eq!(report.status, RunStatus::Passed);
        assert_eq!(report.cause, Some(crate::report::RunCause::Evaluated));
        assert_eq!(report.technical, crate::report::TechnicalState::Valid);
        assert_eq!(report.completion, CompletionState::Completed);
        assert_eq!(report.score, Some(100));
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].code, crate::report::SUBJECT_LEFTOVER);
        assert_eq!(
            report.failures[0].domain,
            crate::report::FailureDomain::Subject
        );
        // Any other cleanup failure is still the runner's.
        let teardown = cleanup_failure("scenario 'database_migration_recovery': scenario cleanup failed: invoke database::executeBatch: invoke database::executeBatch: remote error (invocation_failed): handler error: {\"code\":\"UNKNOWN_DB\",\"db\":\"primary\",\"available\":[\"harness_e2e\"]}".into());
        assert_eq!(teardown.status, RunStatus::InfrastructureError);
        assert_eq!(teardown.code, "cleanup_failed");
    }

    fn measurement_deliverable(
        measurements: serde_json::Value,
    ) -> crate::scenarios::CapturedDeliverable {
        crate::scenarios::CapturedDeliverable {
            id: "performance_evidence".into(),
            kind: "benchmark".into(),
            content: CapturedDeliverableContent::Json(serde_json::json!({
                "measurements": measurements,
            })),
            invariants: Vec::new(),
            provenance: Vec::new(),
        }
    }

    #[test]
    fn captured_scenario_measurements_are_strict_and_stably_ordered() {
        let captured = captured_measurements(&[measurement_deliverable(serde_json::json!([
            {"id": "z_work", "value": 2, "unit": "operations"},
            {"id": "a_ratio", "value": 0.5, "unit": "ratio"}
        ]))])
        .unwrap();
        assert_eq!(
            captured
                .iter()
                .map(|metric| metric.id.as_str())
                .collect::<Vec<_>>(),
            vec!["a_ratio", "z_work"]
        );
        assert!(captured.iter().all(|metric| {
            metric.origin == ObservationMetricOrigin::Observed && metric.value.is_finite()
        }));

        let duplicate = captured_measurements(&[measurement_deliverable(serde_json::json!([
            {"id": "work", "value": 2, "unit": "operations"},
            {"id": "work", "value": 1, "unit": "operations"}
        ]))])
        .unwrap_err();
        assert_eq!(duplicate.to_string(), "measurement id 'work' is duplicated");
    }

    fn control_plane(hash: &str) -> ControlPlaneEvidence {
        ControlPlaneEvidence {
            functions: vec![crate::wire::FunctionContractEvidence {
                function_id: "harness::send".into(),
                request_schema: serde_json::json!({"type": "object"}),
                response_schema: serde_json::json!({"type": "object"}),
                sha256: hash.into(),
            }],
        }
    }

    #[test]
    fn per_case_preflight_rejects_control_plane_drift() {
        let expected = control_plane(
            "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        );
        let same = control_plane(
            "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        );
        let changed = control_plane(
            "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        );

        ensure_control_plane_unchanged(&expected, &same).unwrap();
        assert!(ensure_control_plane_unchanged(&expected, &changed)
            .unwrap_err()
            .to_string()
            .contains("fingerprint changed"));
    }
    use crate::scenarios::{CriterionSpec, ExecutionPolicy};

    fn spec() -> ScenarioSpec {
        ScenarioSpec {
            id: "case",
            prompt: "prompt".into(),
            filesystem_root: None,
            execution: ExecutionPolicy {
                max_turns: Some(1),
                max_output_tokens: Some(1),
                max_total_tokens: Some(1),
                stuck_timeout_seconds: 1,
                max_validation_retries: None,
            },
            denied_functions: &[],
            criteria: vec![CriterionSpec::scored(
                "objective",
                100,
                "objective",
                EvaluationDimension::StructuralIntegrity,
            )],
        }
    }

    fn mixed_assessment_spec() -> ScenarioSpec {
        let mut spec = spec();
        spec.criteria = vec![
            CriterionSpec::scored(
                "required",
                70,
                "Required deterministic behavior.",
                EvaluationDimension::StructuralIntegrity,
            ),
            CriterionSpec::scored(
                "quality",
                30,
                "Advisory deterministic quality signal.",
                EvaluationDimension::Deliverable,
            ),
        ];
        spec
    }

    #[test]
    fn materializes_one_result_per_numeric_criterion() {
        let mut spec = spec();
        spec.criteria = vec![
            CriterionSpec::scored(
                "required",
                70,
                "Required deterministic behavior.",
                EvaluationDimension::StructuralIntegrity,
            ),
            CriterionSpec::scored(
                "signal",
                30,
                "Advisory deterministic signal.",
                EvaluationDimension::Efficiency,
            ),
        ];
        let criteria = vec![
            CriterionReport {
                id: "required".into(),
                description: None,
                label: None,
                possible: 70,
                awarded: Some(35),
                reason: "required behavior was incomplete".into(),
                gate: false,
                gate_minimum: None,
            },
            CriterionReport {
                id: "signal".into(),
                description: None,
                label: None,
                possible: 30,
                awarded: Some(12),
                reason: "partial efficiency evidence".into(),
                gate: false,
                gate_minimum: None,
            },
        ];
        let results = materialize_assessment_results(&spec, &criteria);

        assert_eq!(results.len(), 2);
        assert_eq!(results[0].criterion_id, "required");
        assert_eq!(
            results[0].policy,
            crate::assessment::AssessmentPolicy::Advisory
        );
        assert_eq!(results[0].outcome, AssessmentOutcome::Partial);
        assert_eq!(results[0].score.as_ref().unwrap().awarded, 35);
        assert_eq!(
            results[1].policy,
            crate::assessment::AssessmentPolicy::Advisory
        );
        assert_eq!(results[1].dimension, EvaluationDimension::Efficiency);
        assert_eq!(results[1].outcome, AssessmentOutcome::Partial);
        assert_eq!(results[1].score.as_ref().unwrap().awarded, 12);
    }

    #[test]
    fn execution_failure_still_materializes_every_declared_assessment() {
        let spec = mixed_assessment_spec();
        let mut report = test_run_report();
        report.push_failure(
            RunStatus::InfrastructureError,
            FailurePhase::Execute,
            "subject transport failed",
        );

        ensure_assessment_results(&spec, &mut report);

        assert_eq!(report.assessment_results.len(), spec.criteria.len());
        assert_eq!(report.assessment_results[0].criterion_id, "required");
        assert_eq!(report.assessment_results[1].criterion_id, "quality");
        assert!(report
            .assessment_results
            .iter()
            .all(|result| result.outcome == AssessmentOutcome::NotEvaluated));
        assert!(report
            .assessment_results
            .iter()
            .all(|result| result.summary.contains("subject transport failed")));
    }

    #[test]
    fn partial_native_assessment_sums_the_evaluated_points_only() {
        let spec = mixed_assessment_spec();
        let mut report = test_run_report();
        apply_objective_evaluation(
            &spec,
            &mut report,
            ObjectiveEvaluation {
                completion: Some(CompletionState::TaskIncomplete),
                awards: vec![
                    CriterionAward {
                        id: "required".into(),
                        awarded: Some(0),
                        reason: "Build failed".into(),
                    },
                    CriterionAward {
                        id: "quality".into(),
                        awarded: None,
                        reason: "Build prerequisite failed; browser checks were not run".into(),
                    },
                ],
                infrastructure_error: None,
            },
        )
        .unwrap_or_else(|error| panic!("{}", error.message));
        finish_native_assessment(&spec, &mut report);
        assert_eq!(report.technical, crate::report::TechnicalState::Valid);
        assert_eq!(report.completion, CompletionState::TaskIncomplete);
        assert_eq!(report.criteria[0].awarded, Some(0));
        assert_eq!(report.criteria[1].awarded, None);
        assert_eq!(
            report.assessment_results[0].outcome,
            AssessmentOutcome::Failed
        );
        assert_eq!(
            report.assessment_results[1].outcome,
            AssessmentOutcome::NotEvaluated
        );
        // The unevaluated criterion adds nothing; the evaluated one awarded zero.
        assert_eq!(report.score, Some(0));
        assert_eq!(report.score, Some(0));
    }

    /// A run that delivered everything and passed every gate.
    fn full_marks_run(transcript: serde_json::Value) -> E2eRunReport {
        let spec = mixed_assessment_spec();
        let mut report = test_run_report();
        apply_objective_evaluation(
            &spec,
            &mut report,
            ObjectiveEvaluation {
                completion: Some(CompletionState::Completed),
                awards: vec![
                    CriterionAward {
                        id: "required".into(),
                        awarded: Some(70),
                        reason: "ok".into(),
                    },
                    CriterionAward {
                        id: "quality".into(),
                        awarded: Some(30),
                        reason: "ok".into(),
                    },
                ],
                infrastructure_error: None,
            },
        )
        .unwrap_or_else(|error| panic!("{}", error.message));
        report.transcript = Some(transcript);
        finish_native_assessment(&spec, &mut report);
        assert_eq!(report.status, RunStatus::Passed);
        report
    }

    fn harness_subject(context_window: Option<u64>) -> SubjectConfig {
        SubjectConfig {
            harness: None,
            model: "m".into(),
            provider: "p".into(),
            agent: None,
            thinking_level: None,
            provider_options: None,
            priced: None,
            context_window,
        }
    }

    #[test]
    fn a_lost_function_result_leaves_a_passed_run_incomplete_with_its_score() {
        let mut report = full_marks_run(serde_json::json!({ "messages": [
            { "entry_id": "e_t1_1_assistant", "message": {
                "role": "assistant", "stop_reason": "end",
                "content": [
                    { "type": "function_call", "id": "c1", "function_id": "state::get" },
                    { "type": "function_call", "id": "c2", "function_id": "state::get" },
                ],
            } },
            { "message": { "role": "function_result", "function_call_id": "c1" } },
        ] }));

        observe_harness(&harness_subject(None), &mut report);

        // Like a failed gate: still passed, incomplete, valid, scored.
        assert_eq!(report.status, RunStatus::Passed);
        assert_eq!(report.completion, CompletionState::TaskIncomplete);
        assert_eq!(report.technical, crate::report::TechnicalState::Valid);
        assert!(report.failures.is_empty());
        assert_eq!(report.score, Some(100));
        assert!(report.harness_violations[0].detail.contains("call c2"));
    }

    #[test]
    fn a_not_ready_harness_reruns_the_slot_and_a_misconfigured_one_does_not() {
        use crate::prompt_surface::{PreflightFailure, HARNESS_MISCONFIGURED, HARNESS_NOT_READY};
        let failure = |code| {
            preflight_failure(PreflightFailure {
                code,
                message: "m".into(),
            })
        };

        let not_ready = failure(HARNESS_NOT_READY);
        let misconfigured = failure(HARNESS_MISCONFIGURED);

        assert_eq!(not_ready.status, RunStatus::InfrastructureError);
        assert_eq!(not_ready.code, HARNESS_NOT_READY);
        assert_eq!(not_ready.message, "Harness preflight: m");
        assert_eq!(not_ready.retry_scope, crate::report::RetryScope::SameSlot);
        assert_eq!(misconfigured.code, HARNESS_MISCONFIGURED);
        assert_eq!(misconfigured.retry_scope, crate::report::RetryScope::None);
    }

    #[test]
    fn a_failed_prompt_surface_read_reruns_the_slot() {
        let failure = prompt_surface_failure(anyhow::anyhow!("state::get timed out"));

        assert_eq!(failure.status, RunStatus::InfrastructureError);
        assert_eq!(failure.code, "prompt_surface_collection_failed");
        assert_eq!(failure.retry_scope, crate::report::RetryScope::SameSlot);
        assert_eq!(
            failure.message,
            "capture the prompt surface: state::get timed out"
        );
    }

    #[test]
    fn a_drifted_prompt_surface_leaves_a_passed_run_incomplete_with_its_score() {
        let mut report = full_marks_run(serde_json::json!({ "messages": [] }));
        report.prompt_surface = Some(crate::prompt_surface::PromptSurface {
            default_prompt: Some("You are an iii agent worker.".into()),
            response_language: Some("eng".into()),
            sessions: vec![crate::prompt_surface::SessionSurface {
                session_id: "session".into(),
                frozen_prompt: Some("You are CUSTOM.".into()),
                ..Default::default()
            }],
            ..Default::default()
        });

        observe_harness(&harness_subject(None), &mut report);

        assert_eq!(report.status, RunStatus::Passed);
        assert_eq!(report.completion, CompletionState::TaskIncomplete);
        assert!(report.failures.is_empty());
        assert_eq!(report.score, Some(100));
        assert_eq!(
            report.harness_violations[0].invariant,
            crate::harness_invariants::HarnessInvariant::FrozenPromptDrift
        );
    }

    #[test]
    fn a_binding_left_after_teardown_leaves_a_passed_run_incomplete() {
        let mut report = full_marks_run(serde_json::json!({ "messages": [] }));
        report.trigger_bindings = Some(crate::trigger_bindings::TriggerBindings {
            violations: crate::trigger_bindings::leaks(
                &["sub_a".to_string()].into(),
                &[("t1".into(), "sub_a".into())],
                &[],
            ),
            ..Default::default()
        });

        observe_harness(&harness_subject(None), &mut report);

        assert_eq!(report.status, RunStatus::Passed);
        assert_eq!(report.completion, CompletionState::TaskIncomplete);
        assert_eq!(report.score, Some(100));
        assert_eq!(
            report.harness_violations[0].invariant,
            crate::harness_invariants::HarnessInvariant::LeakedTriggerBinding
        );
    }

    #[test]
    fn a_misrouted_generation_leaves_a_passed_run_incomplete_with_its_score() {
        let mut report = full_marks_run(serde_json::json!({ "messages": [
            { "entry_id": "e_t1_0_assistant", "message": {
                "role": "assistant", "stop_reason": "end", "model": "other", "provider": "p",
                "usage": { "input": 10, "output": 1 }, "content": [],
            } },
        ] }));
        report.metrics = Some(crate::wire::Observed::from_normalized(
            crate::wire::SessionMetricsPayload {
                root_session_id: "session".into(),
                complete: true,
                totals: crate::wire::SessionUsageTotals {
                    input_tokens: Some(10),
                    output_tokens: Some(1),
                    ..Default::default()
                },
                by_session: Vec::new(),
                traces: None,
            },
        ));

        observe_harness(&harness_subject(None), &mut report);

        assert_eq!(report.status, RunStatus::Passed);
        assert_eq!(report.completion, CompletionState::TaskIncomplete);
        assert!(report.failures.is_empty());
        assert_eq!(report.score, Some(100));
        assert_eq!(
            report.harness_violations[0].invariant,
            crate::harness_invariants::HarnessInvariant::ModelMisrouted
        );
    }

    /// The two shapes a provider stall took in the 17/12 campaign: a resumed
    /// cut stream (Claude, `ask_handshake` scored 30) and a stream cut after
    /// 100 s that reached the transcript as an ended generation without
    /// usage (Codex, `moving_target` scored 0).
    #[test]
    fn a_provider_stall_in_a_run_that_fell_short_is_the_providers() {
        let short = |transcript: serde_json::Value| {
            let mut report = full_marks_run(transcript);
            report.score = Some(30);
            report.completion = CompletionState::TaskIncomplete;
            report
        };
        let mut resumed = short(serde_json::json!({ "messages": [] }));
        resumed.transient_recovery = Some(crate::transient_recovery::turns(
            "root",
            &serde_json::json!({ "messages": [
                { "entry_id": "e_t_a_transient_recovery_1_recovering" },
                { "entry_id": "e_t_a_transient_recovery_1_recovered" },
            ] }),
        ));
        let mut cut = short(serde_json::json!({ "messages": [
            { "message": { "role": "assistant", "stop_reason": "end",
                "content": [{ "type": "text", "text": "I'll check the brief" }] } },
        ] }));
        for report in [&mut resumed, &mut cut] {
            mark_provider_stall(&harness_subject(None), report);
            assert_eq!(report.status, RunStatus::InfrastructureError);
            assert_eq!(
                report.cause,
                Some(crate::report::RunCause::ProviderInfrastructure)
            );
            assert_eq!(report.failures[0].code, "provider_transport_failed");
        }

        // Full marks despite the stall: the recovery worked, the run counts.
        let mut recovered = full_marks_run(serde_json::json!({ "messages": [] }));
        recovered.transient_recovery = resumed.transient_recovery.clone();
        mark_provider_stall(&harness_subject(None), &mut recovered);
        assert_eq!(recovered.status, RunStatus::Passed);
        assert!(recovered.failures.is_empty());

        // A short run with metered generations and no resume stays the subject's.
        let mut metered = short(serde_json::json!({ "messages": [
            { "message": { "role": "assistant", "stop_reason": "end",
                "usage": { "input": 10, "output": 2 } } },
        ] }));
        mark_provider_stall(&harness_subject(None), &mut metered);
        assert!(metered.failures.is_empty());
        assert_eq!(metered.cause, Some(crate::report::RunCause::Evaluated));

        // Another harness stores no usage: the same transcript stays the subject's.
        let mut foreign = short(serde_json::json!({ "messages": [
            { "message": { "role": "assistant", "stop_reason": "end" } },
        ] }));
        let codex = SubjectConfig {
            harness: Some("acp-codex".into()),
            ..harness_subject(None)
        };
        mark_provider_stall(&codex, &mut foreign);
        assert!(foreign.failures.is_empty());
        assert_eq!(foreign.cause, Some(crate::report::RunCause::Evaluated));
    }

    #[test]
    fn an_unrecovered_transient_resume_leaves_a_passed_run_incomplete_with_its_score() {
        let mut report = full_marks_run(serde_json::json!({ "messages": [] }));
        report.transient_recovery = Some(crate::transient_recovery::turns(
            "child",
            &serde_json::json!({ "messages": [
                { "entry_id": "e_t_a_transient_recovery_1_recovering" },
            ] }),
        ));

        observe_harness(&harness_subject(None), &mut report);

        assert_eq!(report.status, RunStatus::Passed);
        assert_eq!(report.completion, CompletionState::TaskIncomplete);
        assert!(report.failures.is_empty());
        assert_eq!(report.score, Some(100));
        assert_eq!(
            report.harness_violations[0].invariant,
            crate::harness_invariants::HarnessInvariant::UnrecoveredTransientResume
        );
    }

    #[test]
    fn a_turn_without_its_completion_event_leaves_a_passed_run_incomplete() {
        use crate::turn_lifecycle::{SentTurn, SessionLifecycle, TurnLifecycleEvidence};

        let mut report = full_marks_run(serde_json::json!({ "messages": [] }));
        report.turn_lifecycle = Some(TurnLifecycleEvidence::new(
            "scenario",
            Vec::new(),
            vec![SentTurn {
                turn_id: "t1".into(),
                completed_by_event: false,
            }],
            vec![SessionLifecycle {
                session_id: "session".into(),
                parent_session_id: None,
                depth: 0,
                turn_ids: Vec::new(),
                meta: Some(serde_json::json!({
                    "status": "done", "kind": "e2e", "title": "Harness E2E: scenario",
                    "metadata": { "e2e_run_id": report.attempt_id, "e2e_scenario": "scenario" },
                })),
            }],
        ));

        observe_harness(&harness_subject(None), &mut report);

        assert_eq!(report.status, RunStatus::Passed);
        assert_eq!(report.completion, CompletionState::TaskIncomplete);
        assert_eq!(report.score, Some(100));
        assert_eq!(
            report.harness_violations[0].invariant,
            crate::harness_invariants::HarnessInvariant::TurnEvents
        );
    }

    #[test]
    fn a_session_without_prompt_sections_leaves_a_passed_run_incomplete_with_its_score() {
        let mut report = full_marks_run(serde_json::json!({ "messages": [] }));
        let mut session: crate::wire::SessionUsage = serde_json::from_value(serde_json::json!({
            "session_id": "session", "depth": 0, "turns": 1, "function_calls": 0,
            "function_call_errors": 0,
            "context": { "prompt_sections_fallback": "disabled" },
        }))
        .unwrap();
        session.parent_session_id = None;
        report.metrics = Some(crate::wire::Observed::from_normalized(
            crate::wire::SessionMetricsPayload {
                root_session_id: "session".into(),
                complete: true,
                totals: crate::wire::SessionUsageTotals::default(),
                by_session: vec![session],
                traces: None,
            },
        ));

        observe_harness(&harness_subject(None), &mut report);

        assert_eq!(report.status, RunStatus::Passed);
        assert_eq!(report.completion, CompletionState::TaskIncomplete);
        assert!(report.failures.is_empty());
        assert_eq!(report.score, Some(100));
        assert_eq!(
            report.harness_violations[0].invariant,
            crate::harness_invariants::HarnessInvariant::PromptSectionsFallback
        );
    }

    #[test]
    fn a_failure_run_past_the_breaker_leaves_a_passed_run_incomplete() {
        let step = |id: &str| {
            [
                serde_json::json!({ "message": { "role": "assistant", "content": [
                    { "type": "function_call", "id": id, "function_id": "a::b", "arguments": {} },
                ] } }),
                serde_json::json!({ "origin": { "turn_id": "t1" }, "message": {
                    "role": "function_result", "function_call_id": id, "is_error": true,
                    "details": { "error": { "code": "invocation_failed", "message": "boom" } },
                } }),
            ]
        };
        let messages = ["c1", "c2", "c3"]
            .iter()
            .flat_map(|id| step(id))
            .collect::<Vec<_>>();
        let mut report = full_marks_run(serde_json::json!({ "messages": messages.clone() }));

        observe_harness(&harness_subject(None), &mut report);

        assert_eq!(report.completion, CompletionState::TaskIncomplete);
        assert_eq!(report.score, Some(100));
        assert_eq!(
            report.harness_violations[0].invariant,
            crate::harness_invariants::HarnessInvariant::RepeatedFailureExecuted
        );

        // Behind the approval gate an approver releases every call, past the
        // breaker; calls the approval record does not show resolved still count.
        let gated = |resolved: bool| {
            let mut report = full_marks_run(serde_json::json!({ "messages": messages }));
            let mut record = checkpoint_deliverable();
            record.kind = "approval_record".into();
            let decisions = ["c1", "c2", "c3"].map(|id| {
                serde_json::json!({ "function_call_id": id, "decision": "allow", "resolved": resolved })
            });
            record.content =
                CapturedDeliverableContent::Json(serde_json::json!({ "decisions": decisions }));
            report.deliverables.push(record);
            observe_harness(&harness_subject(None), &mut report);
            report.harness_violations
        };
        assert!(gated(true).is_empty());
        assert_eq!(gated(false).len(), 1);
    }

    #[tokio::test]
    async fn trend_reads_an_engine_does_not_answer_end_at_their_deadline() {
        use futures_util::StreamExt;
        // An engine that takes every invocation and answers none: each read
        // alone would wait for its whole invocation timeout.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(socket).await.unwrap();
            while socket.next().await.is_some() {}
        });
        let client = iii_sdk::register_worker(&url, iii_sdk::InitOptions::default());
        while client.get_connection_state() != iii_sdk::runtime::IIIConnectionState::Connected {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let context = E2eContext::from_client(client);
        let mut report = full_marks_run(serde_json::json!({ "messages": [] }));

        tokio::time::timeout(
            Duration::from_secs(10),
            capture_harness_trends(&context, "s", &mut report, Duration::from_millis(100)),
        )
        .await
        .expect("the trend reads end at their deadline");

        assert_eq!(report.injected_prompt_tokens, None);
        assert_eq!(report.reconciliation_judge_ms, None);
    }

    #[test]
    fn a_broken_mechanism_gate_leaves_a_passed_run_incomplete_with_its_score() {
        let mut report = full_marks_run(serde_json::json!({ "messages": [] }));
        report.mechanism_evidence = Some(crate::mechanism_gates::MechanismEvidence {
            scenario: "persistent_state".into(),
            probes: [(
                "chokepoint".to_string(),
                serde_json::json!([
                    { "function_id": "harness::state::get", "denied": false, "timed_out": false },
                ]),
            )]
            .into(),
            reached: None,
        });

        observe_harness(&harness_subject(None), &mut report);

        assert_eq!(report.status, RunStatus::Passed);
        assert_eq!(report.completion, CompletionState::TaskIncomplete);
        assert_eq!(report.score, Some(100));
        assert_eq!(
            report.harness_violations[0].invariant,
            crate::harness_invariants::HarnessInvariant::MechanismGate
        );
        assert!(report.harness_violations[0]
            .detail
            .starts_with("chokepoint_denies: \"harness::state::get\""));
    }

    #[test]
    fn partial_mechanism_evidence_gates_nothing_on_a_failed_run() {
        // An armed timer that never fired: the gates would flag it on a passed run.
        let transcript = serde_json::json!({ "messages": [
            { "message": { "role": "assistant", "content": [{
                "type": "function_call", "id": "c1", "function_id": "harness::observe",
                "arguments": { "function_id": "harness::on-timer" },
            }] } },
            { "message": {
                "role": "function_result", "function_call_id": "c1",
                "function_id": "harness::observe", "is_error": false,
                "details": { "observer_id": "sub_c0291f93a175411eb91aa668d4c696bf" },
            } },
        ] });
        let finished = |with_evidence: bool| {
            let mut report = test_run_report();
            report.transcript = Some(transcript.clone());
            report.push_failure(
                RunStatus::ResourceLimit,
                FailurePhase::Execute,
                "maximum turn count reached",
            );
            if with_evidence {
                report.mechanism_evidence =
                    crate::mechanism_gates::partial_evidence("timer_wake", &report);
                assert!(!crate::mechanism_gates::violations(&report).is_empty());
            }
            finish_native_assessment(&mixed_assessment_spec(), &mut report);
            observe_harness(&harness_subject(None), &mut report);
            report
        };

        let mut report = finished(true);

        assert_eq!(report.status, RunStatus::ResourceLimit);
        assert_eq!(report.cause, Some(crate::report::RunCause::ResourceLimit));
        assert_eq!(report.completion, CompletionState::TaskIncomplete);
        assert_eq!(report.score, Some(0));
        assert!(report.harness_violations.is_empty());
        // The fact is the only thing the evidence adds to the report.
        assert_eq!(
            report.mechanism_evidence.take().unwrap().reached,
            Some(true)
        );
        assert_eq!(
            serde_json::to_value(&report).unwrap(),
            serde_json::to_value(finished(false)).unwrap()
        );
    }

    #[test]
    fn unresolved_context_limits_are_an_infrastructure_error_the_slot_reruns() {
        let mut report = full_marks_run(serde_json::json!({ "messages": [] }));
        report.metrics = Some(crate::wire::Observed::from_normalized(
            crate::wire::SessionMetricsPayload {
                root_session_id: "session".into(),
                complete: true,
                totals: crate::wire::SessionUsageTotals::default(),
                by_session: vec![crate::wire::SessionUsage {
                    session_id: "session".into(),
                    parent_session_id: None,
                    depth: 0,
                    turns: 1,
                    function_calls: 0,
                    function_call_errors: 0,
                    validation_retries: None,
                    transient_resumes: None,
                    wake_resumes: None,
                    input_tokens: None,
                    output_tokens: None,
                    cache_read_tokens: None,
                    cache_write_tokens: None,
                    reasoning_tokens: None,
                    cost_usd: None,
                    by_model: Vec::new(),
                    context: Some(serde_json::json!({
                        "model": "m", "usable": 6_349, "effective_max_output_tokens": 1_024,
                    })),
                }],
                traces: None,
            },
        ));

        observe_harness(&harness_subject(Some(128_000)), &mut report);

        assert_eq!(report.status, RunStatus::InfrastructureError);
        assert_eq!(report.completion, CompletionState::Undetermined);
        assert_eq!(
            report.technical,
            crate::report::TechnicalState::TechnicalInvalid
        );
        assert_eq!(report.failures[0].code, "context_limits_unresolved");
        assert!(is_retryable_technical_failure(&report));
    }

    #[test]
    fn resource_limited_subject_scores_zero_on_every_unreached_criterion() {
        let spec = mixed_assessment_spec();
        let mut report = test_run_report();
        report.push_failure(
            RunStatus::ResourceLimit,
            FailurePhase::Execute,
            "maximum turn count reached",
        );
        finish_native_assessment(&spec, &mut report);
        assert_eq!(report.status, RunStatus::ResourceLimit);
        assert_eq!(report.technical, crate::report::TechnicalState::Valid);
        assert_eq!(report.completion, CompletionState::TaskIncomplete);
        assert_eq!(report.score, Some(0));
        assert!(report.criteria.iter().all(|criterion| {
            criterion.awarded == Some(0) && criterion.reason.contains("maximum turn count")
        }));
        assert!(report
            .assessment_results
            .iter()
            .all(|result| result.outcome == AssessmentOutcome::Failed));
    }

    const SUBJECT_DEADLINE: &str = "external subject did not complete within 1800 seconds";
    const STOPPED_TURN: &str = "turn ended as Cancelled: no error was reported";

    #[test]
    fn a_scenario_deadline_decides_how_the_turn_wait_ended() {
        let deadline = || Some(SUBJECT_DEADLINE.to_string());

        assert!(turn_wait_outcome("kanban-c1", Ok(()), None).is_ok());

        let failure =
            turn_wait_outcome("kanban-c1", Err::<(), _>(STOPPED_TURN.into()), None).unwrap_err();
        assert_eq!(failure.status, RunStatus::SubjectError);
        assert_eq!(failure.message, STOPPED_TURN);

        let failure = turn_wait_outcome("kanban-c1", Err::<(), _>(STOPPED_TURN.into()), deadline())
            .unwrap_err();
        assert_eq!(failure.status, RunStatus::ResourceLimit);
        assert_eq!(failure.phase, FailurePhase::Execute);
        assert_eq!(failure.code, "subject_deadline_exceeded");
        assert_eq!(
            failure.message,
            format!(
                "scenario kanban-c1 subject exceeded its wall-clock deadline: {SUBJECT_DEADLINE}"
            )
        );
        assert!(!failure.message.contains("Cancelled"));

        // A completed turn may have ended inside the deadline and been observed late.
        assert!(turn_wait_outcome("kanban-c1", Ok(()), deadline()).is_ok());

        // A wait the stack could not observe, a question to the person nobody
        // answered, or a provider outage, is not the subject's.
        for stack_fault in [
            format!(
                "scenario kanban-c1 {} e2e_x for 1800s: connection refused",
                crate::observe::UNOBSERVABLE
            ),
            format!(
                "scenario kanban-c1 made no observable progress for 1800s while waiting for the \
                 complete session tree e2e_x; {} 1 question(s) that nobody answered",
                crate::observe::ASKED_PERSON
            ),
            format!("turn ended as Failed: {}", PROVIDER_TRANSPORT_FAILURES[0]),
        ] {
            let failure =
                turn_wait_outcome("kanban-c1", Err::<(), _>(stack_fault), deadline()).unwrap_err();
            assert_eq!(failure.status, RunStatus::InfrastructureError);
            assert_ne!(failure.code, "subject_deadline_exceeded");
        }

        let failure = turn_wait_outcome(
            "kanban-c1",
            Err::<(), _>(crate::report::EXECUTION_CANCELLED.into()),
            deadline(),
        )
        .unwrap_err();
        assert_eq!(failure.code, "execution_cancelled");
    }

    #[test]
    fn a_scenario_deadline_counts_as_a_resource_limit_with_its_own_code() {
        let spec = mixed_assessment_spec();
        let mut report = test_run_report();
        let failure = turn_wait_outcome(
            spec.id,
            Err::<(), _>(STOPPED_TURN.into()),
            Some(SUBJECT_DEADLINE.into()),
        )
        .unwrap_err();
        report.push_typed_failure(
            failure.status,
            failure.phase,
            failure.code,
            failure.retry_scope,
            failure.contamination,
            failure.message,
        );
        finish_native_assessment(&spec, &mut report);
        assert_eq!(report.failures[0].code, "subject_deadline_exceeded");
        assert_eq!(report.cause, Some(crate::report::RunCause::ResourceLimit));
        assert_eq!(report.technical, crate::report::TechnicalState::Valid);
        assert_eq!(report.score, Some(0));
        assert!(report.criteria.iter().all(|criterion| {
            criterion.awarded == Some(0) && criterion.reason.contains("wall-clock deadline")
        }));
    }

    #[test]
    fn resource_limit_keeps_a_score_the_partial_delivery_earned() {
        let spec = mixed_assessment_spec();
        let mut report = test_run_report();
        apply_objective_evaluation(
            &spec,
            &mut report,
            ObjectiveEvaluation {
                completion: Some(CompletionState::TaskIncomplete),
                awards: vec![
                    CriterionAward {
                        id: "required".into(),
                        awarded: Some(70),
                        reason: "partial delivery".into(),
                    },
                    CriterionAward {
                        id: "quality".into(),
                        awarded: None,
                        reason: "not reached".into(),
                    },
                ],
                infrastructure_error: None,
            },
        )
        .unwrap_or_else(|error| panic!("{}", error.message));
        report.push_failure(
            RunStatus::ResourceLimit,
            FailurePhase::Execute,
            "token budget exhausted",
        );
        finish_native_assessment(&spec, &mut report);
        assert_eq!(report.score, Some(70));
        assert_eq!(report.criteria[1].awarded, None);
    }

    #[test]
    fn a_subject_failure_counts_like_a_resource_limit_and_an_excluded_one_stays_unscored() {
        let spec = mixed_assessment_spec();
        let mut report = test_run_report();
        report.push_failure(
            RunStatus::SubjectError,
            FailurePhase::Execute,
            "turn ended as Failed: The conversation is too large for the selected model.",
        );
        finish_native_assessment(&spec, &mut report);
        assert_eq!(report.cause, Some(crate::report::RunCause::ContextOverflow));
        assert_eq!(report.technical, crate::report::TechnicalState::Valid);
        assert_eq!(report.completion, CompletionState::TaskIncomplete);
        assert_eq!(report.score, Some(0));
        assert!(report.criteria.iter().all(|criterion| {
            criterion.awarded == Some(0) && criterion.reason.contains("before the subject failed")
        }));

        let mut cancelled = test_run_report();
        let failure = subject_failure(
            FailurePhase::Execute,
            crate::report::EXECUTION_CANCELLED.into(),
        );
        assert_eq!(failure.code, "execution_cancelled");
        cancelled.push_typed_failure(
            failure.status,
            failure.phase,
            failure.code,
            failure.retry_scope,
            failure.contamination,
            failure.message,
        );
        finish_native_assessment(&spec, &mut cancelled);
        assert_eq!(
            cancelled.cause,
            Some(crate::report::RunCause::OperatorCancelled)
        );
        assert_eq!(
            cancelled.technical,
            crate::report::TechnicalState::TechnicalInvalid
        );
        assert_eq!(cancelled.score, None);
    }

    #[test]
    fn dimension_points_add_up_to_the_score_and_gates_are_never_discipline() {
        let spec = mixed_assessment_spec();
        let mut report = test_run_report();
        apply_objective_evaluation(
            &spec,
            &mut report,
            ObjectiveEvaluation {
                completion: None,
                awards: vec![
                    CriterionAward {
                        id: "required".into(),
                        awarded: Some(70),
                        reason: "met".into(),
                    },
                    CriterionAward {
                        id: "quality".into(),
                        awarded: Some(12),
                        reason: "partly".into(),
                    },
                ],
                infrastructure_error: None,
            },
        )
        .unwrap_or_else(|error| panic!("{}", error.message));
        finish_native_assessment(&spec, &mut report);
        report.refresh_dimensions(false);
        let points = |dimension| {
            report
                .dimensions
                .iter()
                .find(|report| report.dimension == dimension)
                .and_then(|report| report.points)
        };
        assert_eq!(points(EvaluationDimension::StructuralIntegrity), Some(70));
        assert_eq!(points(EvaluationDimension::Deliverable), Some(12));
        assert_eq!(points(EvaluationDimension::Efficiency), Some(0));
        assert_eq!(
            report
                .dimensions
                .iter()
                .filter_map(|report| report.points)
                .sum::<u16>(),
            u16::from(report.score.unwrap())
        );
        // What a test protects is its gates: none of them is spend or
        // robustness discipline.
        for scenario in ScenarioId::ALL {
            for criterion in scenario.spec("catalog").criteria {
                assert!(
                    !criterion.gate
                        || matches!(
                            criterion.dimension,
                            EvaluationDimension::Deliverable
                                | EvaluationDimension::StructuralIntegrity
                        ),
                    "{scenario:?} gate {} is {:?}",
                    criterion.id,
                    criterion.dimension
                );
            }
        }
    }

    #[test]
    fn max_turns_is_a_turn_limit_in_native_and_composite_flows() {
        let message = "turn ended as Failed: max_turns reached with the post-turn gate unsatisfied: result rejected by validator fp::pipe";
        assert_eq!(
            subject_failure(FailurePhase::Execute, message.into()).status,
            RunStatus::ResourceLimit
        );
        let step = |message: &str| crate::workflow::WorkflowStepFailure {
            phase: WorkflowFailurePhase::Execute,
            message: message.into(),
            technical: true,
        };
        assert_eq!(
            step_failure(&step(message), true).status,
            RunStatus::ResourceLimit
        );
        assert_eq!(
            step_failure(
                &step(
                    "turn ended as Failed: The conversation is too large for the selected model."
                ),
                true
            )
            .status,
            RunStatus::SubjectError
        );
        assert_eq!(
            step_failure(
                &step("turn ended as Failed: The provider is busy right now."),
                true
            )
            .code,
            "provider_transport_failed"
        );
        assert_eq!(
            step_failure(
                &step("workflow token budget exceeded: observed 12, limit 10"),
                true
            )
            .status,
            RunStatus::ResourceLimit
        );
        // Time the subject spent is a resource limit, as a native turn that
        // stops progressing is; a runner step that hangs is not the subject's.
        for (message, harness, status) in [
            (
                "step timed out after 30 seconds",
                true,
                RunStatus::ResourceLimit,
            ),
            (
                "workflow timed out after 600 seconds",
                false,
                RunStatus::ResourceLimit,
            ),
            (
                "step timed out after 30 seconds",
                false,
                RunStatus::InfrastructureError,
            ),
        ] {
            assert_eq!(step_failure(&step(message), harness).status, status);
        }
        assert_eq!(
            subject_failure(
                FailurePhase::Execute,
                "scenario validation_loop made no observable progress for 300s while waiting for the complete session tree s".into()
            )
            .status,
            RunStatus::ResourceLimit
        );
        // A step the flow stopped after another one spent the budget does not
        // decide the cause; the budget does, whatever the first status was.
        let mut report = test_run_report();
        for failure in [
            step(crate::report::EXECUTION_CANCELLED),
            step("workflow token budget exceeded: observed 12, limit 10"),
        ] {
            let failure = step_failure(&failure, true);
            report.push_typed_failure(
                failure.status,
                failure.phase,
                failure.code,
                failure.retry_scope,
                failure.contamination,
                format!("semantic test 'node': {}", failure.message),
            );
        }
        assert_eq!(report.cause, Some(crate::report::RunCause::ResourceLimit));
        assert_eq!(report.technical, crate::report::TechnicalState::Valid);
        assert_eq!(report.status, RunStatus::InfrastructureError);
        zero_unreached_criteria(&mixed_assessment_spec(), &mut report);
        assert_eq!(report.score, Some(0));
    }

    /// A composite step's failed turn keeps its transcript; the failure is
    /// classified once the step is attached, by the error code it recorded.
    #[test]
    fn a_composite_step_failure_is_classified_by_its_recorded_error() {
        let workflow = |summary: &str,
                        data: serde_json::Value|
         -> crate::workflow::WorkflowAttemptReport {
            serde_json::from_value(json!({
                "workflow_id": "flow", "workflow_sha256": "sha256:0", "run_id": "run",
                "attempt_id": "attempt", "attempt_number": 1, "started_at": "",
                "completed_at": "", "duration_ms": 1, "passed": false,
                "technical_failure": true, "aggregate_cost_usd": null,
                "checkpoint": {"id": "c", "kind": "k", "path": "p", "sha256": "s",
                               "size_bytes": 0, "media_type": "m"},
                "steps": [{
                    "node_id": "plan", "step_type": crate::workflow::HARNESS_STEP_ID,
                    "required": true, "dependencies": [],
                    "dependency_policy": "succeeded", "activation": {"policy": "always"},
                    "status": "failed", "started_at": null, "completed_at": null,
                    "duration_ms": 1,
                    "transcript": {"messages": [{"custom": {"custom_type": "error", "data": data}}]},
                    "failures": [{"phase": "execute", "technical": true,
                                  "message": format!("turn ended as Failed: {summary}")}],
                }],
            }))
            .unwrap()
        };
        let spec = mixed_assessment_spec();
        // tool_contract_recovery's refusal in the local history.
        let mut balance = test_run_report();
        populate_composite_report(
            &mut balance,
            workflow(
                "The provider rejected this request.",
                json!({"code": "router/provider_rejected", "class": "llm.permanent",
                       "summary": "The provider rejected this request.",
                       "detail": "{\"error\":{\"message\":\"Insufficient Balance (request_id: 80ee98c2-eb8b-4697-8709-522b82bd642a)\",\"type\":\"unknown_error\",\"param\":null,\"code\":\"invalid_request_error\"}}"}),
            ),
            &spec,
        );
        zero_unreached_criteria(&spec, &mut balance);
        assert_eq!(
            balance.cause,
            Some(crate::report::RunCause::ProviderInfrastructure)
        );
        assert_eq!(
            balance.failures[0].domain,
            crate::report::FailureDomain::E2eInfrastructure
        );
        assert_eq!(balance.score, None);
        // registry_planning's malformed request: counted, with a score.
        let mut request = test_run_report();
        populate_composite_report(
            &mut request,
            workflow(
                "The provider rejected this request.",
                json!({"code": "provider/invalid_request", "class": "llm.permanent",
                       "summary": "The provider rejected this request.",
                       "detail": "remote error (provider/invalid_request): bad ProviderStreamInput: data did not match any variant of untagged enum AgentMessage"}),
            ),
            &spec,
        );
        zero_unreached_criteria(&spec, &mut request);
        assert_eq!(
            request.cause,
            Some(crate::report::RunCause::InvalidProviderRequest)
        );
        assert_eq!(request.technical, crate::report::TechnicalState::Valid);
        assert_eq!(request.score, Some(0));
        // Two failed steps with the same summary: each reads its own
        // transcript, so step b's balance is not step a's malformed request.
        let mut steps = workflow(
            "The provider rejected this request.",
            json!({"code": "provider/invalid_request", "class": "llm.permanent",
                   "summary": "The provider rejected this request.",
                   "detail": "remote error (provider/invalid_request): bad ProviderStreamInput: data did not match any variant of untagged enum AgentMessage"}),
        );
        let mut second = steps.steps[0].clone();
        second.node_id = "review".into();
        second.transcript = Some(
            json!({"messages": [{"custom": {"custom_type": "error", "data": {
            "code": "router/provider_rejected", "class": "llm.permanent",
            "summary": "The provider rejected this request.",
            "detail": "{\"error\":{\"message\":\"Insufficient Balance\",\"type\":\"unknown_error\",\"param\":null,\"code\":\"invalid_request_error\"}}"}}}]}),
        );
        steps.steps.push(second);
        let mut both = test_run_report();
        populate_composite_report(&mut both, steps, &spec);
        let causes = |report: &E2eRunReport| {
            report
                .failures
                .iter()
                .map(|failure| failure.domain)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            causes(&both),
            [
                crate::report::FailureDomain::Subject,
                crate::report::FailureDomain::E2eInfrastructure
            ]
        );
        assert_eq!(
            both.cause,
            Some(crate::report::RunCause::ProviderInfrastructure)
        );
    }

    #[test]
    fn an_adaptive_planner_turn_is_classified_as_a_native_turn() {
        use crate::report::RunCause;
        let spec = mixed_assessment_spec();
        let classified = |rendered: &str| {
            let failure = adaptive_planner_failure(rendered.into());
            let mut report = test_run_report();
            report.push_typed_failure(
                failure.status,
                failure.phase,
                failure.code,
                failure.retry_scope,
                failure.contamination,
                failure.message,
            );
            zero_unreached_criteria(&spec, &mut report);
            (report.cause.unwrap(), report.score)
        };
        for (rendered, cause, score) in [
            (
                "wait for adaptive planner turn: turn ended as Failed: The conversation is too large for the selected model.",
                RunCause::ContextOverflow,
                Some(0),
            ),
            (
                "wait for adaptive planner turn: turn ended as Failed: max_turns reached",
                RunCause::ResourceLimit,
                Some(0),
            ),
            (
                "wait for adaptive planner turn: scenario release_train_recovery made no observable progress for 120s while waiting for the complete session tree adaptive_planner_a",
                RunCause::ResourceLimit,
                Some(0),
            ),
            (
                "adaptive planner response must be bare JSON without code fences",
                RunCause::PlannerFormat,
                Some(0),
            ),
            (
                "wait for adaptive planner turn: scenario release_train_recovery could not sample the session tree adaptive_planner_a for 120s: transport timeout",
                RunCause::E2eInfrastructure,
                None,
            ),
            (
                "wait for adaptive planner turn: E2E execution was cancelled",
                RunCause::OperatorCancelled,
                None,
            ),
            // A planner turn keeps no error entry: the Harness's copy decides.
            (
                "wait for adaptive planner turn: turn ended as Failed: The provider authentication needs attention.",
                RunCause::ProviderInfrastructure,
                None,
            ),
            (
                "wait for adaptive planner turn: turn ended as Failed: No configured provider can serve the selected model.",
                RunCause::TestEnvironmentIncomplete,
                None,
            ),
            (
                "send adaptive planner turn: invocation timed out",
                RunCause::E2eInfrastructure,
                None,
            ),
        ] {
            assert_eq!(classified(rendered), (cause, score), "{rendered}");
        }
    }

    #[test]
    fn native_finalizer_rejects_absent_evaluation() {
        let spec = mixed_assessment_spec();
        let mut report = test_run_report();
        finish_native_assessment(&spec, &mut report);
        assert_eq!(report.status, RunStatus::InfrastructureError);
        assert!(report.failures[0]
            .message
            .contains("without criterion observations"));
    }

    #[test]
    fn native_infrastructure_failure_preserves_prior_criterion_observations() {
        let spec = mixed_assessment_spec();
        let mut report = test_run_report();
        let error = apply_objective_evaluation(
            &spec,
            &mut report,
            ObjectiveEvaluation {
                completion: Some(CompletionState::Undetermined),
                awards: vec![
                    CriterionAward {
                        id: "required".into(),
                        awarded: Some(70),
                        reason: "Delivery verified".into(),
                    },
                    CriterionAward {
                        id: "quality".into(),
                        awarded: None,
                        reason: "Browser failed to launch".into(),
                    },
                ],
                infrastructure_error: Some("Browser executable unavailable".into()),
            },
        )
        .unwrap_err();
        assert_eq!(error.status, RunStatus::InfrastructureError);
        report.push_failure(error.status, error.phase, error.message);
        ensure_assessment_results(&spec, &mut report);
        assert_eq!(
            report.technical,
            crate::report::TechnicalState::TechnicalInvalid
        );
        assert_eq!(
            report.assessment_results[0].score.as_ref().unwrap().awarded,
            70
        );
        assert_eq!(
            report.assessment_results[1].outcome,
            AssessmentOutcome::NotEvaluated
        );
        // The observed criterion keeps its points; the technical axis says the
        // run cannot be trusted, and aggregates leave it out of the mean.
        assert_eq!(report.score, Some(70));
        assert_eq!(
            report.technical,
            crate::report::TechnicalState::TechnicalInvalid
        );
    }

    #[test]
    fn e2e_policy_denies_the_control_plane_without_scenario_overrides() {
        let policy = e2e_function_policy(&spec(), None);
        assert_eq!(policy.allow, ["*"]);
        assert_eq!(policy.deny, ["auth::*", "e2e::*", "provider::*::auth::*"]);
        assert_eq!(policy.expose, Default::default());
    }

    #[test]
    fn e2e_policy_applies_scenario_denies() {
        let mut scenario = spec();
        scenario.denied_functions = &["state::*"];
        let policy = e2e_function_policy(&scenario, None);

        assert_eq!(policy.allow, ["*"]);
        assert_eq!(
            policy.deny,
            ["auth::*", "e2e::*", "provider::*::auth::*", "state::*"]
        );
    }

    #[test]
    fn fixed_and_rotating_seeds_materialize_distinct_deduplicated_cases() {
        assert_eq!(
            case_seeds(ScenarioId::MechanicalReaction, Some(7), &[7, 8, 9, 8]),
            vec![7, 8, 9]
        );
        assert_eq!(
            case_seeds(ScenarioId::MechanicalReaction, None, &[]),
            vec![ScenarioId::MechanicalReaction.canonical_seed()]
        );
    }

    #[test]
    fn consolidated_scenarios_ignore_fixed_and_rotating_seed_matrices() {
        assert_eq!(
            case_seeds(ScenarioId::ChessPlayLadder, Some(7), &[8, 9]),
            vec![ScenarioId::ChessPlayLadder.canonical_seed()]
        );
    }

    #[test]
    fn objective_awards_must_be_complete_and_bounded() {
        let spec = spec();
        assert!(validate_objective_evaluation(
            &spec,
            &ObjectiveEvaluation {
                completion: Some(crate::report::CompletionState::Completed),
                infrastructure_error: None,
                awards: vec![CriterionAward {
                    id: "objective".into(),
                    awarded: Some(100),
                    reason: "ok".into(),
                }],
            }
        )
        .is_ok());
        assert!(validate_objective_evaluation(
            &spec,
            &ObjectiveEvaluation {
                completion: Some(crate::report::CompletionState::Completed),
                infrastructure_error: None,
                awards: Vec::new(),
            }
        )
        .is_err());
        let error = validate_objective_evaluation(
            &spec,
            &ObjectiveEvaluation {
                completion: Some(crate::report::CompletionState::Completed),
                infrastructure_error: None,
                awards: vec![CriterionAward {
                    id: "objective".into(),
                    awarded: Some(101),
                    reason: "too high".into(),
                }],
            },
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "scenario 'case': evaluation contract violation: criterion 'objective' awarded 101; expected awarded in 0..=100; action: reduce the award or change the configured weight"
        );
    }

    #[test]
    fn criterion_reports_reuse_the_declared_description() {
        let reports = criterion_reports(
            &spec(),
            vec![CriterionAward {
                id: "objective".into(),
                awarded: Some(100),
                reason: "measured evidence".into(),
            }],
        );

        assert_eq!(reports[0].description.as_deref(), Some("objective"));
        assert_eq!(reports[0].reason, "measured evidence");
        assert!(!reports[0].gate);
    }

    #[test]
    fn criterion_reports_say_which_criteria_are_gates() {
        let mut spec = spec();
        spec.criteria[0] = spec.criteria[0].clone().with_gate(true);
        let reports = criterion_reports(&spec, Vec::new());
        assert!(reports[0].gate);
        // An unevaluated gate is still named as one: that is the case a reader needs explained.
        assert_eq!(reports[0].awarded, None);
    }

    #[test]
    fn objective_contract_errors_identify_the_invalid_ids_and_values() {
        let spec = spec();
        let unknown = validate_objective_evaluation(
            &spec,
            &ObjectiveEvaluation {
                completion: Some(crate::report::CompletionState::Completed),
                infrastructure_error: None,
                awards: vec![CriterionAward {
                    id: "unknown".into(),
                    awarded: Some(1),
                    reason: "observed".into(),
                }],
            },
        )
        .unwrap_err();
        assert_eq!(
            unknown.to_string(),
            "scenario 'case': evaluation contract violation: unknown criterion 'unknown'; expected one of ['objective']; action: return exactly one award for each configured criterion"
        );

        let duplicate = validate_objective_evaluation(
            &spec,
            &ObjectiveEvaluation {
                completion: Some(crate::report::CompletionState::Completed),
                infrastructure_error: None,
                awards: vec![
                    CriterionAward {
                        id: "objective".into(),
                        awarded: Some(1),
                        reason: "first".into(),
                    },
                    CriterionAward {
                        id: "objective".into(),
                        awarded: Some(1),
                        reason: "second".into(),
                    },
                ],
            },
        )
        .unwrap_err();
        assert_eq!(
            duplicate.to_string(),
            "scenario 'case': evaluation contract violation: criterion 'objective' was returned more than once; expected exactly one award per configured criterion"
        );
    }

    #[test]
    fn token_budget_failures_are_classified_as_resource_limits() {
        let failure = subject_failure(
            FailurePhase::Execute,
            "generation requires more tokens than remain in the token budget".into(),
        );
        assert_eq!(failure.status, RunStatus::ResourceLimit);
        let collection = collection_failure(
            FailurePhase::Collect,
            "scenario exceeded 600s while waiting for the complete session tree".into(),
        );
        assert_eq!(collection.status, RunStatus::ResourceLimit);
    }

    #[test]
    fn provider_transport_failures_are_infrastructure_not_subject() {
        for reason in PROVIDER_TRANSPORT_FAILURES {
            let failure = subject_failure(
                FailurePhase::Execute,
                format!("turn ended as Failed: {reason}"),
            );
            assert_eq!(failure.status, RunStatus::InfrastructureError, "{reason}");
            assert_eq!(failure.code, "provider_transport_failed");
            assert_eq!(failure.retry_scope, crate::report::RetryScope::None);
            assert!(failure.message.contains(reason));
        }

        for (message, status) in [
            // The agent's own failures stay with the subject.
            (
                "turn ended as Failed: pre_generate hook denied: tool budget",
                RunStatus::SubjectError,
            ),
            (
                "turn ended as Failed: The provider rejected this request.",
                RunStatus::SubjectError,
            ),
            (
                "turn ended as Failed: The provider authentication needs attention.",
                RunStatus::SubjectError,
            ),
            // Ambiguous: transport words without the harness's provider copy.
            (
                "turn ended as Failed: curl: (7) Failed to connect: Connection refused (HTTP 503)",
                RunStatus::SubjectError,
            ),
            (
                "turn ended as Failed: The provider is busy right now. Rate limit 429",
                RunStatus::SubjectError,
            ),
            (
                "turn ended as Cancelled: The provider is busy right now.",
                RunStatus::SubjectError,
            ),
        ] {
            let failure = subject_failure(FailurePhase::Execute, message.into());
            assert_eq!(failure.status, status, "{message}");
            assert_eq!(failure.code, "subject_execution_failed", "{message}");
        }
    }

    #[test]
    fn runner_owned_scenario_setup_failures_are_infrastructure_errors() {
        let failure = scenario_setup_failure("fixture digest mismatch".into());
        assert_eq!(failure.status, RunStatus::InfrastructureError);
        assert_eq!(failure.phase, FailurePhase::Setup);
        assert_eq!(
            failure.message,
            "scenario setup failed: fixture digest mismatch"
        );
    }

    #[test]
    fn a_teacher_off_its_script_reruns_the_slot() {
        use crate::scenarios::memory::runtime::TEACHER_OFF_SCRIPT;
        let teacher = scenario_setup_failure(format!(
            "{TEACHER_OFF_SCRIPT} \"noted. I will not keep health details.\""
        ));
        assert_eq!(teacher.status, RunStatus::InfrastructureError);
        assert_eq!(teacher.phase, FailurePhase::Setup);
        assert_eq!(teacher.code, "teacher_off_script");
        assert_eq!(teacher.retry_scope, crate::report::RetryScope::SameSlot);
        let mut report = test_run_report();
        report.push_typed_failure(
            teacher.status,
            teacher.phase,
            teacher.code,
            teacher.retry_scope,
            teacher.contamination,
            teacher.message,
        );
        assert!(is_retryable_technical_failure(&report));
        // Every other setup failure, other preconditions included, is final.
        for other in [
            "fixture digest mismatch",
            "case precondition no longer holds: memory::preview injects fp-a first, not \"x\"",
        ] {
            let failure = scenario_setup_failure(other.into());
            assert_eq!(failure.code, "infrastructure_failed", "{other}");
            assert_eq!(
                failure.retry_scope,
                crate::report::RetryScope::None,
                "{other}"
            );
        }
    }

    #[test]
    fn only_explicitly_typed_transient_failures_are_retried() {
        let mut transient = test_run_report();
        transient.push_typed_failure(
            RunStatus::SubjectError,
            FailurePhase::Execute,
            "subject_transport_transient",
            crate::report::RetryScope::SameSlot,
            crate::report::ContaminationScope::None,
            "zai stream ended without a terminal frame",
        );
        assert!(is_retryable_technical_failure(&transient));

        let mut untyped = test_run_report();
        untyped.push_failure(
            RunStatus::SubjectError,
            FailurePhase::Execute,
            "zai stream ended without a terminal frame",
        );
        assert!(!is_retryable_technical_failure(&untyped));

        let mut deterministic = test_run_report();
        deterministic.push_failure(
            RunStatus::InfrastructureError,
            FailurePhase::Evaluate,
            "evaluator returned an invalid criterion set",
        );
        assert!(!is_retryable_technical_failure(&deterministic));

        let mut cleanup = test_run_report();
        cleanup.push_failure(
            RunStatus::InfrastructureError,
            FailurePhase::Cleanup,
            "connection reset during cleanup",
        );
        assert!(!is_retryable_technical_failure(&cleanup));

        let mut budget = test_run_report();
        budget.push_failure(
            RunStatus::ResourceLimit,
            FailurePhase::Execute,
            "scenario exceeded its deadline",
        );
        assert!(!is_retryable_technical_failure(&budget));
    }

    fn test_run_report() -> E2eRunReport {
        E2eRunReport::new(
            "run".into(),
            "attempt".into(),
            1,
            "session".into(),
            "prompt".into(),
        )
    }
}
