use crate::context::function_ids;
use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use iii_sdk::errors::Error;
use iii_sdk::protocol::{CallAction, CallRequest};
use iii_sdk::{IIIClient, RegisterFunction};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::controller::Controller;
use super::presenter::{repository_url, validate_execution_id, MAX_EXECUTIONS};
use super::read_model::{
    EvaluatedVersionsRequest, EvaluatedVersionsResponse, TestHistoryRequest, TestHistoryResponse,
    TestVersionGetRequest, TestVersionResult, TestsListRequest, TestsListResponse,
};
use super::trends::TrendsRequest;
use crate::catalog::CatalogModel;
use crate::context::E2eContext;
use crate::plans::credentials::CredentialView;
use crate::plans::stack_sources::{
    self, IiiReleasesRequest, StackTemplatesRequest, WorkerResolveRequest,
};
use crate::plans::stacks::{
    self, StackCreateRequest, StackPreviewRequest, StackUpdateRequest, StackView,
};
use crate::plans::store::{
    ExecutionParameters, GithubRunContractsRequest, GithubRunImportRequest, GithubRunsListRequest,
    SuiteView, VersionCompareRequest,
};
use crate::plans::{SuiteCreateRequest, SuiteUpdateRequest};

pub(super) const EXECUTIONS_LIST: &str = "e2e::dashboard::executions-list";
pub(super) const EXECUTION_GET: &str = "e2e::dashboard::execution-get";
pub(super) const EXECUTION_VERDICT: &str = "e2e::dashboard::execution-verdict";
pub(super) const EXECUTION_DELETE: &str = "e2e::dashboard::execution-delete";
pub(super) const EXECUTION_RENAME: &str = "e2e::dashboard::execution-rename";
pub(super) const EXECUTION_START: &str = "e2e::dashboard::execution-start";
pub(super) const EXECUTION_SLOT_RERUN: &str = "e2e::dashboard::execution-slot-rerun";
pub(super) const EXECUTION_CANCEL: &str = "e2e::dashboard::execution-cancel";
pub(super) const EVIDENCE_READ: &str = "e2e::dashboard::evidence-read";
pub(super) const GITHUB_RUNS_LIST: &str = "e2e::dashboard::github-runs-list";
pub(super) const GITHUB_RUN_CONTRACTS: &str = "e2e::dashboard::github-run-contracts";
pub(super) const GITHUB_RUN_IMPORT: &str = "e2e::dashboard::github-run-import";
pub(super) const GITHUB_STATUS_GET: &str = "e2e::dashboard::github-status-get";
pub(super) const CI_SYNC_STATUS_GET: &str = "e2e::dashboard::ci-sync-status-get";
pub(super) const CI_SYNC_SET: &str = "e2e::dashboard::ci-sync-set";
pub(super) const CI_SYNC_CHECK: &str = "e2e::dashboard::ci-sync-check";
pub(super) const ATTEMPT_GET: &str = "e2e::dashboard::attempt-get";
pub(super) const EVALUATED_VERSIONS_LIST: &str = "e2e::dashboard::evaluated-versions-list";
pub(super) const TESTS_LIST: &str = "e2e::dashboard::tests-list";
pub(super) const TEST_VERSION_GET: &str = "e2e::dashboard::test-version-get";
pub(super) const TEST_HISTORY_GET: &str = "e2e::dashboard::test-history-get";
pub(super) const TRENDS_GET: &str = "e2e::dashboard::trends-get";
pub(super) const RELEASE_OVERVIEW_GET: &str = "e2e::dashboard::release-overview-get";
pub(super) const INTELLIGENCE_GET: &str = "e2e::dashboard::intelligence-get";
pub(super) const VERSION_COMPARE: &str = "e2e::dashboard::version-compare";
pub(super) const CATALOG_GET: &str = "e2e::dashboard::catalog-get";
pub(super) const SUITES_LIST: &str = "e2e::dashboard::suites-list";
pub(super) const SUITE_CREATE: &str = "e2e::dashboard::suite-create";
pub(super) const SUITE_UPDATE: &str = "e2e::dashboard::suite-update";
pub(super) const SUITE_DELETE: &str = "e2e::dashboard::suite-delete";
pub(super) const STACKS_LIST: &str = "e2e::dashboard::stacks-list";
pub(super) const STACK_CREATE: &str = "e2e::dashboard::stack-create";
pub(super) const STACK_UPDATE: &str = "e2e::dashboard::stack-update";
pub(super) const STACK_DELETE: &str = "e2e::dashboard::stack-delete";
pub(super) const STACK_PREVIEW: &str = "e2e::dashboard::stack-preview";
pub(super) const STACK_TEMPLATES_LIST: &str = "e2e::dashboard::stack-templates-list";
pub(super) const WORKER_RESOLVE: &str = "e2e::dashboard::worker-resolve";
pub(super) const III_RELEASES_LIST: &str = "e2e::dashboard::iii-releases-list";
pub(super) const CREDENTIALS_LIST: &str = "e2e::dashboard::credentials-list";
pub(super) const CREDENTIAL_SET: &str = "e2e::dashboard::credential-set";
pub(super) const CREDENTIAL_DELETE: &str = "e2e::dashboard::credential-delete";
pub(super) const RUN_CANCEL: &str = "e2e::dashboard::run-cancel";
pub(super) const CHANGED_TRIGGER: &str = "e2e::dashboard::changed";

