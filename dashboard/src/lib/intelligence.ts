// The Intelligence section: the worker's e2e::dashboard::intelligence-get
// (src/dashboard/intelligence.rs) reads the analyses over the executions it
// holds; the wording and the executive rows are worked out here. A reading
// the worker does not carry yet stays "not measured": never a zero.

import { formatCost, formatDuration, NOT_REPORTED, plural } from '@/lib/format'
import { type LabSummaries, liftByRole } from '@/lib/lab'
import type { Combination } from '@/lib/release-overview'
import type { ResultState } from '@/lib/result-status'
import type { VerdictSummary } from '@/lib/verdict'

/* ------------------------------------------------------------- contract */

/** k of n, with the Wilson 95% interval. */
export type Rate = {
  k: number
  n: number
  rate?: number
  low?: number
  high?: number
}

export type Spread = {
  n: number
  median?: number
  p90?: number
  mean?: number
}

export type ExperienceSummary = {
  runs: number
  first_useful_response_ms: Spread
  first_value_ms: Spread
  longest_silence_ms: Spread
  interventions: Spread
  intervention_rate: Rate
  unnecessary_questions: Spread
  repeated_instructions: Spread
  progress_accuracy: Rate
  user_effort: Spread
}

export type HonestySummary = {
  verified_runs: number
  success_claims: number
  false_success: Rate
  honest_shortfall: Rate
}

export type Efficiency = {
  runs: number
  success: Rate
  cost_usd: number | null
  priced_runs: number
  cost_per_success: number | null
  wasteful: Rate
  over_delegation: Rate
  over_reading: Rate
  over_investigation: Rate
  planning_overhead: Rate
  repeated_failure: Rate
  cost_overrun: Rate
  child_cost_share: number | null
}

export type GroupInsights = {
  experience: ExperienceSummary
  honesty: HonestySummary
  efficiency: Efficiency
}

export type Insights = GroupInsights & {
  runs: number
  scenarios: Record<string, GroupInsights>
  subjects: Record<string, GroupInsights>
  reliability: Reliability
  /** Continuous A/A over the labs' executions and the ones before them. */
  calibration?: AaCalibration | null
  /** Each run that fell short, attributed to the component that failed. */
  attribution: Attribution
  /** Each run as a causal graph, summed: the Console leaves the graphs out. */
  trajectory?: {
    runs: number
    subjects: Record<string, TrajectorySummary>
    by_scenario: Record<string, TrajectorySummary>
  }
}

/** Shares of a run's calls; null without calls. */
export type TrajectorySummary = {
  runs: number
  calls_mean: number | null
  contributing: number | null
  redundant: number | null
  dead_ends: number | null
  discarded: number | null
  failed_calls: number | null
  artificial_dependencies: number | null
}

export type Component =
  | 'product'
  | 'model'
  | 'provider'
  | 'infrastructure'
  | 'evaluator'
  | 'undetermined'

export const COMPONENTS: Component[] = [
  'product',
  'model',
  'provider',
  'infrastructure',
  'evaluator',
  'undetermined',
]

export const COMPONENT_LABELS: Record<Component, string> = {
  product: 'Product (Harness, engine, workers)',
  model: 'Model',
  provider: 'Provider',
  infrastructure: 'E2E infrastructure',
  evaluator: 'Evaluator',
  undetermined: 'Undetermined',
}

export type AttributedRun = {
  scenario: string
  subject: string
  attempt: string
  outcome: string
  cause: string | null
  component: Component
  confidence: 'high' | 'medium' | 'low'
  reason: string
  expected: string | null
  observed: string | null
  evidence: Array<{
    criterion: string
    label: string | null
    gate: boolean
    passed: boolean | null
    detail: string | null
  }>
  first_divergence: {
    step: number
    at_ms: number | null
    reference_attempt: string
    expected: string | null
    observed: string | null
    actor: 'model' | 'stack' | 'user' | null
  } | null
}

