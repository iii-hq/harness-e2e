import type {
  AssessmentContract,
  AssessmentSummary,
  RunAssessmentContract,
} from '@/lib/assessment-contract'
import { getDashboardIiiClient } from '@/lib/iii-client'
import type { IntelligenceView } from '@/lib/intelligence'
import type { PlanExecution } from '@/lib/plan-execution'
import type { ReleaseOverview } from '@/lib/release-overview'
import type {
  EvaluatedVersionsResponse,
  TestHistoryInput,
  TestHistoryResponse,
  TestsListInput,
  TestsListResponse,
  TestVersionInput,
  TestVersionResult,
} from '@/lib/test-catalog'
import type {
  TrendsRequest,
  TrendsResponse,
  VersionCompareRequest,
  VersionCompareResponse,
} from '@/lib/trends'
import type { ExecutionVerdict } from '@/lib/verdict'

export type JsonObject = Record<string, unknown>
export type JsonValue =
  | null
  | boolean
  | number
  | string
  | JsonValue[]
  | { [key: string]: JsonValue }

/** A suite: only what to test. `repository` ones come from the master
 *  plan and are read-only; `local` ones are this Console's. */
export type Suite = {
  id: string
  label: string
  source: 'repository' | 'local'
  purpose: string
  scenarios: string[]
  repetitions: number
  technical_retries: number
  /** Digest of the snapshot this runner materializes it to. */
  sha256: string | null
  updated_at: string | null
  /** Only on a suite just created: a group it completed, a test it left
   *  out. */
  warnings?: string[]
}

/** A container a stack declares: its worker as written (`package://…`,
 *  `path://…`) and the version or commit it pins. */
export type StackContainer = {
  name: string
  worker: string | null
  version: string | null
  commit: string | null
}

/** A stack: where a suite runs, an iii Compose project plus `iii` and an
 *  optional `template`. `repository` ones come from `stacks/` and are
 *  read-only; `local` ones are this Console's. */
export type Stack = {
  id: string
  label: string
  source: 'repository' | 'local'
  /** The stack as written, comments included. */
  yaml: string
  iii: string | null
  template: string | null
  containers: StackContainer[]
  /** What may not run as written; never blocking. */
  warnings: string[]
  updated_at: string | null
}

/** A container an iii-hq/templates project's worker-compose.yaml declares. */
export type TemplateWorker = {
  name: string
  /** As written: `package://…` or `path://…`. */
  worker: string
  version: string | null
}

/** An iii-hq/templates project a stack can start from. */
export type StackTemplate = {
  id: string
  name: string
  description: string
  workers: TemplateWorker[]
  /** Why it declares no workers. */
  note?: string
  /** The oldest iii release it runs on, when its template.yaml says. */
  min_iii_version?: string
}

/** iii-hq/templates at a revision (`ref`, `main` by default) and the commit
 *  it was at when the worker read it. */
export type StackTemplates = {
  repository: string
  ref: string
  revision: string
  templates: StackTemplate[]
}

/** What a draft's YAML declares, read as a saved stack would be (the
 *  template's `@revision` apart), or why saving it would be refused. */
export type StackPreview =
  | {
      iii: string | null
      template: { id: string; revision: string | null } | null
      containers: StackContainer[]
      warnings: string[]
    }
  | { refused: string }

/** A release of the iii CLI (tag `iii/v<version>`). */
export type IiiRelease = {
  version: string
  prerelease: boolean
  published_at: string | null
  /** Whether it publishes the CLI archive a group installs. */
  cli: boolean
}

/** The newest iii releases and what `iii: latest` installs; with a version
 *  asked about, whether that release exists. */
export type IiiReleases = {
  latest_candidate: string | null
  releases: IiiRelease[]
  checked?: { version: string; release: IiiRelease | null }
}

/** What the iii registry resolves a worker to: its newest release and the
 *  workers it brings, or the registry's error (`worker_not_found`). */
export type WorkerResolution =
  | { name: string; version: string; dependencies: string[] }
  | { error: { code: string; message: string } }

/** Whether the worker's `gh` can dispatch executions to GitHub. */
export type GithubStatus = {
  ready: boolean
  repository: string
  account: string | null
  /** How to fix it when not ready. */
  message: string | null
}

/** Where CI sync is: off, importing the latest releases' runs first
 *  (`quick`), then every run GitHub keeps (`backfill`), then the recent runs
 *  at each check (`keeping_up`). */