const CONTRACT_NAME: &str = "harness-e2e-dashboard";
const DEFAULT_PAGE_SIZE: u16 = 25;

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub(super) struct ExecutionListRequest {
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<u16>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub event: Option<String>,
    #[serde(default)]
    pub ids: Vec<String>,
    #[serde(default)]
    pub ids_csv: Option<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub(super) struct Retention {
    summaries: usize,
    details: usize,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub(super) struct ExecutionListResponse {
    pub mode: String,
    pub last_update: String,
    pub repo_url: String,
    pub retention: Retention,
    pub executions: Vec<Value>,
    pub total: usize,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub(super) struct ExecutionGetRequest {
    pub execution_id: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub(super) struct ExecutionVerdictRequest {
    /// A, the reference.
    pub a: String,
    /// B, compared with it.
    pub b: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub(super) struct ExecutionRenameRequest {
    pub execution_id: String,
    /// Empty restores the default name.
    pub label: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub(super) struct ExecutionStartRequest {
    /// What to run; a previous execution's parameters run it again.
    pub parameters: ExecutionParameters,
    /// Empty or absent uses the default name.
    #[serde(default)]
    pub label: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub(super) struct ExecutionSlotRerunRequest {
    pub execution_id: String,
    /// The scenario to run again; a sequential group runs again whole.
    pub scenario_id: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub(super) struct EvidenceReadRequest {
    /// The native execution whose report declares the file.
    pub execution_id: String,
    /// A path the report declares for one of its runs (evidence or a deliverable).
    pub path: String,
    /// A declared screenshot's JSON Pointer inside that deliverable; only the image is returned.
    #[serde(default)]
    pub pointer: Option<String>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub(super) struct AttemptGetRequest {
    pub execution_id: String,
    pub run_id: String,
    pub attempt_id: String,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub(super) struct ExecutionBundle {
    pub manifest: ExecutionListResponse,
    pub detail: Value,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub(super) struct CatalogRequest {
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
struct DashboardEmptyRequest {
    #[serde(rename = "_caller_worker_id", default)]
    #[schemars(skip)]
    _caller_worker_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
struct CiSyncSetRequest {
    enabled: bool,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
struct SuiteDeleteRequest {
    suite_id: String,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
struct SuitesListResponse {
    /// The master plan's suites, then this Console's.
    suites: Vec<SuiteView>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
struct StackDeleteRequest {
    stack_id: String,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
struct StacksListResponse {
    /// The repository's stacks, then this Console's.
    stacks: Vec<StackView>,
}

/// A credential to set. No `Debug`: its value is never printed.
#[derive(Clone, Deserialize, JsonSchema)]
struct CredentialSetRequest {
    /// An environment variable's name (OPENAI_API_KEY).
    name: String,
    /// The value, under a key the iii SDKs redact from the invocation
    /// payloads they record in traces (`iii.invocation.input`): `value`
    /// would be kept there as sent.
    secret: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
struct CredentialDeleteRequest {
    name: String,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
struct CredentialsListResponse {
    /// By name, whether each is set and where from; never a value.
    credentials: Vec<CredentialView>,
}

type PlanControlResponse = BTreeMap<String, Value>;

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct AttemptResponse {
    status: crate::report::RunStatus,
    completion: crate::report::CompletionState,
    technical: crate::report::TechnicalState,
    #[serde(skip_serializing_if = "Option::is_none")]
    criteria: Option<Vec<crate::report::CriterionReport>>,
    dimensions: Vec<crate::report::DimensionReport>,
    failures: Vec<crate::report::FailureRecord>,
    efficiency: Option<crate::report::EfficiencyReport>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub(super) struct CatalogResponse {
    url: String,
    models: Vec<CatalogModel>,
    scenarios: Vec<String>,
    /// Scenarios that run only together, in this order: picking one runs all.
    scenario_groups: Vec<Vec<String>>,
    /// Groups a Docker execution runs at once, across executions.
    docker_parallel_groups: usize,
}

/// Whether `gh` can dispatch executions to GitHub from this worker.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub(super) struct GithubStatusResponse {
    ready: bool,
    repository: String,
    account: Option<String>,
    /// How to fix it when not ready.
    message: Option<String>,
}

/// What `e2e::dashboard::changed` carries: an execution and what happened to it.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub(super) struct DashboardChange {
    /// `started`, `progress`, `cancelling`, `finished`, `renamed` or `deleted`.
    kind: String,
    execution_id: String,
    /// When it happened (RFC 3339).
    at: String,
}

/// `e2e::dashboard::changed`: a private function whose handler returns the
/// change it is called with, so its observers receive every one.
pub(super) struct DashboardEvents {
    iii: IIIClient,
}

impl DashboardEvents {
    pub(super) fn register(iii: &IIIClient) -> Arc<Self> {
        iii.register_function(
            CHANGED_TRIGGER,
            RegisterFunction::new(|change: DashboardChange| Ok::<DashboardChange, Error>(change))
                .description(
                    "A local E2E execution started, produced progress, or reached a terminal state.",
                )
                .private(),
        );
        Arc::new(Self { iii: iii.clone() })
    }

    pub(super) async fn emit(&self, kind: &str, execution_id: &str) {
        let payload = json!(DashboardChange {
            kind: kind.to_owned(),
            execution_id: execution_id.to_owned(),
            at: chrono::Utc::now().to_rfc3339(),
        });
        if let Err(error) = self
            .iii
            .call(CallRequest {
                function_id: CHANGED_TRIGGER.to_string(),
                payload,
                action: Some(CallAction::Void),
                timeout_ms: None,
            })
            .await
        {
            tracing::debug!(%error, "emit dashboard change signal");
        }
    }
}

pub(super) fn register_functions(iii: &IIIClient, controller: Arc<Controller>) {
    register(
        iii,
        EXECUTIONS_LIST,
        "List compact retained execution summaries with server-side filters and cursor pagination.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |request: ExecutionListRequest| {
                let controller = controller.clone();
                async move {
                    execution_list(&controller, request)
                        .await
                        .map_err(handler_error)
                }
            })
        },
    );
    register(
        iii,
        EXECUTION_GET,
        "Read one retained execution summary and its diagnostic report.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |request: ExecutionGetRequest| {
                let controller = controller.clone();
                async move {
                    execution_bundle(&controller, request)
                        .await
                        .map_err(handler_error)
                }
            })
        },
    );
    register(
        iii,
        EXECUTION_VERDICT,
        "Compare two executions over their counted runs, test by test under one definition: B better than A, no different, worse, or cannot tell yet, with the reasons, the repetitions missing and each criterion's health per side. The verdict `harness-e2e compare` gives.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |request: ExecutionVerdictRequest| {
                let controller = controller.clone();
                async move {
                    execution_verdict(&controller, request)
                        .await
                        .map_err(handler_error)
                }
            })
        },
    );
    register(
        iii,
        EXECUTION_DELETE,
        "Delete one finished native run, or one finished execution together with its native runs.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |request: ExecutionGetRequest| {
                let controller = controller.clone();
                async move {
                    controller
                        .delete_execution(&request.execution_id)
                        .await
                        .map(|()| PlanControlResponse::new())
                        .map_err(handler_error)
                }
            })
        },
    );
    register(
        iii,
        EXECUTION_RENAME,
        "Name one execution; an empty label restores its default name.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |request: ExecutionRenameRequest| {
                let controller = controller.clone();
                async move {
                    let execution = controller
                        .rename_execution(&request.execution_id, &request.label)
                        .await
                        .map_err(handler_error)?;
                    serde_json::from_value::<PlanControlResponse>(execution).map_err(handler_error)
                }
            })
        },
    );
    register(
        iii,
        EXECUTION_START,
        "Start an execution from its parameters on this harness, in Docker on a stack, or on GitHub (dispatching the exact-stack workflow, followed and imported when the run ends); answers with its id and runs in the background.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |request: ExecutionStartRequest| {
                let controller = controller.clone();
                async move {
                    let started = controller
                        .start_execution(request.parameters, &request.label)
                        .await
                        .map_err(handler_error)?;
                    serde_json::from_value::<PlanControlResponse>(started).map_err(handler_error)
                }
            })
        },
    );
    register(
        iii,
        EXECUTION_SLOT_RERUN,
        "Run one scenario of a finished execution again where it ran: on this harness, in Docker as the next attempt, or on GitHub by re-running its group's job (followed and imported again when the run ends); the last attempt counts. Answers with its id and runs in the background.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |request: ExecutionSlotRerunRequest| {
                let controller = controller.clone();
                async move {
                    let started = controller
                        .rerun_scenario(&request.execution_id, &request.scenario_id)
                        .await
                        .map_err(handler_error)?;
                    serde_json::from_value::<PlanControlResponse>(started).map_err(handler_error)
                }
            })
        },
    );
    register(
        iii,
        EXECUTION_CANCEL,
        "Stop an execution where it runs: no next scenario is admitted and the running one is cancelled; in Docker the running groups stop; on GitHub `gh run cancel`, and what finished is imported when the run ends.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |request: ExecutionGetRequest| {
                let controller = controller.clone();
                async move {
                    let execution = controller
                        .cancel_execution(&request.execution_id)
                        .await
                        .map_err(handler_error)?;
                    serde_json::from_value::<PlanControlResponse>(execution).map_err(handler_error)
                }
            })
        },
    );
    register(
        iii,
        EVIDENCE_READ,
        "Read one evidence file or deliverable screenshot a retained run's report declares, as base64 (10 MB at most).",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |request: EvidenceReadRequest| {
                let controller = controller.clone();
                async move { controller.read_evidence(request).await.map_err(handler_error) }
            })
        },
    );
    register(
        iii,
        GITHUB_RUNS_LIST,
        "List completed exact-stack workflow runs on GitHub with their local import; suites and subjects already read come along.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |request: GithubRunsListRequest| {
                let controller = controller.clone();
                async move {
                    let runs = controller.github_runs(request).await.map_err(handler_error)?;
                    serde_json::from_value::<PlanControlResponse>(runs).map_err(handler_error)
                }
            })
        },
    );
    register(
        iii,
        GITHUB_STATUS_GET,
        "Tell whether the GitHub CLI on this worker's machine is installed and signed in, so executions can be dispatched to the repository's exact-stack workflow; never fails for a missing or signed-out gh.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |_request: DashboardEmptyRequest| {
                let controller = controller.clone();
                async move {
                    serde_json::from_value::<GithubStatusResponse>(controller.github_status().await)
                        .map_err(handler_error)
                }
            })
        },
    );
    register(
        iii,
        GITHUB_RUN_CONTRACTS,
        "Read the suite, subject, profile and runner of listed GitHub runs from their contract artifacts.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |request: GithubRunContractsRequest| {
                let controller = controller.clone();
                async move {
                    let runs = controller
                        .github_run_contracts(request)
                        .await
                        .map_err(handler_error)?;
                    serde_json::from_value::<PlanControlResponse>(runs).map_err(handler_error)
                }
            })
        },
    );
    register(
        iii,
        GITHUB_RUN_IMPORT,
        "Import one exact-stack workflow run from GitHub as an execution; answers at once and imports in the background.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |request: GithubRunImportRequest| {
                let controller = controller.clone();
                async move {
                    let accepted = controller
                        .github_run_import(request)
                        .await
                        .map_err(handler_error)?;
                    serde_json::from_value::<PlanControlResponse>(accepted).map_err(handler_error)
                }
            })
        },
    );
    register(
        iii,
        CI_SYNC_STATUS_GET,
        "Read CI sync: whether it is on, its phase, whether gh is signed in, the last and next check, imported, failed and remaining runs, and a rate-limit pause.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |_request: DashboardEmptyRequest| {
                let controller = controller.clone();
                async move { Ok::<_, Error>(controller.ci_sync_status()) }
            })
        },
    );
    register(
        iii,
        CI_SYNC_SET,
        "Turn CI sync on or off for this worker: on, it imports the exact-stack workflow's runs in the background, the latest releases first, then keeps up every 10 minutes. Answers its status.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |request: CiSyncSetRequest| {
                let controller = controller.clone();
                async move {
                    controller
                        .ci_sync_set(request.enabled)
                        .map_err(handler_error)
                }
            })
        },
    );
    register(
        iii,
        CI_SYNC_CHECK,
        "Check GitHub for new runs now when CI sync is on. Answers its status.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |_request: DashboardEmptyRequest| {
                let controller = controller.clone();
                async move { Ok::<_, Error>(controller.ci_sync_check()) }
            })
        },
    );
    register(
        iii,
        ATTEMPT_GET,
        "Read the persisted projection for one logical-run attempt.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |request: AttemptGetRequest| {
                let controller = controller.clone();
                async move {
                    attempt_get(&controller, request)
                        .await
                        .map_err(handler_error)
                }
            })
        },
    );
    register(
        iii,
        EVALUATED_VERSIONS_LIST,
        "List immutable evaluated-system versions and their exact evaluation cohorts.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |request: EvaluatedVersionsRequest| {
                let controller = controller.clone();
                async move {
                    evaluated_versions(&controller, request)
                        .await
                        .map_err(handler_error)
                }
            })
        },
    );
    register(
        iii,
        TESTS_LIST,
        "List the versioned test catalog with compact A/B results and stable pagination.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |request: TestsListRequest| {
                let controller = controller.clone();
                async move {
                    tests_list(&controller, request)
                        .await
                        .map_err(handler_error)
                }
            })
        },
    );
    register(
        iii,
        TEST_VERSION_GET,
        "Read one test version across two immutable evaluated-system versions.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |request: TestVersionGetRequest| {
                let controller = controller.clone();
                async move {
                    test_version_get(&controller, request)
                        .await
                        .map_err(handler_error)
                }
            })
        },
    );
    register(
        iii,
        TEST_HISTORY_GET,
        "Read local metric history for one test version, with provider-grouped execution models, without comparison actions.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |request: TestHistoryRequest| {
                let controller = controller.clone();
                async move {
                    test_history(&controller, request)
                        .await
                        .map_err(handler_error)
                }
            })
        },
    );
    register(
        iii,
        TRENDS_GET,
        "Read how one suite moves over time on one provider, model and profile (or `any` model or profile, on one line): every series, the stacks of the selected one, and a point per execution measured over its technically valid runs.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |request: TrendsRequest| {
                let controller = controller.clone();
                async move {
                    controller
                        .trends(request)
                        .await
                        .map_err(handler_error)
                }
            })
        },
    );
    register(
        iii,
        RELEASE_OVERVIEW_GET,
        "Read how each Harness release did in Release Control, newest last: per combination (suite, provider, model, profile, stack), the first completed execution of each release compared with the release before it over the tests both counted under one definition, with coverage, what else changed and, on the latest pair (the verdict), the calibrated verdict; local and Docker runs beside their release, and how many CI runs fall outside Release Control.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |_request: DashboardEmptyRequest| {
                let controller = controller.clone();
                async move {
                    let overview = controller.release_overview().await.map_err(handler_error)?;
                    Ok((*overview).clone())
                }
            })
        },
    );
    register(
        iii,
        INTELLIGENCE_GET,
        "Read what the analyses say about the executions held: the latest Harness release against the previous one, combination by combination, as a release recommendation (user impact, P0 guarantees, P1 capabilities, evidence with the first divergence); and, over the newest execution of each series of the last 7 days, experience, trust and efficiency by subject and test, failed runs by owner and lost criterion, problems found in sessions and the day-by-day trajectories of projects kept over days.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |_request: DashboardEmptyRequest| {
                let controller = controller.clone();
                async move {
                    let view = controller.intelligence().await.map_err(handler_error)?;
                    Ok((*view).clone())
                }
            })
        },
    );
    register(
        iii,
        VERSION_COMPARE,
        "Link to what changed between two builds of iii, the runner or a worker (release tags or commits) on GitHub, with how many commits apart they are when gh can tell.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |request: VersionCompareRequest| {
                let controller = controller.clone();
                async move {
                    controller
                        .plan_store
                        .version_compare(&request)
                        .await
                        .map_err(handler_error)
                }
            })
        },
    );
    register(
        iii,
        SUITES_LIST,
        "List the suites an execution can run: the master plan's (read-only) and this Console's.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |_request: DashboardEmptyRequest| {
                let controller = controller.clone();
                async move {
                    Ok(SuitesListResponse {
                        suites: controller.suites().await.map_err(handler_error)?,
                    })
                }
            })
        },
    );
    register(
        iii,
        SUITE_CREATE,
        "Create a suite of this Console as a copy of another suite, or holding the tests given.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |request: SuiteCreateRequest| {
                let controller = controller.clone();
                async move {
                    controller
                        .create_suite(request)
                        .await
                        .map_err(handler_error)
                }
            })
        },
    );
    register(
        iii,
        SUITE_UPDATE,
        "Change the name, scenarios, runs or technical retries of a suite of this Console.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |request: SuiteUpdateRequest| {
                let controller = controller.clone();
                async move {
                    controller
                        .update_suite(request)
                        .await
                        .map_err(handler_error)
                }
            })
        },
    );
    register(iii, SUITE_DELETE, "Delete a suite of this Console.", {
        let controller = controller.clone();
        RegisterFunction::new_async(move |request: SuiteDeleteRequest| {
            let controller = controller.clone();
            async move {
                controller
                    .delete_suite(&request.suite_id)
                    .await
                    .map(|()| PlanControlResponse::new())
                    .map_err(handler_error)
            }
        })
    });
    register(
        iii,
        STACKS_LIST,
        "List the stacks an execution can run on: the repository's (read-only) and this Console's, each with its YAML, what it declares and its warnings.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |_request: DashboardEmptyRequest| {
                let controller = controller.clone();
                async move {
                    Ok(StacksListResponse {
                        stacks: controller.stacks().await.map_err(handler_error)?,
                    })
                }
            })
        },
    );
    register(
        iii,
        STACK_CREATE,
        "Create a stack of this Console as a copy of another stack, or from its YAML, refused only as stack-update refuses it.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |request: StackCreateRequest| {
                let controller = controller.clone();
                async move {
                    controller
                        .create_stack(request)
                        .await
                        .map_err(handler_error)
                }
            })
        },
    );
    register(
        iii,
        STACK_UPDATE,
        "Change the name or the YAML of a stack of this Console; refused only when the YAML does not parse or declares no containers.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |request: StackUpdateRequest| {
                let controller = controller.clone();
                async move {
                    controller
                        .update_stack(request)
                        .await
                        .map_err(handler_error)
                }
            })
        },
    );
    register(iii, STACK_DELETE, "Delete a stack of this Console.", {
        let controller = controller.clone();
        RegisterFunction::new_async(move |request: StackDeleteRequest| {
            let controller = controller.clone();
            async move {
                controller
                    .delete_stack(&request.stack_id)
                    .await
                    .map(|()| PlanControlResponse::new())
                    .map_err(handler_error)
            }
        })
    });
    register(
        iii,
        STACK_PREVIEW,
        "Read a stack's YAML as stack-create and stack-update would, without saving it: what it declares (the template's revision apart) and its warnings, or why it would be refused.",
        RegisterFunction::new_async(move |request: StackPreviewRequest| async move {
            Ok::<_, Error>(stacks::preview(&request.yaml))
        }),
    );
    register(
        iii,
        STACK_TEMPLATES_LIST,
        "List the iii-hq/templates projects a stack can start from at a revision (a commit, tag or branch; main when none), each with the workers its worker-compose.yaml declares and the oldest iii it runs on; kept ten minutes.",
        RegisterFunction::new_async(move |request: StackTemplatesRequest| async move {
            stack_sources::templates(request.revision.as_deref())
                .await
                .map_err(handler_error)
        }),
    );
    register(
        iii,
        III_RELEASES_LIST,
        "List the newest iii CLI releases (iii-hq/iii tags iii/v*, alphas left out), each with its date and whether it publishes the CLI, and the newest release candidate `iii: latest` installs; with a version, whether that release exists. Kept ten minutes.",
        RegisterFunction::new_async(move |request: IiiReleasesRequest| async move {
            stack_sources::iii_releases(request.version.as_deref())
                .await
                .map_err(handler_error)
        }),
    );
    register(
        iii,
        WORKER_RESOLVE,
        "What the iii registry resolves a worker to: its newest release and the workers it brings, or the registry's error; kept ten minutes.",
        RegisterFunction::new_async(move |request: WorkerResolveRequest| async move {
            stack_sources::resolve(&request.worker)
                .await
                .map_err(handler_error)
        }),
    );
    register(
        iii,
        CREDENTIALS_LIST,
        "List the provider credentials Docker executions receive: each by name, whether it is set and where from, never its value.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |_request: DashboardEmptyRequest| {
                let controller = controller.clone();
                async move { credentials_list(&controller).map_err(handler_error) }
            })
        },
    );
    register(
        iii,
        CREDENTIAL_SET,
        "Set a provider credential (an environment variable's name and its value) for Docker executions; answers with the list, never a value.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |request: CredentialSetRequest| {
                let controller = controller.clone();
                async move {
                    controller
                        .plan_store
                        .credentials()
                        .set(&request.name, &request.secret)
                        .and_then(|()| credentials_list(&controller))
                        .map_err(handler_error)
                }
            })
        },
    );
    register(
        iii,
        CREDENTIAL_DELETE,
        "Delete a provider credential this Console set; answers with the list.",
        {
            let controller = controller.clone();
            RegisterFunction::new_async(move |request: CredentialDeleteRequest| {
                let controller = controller.clone();
                async move {
                    controller
                        .plan_store
                        .credentials()
                        .delete(&request.name)
                        .and_then(|()| credentials_list(&controller))
                        .map_err(handler_error)
                }
            })
        },
    );
    register(
        iii,
        CATALOG_GET,
        "Read models and scenarios when the execution dialog opens.",
        {
            let controller = controller.clone();
            let iii = iii.clone();
            RegisterFunction::new_async(move |request: CatalogRequest| {
                let controller = controller.clone();
                let iii = iii.clone();
                async move {
                    catalog(&controller, request, Some(&iii))
                        .await
                        .map_err(handler_error)
                }
            })
        },
    );
    register(iii, RUN_CANCEL, "Cancel the active local E2E execution.", {
        let controller = controller.clone();
        RegisterFunction::new_async(move |_request: DashboardEmptyRequest| {
            let controller = controller.clone();
            async move {
                controller.cancel().await.map_err(handler_error)?;
                controller.snapshot(None).await.map_err(handler_error)
            }
        })
    });
}