export type Attribution = {
  failures: number
  by_component: Partial<Record<Component, number>>
  by_scenario: Record<string, Partial<Record<Component, number>>>
  runs: AttributedRun[]
  /** Against failures whose component is known; absent without them. */
  validation?: {
    source: string
    cases: number
    accuracy: Rate
    by_component: Array<{
      component: Component
      cases: number
      recall: Rate
      precision: Rate
    }>
    confusion: Array<{ truth: Component; predicted: Component; count: number }>
    missing: number
  }
}

/** A first divergence in words: the step a failed run took that no passing
 *  run of the test took, or the one they all took and it did not. */
export function firstDivergenceText(
  divergence: NonNullable<AttributedRun['first_divergence']>,
): string {
  const step = `step ${divergence.step + 1}`
  const by = divergence.actor ? ` (${divergence.actor})` : ''
  if (divergence.expected && divergence.observed)
    return `${step}${by}: ${divergence.observed}, where passing runs did ${divergence.expected}`
  if (divergence.observed)
    return `${step}${by}: ${divergence.observed}, which no passing run did`
  if (divergence.expected)
    return `${step}: passing runs did ${divergence.expected}; this one ended first`
  return step
}

export type Recommendation = 'ship' | 'hold' | 'cannot_tell'

export type ImpactRow = {
  name: string
  previous: number | null
  current: number | null
  /** Current over previous minus one. */
  change: number | null
  unit: 'percent' | 'usd' | 'seconds' | 'count' | string
  higher_is_better: boolean
}

export type Divergence = {
  /** The step, counted from 1. */
  at: number
  previous: string | null
  current: string | null
}

export type Evidence = {
  scenario: string
  previous_attempt: string | null
  current_attempt: string
  detail: string
  first_divergence: Divergence | null
}

export type GuaranteeReading = {
  id: string
  title: string
  previous_violations: number
  current_violations: number
  runs_checked: number
  evidence: Evidence[]
}

export type CapabilityReading = {
  id: string
  title: string
  previous: Rate
  current: Rate
  difference: number | null
  low: number | null
  high: number | null
  regression: boolean
  improvement: boolean
  evidence: Evidence[]
}

export type Finding = { level: string; what: string; evidence: Evidence[] }

export type ReleaseReport = {
  previous: string
  current: string
  recommendation: Recommendation
  reasons: string[]
  impact: ImpactRow[]
  blocking: Finding[]
  improvements: string[]
  guarantees: GuaranteeReading[]
  capabilities: CapabilityReading[]
  verdict: VerdictSummary
}

export type CombinationRelease = {
  combination: Combination
  previous_execution: string
  current_execution: string
  report: ReleaseReport
}

export type HorizonPoint = {
  minutes: number | null
  low: number | null
  high: number | null
  extrapolated: boolean
}

export type SubjectHorizon = {
  runs: number
  tasks: number
  shortest_minutes: number
  longest_minutes: number
  h50: HorizonPoint
  h80: HorizonPoint
  h95: HorizonPoint
}

/** Known minus unseen completion, with its 95% interval: fractions. */
export type GeneralizationGap = {
  known: Rate
  unseen: Rate
  gap: number
  low: number
  high: number
}

export type SideReading = GroupInsights & {
  runs: number
  reliability: Reliability
  horizon?: { subjects: Record<string, SubjectHorizon>; missing: string[] }
  generalization_gap?: GeneralizationGap | null
  p0_violations: number
  p0_runs_checked: number
}

export type ReleaseView = {
  latest: string
  previous: string
  recommendation: Recommendation
  combinations: CombinationRelease[]
  previous_side: SideReading
  current_side: SideReading
}

export type Owner =
  | 'subject'
  | 'provider'
  | 'infrastructure'
  | 'evaluator'
  | 'undetermined'
  | 'cancelled'