export type CiSyncPhase = 'off' | 'quick' | 'backfill' | 'keeping_up'

/** What CI sync did and does next; times are RFC 3339, counters count since
 *  the worker started. */
export type CiSyncStatus = {
  enabled: boolean
  phase: CiSyncPhase
  /** Whether `gh` was signed in at the last check; null before one. */
  signed_in: boolean | null
  /** What stopped the last check short. */
  message: string | null
  checked_at: string | null
  next_check_at: string | null
  imported: number
  failed: number
  /** Runs that left no results, skipped until GitHub runs them again. */
  skipped: number
  /** Runs the current pass has yet to import. */
  remaining: number
  /** Until when a GitHub rate limit holds every check. */
  paused_until: string | null
}

/** The suite an execution ran; `id` is absent for an unnamed suite. The
 *  runner sets `sha256`, the digest of what it materialized; a request never
 *  does. */
export type ExecutionSuite = {
  id?: string | null
  label: string
  sha256?: string
}

/** Where an execution runs: on this harness, in Docker from this worker,
 *  or on GitHub (imported runs). */
export type ExecutionWhere = 'harness' | 'docker' | 'github'

/** A provider credential Docker executions receive, by name: the worker
 *  never answers with a value. `source` is where it is set from: this
 *  Console, the worker's `provider_env_file`, or only the worker's own
 *  environment. */
export type Credential = {
  name: string
  set: boolean
  source?: 'console' | 'provider_env_file' | 'environment'
  /** The providers that read it. */
  providers: string[]
}

/** The stack an execution ran on in Docker or on GitHub: once imported, the
 *  final `stack.yaml` its contract recorded. The worker sets `sha256`. */
export type ExecutionStack = {
  name: string
  yaml: string
  sha256?: string
}

/** What running an execution again would need. */
export type ExecutionParameters = {
  /** Absent for an execution from before suites. */
  suite?: ExecutionSuite | null
  scenarios: string[]
  runs: number
  technical_retries: number
  model: string
  provider: string
  /** Agent profile the subject ran under. */
  agent: string | null
  /** Absent for an execution from before Docker: this harness. */
  where?: ExecutionWhere
  /** Docker and GitHub only; this harness runs on its own stack. */
  stack?: ExecutionStack | null
}

/** One group of a Docker execution and where it is. */
export type DockerGroup = {
  round: number
  /** Empty until the stack's runner materialized the suite. */
  campaign_id: string
  group_id: string
  scenarios: string[]
  state: 'queued' | 'running' | 'done' | 'failed' | 'cancelled' | 'interrupted'
  attempt: number
  error?: string | null
}

/** Where an execution came from; data only, every execution reads alike. */
export type ExecutionSource =
  | { kind: 'local' }
  | {
      kind: 'github'
      repository: string
      run_id: number
      run_attempt: number
      url: string
      release_control_execution_id: string | null
      /** The stack its contract names. */
      stack?: string | null
      /** The run's status while this worker follows an execution it
       *  started there: `queued`, `in_progress`, then `completed`. */
      status?: string | null
      /** What following the run adds; absent until this worker follows it. */
      follow?: GithubFollow
    }
  | {
      kind: 'docker'
      /** The last root bundle's attempt: 1, then one more per re-run. */
      attempt: number
      phase: 'prepare' | 'groups' | 'finalize' | 'import' | 'done'
      image?: string | null
      groups: DockerGroup[]
    }

/** One job of a followed GitHub run's latest attempt. */
export type GithubJob = {
  id: number
  name: string
  status: 'queued' | 'in_progress' | 'completed' | string
  conclusion?: string | null
  started_at?: string | null
  completed_at?: string | null
  url: string
}

export type GithubFollow = {
  /** This worker follows the run (started here, or a job re-run). */
  followed?: boolean
  head_branch?: string | null
  head_sha?: string | null
  jobs?: GithubJob[]
}

export type StackWorker = {
  name: string
  source: 'package' | 'path'
  requested: string | null
  /** The version the compose lock resolved: the release a packaged worker
   *  ran. Only executions that ran from a lock (GitHub, Docker) have one. */
  resolved?: string | null
  /** The version the engine reported: the binary's Cargo version, which
   *  lagged the published release (iii-hq/workers before 9cf019231). */
  observed: string | null
  commit: string | null
  dirty: boolean | null
  /** Groups that ran this version, listed only when groups disagree. */
  groups?: string[]
}

