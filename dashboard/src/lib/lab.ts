// The Harness Lab's summaries (front 3, docs/evolution/lab.md): the worker
// hands over the newest file of each kind from its runs folder's lab
// directory as written; the shapes below are the parts the Console reads.

import type { Rate } from '@/lib/intelligence'
import type { ResultState } from '@/lib/result-status'

/** A difference with its 95% bootstrap interval; `ci95` null without a sample. */
export type Effect = { value: number; ci95: [number, number] | null }

export type ArmSummary = {
  runs: number
  counted: number
  excluded_causes?: Record<string, number>
  completion: Rate
  score: number | null
  cost_usd: number | null
  cost_per_success_usd?: number | null
  wall_s: number | null
}

export type Campaign = {
  runs?: number
  cost_usd?: number | null
  priced_runs?: number
  wall_s?: number
}

type Model = { provider: string; model: string } | string | null

export type LabEntry = {
  id: string
  bug_title?: string
  title?: string
  expect?: string
  critical?: boolean
  category?: string
  scenarios?: string[]
  outcome: string
  checked_criteria?: string[]
  error?: string
}

export type DefectSummary = {
  kind: 'historical_regressions' | 'mutations'
  generated_at?: string
  model?: Model
  runs_per_arm?: number
  campaign?: Campaign
  entries?: LabEntry[]
}

export type AblationSummary = {
  kind: 'ablation'
  generated_at?: string
  model?: Model
  runs_per_scenario?: number
  scenarios?: string[]
  components?: Array<{ id: string; switch: string; title: string }>
  campaign?: Campaign
  configs: Array<{
    id: string
    off: string[]
    summary: ArmSummary | null
    effect?: {
      completion_pp: Effect
      score_points: Effect
      cost_relative: Effect
    } | null
    verdict?: { verdict: string; qualifier?: string | null } | null
  }>
  interactions?: Array<{
    components: string[]
    outcome?: string
    interaction_pp?: Effect
  }>
}

export type LiftCell = {
  arm: string
  model: string
  version: string
  role: 'current' | 'experimental' | 'previous'
  profile: string
  budget: string
  summary: ArmSummary | null
  lift?: { completion_pp: Effect; cost_relative: Effect } | null
  pareto: boolean | null
}

export type LiftSummary = {
  kind: 'harness_lift'
  generated_at?: string
  runs_per_scenario?: number
  scenarios?: string[]
  models?: string[]
  campaign?: Campaign
  cells: LiftCell[]
  pareto?: { keys: string[]; frontier: string[]; unpriced?: string[] }
}

export type ForkingSummary = {
  kind: 'execution_forking'
  generated_at?: string
  model?: Model
  task?: { name: string; checks: string[]; description?: string }
  trunks?: unknown[]
  campaign?: { trunks: number; continuations: number; cost_usd: number }
  variants: Array<{
    id: string
    question: string
    fork_point: string
    model: string
    success: Rate
    cost_usd: number | null
    vs_original_pp?: Effect | null
    answer?: string | null
  }>
  shared_bank_pass?: { note?: string } | null
}

export type LabSummaries = {
  historical_regressions?: DefectSummary
  mutations?: DefectSummary
  ablation?: AblationSummary
  harness_lift?: LiftSummary
  execution_forking?: ForkingSummary
}

export function modelName(model: Model | undefined): string {
  if (!model) return 'model unknown'
  return typeof model === 'string' ? model : `${model.provider}/${model.model}`
}

/** `+25.0 pp (16.7 to 33.3)`; a relative effect reads in percent. */
export function effectText(
  effect: Effect | null | undefined,
  unit: 'pp' | 'points' | 'relative',
): string {
  if (!effect) return '—'
  const scale = unit === 'relative' ? 100 : 1
  const suffix = unit === 'relative' ? '%' : unit === 'pp' ? ' pp' : ''
  const one = (value: number) =>
    `${value * scale > 0 ? '+' : ''}${(value * scale).toFixed(1)}${suffix}`
  if (!effect.ci95) return one(effect.value)
  const [low, high] = effect.ci95
  return `${one(effect.value)} (${(low * scale).toFixed(1)} to ${(high * scale).toFixed(1)})`
}

/** Whether an effect's interval leaves zero: what a reader can act on. */
export function effectClears(effect: Effect | null | undefined): boolean {
  return Boolean(effect?.ci95 && (effect.ci95[0] > 0 || effect.ci95[1] < 0))
}

export const LAB_OUTCOMES: Record<string, string> = {
  detected: 'Detected',
  caught: 'Caught',
  missed: 'Missed',
  wrong_reason: 'Red for another reason',
  inconclusive: 'Inconclusive',
  not_run: 'Not run',
}

export function labOutcomeState(outcome: string): ResultState {
  if (outcome === 'detected' || outcome === 'caught') return 'passed'
  if (outcome === 'missed' || outcome === 'wrong_reason') return 'failed'
  if (outcome === 'inconclusive') return 'inconclusive'
  return 'never_run'
}

/** Harness Lift for the executive table: the mean, over models, of the
 *  completion lift of the full profile at the default budget, for the
 *  version in each role. */
export function liftByRole(
  lift: LiftSummary | undefined,
  role: LiftCell['role'],
): { value: number | null; models: number; version: string | null } {
  const cells = (lift?.cells ?? []).filter(
    (cell) =>
      cell.role === role &&
      cell.profile === 'full' &&
      cell.budget === 'default' &&
      cell.lift?.completion_pp,
  )
  if (cells.length === 0) return { value: null, models: 0, version: null }
  const total = cells.reduce(
    (sum, cell) => sum + (cell.lift?.completion_pp.value ?? 0),
    0,
  )
  return {
    value: total / cells.length,
    models: cells.length,
    version: cells[0].version,
  }
}