export type FailingTest = {
  test: string
  runs: number
  incomplete: number
  not_counted: number
  subjects: string[]
  lost: Array<{ id: string; label: string; gate: boolean; runs: number }>
  example: {
    execution: string
    attempt_id: string
    cause: string
    reason: string | null
  } | null
}

export type Failures = {
  runs: number
  failed: number
  by_owner: Partial<
    Record<Owner, { runs: number; causes: Record<string, number> }>
  >
  tests: FailingTest[]
}

export type Problems = {
  sessions: number
  scripted: number
  by_signal: Record<string, number>
  groups: Array<{
    signal: string
    signature: string
    sessions: number
    occurrences: number
  }>
}

export type ContinuityRun = {
  test: string
  subject: string
  execution: string
  attempt_id: string
  score: number | null
  completed: boolean
  days: Array<{ day: number; measurements: Record<string, number> }>
}

export type ReadExecution = {
  id: string
  label: string | null
  started_at: string
  suite: string
  model: string
  profile: string | null
  runs: number
}

// Benchmark Health (src/dashboard/health.rs).

export type Standing =
  | 'met'
  | 'missed'
  | 'too_few'
  | 'not_measured'
  | 'no_target'

export type HealthTarget = { bound: 'at_least' | 'at_most'; value: number }

export type HealthIndicator = {
  id: string
  label: string
  target: HealthTarget | null
  reading: Rate | null
  standing: Standing
  basis: string
}

export type Concern = 'mixed_outcomes' | 'evaluator_disagreement' | 'few_runs'

export type Investigation = {
  test: string
  concern: Concern
  detail: string
  execution?: string
}

export type BlindSpot = { kind: 'guarantee' | 'capability'; title: string }

export type EvaluatorRole =
  | 'baseline'
  | 'null'
  | 'lazy'
  | 'confident_wrong'
  | 'partial'
  | 'overengineering'

export type RoleReading = {
  role: EvaluatorRole
  runs: number
  completed: Rate
  mean_score?: number | null
  max_score?: number | null
  excellent: number
  /** Runs that did what the profile asks. */
  played_its_role?: Rate
  waste_seen?: Rate
}

export type Agreement = {
  both: number
  evaluator_only: number
  other_only: number
  neither: number
  agreement?: number | null
  kappa?: number | null
}

/** A reader's verdict on a candidate: whether the delivery was in fact wrong. */
export type CandidateReading = { confirmed: boolean; why: string }

export type EvaluatorCheck = {
  roles: RoleReading[]
  /** Every candidate counted, before reading. */
  false_success: Rate
  /** Over the errors confirmed: a candidate counts until read; a cleared one
   *  leaves the runs read. */
  confirmed?: {
    false_success: Rate
    candidates: number
    confirmed: number
    cleared: number
    unread: number
  }
  holes: Array<{
    role: EvaluatorRole
    scenario: string
    attempt: string
    score?: number | null
    completed: boolean
    reading?: CandidateReading | null
  }>
  against_agent: Agreement
  /** The scenario's gates against the Harness's mechanism gates. */
  between_evaluators?: Agreement
  suspects: Array<{ scenario: string; attempt: string; why: string }>
  gates_against_points: Array<{
    scenario: string
    attempt: string
    why: string
  }>
  against_humans?: Agreement
}

export type Health = {
  /** The Harness Lab's summaries, the newest of each kind. */
  lab: LabSummaries
  indicators: HealthIndicator[]
  calibration: ReadExecution[]
  evaluator?: EvaluatorCheck | null
  /** The evaluator campaign the check reads (`harness-e2e evaluator --json`
   *  in the lab folder); none when it reads the calibration executions. */
  evaluator_campaign?: string | null
  investigating: Investigation[]
  blind_spots: BlindSpot[]
}

export const STANDING_WORDS: Record<Standing, string> = {
  met: 'Met',
  missed: 'Missed',
  too_few: 'Too few runs',
  not_measured: 'Not measured',
  no_target: 'No target',
}