export type GithubRun = {
  run_id: number
  run_attempt: number
  title: string
  /** When the run was created; the list is ordered and dated by it. */
  created_at: string | null
  /** When its latest attempt started. */
  attempt_started_at?: string | null
  conclusion: string | null
  head_branch?: string | null
  /** The whole commit; the dialog shortens it. */
  head_sha?: string | null
  url: string
  release_control_execution_id: string | null
  suite?: string | null
  suite_label?: string | null
  model?: string | null
  provider?: string | null
  agent?: string | null
  runner_version?: string | null
  stack?: string | null
  contract_error?: string
  /** Listed before its contract was read; the dialog reads it next. */
  contract_pending?: boolean
  execution_id: string | null
  execution_state: string | null
  /** Why the execution holding it failed, as its last import said. */
  execution_error?: string | null
}

export type GithubRunsResponse = {
  repository: string
  page: number
  runs: GithubRun[]
  next_page: number | null
  /** Completed runs of the workflow on GitHub, over every page. */
  total_count?: number | null
}

export type ExecutionTotals = JsonObject & {
  expected_reports?: number | null
  received_reports?: number | null
  missing_reports?: number | null
  passed_scenarios?: number | null
  technical_failures?: number | null
  infra_failures?: number | null
  resource_limit_failures?: number | null
  scenario_pass_rate?: number | null
  report_coverage?: number | null
  total_cost_usd?: number | null
  wall_time_seconds?: number | null
  workflow_duration_seconds?: number | null
  total_tokens?: number | null
  function_calls?: number | null
  function_call_errors?: number | null
  turns?: number | null
  /** Retry plus non-completed consumption, pooled across scenarios. */
  failed_attempt_tokens?: number | null
  /** Subject tokens over completed logical runs, pooled across scenarios. */
  tokens_per_completion?: number | null
}

export type DashboardScenarioSummary = JsonObject & {
  id: string
  behavior_sha256?: string
  case_id?: string
  status?: string
  passed?: boolean
  pass_rate?: number | null
  mean_score?: number | null
  technical_failures?: number | null
  wall_time_seconds?: number | null
  total_cost_usd?: number | null
  assessment_summary?: AssessmentSummary
}

export type DashboardScenarioMetricSummary = JsonObject & {
  scenario_id: string
  behavior_sha256?: string
  subject_id?: string
  contract_fingerprint?: string
  run_count?: number
  averages?: JsonObject & {
    cost_usd?: number | null
    duration_seconds?: number | null
    function_call_errors?: number | null
    function_calls?: number | null
    turns?: number | null
    tokens?: number | null
    failed_attempt_tokens?: number | null
    tokens_per_completion?: number | null
  }
  samples?: JsonObject & {
    cost_usd?: number | null
    duration_seconds?: number | null
    function_call_errors?: number | null
    function_calls?: number | null
    turns?: number | null
    failed_attempt_tokens?: number | null
    tokens_per_completion?: number | null
    tokens?: number | null
  }
  workflow?: DashboardWorkflowMetricSummary | null
}

/** Consolidated workflow metrics. Usage totals are sourced exclusively from
 * persisted step metrics and may cover only part of a composite workflow. */
export type DashboardWorkflowMetricSummary = JsonObject & {
  step_count?: number
  succeeded_steps?: number
  failed_steps?: number
  skipped_steps?: number
  cancelled_steps?: number
  running_steps?: number
  pending_steps?: number
  duration_ms?: number
  asset_count?: number
  evaluation_count?: number
  failure_count?: number
  input_tokens?: number | null
  output_tokens?: number | null
  total_tokens?: number | null
  function_calls?: number | null
  function_call_errors?: number | null
  input_token_metric_steps?: number
  output_token_metric_steps?: number
  token_metric_steps?: number
  function_call_metric_steps?: number
  function_call_error_metric_steps?: number
  numeric_metrics?: JsonObject & Record<string, number>
}

export type DashboardSubjectSummary = JsonObject & {
  id: string
  model?: string
  provider?: string
  assessment_summary?: AssessmentSummary
  scenarios: DashboardScenarioSummary[]
}