fn credentials_list(controller: &Controller) -> Result<CredentialsListResponse> {
    Ok(CredentialsListResponse {
        credentials: controller.plan_store.credentials().list()?,
    })
}

fn register(iii: &IIIClient, id: &str, description: &str, function: RegisterFunction) {
    iii.register_function(
        id,
        function.description(description).metadata(json!({
            "internal": true,
            "contract": {
                "name": CONTRACT_NAME,
                "capability": id.trim_start_matches("e2e::dashboard::"),
            }
        })),
    );
}

pub(super) async fn execution_list(
    controller: &Controller,
    request: ExecutionListRequest,
) -> Result<ExecutionListResponse> {
    let limit = request.limit.unwrap_or(DEFAULT_PAGE_SIZE);
    if limit == 0 || usize::from(limit) > MAX_EXECUTIONS {
        bail!("execution list limit must be between 1 and {MAX_EXECUTIONS}");
    }
    let offset = request
        .cursor
        .as_deref()
        .unwrap_or("0")
        .parse::<usize>()
        .context("execution list cursor is invalid")?;
    let query = request.query.unwrap_or_default().trim().to_lowercase();
    let status = normalized_filter(request.status);
    let event = normalized_filter(request.event);
    let mut ids = request.ids;
    ids.extend(
        request
            .ids_csv
            .as_deref()
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
    );
    if ids.len() > MAX_EXECUTIONS {
        bail!("execution id filter exceeds {MAX_EXECUTIONS} entries");
    }
    for id in &ids {
        validate_execution_id(id).map_err(anyhow::Error::msg)?;
    }

    let all = controller.execution_summaries().await?;
    let filtered = all
        .iter()
        .filter(|execution| {
            ((ids.is_empty() && execution.get("parent_plan_execution_id").is_none())
                || execution
                    .get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| ids.iter().any(|candidate| candidate == id)))
                && status
                    .as_deref()
                    .is_none_or(|wanted| string_field(execution, "status") == wanted)
                && event
                    .as_deref()
                    .is_none_or(|wanted| string_field(execution, "event") == wanted)
                && (query.is_empty() || execution_haystack(execution).contains(&query))
        })
        .cloned()
        .collect::<Vec<_>>();
    let total = filtered.len();
    let executions = filtered
        .into_iter()
        .skip(offset)
        .take(usize::from(limit))
        .collect::<Vec<_>>();
    let end = offset.saturating_add(executions.len());
    let last_update = all
        .first()
        .and_then(|value| value.get("completed_at"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    Ok(ExecutionListResponse {
        mode: "local".into(),
        last_update,
        repo_url: repository_url(),
        retention: Retention {
            summaries: MAX_EXECUTIONS,
            details: MAX_EXECUTIONS,
        },
        executions,
        total,
        next_cursor: (end < total).then(|| end.to_string()),
    })
}

pub(super) async fn execution_bundle(
    controller: &Controller,
    request: ExecutionGetRequest,
) -> Result<ExecutionBundle> {
    validate_execution_id(&request.execution_id).map_err(anyhow::Error::msg)?;
    let mut manifest = execution_list(
        controller,
        ExecutionListRequest {
            ids: vec![request.execution_id.clone()],
            limit: Some(1),
            ..ExecutionListRequest::default()
        },
    )
    .await?;
    if manifest.executions.is_empty() {
        bail!("execution not found");
    }
    if let Some(detail) = controller
        .plan_store
        .execution_detail(
            &request.execution_id,
            &controller.read_model().await?.summaries,
        )
        .await?
    {
        return Ok(ExecutionBundle { manifest, detail });
    }
    let detail = controller.execution_detail(&request.execution_id).await?;
    manifest.executions[0]["availability"] = detail["availability"].clone();
    Ok(ExecutionBundle { manifest, detail })
}

/// B against A, over the runs each execution's reports hold now.
pub(super) async fn execution_verdict(
    controller: &Controller,
    request: ExecutionVerdictRequest,
) -> Result<crate::verdict::Comparison> {
    let (mut sides, mut doubts) = (Vec::new(), Vec::new());
    for (side, execution_id) in [("A", request.a), ("B", request.b)] {
        let bundle = execution_bundle(controller, ExecutionGetRequest { execution_id }).await?;
        let (runs, warnings) = verdict_runs(&bundle.detail);
        sides.push(runs);
        doubts.extend(
            warnings
                .into_iter()
                .map(|warning| format!("{side}: {warning}")),
        );
    }
    let shared = crate::verdict::shared_runs(&sides[0], &sides[1]);
    // Tens of thousands of permutations: off the async workers.
    let mut comparison = tokio::task::spawn_blocking(move || {
        crate::verdict::compare(&sides[0], &sides[1], &crate::verdict::Rule::default())
    })
    .await
    .context("compare two executions")?;
    comparison.warnings.extend(shared);
    comparison.warnings.extend(doubts);
    Ok(comparison)
}

/// The runs of an execution detail's available reports, and a warning for
/// each run left out or kept with a doubt.
fn verdict_runs(detail: &Value) -> (Vec<crate::verdict::Run>, Vec<String>) {
    crate::verdict::runs_of(
        detail["reports"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|record| record["available"] != false)
            .map(|record| &record["report"]),
    )
}

async fn attempt_get(
    controller: &Controller,
    request: AttemptGetRequest,
) -> Result<AttemptResponse> {
    validate_execution_id(&request.execution_id).map_err(anyhow::Error::msg)?;
    if request.run_id.trim().is_empty() || request.attempt_id.trim().is_empty() {
        bail!("run_id and attempt_id are required");
    }
    let response = controller
        .attempt_get(&request.execution_id, &request.run_id, &request.attempt_id)
        .await?;
    Ok(serde_json::from_value(response)?)
}

pub(super) async fn evaluated_versions(
    controller: &Controller,
    request: EvaluatedVersionsRequest,
) -> Result<EvaluatedVersionsResponse> {
    Ok(controller.read_model().await?.evaluated_versions(request))
}

pub(super) async fn tests_list(
    controller: &Controller,
    request: TestsListRequest,
) -> Result<TestsListResponse> {
    controller.read_model().await?.tests_list(request)
}

pub(super) async fn test_version_get(
    controller: &Controller,
    request: TestVersionGetRequest,
) -> Result<TestVersionResult> {
    controller.read_model().await?.test_version_get(request)
}

pub(super) async fn test_history(
    controller: &Controller,
    request: TestHistoryRequest,
) -> Result<TestHistoryResponse> {
    controller.test_history(request).await
}

pub(super) async fn catalog(
    controller: &Controller,
    request: CatalogRequest,
    connected: Option<&IIIClient>,
) -> Result<CatalogResponse> {
    let url = request
        .url
        .unwrap_or_else(|| controller.default_url().to_string());
    super::controller::validate_stack_url(&url)?;
    if url == controller.default_url() {
        if let Some(iii) = connected {
            let functions = iii
                .call(CallRequest {
                    function_id: "engine::functions::list".into(),
                    payload: json!({ "include_internal": true }),
                    action: None,
                    timeout_ms: Some(5_000),
                })
                .await?;
            let ids = function_ids(&functions).collect::<Vec<_>>();
            if !ids.contains(&"harness::send") {
                bail!("connected iii stack does not expose harness::send");
            }
            if !ids.contains(&"router::models::list") {
                bail!("connected Harness stack does not expose router::models::list; start its llm-router");
            }
            let models = crate::catalog::list_with_client(iii, None).await?;
            if models.is_empty() {
                bail!("the running Harness has no registered models");
            }
            let scenario_catalog = controller.scenario_catalog().await?;
            let scenarios = scenario_catalog
                .scenarios
                .iter()
                .map(|scenario| scenario.scenario_id.to_string())
                .collect();
            return Ok(CatalogResponse {
                url,
                models,
                scenarios,
                scenario_groups: crate::plans::store::sequential_groups(
                    &crate::test_plan::embedded()?,
                ),
                docker_parallel_groups: controller.docker_parallel_groups(),
            });
        }
    }
    let context = E2eContext::connect(&url).await?;
    let result = async {
        if !context.function_exists("harness::send").await? {
            bail!("connected iii stack does not expose harness::send");
        }
        if !context.function_exists("router::models::list").await? {
            bail!("connected Harness stack does not expose router::models::list; start its llm-router");
        }
        let models = crate::catalog::list(&context, None).await?;
        if models.is_empty() {
            bail!("the running Harness has no registered models");
        }
        let scenarios = if url == controller.default_url() {
            controller
                .scenario_catalog()
                .await?
                .scenarios
                .iter()
                .map(|scenario| scenario.scenario_id.to_string())
                .collect()
        } else {
            crate::scenarios::ScenarioId::ALL
                .iter()
                .map(ToString::to_string)
                .collect()
        };
        Ok(CatalogResponse {
            url,
            models,
            scenarios,
            scenario_groups: crate::plans::store::sequential_groups(
                &crate::test_plan::embedded()?,
            ),
            docker_parallel_groups: controller.docker_parallel_groups(),
        })
    }
    .await;
    context.shutdown().await;
    result
}

fn normalized_filter(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_lowercase())
        .filter(|value| !value.is_empty() && value != "all")
}