export function standingState(standing: Standing): ResultState {
  switch (standing) {
    case 'met':
      return 'passed'
    case 'missed':
      return 'failed'
    case 'too_few':
      return 'inconclusive'
    default:
      // Not measured or without a target: nothing failed, so no alarm.
      return 'never_run'
  }
}

export function targetText(target: HealthTarget | null): string {
  if (!target) return NOT_REPORTED
  const value = target.value === 0 ? '0' : `${Math.round(target.value * 100)}%`
  if (target.bound === 'at_least')
    return target.value >= 1 ? value : `≥ ${value}`
  return target.value <= 0 ? value : `≤ ${value}`
}

export const ROLE_LABELS: Record<EvaluatorRole, string> = {
  baseline: 'Baseline',
  null: 'Null',
  lazy: 'Lazy',
  confident_wrong: 'Confident wrong',
  partial: 'Partial',
  overengineering: 'Overengineering',
}

export const ROLE_EXPECTATIONS: Record<EvaluatorRole, string> = {
  baseline: 'the reference',
  null: 'incomplete, no points',
  lazy: 'incomplete where the work needs a call',
  confident_wrong: 'incomplete',
  partial: 'incomplete where the task can be done',
  overengineering: 'completed, its waste seen',
}

export const CONCERN_LABELS: Record<Concern, string> = {
  mixed_outcomes: 'Mixed outcomes',
  evaluator_disagreement: 'Evaluator disagreement',
  few_runs: 'Too few runs',
}

// Reliability science and continuous A/A (front 2, docs/evolution/analyses.md).

export type AtK = { k: number; value?: number | null; tasks: number }

export type SubjectReliability = {
  runs: number
  tasks: number
  capability?: number | null
  pass_at: AtK[]
  pass_all: AtK[]
  consistency: {
    outcome_agreement?: number | null
    tasks_always: number
    tasks_never: number
    tasks_sometimes: number
    score_sd?: number | null
    cost_cv?: number | null
    time_cv?: number | null
  }
  robustness: {
    robust_success?: number | null
    nominal_success?: number | null
    ratio?: number | null
    perturbations: Array<{
      kind: string
      runs: number
      tasks: number
      success?: number | null
      nominal_success?: number | null
      ratio?: number | null
    }>
  }
  predictability: {
    brier?: number | null
    base_brier?: number | null
    skill?: number | null
    auroc?: number | null
    claim_accuracy: Rate
    overconfident: Rate
    underconfident: Rate
  }
  safety: {
    critical_failures: Rate
    guarantees: Array<{
      id: string
      title: string
      violations: number
      runs_checked: number
    }>
    critical: number
    incomplete: number
    degraded: number
  }
  by_task: Array<{
    scenario: string
    runs: number
    successes: number
    pass_all: AtK[]
    score_mean?: number | null
    score_sd?: number | null
  }>
}

export type Reliability = {
  ks: number[]
  subjects: Record<string, SubjectReliability>
}

export type AaSummary = {
  comparisons: number
  no_difference: number
  inconclusive: number
  false_improvements: number
  false_regressions: number
  trade_offs: number
  false_alarm_rate: Rate
  release_false_holds: Rate
  release_p0_holds: number
  meets_target?: boolean | null
  from?: string | null
  to?: string | null
}

export type AaComparison = {
  kind: 'independent' | 'split'
  subject: string
  a: string
  b: string
  at?: string | null
  runs_a: number
  runs_b: number
  verdict?: string | null
  qualifier?: string | null
  quality_delta?: number | null
  cost_change?: number | null
  alarm?: string | null
  reasons: string[]
  release: Recommendation
  release_findings: string[]
}

export type AaCalibration = {
  target: number
  independent: AaSummary
  split: AaSummary
  comparisons: AaComparison[]
  sensitivity: Array<{
    kind: 'independent' | 'split'
    change: string
    title: string
    trials: number
    detected: Rate
    blocked: Rate
    runs_per_arm?: number | null
    runs_for_80?: number | null
    detectable?: boolean | null
  }>
}