export type DashboardExecutionSummary = JsonObject & {
  id: string
  label?: string
  run_id?: string
  attempt?: number
  status: string
  started_at?: string
  completed_at?: string
  generated_at?: string
  workflow_name?: string
  workflow_url?: string | null
  event?: string
  actor?: string
  conclusion?: string
  availability?: 'full' | 'aggregate' | 'unavailable' | string
  /** A native run's stack source, or an execution's origin. */
  source?: JsonObject
  release?: JsonObject
  lane?: string
  /** Execution state (`importing`, `completed`, …) of a composed execution. */
  state?: string
  /** Why it failed, when it did and no report says. */
  first_failure?: { kind: string; message: string } | null
  parameters?: ExecutionParameters | null
  stack?: JsonObject | StackWorker[]
  subjects: DashboardSubjectSummary[]
  scenario_metrics?: DashboardScenarioMetricSummary[]
  workflow_metrics?: DashboardWorkflowMetricSummary | null
  totals?: ExecutionTotals
  assessment_summary?: AssessmentSummary
  live_progress?: LiveProgress | null
  live_progress_error?: string | null
  persistence_errors?: string[]
  slot_start_deadline_seconds?: number | null
}

export type LiveProgress = {
  updated_at: string
  phase?: string | null
  terminal: boolean
  terminal_reason?: string | null
  committed_events: number
  planned_slots: number
  runs_committed: number
  slots_deferred: number
  attempts_started: number
  attempts_finished: number
  subject_observations_committed: number
  active_attempt: {
    scenario_id: string
    run_id: string
    attempt_id: string
    session_id: string
    started_at: string
  } | null
  slots: Array<{
    slot_id: string
    scenario_id: string
    repetition: number
    state: 'pending' | 'committed' | 'deferred'
    reason: string | null
    run_id: string | null
    completion: CompletionState | null
    technical: TechnicalState | null
    score: number | null
  }>
  completed_runs: number
  task_incomplete_runs: number
  undetermined_runs: number
  technical_invalid_runs: number
  completion_rate: number | null
  observed_tokens: number | null
  token_observed_attempts: number
  observed_cost_usd: number | null
  cost_observed_runs: number
}

export type DashboardRunMetricTotals = JsonObject & {
  input_tokens?: number | null
  output_tokens?: number | null
  cache_read_tokens?: number | null
  cache_write_tokens?: number | null
  reasoning_tokens?: number | null
  function_calls?: number | null
  function_call_errors?: number | null
  sessions?: number | null
  turns?: number | null
}

export type DashboardRunMetrics = JsonObject & {
  complete?: boolean
  totals?: DashboardRunMetricTotals | null
}

export type DashboardRunCost = JsonObject & {
  subject_usd?: number | null
  total_usd?: number | null
}

export type CompletionState = 'completed' | 'task_incomplete' | 'undetermined'
export type TechnicalState = 'valid' | 'technical_invalid'
export type EvaluatorAvailability =
  | 'not_required'
  | 'pending'
  | 'available'
  | 'unavailable'

export type DashboardEvaluatorStates = {
  completion: EvaluatorAvailability
}

export type DashboardScenarioAggregate = JsonObject & {
  planned_runs: number
  observed_runs: number
  deferred_runs: number
  completed_runs: number
  task_incomplete_runs: number
  undetermined_runs: number
  technical_valid_runs: number
  technical_invalid_runs: number
  execution_reliability: number | null
  completion_evidence_coverage: number | null
  completion_rate: number | null
  /** Technically valid runs that carry a score. */
  scored_runs: number
  /** Mean score of the scored runs; null when none was scored. */
  mean_score: number | null
  total_tokens_consumed: number | null
  tokens_completed_p50: number | null
  failed_attempt_tokens: number | null
  tokens_per_completion: number | null
  technical_failures: number
  /** Observed runs per cause; absent in reports written before causes. */
  causes?: Record<string, number>
}

export type DashboardRunEfficiency = JsonObject & {
  wall_time_ms?: number | null
  total_tokens?: number | null
  function_calls?: number | null
  function_call_errors?: number | null
  sessions?: number | null
  turns?: number | null
  /** Input plus cache reads and writes. */
  processed_prompt_tokens?: number | null
  /** The largest prompt one step of the root session sent. */
  peak_context_tokens?: number | null
  /** The root session's usable window. */
  usable_context_tokens?: number | null
  /** Compaction records in the root session's transcript. */
  compactions?: number | null
  /** False for a provider whose prompt does not match the Harness's count. */
  cache_comparable?: boolean | null
}

export type SemanticTestAsset = JsonObject & {
  id: string
  namespaced_id?: string
  kind?: string
  media_type?: string
  size_bytes?: number
  artifact: JsonObject & { path: string; sha256?: string }
}