fn string_field<'a>(execution: &'a Value, field: &str) -> &'a str {
    execution
        .get(field)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn execution_haystack(execution: &Value) -> String {
    let source = execution.get("source").unwrap_or(&Value::Null);
    [
        string_field(execution, "label"),
        string_field(execution, "id"),
        string_field(execution, "run_id"),
        source
            .get("sha")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        source
            .get("ref")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        string_field(execution, "completed_at"),
        string_field(execution, "started_at"),
    ]
    .join(" ")
    .to_lowercase()
}

fn handler_error(error: impl std::fmt::Display) -> Error {
    Error::Handler(error.to_string())
}

#[cfg(test)]
mod response_contract_tests {
    use super::*;

    /// The release refuses a function whose schemas are untyped, private ones
    /// included; the dashboard change event is typed, and its handler takes
    /// and returns exactly the payload the dashboard reads.
    #[test]
    fn the_dashboard_change_event_is_typed_and_keeps_its_payload() {
        let schema = serde_json::to_value(schemars::schema_for!(DashboardChange)).unwrap();
        assert_eq!(schema["type"], "object");
        assert_eq!(keys(&schema["properties"]), "at,execution_id,kind");
        let mut required: Vec<&str> = schema["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|field| field.as_str().unwrap())
            .collect();
        required.sort();
        assert_eq!(required, ["at", "execution_id", "kind"]);
        let sent =
            json!({"kind": "finished", "execution_id": "e2e_1", "at": "2026-11-02T12:00:00+00:00"});
        let change: DashboardChange = serde_json::from_value(sent.clone()).unwrap();
        assert_eq!(serde_json::to_value(change).unwrap(), sent);
        assert!(serde_json::from_value::<DashboardChange>(json!({"kind": "finished"})).is_err());
    }

    /// The keys of an object, sorted and comma-joined.
    fn keys(value: &Value) -> String {
        let mut keys = value
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        keys.sort();
        keys.join(",")
    }

    #[test]
    fn registered_response_types_describe_and_preserve_existing_payloads() {
        let attempt_schema = serde_json::to_value(schemars::schema_for!(AttemptResponse)).unwrap();
        for field in [
            "status",
            "completion",
            "technical",
            "dimensions",
            "failures",
            "efficiency",
        ] {
            assert!(
                attempt_schema["properties"][field].is_object(),
                "missing {field}"
            );
        }
        for payload in [
            json!({"status": "passed", "completion": "completed", "technical": "valid", "criteria": [], "dimensions": [], "failures": [], "efficiency": null}),
            json!({"status": "subject_error", "completion": "task_incomplete", "technical": "technical_invalid", "dimensions": [], "failures": [], "efficiency": null}),
        ] {
            let typed: AttemptResponse = serde_json::from_value(payload.clone()).unwrap();
            assert_eq!(serde_json::to_value(typed).unwrap(), payload);
        }

        let object_schema =
            serde_json::to_value(schemars::schema_for!(PlanControlResponse)).unwrap();
        assert_eq!(object_schema["type"], "object");
        assert_eq!(
            serde_json::to_value(PlanControlResponse::new()).unwrap(),
            json!({})
        );
        // A credential's value travels under `secret`, a key the SDKs'
        // trace payload capture redacts; `value` would be recorded.
        let set: CredentialSetRequest =
            serde_json::from_value(json!({"name": "OPENAI_API_KEY", "secret": "sk-x"})).unwrap();
        assert_eq!(
            (set.name.as_str(), set.secret.as_str()),
            ("OPENAI_API_KEY", "sk-x")
        );
        assert!(serde_json::from_value::<CredentialSetRequest>(
            json!({"name": "OPENAI_API_KEY", "value": "sk-x"})
        )
        .is_err());
        for payload in [
            json!({"id": "plan-local", "snapshot": {"models": []}}),
            json!({"execution_id": "plan-imported", "state": "importing"}),
        ] {
            let typed: PlanControlResponse = serde_json::from_value(payload.clone()).unwrap();
            assert_eq!(serde_json::to_value(typed).unwrap(), payload);
        }
    }

    #[test]
    fn trends_and_comparisons_answer_with_the_names_the_console_reads() {
        use super::super::trends::{trends, TrendRun, TrendsResponse};
        let schema = serde_json::to_value(schemars::schema_for!(TrendsResponse)).unwrap();
        for field in ["series", "selected", "stack", "stacks", "points"] {
            assert!(schema["properties"][field].is_object(), "missing {field}");
        }
        let request: TrendsRequest = serde_json::from_value(json!({
            "suite": "regression", "provider": "deepseek", "model": "flash", "profile": null,
            "stack": "any", "_caller_worker_id": "console",
        }))
        .unwrap();
        assert_eq!(request.profile, Some(None));
        let summaries = [
            json!({"id": "plan-a", "label": "", "started_at": "2026-09-22T14:35:00Z",
                "source": {"kind": "github", "repository": "iii-hq/harness-e2e", "run_id": 42, "run_attempt": 1,
                    "url": "https://github.com/iii-hq/harness-e2e/actions/runs/42", "release_control_execution_id": "75b03d86"},
                "stack": [{"name": "harness", "source": "package", "requested": "latest", "resolved": "1.8.31", "observed": "1.8.8", "commit": null, "dirty": null}],
                "parameters": {"suite": {"id": "regression", "label": "Regression", "sha256": "sha256:r"},
                    "scenarios": ["minimal_path"], "runs": 1, "technical_retries": 0,
                    "model": "flash", "provider": "deepseek", "agent": null, "where": "github",
                    "stack": {"name": "default", "yaml": "iii: 0.24.2\n", "sha256": ""}}}),
            json!({"id": "native", "parent_plan_execution_id": "plan-a", "engine_version": "0.24.2"}),
        ];
        let runs = BTreeMap::from([(
            "native".to_owned(),
            vec![TrendRun {
                test: "minimal_path".into(),
                counted: true,
                completed: true,
                score: Some(40.0),
                ..TrendRun::default()
            }],
        )]);
        let response = serde_json::to_value(trends(&request, &summaries, &runs)).unwrap();
        assert_eq!(keys(&response), "points,selected,series,stack,stacks");
        assert_eq!(
            keys(&response["series"][0]),
            "executions,latest_at,model,profile,provider,suite,suite_label,where"
        );
        assert_eq!(response["series"][0]["where"], json!(["github"]));
        assert_eq!(keys(&response["selected"]), "model,profile,provider,suite");
        assert_eq!(
            response["stacks"],
            json!([{"name": "default", "executions": 1}, {"name": "any", "executions": 1}])
        );
        let point = &response["points"][0];
        assert_eq!(
            keys(point),
            "counted,engine,execution_id,label,measures,model,planned,profile,provider,reason,release,runs,source,stack,started_at,tests,workers"
        );
        assert_eq!(
            point["source"],
            json!({"kind": "github", "role": "release_control", "run_id": 42, "run_attempt": 1,
                "release_control_execution_id": "75b03d86",
                "url": "https://github.com/iii-hq/harness-e2e/actions/runs/42"})
        );
        assert_eq!(
            point["stack"],
            json!({"name": "default", "matched_by_workers": false})
        );
        assert_eq!(point["workers"], json!({"harness": "1.8.31"}));
        assert_eq!(point["release"], "1.8.31");
        assert_eq!(
            keys(&point["measures"]),
            "agent_trigger_no_target_mean,arguments_truncated_incomplete_json_mean,arguments_truncated_invalid_json_mean,arguments_truncated_max_output_tokens_mean,cache_read_tokens_mean,cache_write_tokens_mean,compactions_mean,completed,cost_usd_mean,duplicate_entry_events_mean,duration_ms_mean,error_spans_mean,function_call_errors,function_calls,function_calls_mean,functions_info_repeats_mean,hook_guidance_tokens_mean,hook_notices_mean,injected_prompt_tokens_mean,input_tokens_mean,output_tokens_mean,peak_context_fill_mean,planned,prefix_divergences_mean,reasoning_tokens_mean,reconciled_calls_mean,reconciled_p95_ms_mean,registry_notices_mean,repeated_failure_mean,samples,score_mean,sweep_resolved_calls_mean,technical_retries_mean,trace_spans_mean,turns_mean,validation_retries_mean"
        );
        assert_eq!(
            point["tests"],
            json!([{"id": "minimal_path", "state": "scored", "score": 40.0, "behavior_sha256": null}])
        );

        let compare: VersionCompareRequest = serde_json::from_value(
            json!({"name": "harness", "base": "1.8.31", "head": "@3f2a9c1*"}),
        )
        .unwrap();
        assert_eq!(compare.head, "@3f2a9c1*");
    }

    #[test]
    fn the_execution_verdict_reads_the_available_reports_with_the_names_the_console_reads() {
        let run = |attempt: &str, score: u32| {
            json!({"attempt_id": attempt, "cause": "evaluated", "technical": "valid",
                "completion": "completed", "score": score, "cost": {"subject_usd": 0.1},
                "criteria": [{"id": "c1", "awarded": score, "possible": 100}]})
        };
        let detail = |runs: Vec<Value>| {
            json!({"reports": [
                {"available": true, "report": {"scenarios": [
                    {"scenario_id": "t", "behavior_sha256": "sha256:t", "runs": runs.clone()}]}},
                // A slot reported twice, and one that reported nothing.
                {"available": true, "report": {"scenarios": [
                    {"scenario_id": "t", "behavior_sha256": "sha256:t", "runs": runs}]}},
                {"available": false, "scenario_id": "u", "subject_id": "flash"},
            ]})
        };
        let (a, doubts) = verdict_runs(&detail(vec![run("a1", 90), run("a2", 92)]));
        let (b, _) = verdict_runs(&detail(vec![run("b1", 91), run("b2", 93)]));
        // The slot reported twice is the same run, read once and not doubted.
        assert_eq!((a.len(), doubts.len()), (2, 0));
        let answer = serde_json::to_value(crate::verdict::compare(
            &a,
            &b,
            &crate::verdict::Rule::default(),
        ))
        .unwrap();
        assert_eq!(
            keys(&answer),
            "cost,criteria,dropped,figures,qualifier,quality,reasons,repetitions,rule,runs,tests,unavailable,verdict,warnings"
        );
        assert_eq!(
            keys(&answer["quality"]),
            "a,b,delta,p_fell,p_improved,p_inferior,p_non_inferior,state,tests"
        );
        assert_eq!(
            keys(&answer["cost"]),
            "a,b,p_cheaper,p_more_expensive,p_within_high,p_within_low,relative,state,tests"
        );
        assert_eq!(
            keys(&answer["repetitions"]),
            "have,missing,more_than,needed,note,settles,sigma"
        );
        assert_eq!(
            keys(&answer["tests"][0]),
            "a,b,behavior,delta,p_fell,p_inferior,p_inferior_adjusted,runs,scenario,warning"
        );
        assert_eq!(
            keys(&answer["criteria"]),
            "changes,configurations,min_runs,warnings"
        );
        assert_eq!(
            keys(&answer["criteria"]["configurations"][0]),
            "behavior,criteria,groups,model,not_evaluated,runs,scenario,side,stack,sufficient"
        );
        assert_eq!(
            keys(&answer["criteria"]["configurations"][0]["criteria"][0]),
            "class,full,high,id,low,n,not_evaluated,rate"
        );
        assert_eq!(
            keys(&answer["criteria"]["changes"][0]),
            "behavior,criteria,delta,failing,not_evaluated,points,runs,scenario"
        );
        assert_eq!(
            keys(&answer["runs"]["a"]),
            "causes,classes,counted,excluded"
        );
        assert_eq!(answer["verdict"], "cannot_tell");
    }

    #[test]
    fn the_release_overview_answers_with_the_names_the_console_reads() {
        use super::super::overview::tests::{rc, runs, scored, suite, with};
        use super::super::overview::{overview, ReleaseOverview};
        let schema = serde_json::to_value(schemars::schema_for!(ReleaseOverview)).unwrap();
        for field in [
            "releases",
            "verdict",
            "locals",
            "outside_release_control",
            "unversioned",
        ] {
            assert!(schema["properties"][field].is_object(), "missing {field}");
        }
        let summaries = [
            rc("p", 1, "1.9.2"),
            rc("l", 2, "1.9.3"),
            with(rc("o", 2, "1.9.3"), suite("onboarding", "Onboarding")),
            with(rc("local", 3, "1.9.3"), |summary| {
                summary["source"] = json!({"kind": "local"})
            }),
        ]
        .concat();
        let answer = serde_json::to_value(overview(
            &summaries,
            &runs(vec![
                ("p", vec![scored("t1", 80.0)]),
                ("l", vec![scored("t1", 90.0)]),
                ("o", vec![scored("t9", 50.0)]),
                ("local", vec![scored("t1", 70.0)]),
            ]),
        ))
        .unwrap();
        assert_eq!(
            keys(&answer),
            "locals,outside_release_control,releases,unversioned,verdict"
        );
        let release = &answer["releases"][1];
        assert_eq!(keys(release), "combinations,executions,firsts,release,step");
        assert_eq!(
            keys(&release["firsts"][0]),
            "combination,harness_failed_runs,infra_failed_runs,not_run,point"
        );
        assert_eq!(
            keys(&release["combinations"][0]),
            "model,profile,provider,stack,suite,suite_label"
        );
        assert_eq!(answer["releases"][0]["step"], Value::Null);
        let step = &release["step"];
        assert_eq!(keys(step), "compared,left_out,previous");
        let compared = &step["compared"][0];
        assert_eq!(
            keys(compared),
            "also_changed,calibrated,combination,compared_tests,completed_delta,latest,previous,score_delta,tests_left_out"
        );
        assert_eq!(keys(&compared["latest"]), "counted_runs,execution,measures");
        assert_eq!(
            keys(&compared["calibrated"]),
            "cost,qualifier,quality,reasons,repetitions,rule,unavailable,verdict,warnings"
        );
        assert_eq!(
            keys(&step["left_out"][0]),
            "combination,infra_failed_runs,only_in,reason"
        );
        assert_eq!(step["left_out"][0]["reason"], "only_in_one_release");
        let verdict = &answer["verdict"];
        assert_eq!(keys(verdict), "latest,latest_started_at,previous");
        assert_eq!(verdict["latest"], "1.9.3");
        assert_eq!(
            keys(&answer["locals"][0]),
            "combination,execution_id,point,ran,release,role,started_at,suite_label"
        );
        assert_eq!(answer["locals"][0]["role"], "local");
        assert_eq!(
            answer["outside_release_control"],
            json!({"executions": 0, "latest_at": null})
        );
    }
}