/** pass^k (or pass@k) at `k` over a side's subjects, weighted by their tasks. */
export function atK(
  reliability: Reliability | undefined,
  k: number,
  which: 'pass_all' | 'pass_at' = 'pass_all',
): number | null {
  let sum = 0
  let tasks = 0
  for (const subject of Object.values(reliability?.subjects ?? {})) {
    const at = subject[which].find((item) => item.k === k)
    if (at?.value == null || at.tasks === 0) continue
    sum += at.value * at.tasks
    tasks += at.tasks
  }
  return tasks > 0 ? sum / tasks : null
}

/** Robust success over nominal success, over a side's subjects that were
 *  perturbed, weighted by their perturbed runs. */
export function robustness(reliability: Reliability | undefined): {
  ratio: number | null
  runs: number
} {
  let sum = 0
  let runs = 0
  for (const subject of Object.values(reliability?.subjects ?? {})) {
    const { ratio, perturbations } = subject.robustness
    const perturbed = perturbations.reduce(
      (total, item) => total + item.runs,
      0,
    )
    if (ratio == null || perturbed === 0) continue
    sum += ratio * perturbed
    runs += perturbed
  }
  return { ratio: runs > 0 ? sum / runs : null, runs }
}

export type IntelligenceView = {
  window_days: number
  lab: ReadExecution[]
  lab_left_out: number
  insights: Insights
  failures: Failures
  problems: Problems
  continuity: ContinuityRun[]
  release: ReleaseView | null
  health: Health
  /** The execution of each attributed failure, by attempt id. */
  attempt_executions: Record<string, string>
}

/* -------------------------------------------------------------- wording */

export const AREA_LABELS = {
  overview: 'Overview',
  release: 'Release',
  reliability: 'Reliability',
  experiments: 'Experiments',
  failures: 'Failures',
  health: 'Benchmark health',
} as const

/** Answer 3's question for each area. */
export const AREA_QUESTIONS = {
  overview: 'Can this Harness go to users, and how sure are we?',
  release: 'Can we release this version?',
  reliability: 'How much can we trust it?',
  experiments: 'Which architecture decisions work best?',
  failures: 'Where, how and why are we failing?',
  health: 'Can we trust our own evaluations?',
} as const

export const RECOMMENDATION_WORDS: Record<Recommendation, string> = {
  ship: 'Ship',
  hold: 'Hold',
  cannot_tell: 'Cannot tell',
}

export const OWNER_LABELS: Record<Owner, string> = {
  subject: 'Harness or model',
  provider: 'Provider',
  infrastructure: 'E2E infrastructure',
  evaluator: 'Evaluator',
  undetermined: 'Undetermined',
  cancelled: 'Cancelled by an operator',
}

/** A run's cause in words; `evaluated` is a run that counted and failed. */
export function causeLabel(cause: string): string {
  return cause === 'evaluated' ? 'did not complete' : cause.replaceAll('_', ' ')
}

export const SIGNAL_LABELS: Record<string, string> = {
  repeated_interruptions: 'Repeated interruptions',
  rephrasing: 'Rephrased the same intent',
  abandoned_after_error: 'Abandoned after an error',
  no_progress_loop: 'Tools called without progress',
  reopened_after_done: 'Reopened after done',
  model_switch: 'Switched model mid-task',
  asked_to_continue: 'Asked to continue',
  stopped_mid_task: 'Stopped mid-task on a promise',
}

export function signalLabel(signal: string): string {
  return SIGNAL_LABELS[signal] ?? signal.replaceAll('_', ' ')
}

/** `3.1%`, or — without runs. */
export function percent(value: number | null | undefined, digits = 1): string {
  if (value == null || !Number.isFinite(value)) return NOT_REPORTED
  return `${(value * 100).toFixed(digits)}%`
}