export type SemanticTestReport = JsonObject & {
  node_id: string
  step_type: string
  required: boolean
  dependencies: string[]
  status: string
  duration_ms: number
  metrics?: JsonValue | null
  cost_usd?: number | null
  assets?: SemanticTestAsset[]
  hard_gates?: Array<
    JsonObject & {
      id: string
      passed: boolean
      reason: string
      evidence_ids?: string[]
    }
  >
  evaluations?: Array<
    JsonObject & {
      id: string
      outcome: string
      summary: string
      score?: number | null
      evidence_ids?: string[]
    }
  >
  failures?: Array<
    JsonObject & { phase: string; message: string; technical?: boolean }
  >
  skip_reason?: string | null
}

export type ScenarioFlowEvidence = JsonObject & {
  definition_sha256: string
  snapshot: JsonObject & {
    executable: false
    scenario_id?: string
  }
  checkpoint: JsonObject & { path: string; sha256?: string }
  cleanup: JsonObject & {
    status: 'succeeded' | 'failed'
    duration_ms: number
    failure?: string | null
  }
}

export type DashboardRunProjection = JsonObject & {
  run_id: string
  attempt_id: string
  attempt_number?: number
  session_id?: string
  assessment: RunAssessmentContract
  transcript?: JsonObject
  status: string
  /** Why the run ended as it did; absent in reports written before causes,
   *  which were classified by the earlier rule. */
  cause?: string | null
  completion: CompletionState
  technical: TechnicalState
  evaluators: DashboardEvaluatorStates
  /** Plain sum of the points the evaluated criteria awarded; null when the
   *  run evaluated nothing. */
  score: number | null
  failures?: Array<JsonObject & { phase?: string; message?: string }>
  wall_time_ms?: number | null
  metrics?: DashboardRunMetrics | null
  cost?: DashboardRunCost | null
  efficiency?: DashboardRunEfficiency | null
  semantic_tests?: SemanticTestReport[]
  scenario_flow?: ScenarioFlowEvidence | null
  retry_attempts?: DashboardRetryAttemptProjection[]
}

export type DashboardRetryAttemptProjection = JsonObject & {
  transcript?: JsonObject
  metrics?: DashboardRunMetrics | null
  run_id: string
  attempt_id: string
  attempt_number: number
  session_id: string
  status: string
  completion: CompletionState
  technical: TechnicalState
  evaluators: DashboardEvaluatorStates
  score: number | null
  wall_time_ms?: number | null
}

export type DashboardReportProjection = JsonObject & {
  result_contract_sha256: string
  report_state: 'complete' | 'partial'
  objective_outcome: 'passed' | 'failed' | 'inconclusive'
  assessment_availability?: 'available' | 'unavailable'
  assessment_contract: AssessmentContract
  assessment_summary: AssessmentSummary
  scenarios: Array<
    JsonObject & {
      scenario_id: string
      title?: string | null
      summary?: string | null
      /** Digest of the definition the case was materialized from; absent only
       *  when no case could be materialized for the slot. */
      behavior_sha256?: string
      case_id?: string
      case?: JsonObject | null
      assessment_summary?: AssessmentSummary
      status?: string
      passed?: boolean
      pass_rate?: number | null
      mean_score?: number | null
      technical_failures?: number
      aggregate: DashboardScenarioAggregate
      runs: DashboardRunProjection[]
    }
  >
}

/** What one native run reports for one slot, or why it reports nothing. */
export type DashboardReportRecord = JsonObject & {
  subject_id: string
  scenario_id: string
  available: boolean
  report?: DashboardReportProjection
}

export type DashboardExecutionDetail = DashboardExecutionSummary & {
  plan_execution?: PlanExecution
  evidence_error?: string
  reports: DashboardReportRecord[]
  /** The attempts a scenario ran before its current one, per slot: shown,
   *  counted nowhere. */
  previous_reports?: DashboardReportRecord[]
}

export type ExecutionManifest = JsonObject & {
  executions: DashboardExecutionSummary[]
  mode?: string
  total?: number
  next_cursor?: string | null
}

export type ExecutionBundle = {
  manifest: ExecutionManifest
  detail: DashboardExecutionDetail
}