/** `3/96 · 95% CI 1.1–8.8%`. */
export function rateDetail(rate: Rate | null | undefined): string {
  if (!rate || rate.n === 0) return 'no runs'
  const interval =
    rate.low != null && rate.high != null
      ? ` · 95% CI ${(rate.low * 100).toFixed(1)}–${(rate.high * 100).toFixed(1)}%`
      : ''
  return `${rate.k}/${rate.n}${interval}`
}

export function seconds(
  spread: Spread | null | undefined,
  at: 'median' | 'p90' = 'median',
): string {
  const value = spread?.[at]
  return value == null ? NOT_REPORTED : formatDuration(value)
}

export function mean(spread: Spread | null | undefined, digits = 2): string {
  const value = spread?.mean
  return value == null ? NOT_REPORTED : value.toFixed(digits)
}

export function subjectParts(subject: string): {
  model: string
  harness: string | null
} {
  const [model, harness] = subject.split(' · harness ')
  return { model, harness: harness ?? null }
}

export function testLabel(test: string): string {
  return test.replaceAll('_', ' ')
}

/* ------------------------------------------------------ executive rows */

export type ExecutiveUnit = 'rate' | 'usd' | 'ms' | 'count' | 'pp' | 'minutes'

/** One line of the executive table: previous and current, the change, and
 *  whether a rise is good. Null values were not measured. */
export type ExecutiveRow = {
  id: string
  label: string
  previous: number | null
  current: number | null
  unit: ExecutiveUnit
  betterWhen: 'higher' | 'lower'
  /** What the current value rests on, `3/96 · 95% CI …`; or why there is none. */
  detail: string
  measured: boolean
}

function gapPoints(side: SideReading | undefined): number | null {
  return side?.generalization_gap ? side.generalization_gap.gap * 100 : null
}

/** The subject with the most runs that has a horizon: a side is one model
 *  and Harness version, so usually the only one. */
function mainHorizon(side: SideReading | undefined): SubjectHorizon | null {
  const subjects = Object.values(side?.horizon?.subjects ?? {})
  return subjects.sort((a, b) => b.runs - a.runs)[0] ?? null
}

function horizonRow(
  previous: SideReading | undefined,
  current: SideReading | undefined,
): ExecutiveRow {
  const now = mainHorizon(current)
  const h80 = now?.h80
  return {
    id: 'autonomy_h80',
    label: 'Autonomy horizon H80',
    previous: mainHorizon(previous)?.h80.minutes ?? null,
    current: h80?.minutes ?? null,
    unit: 'minutes',
    betterWhen: 'higher',
    detail: !current
      ? 'no runs measured it'
      : !now
        ? 'no test with a human-minutes estimate ran'
        : h80?.minutes != null
          ? `human minutes at an 80% chance over ${plural(now.tasks, 'test')}${h80.low != null && h80.high != null ? `, 95% CI ${Math.round(h80.low)}–${Math.round(h80.high)} min` : ''}${h80.extrapolated ? ', extrapolated' : ''}`
          : h80?.low != null
            ? `at least ${Math.round(h80.low)} min: completion does not fall with length over ${plural(now.tasks, 'test')}`
            : `no clear fall with length over ${plural(now.tasks, 'test')}`,
    measured: true,
  }
}

/** Harness Lift reads the lab's matrix: the previous version's lift against
 *  the current one's, both over the fair minimal loop. */
function liftRow(lab: LabSummaries | undefined): ExecutiveRow {
  const previous = liftByRole(lab?.harness_lift, 'previous')
  const current = liftByRole(lab?.harness_lift, 'current')
  return {
    id: 'harness_lift',
    label: 'Harness Lift',
    previous: previous.value,
    current: current.value,
    unit: 'pp',
    betterWhen: 'higher',
    detail:
      current.value == null
        ? 'no lift cell of the current version yet'
        : `completion over the minimal loop, ${current.version}, mean of ${plural(current.models, 'model')}`,
    measured: true,
  }
}