export type RuntimeConfig = {
  functions: {
    executions_list: string
    execution_get: string
    execution_verdict: string
    execution_delete: string
    execution_rename: string
    evidence_read: string
    github_runs_list: string
    github_run_contracts: string
    github_run_import: string
    evaluated_versions_list: string
    tests_list: string
    test_version_get: string
    test_history_get: string
    catalog_get: string
    execution_start: string
    execution_slot_rerun: string
    execution_cancel: string
    run_cancel: string
    suites_list: string
    suite_create: string
    suite_update: string
    suite_delete: string
    stacks_list: string
    github_status_get: string
    stack_create: string
    stack_update: string
    stack_delete: string
    stack_templates_list: string
    stack_preview: string
    worker_resolve: string
    iii_releases_list: string
    credentials_list: string
    credential_set: string
    credential_delete: string
    trends_get: string
    release_overview_get: string
    intelligence_get: string
    version_compare: string
    ci_sync_status_get: string
    ci_sync_set: string
    ci_sync_check: string
    changed_trigger: string
  }
}

export type ExecutionListInput = {
  cursor?: string
  limit?: number
  query?: string
  status?: string
  event?: string
  ids?: string[]
}

export type DashboardDataBridge = {
  listExecutions(input?: ExecutionListInput): Promise<ExecutionManifest>
  getExecution(executionId: string): Promise<DashboardExecutionDetail>
  /** B against A over their technically valid runs: the calibrated verdict
   *  the worker reads, never worked out here. */
  getExecutionVerdict(a: string, b: string): Promise<ExecutionVerdict>
  deleteExecution(executionId: string): Promise<void>
  renameExecution(executionId: string, label: string): Promise<PlanExecution>
  /** One file a run's report declares, or one screenshot inside a deliverable. */
  readEvidence(input: {
    execution_id: string
    path: string
    pointer?: string
  }): Promise<{ media_type: string; base64: string }>
  listGithubRuns(page?: number): Promise<GithubRunsResponse>
  readGithubRunContracts(
    runs: Array<Pick<GithubRun, 'run_id' | 'run_attempt'>>,
  ): Promise<{ runs: Array<Partial<GithubRun> & { run_id: number }> }>
  importGithubRun(
    runId: number,
  ): Promise<{ execution_id: string; state: string }>
  listEvaluatedVersions(input?: {
    cohort_id?: string
  }): Promise<EvaluatedVersionsResponse>
  listTests(input?: TestsListInput): Promise<TestsListResponse>
  getTestVersion(input: TestVersionInput): Promise<TestVersionResult>
  getTestHistory(input: TestHistoryInput): Promise<TestHistoryResponse>
  /** One series' executions over time, the series chosen by the request
   *  (else the one with the latest execution) and its stack filter. */
  getTrends(request: TrendsRequest): Promise<TrendsResponse>
  /** A step per Harness release with Release Control results, and the
   *  verdict of the latest against the previous one. */
  getReleaseOverview(): Promise<ReleaseOverview>
  getIntelligence(): Promise<IntelligenceView>
  /** The GitHub compare between two versions or commits of iii, the runner
   *  or a worker, and how many commits it holds when GitHub answers. */
  compareVersions(
    request: VersionCompareRequest,
  ): Promise<VersionCompareResponse>
  /** The master plan's suites, then this Console's. */
  listSuites(): Promise<{ suites: Suite[] }>
  /** A suite of this Console that starts as a copy of `from`. */
  createSuite(from: string, label?: string): Promise<Suite>
  /** A suite of this Console holding these tests; sequential groups are
   *  completed and unknown tests left out, each said in `warnings`. */
  createSuiteOfTests(tests: string[], label: string): Promise<Suite>
  updateSuite(
    suiteId: string,
    changes: Partial<
      Pick<Suite, 'label' | 'scenarios' | 'repetitions' | 'technical_retries'>
    >,
  ): Promise<Suite>
  deleteSuite(suiteId: string): Promise<void>
  /** The repository's stacks, then this Console's. */
  listStacks(): Promise<{ stacks: Stack[] }>
  /** A stack of this Console that starts as a copy of `from`. */
  createStack(from: string, label?: string): Promise<Stack>
  /** A stack of this Console of this YAML; refused as `updateStack` is. */
  createStackFromYaml(label: string, yaml: string): Promise<Stack>
  /** The iii-hq/templates projects at a revision (`main` when none); the
   *  worker keeps them ten minutes. */
  listStackTemplates(revision?: string): Promise<StackTemplates>
  /** A draft's YAML read as a saved stack would be, without saving it. */
  previewStack(yaml: string): Promise<StackPreview>
  /** The newest iii releases; with `version`, whether it exists. */
  listIiiReleases(version?: string): Promise<IiiReleases>
  /** What the iii registry resolves `<worker>@latest` to. */
  resolveWorker(worker: string): Promise<WorkerResolution>
  /** Refused only when the YAML does not parse or declares no containers. */
  updateStack(
    stackId: string,
    changes: Partial<Pick<Stack, 'label' | 'yaml'>>,
  ): Promise<Stack>
  deleteStack(stackId: string): Promise<void>
  /** By name, whether each is set and where from; never a value. */
  listCredentials(): Promise<{ credentials: Credential[] }>
  setCredential(
    name: string,
    value: string,
  ): Promise<{ credentials: Credential[] }>
  deleteCredential(name: string): Promise<{ credentials: Credential[] }>
  getCatalog(url?: string): Promise<JsonObject>
  /** Whether `gh` on the worker's machine can dispatch to GitHub. */
  getGithubStatus(): Promise<GithubStatus>
  /** What CI sync did and does next. */
  getCiSyncStatus(): Promise<CiSyncStatus>
  /** Turns CI sync on or off; the status after. */
  setCiSync(enabled: boolean): Promise<CiSyncStatus>
  /** Checks GitHub for new runs now when CI sync is on; the status after. */
  checkCiSync(): Promise<CiSyncStatus>
  /** Starts an execution on this harness, in Docker or on GitHub; Run tests
   *  and Run again alike. */
  startExecution(request: {
    parameters: ExecutionParameters
    label: string
  }): Promise<{ execution_id: string }>
  /** Runs one scenario of a finished execution again, its group whole: here,
   *  or in Docker as the execution's next attempt. */
  rerunScenario(
    executionId: string,
    scenarioId: string,
  ): Promise<{ execution_id: string }>
  /** Stops an execution: no next scenario is admitted. */
  cancelExecution(executionId: string): Promise<JsonObject>
  cancelRun(): Promise<JsonObject>
  subscribeRunChanges(
    handler: (payload: JsonObject) => void,
  ): Promise<() => void>
}