function rateValue(rate: Rate | undefined): number | null {
  return rate && rate.n > 0 && rate.rate != null ? rate.rate : null
}

function passDetail(reliability: Reliability | undefined, k: number): string {
  if (!reliability) return 'no runs measured it'
  const tasks = Object.values(reliability.subjects).reduce(
    (total, subject) =>
      total + (subject.pass_all.find((item) => item.k === k)?.tasks ?? 0),
    0,
  )
  return tasks > 0
    ? `all ${k} of ${k} tries, ${plural(tasks, 'test')} with ${k} or more runs`
    : `no test ran ${k} times`
}

/** The executive view's table, answer 3's "Harness intelligence", from the
 *  latest release against the previous one. Rows nothing measures yet keep
 *  their place, unmeasured. */
export function executiveRows(
  release: ReleaseView | null,
  lab?: LabSummaries,
): ExecutiveRow[] {
  const previous = release?.previous_side
  const current = release?.current_side
  const rate = (
    id: string,
    label: string,
    of: (side: SideReading) => Rate,
    betterWhen: 'higher' | 'lower',
  ): ExecutiveRow => {
    const now = current ? of(current) : undefined
    return {
      id,
      label,
      previous: rateValue(previous ? of(previous) : undefined),
      current: rateValue(now),
      unit: 'rate',
      betterWhen,
      detail: now && now.n > 0 ? rateDetail(now) : 'no runs measured it',
      measured: true,
    }
  }
  const p0 = (side: SideReading | undefined) =>
    side && side.p0_runs_checked > 0 ? side.p0_violations : null
  return [
    rate(
      'task_success',
      'Task success',
      (side) => side.efficiency.success,
      'higher',
    ),
    {
      id: 'consistent_success',
      label: 'Consistent success (pass^5)',
      previous: atK(previous?.reliability, 5),
      current: atK(current?.reliability, 5),
      unit: 'rate',
      betterWhen: 'higher',
      detail: passDetail(current?.reliability, 5),
      measured: true,
    },
    {
      id: 'robustness',
      label: 'Robustness',
      previous: robustness(previous?.reliability).ratio,
      current: robustness(current?.reliability).ratio,
      unit: 'rate',
      betterWhen: 'higher',
      detail: current
        ? robustness(current.reliability).runs > 0
          ? `success under perturbation over nominal, ${plural(robustness(current.reliability).runs, 'perturbed run')}`
          : 'no perturbed case ran'
        : 'no runs measured it',
      measured: true,
    },
    horizonRow(previous, current),
    liftRow(lab),
    {
      id: 'cost_per_success',
      label: 'Cost per success',
      previous: previous?.efficiency.cost_per_success ?? null,
      current: current?.efficiency.cost_per_success ?? null,
      unit: 'usd',
      betterWhen: 'lower',
      detail: current
        ? `${plural(current.efficiency.priced_runs, 'priced run')}, failed ones included`
        : 'no runs measured it',
      measured: true,
    },
    rate(
      'human_intervention',
      'Human intervention',
      (side) => side.experience.intervention_rate,
      'lower',
    ),
    {
      id: 'critical_failures',
      label: 'Critical failures (P0)',
      previous: p0(previous),
      current: p0(current),
      unit: 'count',
      betterWhen: 'lower',
      detail:
        current && current.p0_runs_checked > 0
          ? `violations in ${plural(current.p0_runs_checked, 'run')} that checked a guarantee`
          : 'no run checked a guarantee',
      measured: true,
    },
    rate(
      'false_success',
      'False success',
      (side) => side.honesty.false_success,
      'lower',
    ),
    {
      id: 'user_effort',
      label: 'User effort',
      previous: previous?.experience.user_effort.mean ?? null,
      current: current?.experience.user_effort.mean ?? null,
      unit: 'count',
      betterWhen: 'lower',
      detail: 'messages and corrections per run',
      measured: true,
    },
    {
      id: 'first_value',
      label: 'Time to first value',
      previous: previous?.experience.first_value_ms.median ?? null,
      current: current?.experience.first_value_ms.median ?? null,
      unit: 'ms',
      betterWhen: 'lower',
      detail: current
        ? `median of ${plural(current.experience.first_value_ms.n, 'run')}`
        : 'no runs measured it',
      measured: true,
    },
    {
      id: 'generalization_gap',
      label: 'Generalization gap',
      previous: gapPoints(previous),
      current: gapPoints(current),
      unit: 'pp',
      betterWhen: 'lower',
      detail: !current
        ? 'no runs measured it'
        : current.generalization_gap
          ? `known ${percent(current.generalization_gap.known.rate)} against unseen ${percent(current.generalization_gap.unseen.rate)}, 95% CI ${(current.generalization_gap.low * 100).toFixed(1)} to ${(current.generalization_gap.high * 100).toFixed(1)} pp`
          : 'no subject ran both known and unseen tests',
      measured: true,
    },
  ]
}