let bridge: DashboardDataBridge | null = null

export function installDashboardRuntimeConfig(runtime: RuntimeConfig) {
  bridge = makeBridge(runtime)
}

export async function getDashboardDataBridge(): Promise<DashboardDataBridge> {
  if (!bridge) throw new Error('Console dashboard has not been initialized')
  return bridge
}

function makeBridge(runtime: RuntimeConfig): DashboardDataBridge {
  const readCache = new Map<string, Promise<unknown>>()
  const call = async <T>(
    functionId: string,
    payload: JsonObject,
  ): Promise<T> => {
    try {
      const client = await getDashboardIiiClient()
      return await client.trigger<T>(functionId, payload)
    } catch (cause) {
      throw normalizeBridgeError(cause)
    }
  }
  const cachedCall = <T>(
    functionId: string,
    payload: JsonObject,
  ): Promise<T> => {
    const key = `${functionId}:${JSON.stringify(payload)}`
    const existing = readCache.get(key) as Promise<T> | undefined
    if (existing) return existing
    const pending = call<T>(functionId, payload).catch((cause) => {
      readCache.delete(key)
      throw cause
    })
    readCache.set(key, pending)
    return pending
  }
  return {
    listExecutions: (input = {}) =>
      call(runtime.functions.executions_list, input),
    getExecution: (executionId) =>
      call<ExecutionBundle>(runtime.functions.execution_get, {
        execution_id: executionId,
      }).then((bundle) => bundle.detail),
    getExecutionVerdict: (a, b) =>
      call(runtime.functions.execution_verdict, { a, b }),
    deleteExecution: (executionId) =>
      call(runtime.functions.execution_delete, {
        execution_id: executionId,
      }).then(() => undefined),
    renameExecution: (executionId, label) =>
      call(runtime.functions.execution_rename, {
        execution_id: executionId,
        label,
      }),
    readEvidence: (input) => call(runtime.functions.evidence_read, input),
    listGithubRuns: (page = 1) =>
      call(runtime.functions.github_runs_list, { page }),
    readGithubRunContracts: (runs) =>
      call(runtime.functions.github_run_contracts, {
        runs: runs.map(({ run_id, run_attempt }) => ({ run_id, run_attempt })),
      }),
    importGithubRun: (runId) =>
      call(runtime.functions.github_run_import, { run_id: runId }),
    listEvaluatedVersions: (input = {}) =>
      cachedCall(runtime.functions.evaluated_versions_list, input),
    listTests: (input = {}) => cachedCall(runtime.functions.tests_list, input),
    getTestVersion: (input) =>
      cachedCall(runtime.functions.test_version_get, input),
    getTestHistory: (input) =>
      cachedCall(
        runtime.functions.test_history_get,
        input as unknown as JsonObject,
      ),
    getTrends: (request) =>
      call(runtime.functions.trends_get, request as JsonObject),
    // Never cached: an import moves the overview.
    getReleaseOverview: () => call(runtime.functions.release_overview_get, {}),
    // Never cached either: it reads the same executions.
    getIntelligence: () => call(runtime.functions.intelligence_get, {}),
    compareVersions: (request) =>
      cachedCall(runtime.functions.version_compare, request),
    listSuites: () => call(runtime.functions.suites_list, {}),
    createSuite: (from, label = '') =>
      call(runtime.functions.suite_create, { from, label }),
    createSuiteOfTests: (tests, label) =>
      call(runtime.functions.suite_create, { tests, label }),
    updateSuite: (suiteId, changes) =>
      call(runtime.functions.suite_update, { ...changes, suite_id: suiteId }),
    deleteSuite: (suiteId) =>
      call(runtime.functions.suite_delete, { suite_id: suiteId }).then(
        () => undefined,
      ),
    listStacks: () => call(runtime.functions.stacks_list, {}),
    getGithubStatus: () => call(runtime.functions.github_status_get, {}),
    getCiSyncStatus: () => call(runtime.functions.ci_sync_status_get, {}),
    setCiSync: (enabled) => call(runtime.functions.ci_sync_set, { enabled }),
    checkCiSync: () => call(runtime.functions.ci_sync_check, {}),
    createStack: (from, label = '') =>
      call(runtime.functions.stack_create, { from, label }),
    createStackFromYaml: (label, yaml) =>
      call(runtime.functions.stack_create, { label, yaml }),
    listStackTemplates: (revision) =>
      call(
        runtime.functions.stack_templates_list,
        revision ? { revision } : {},
      ),
    previewStack: (yaml) => call(runtime.functions.stack_preview, { yaml }),
    listIiiReleases: (version) =>
      call(runtime.functions.iii_releases_list, version ? { version } : {}),
    resolveWorker: (worker) =>
      call(runtime.functions.worker_resolve, { worker }),
    updateStack: (stackId, changes) =>
      call(runtime.functions.stack_update, { ...changes, stack_id: stackId }),
    deleteStack: (stackId) =>
      call(runtime.functions.stack_delete, { stack_id: stackId }).then(
        () => undefined,
      ),
    listCredentials: () => call(runtime.functions.credentials_list, {}),
    // `secret`: a key the iii SDKs redact from the invocation payloads they
    // record in traces.
    setCredential: (name, value) =>
      call(runtime.functions.credential_set, { name, secret: value }),
    deleteCredential: (name) =>
      call(runtime.functions.credential_delete, { name }),
    getCatalog: (url) =>
      call(runtime.functions.catalog_get, url ? { url } : {}),
    startExecution: (request) =>
      call(runtime.functions.execution_start, request),
    rerunScenario: (executionId, scenarioId) =>
      call(runtime.functions.execution_slot_rerun, {
        execution_id: executionId,
        scenario_id: scenarioId,
      }),
    cancelExecution: (executionId) =>
      call(runtime.functions.execution_cancel, { execution_id: executionId }),
    cancelRun: () => call(runtime.functions.run_cancel, {}),
    subscribeRunChanges: async (handler) => {
      const client = await getDashboardIiiClient()
      const handlerId = 'iii::harness-e2e-dashboard::changed'
      const offHandler = client.on<JsonObject>(handlerId, (payload) => {
        readCache.clear()
        handler(payload)
      })
      // `output`: the handler takes the change the function returned. No
      // namespace: it resolves as the dashboard's calls do.
      const offObserver = client.observe(
        { function_id: runtime.functions.changed_trigger, deliver: 'output' },
        `${handlerId}::${client.browserId}`,
      )
      return () => {
        offObserver()
        offHandler()
      }
    },
  }
}

export function normalizeBridgeError(cause: unknown) {
  if (cause instanceof Error) return cause
  if (typeof cause === 'object' && cause !== null && 'message' in cause) {
    return new Error(String(cause.message))
  }
  return new Error(String(cause))
}