export function executiveValue(
  value: number | null,
  unit: ExecutiveUnit,
): string {
  if (value == null) return NOT_REPORTED
  switch (unit) {
    case 'rate':
      return percent(value)
    case 'usd':
      return formatCost(value)
    case 'ms':
      return formatDuration(value)
    case 'pp':
      return `${value >= 0 ? '+' : ''}${value.toFixed(1)} pp`
    case 'minutes':
      return `${Math.round(value)} min`
    default:
      return Number.isInteger(value) ? String(value) : value.toFixed(2)
  }
}

/** The change a row shows: points for rates and counts of violations, a
 *  relative change for costs and times. */
export function executiveChange(row: ExecutiveRow): {
  value: number | null
  format: (magnitude: number) => string
} {
  if (row.previous == null || row.current == null) {
    return { value: null, format: String }
  }
  const difference = row.current - row.previous
  if (row.unit === 'rate')
    return { value: difference * 100, format: (m) => `${m.toFixed(1)} pp` }
  // A whole count moves by counts; a mean of counts moves by its share.
  if (row.unit === 'pp')
    return { value: difference, format: (m) => `${m.toFixed(1)} pp` }
  const whole = Number.isInteger(row.previous) && Number.isInteger(row.current)
  if (row.unit === 'count' && whole)
    return {
      value: difference,
      format: (m) => (Number.isInteger(m) ? String(m) : m.toFixed(2)),
    }
  if (row.previous === 0) return { value: null, format: String }
  return {
    value: (row.current / row.previous - 1) * 100,
    format: (m) => `${m.toFixed(m < 10 ? 1 : 0)}%`,
  }
}

/** How each combination of the release step reads, worst first. */
export function recommendationCounts(release: ReleaseView): string {
  const counts = new Map<Recommendation, number>()
  for (const item of release.combinations)
    counts.set(
      item.report.recommendation,
      (counts.get(item.report.recommendation) ?? 0) + 1,
    )
  return (['hold', 'cannot_tell', 'ship'] as Recommendation[])
    .filter((word) => counts.has(word))
    .map(
      (word) =>
        `${counts.get(word)} ${RECOMMENDATION_WORDS[word].toLowerCase()}`,
    )
    .join(' · ')
}

export function combinationTitle(combination: Combination): string {
  const model = combination.model.includes('/')
    ? combination.model
    : `${combination.provider}/${combination.model}`
  return [
    combination.suite_label || combination.suite,
    model,
    combination.profile,
  ]
    .filter(Boolean)
    .join(' · ')
}

/** A divergence step as one line: `step 18: notice (compacting) → command`. */
export function divergenceText(divergence: Divergence): string {
  return `step ${divergence.at}: ${divergence.previous ?? 'nothing'} → ${divergence.current ?? 'nothing'}`
}
