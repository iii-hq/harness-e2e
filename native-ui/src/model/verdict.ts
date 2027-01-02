/**
 * One answer, one vocabulary. Every screen says better, worse, no change, not
 * sure yet or can't compare with the same word, colour and mark, read from the
 * worker's verdict (the rule of `harness-e2e compare`, src/verdict.rs). The
 * worker's own sentences stay, one layer down, in "How it was decided".
 */

import type { BadgeVariant, Hue, IconName, Tone } from '@iii-dev/native-ui'
import { arr, each, num, obj, str, strs } from './json'
import { duration, grouped, percent, plural, points, relative, usd } from './words'

export type VerdictState = 'better' | 'no_difference' | 'worse' | 'cannot_tell'
/** A verdict, or `none` when the two sides could not be compared at all. */
export type Mark = VerdictState | 'none'

export interface Look {
  word: string
  /** What it means, in a few words. */
  meaning: string
  tone: Tone
  icon: IconName
  hue: Hue
  badge: BadgeVariant
}

export const LOOK: Record<Mark, Look> = {
  better: {
    word: 'Better',
    meaning: 'The score went up and the cost did not',
    tone: 'success',
    icon: 'arrow-up',
    hue: 'green',
    badge: 'ok',
  },
  worse: {
    word: 'Worse',
    meaning: 'The score fell beyond the margin, or the cost rose',
    tone: 'danger',
    icon: 'arrow-down',
    hue: 'rose',
    badge: 'alert',
  },
  no_difference: {
    word: 'No change',
    meaning: 'Score and cost both within the margin',
    tone: 'secondary',
    icon: 'minus',
    hue: 'none',
    badge: 'default',
  },
  cannot_tell: {
    word: 'Not sure yet',
    meaning: 'The runs so far do not settle it',
    tone: 'warning',
    icon: 'circle-dashed',
    hue: 'amber',
    badge: 'warn',
  },
  none: {
    word: "Can't compare",
    meaning: 'No test ran on both sides the same way',
    tone: 'muted',
    icon: 'ban',
    hue: 'none',
    badge: 'default',
  },
}

/** Worst first: the order a list of verdicts is read in, and the one a group takes. */
const RANK: Record<Mark, number> = {
  worse: 0,
  cannot_tell: 1,
  none: 2,
  no_difference: 3,
  better: 4,
}
export const byConcern = (a: Mark, b: Mark): number => RANK[a] - RANK[b]

/** What a group of verdicts says as one: one worse makes it worse, as one hold holds a release. */
export function overall(marks: readonly Mark[]): Mark {
  const compared = marks.filter((m) => m !== 'none')
  if (!compared.length) return 'none'
  if (compared.includes('worse')) return 'worse'
  if (compared.includes('cannot_tell')) return 'cannot_tell'
  if (compared.includes('better')) return 'better'
  return 'no_difference'
}

const QUALIFIER: Record<string, string> = {
  lost_runs: 'Too many runs were lost to the test infrastructure',
  test_inferior: 'One test got clearly worse on its own',
  fewer_completed: 'Fewer runs completed',
  quality_fell: 'The score fell',
  trade_off: 'A better score, at a higher cost',
}

export interface Quality {
  state: string
  a: number
  b: number
  delta: number
  tests: number
}

export interface Cost {
  state: string
  a: number
  b: number
  relative: number
}

export interface Repetitions {
  have: { a: number; b: number }
  needed: number | null
  missing: number | null
  moreThan: number | null
  settles: string[]
}

/** The worker's verdict on two sides: a release step's (calibrated) or two executions'. */
export interface Summary {
  mark: Mark
  qualifier: string | null
  /** Why there is no verdict, in the worker's words. */
  unavailable: string | null
  reasons: string[]
  warnings: string[]
  quality: Quality | null
  cost: Cost | null
  repetitions: Repetitions
  margin: number
  equivalence: number
  permutations: number
}

const VERDICTS = new Set<string>(['better', 'no_difference', 'worse', 'cannot_tell'])

export function readSummary(value: unknown): Summary | null {
  const o = obj(value)
  if (!o) return null
  const verdict = str(o.verdict)
  const q = obj(o.quality)
  const c = obj(o.cost)
  const r = obj(o.repetitions)
  const have = obj(r?.have)
  const rule = obj(o.rule)
  const quality =
    q && num(q.a) !== null && num(q.b) !== null
      ? {
          state: str(q.state) ?? 'inconclusive',
          a: num(q.a) ?? 0,
          b: num(q.b) ?? 0,
          delta: num(q.delta) ?? (num(q.b) ?? 0) - (num(q.a) ?? 0),
          tests: num(q.tests) ?? 0,
        }
      : null
  const cost =
    c && num(c.a) !== null && num(c.b) !== null
      ? {
          state: str(c.state) ?? 'inconclusive',
          a: num(c.a) ?? 0,
          b: num(c.b) ?? 0,
          relative: num(c.relative) ?? 0,
        }
      : null
  return {
    mark: verdict && VERDICTS.has(verdict) ? (verdict as VerdictState) : 'none',
    qualifier: str(o.qualifier),
    unavailable: str(o.unavailable),
    reasons: strs(o.reasons),
    warnings: strs(o.warnings),
    quality,
    cost,
    repetitions: {
      have: { a: num(have?.a) ?? 0, b: num(have?.b) ?? 0 },
      needed: num(r?.needed),
      missing: num(r?.missing),
      moreThan: num(r?.more_than),
      settles: strs(r?.settles),
    },
    margin: num(rule?.margin) ?? 5,
    equivalence: num(rule?.equivalence) ?? 0.05,
    permutations: num(rule?.permutations) ?? 10_000,
  }
}

/** The qualifier in plain words, or null. */
export const qualifierText = (s: Summary): string | null => (s.qualifier ? (QUALIFIER[s.qualifier] ?? null) : null)

/** One line under the verdict: what moved, in the units people read. */
export function verdictLine(s: Summary): string {
  const parts: string[] = []
  if (s.quality) {
    const d = s.quality.delta
    parts.push(Math.abs(d) < 0.05 ? 'Same score' : `Score ${points(d)}`)
  }
  if (s.cost) {
    const r = relative(s.cost.relative)
    parts.push(r === 'same' ? 'same cost' : `cost ${r}`)
  }
  if (!parts.length) return s.unavailable ? plainUnavailable(s.unavailable) : 'Nothing measured on both sides'
  return parts.join(' \u00b7 ')
}

/** What would settle a verdict that is not sure yet, or null when nothing more is needed. */
export function nextStep(s: Summary): string | null {
  if (s.mark !== 'cannot_tell' && s.mark !== 'none') return null
  const r = s.repetitions
  if (r.missing && r.missing > 0) return `${plural(r.missing, 'more run')} per test on each side would settle it`
  if (r.moreThan) return `Over ${r.moreThan} runs per test would be needed: the difference is too small to see`
  if (s.qualifier === 'lost_runs') return 'Run again: too many runs failed for reasons outside the Harness'
  if (s.unavailable && /one run per test/i.test(s.unavailable)) return 'Run each test at least twice on both sides'
  return null
}

/** The worker's reason for no verdict, said plainly. */
export function plainUnavailable(text: string): string {
  if (/no test ran on both sides/i.test(text)) return 'No test ran on both sides the same way'
  if (/one run per test/i.test(text)) return 'One run per test: too few to compare'
  return text
}

/** `3 runs per test` or `3 and 5 runs per test`. */
export const runsPerTest = (s: Summary): string =>
  s.repetitions.have.a === s.repetitions.have.b
    ? `${plural(s.repetitions.have.a, 'run')} per test on each side`
    : `${s.repetitions.have.a} and ${plural(s.repetitions.have.b, 'run')} per test`

/** The rule in words, for "How it was decided". */
export const ruleText = (s: Summary): string =>
  `A side is better or worse only when the difference is larger than the noise of its runs: ` +
  `the score within ${s.margin} points and the cost within ${percent(s.equivalence)} count as no change. ` +
  `Each test is compared with itself, run by run, and the result is checked ${grouped(s.permutations)} times with the runs shuffled.`

/** A test of a comparison: its score on each side. */
export interface TestDelta {
  test: string
  a: number
  b: number
  delta: number
  runs: { a: number; b: number }
  /** It fell beyond the margin on its own (Holm-adjusted). */
  clearlyWorse: boolean
}

/** A criterion change: the points it moved, and in how many runs it failed on each side. */
export interface CriterionMove {
  test: string
  criteria: string[]
  failing: { a: number; b: number }
  runs: { a: number; b: number }
  delta: number
}

export interface Figure {
  id: string
  a: number | null
  b: number | null
  relative: number | null
}

export interface LeftOut {
  test: string
  reason: string
}

/** `execution-verdict`: the summary, and what each test, criterion and figure did. */
export interface Comparison extends Summary {
  tests: TestDelta[]
  criteria: CriterionMove[]
  figures: Figure[]
  dropped: LeftOut[]
  counted: { a: number; b: number }
  excluded: { a: number; b: number }
}

export function readComparison(value: unknown): Comparison | null {
  const summary = readSummary(value)
  const o = obj(value)
  if (!summary || !o) return null
  const alpha = num(obj(o.rule)?.alpha) ?? 0.025
  const tests = each(o.tests, (t) => {
    const test = str(t.scenario)
    const a = num(t.a)
    const b = num(t.b)
    if (!test || a === null || b === null) return null
    const runs = obj(t.runs)
    const adjusted = num(t.p_inferior_adjusted)
    return {
      test,
      a,
      b,
      delta: num(t.delta) ?? b - a,
      runs: { a: num(runs?.a) ?? 0, b: num(runs?.b) ?? 0 },
      clearlyWorse: adjusted !== null && adjusted < alpha && (num(t.delta) ?? b - a) < -summary.margin,
    }
  })
  const health = obj(o.criteria)
  const criteria = each(health?.changes, (c) => {
    const test = str(c.scenario)
    if (!test) return null
    const failing = obj(c.failing)
    const runs = obj(c.runs)
    return {
      test,
      criteria: strs(c.criteria),
      failing: { a: num(failing?.a) ?? 0, b: num(failing?.b) ?? 0 },
      runs: { a: num(runs?.a) ?? 0, b: num(runs?.b) ?? 0 },
      delta: num(c.delta) ?? 0,
    }
  })
  const figures = each(o.figures, (f) => {
    const id = str(f.id)
    if (!id || f.comparable === false) return null
    return { id, a: num(f.a), b: num(f.b), relative: num(f.relative) }
  })
  const dropped = each(o.dropped, (d) => {
    const test = str(d.scenario)
    return test ? { test, reason: leftOutReason(str(d.reason) ?? '') } : null
  })
  const runs = obj(o.runs)
  const side = (key: 'a' | 'b', field: string) => num(obj(runs?.[key])?.[field]) ?? 0
  return {
    ...summary,
    tests,
    criteria,
    figures,
    dropped,
    counted: { a: side('a', 'counted'), b: side('b', 'counted') },
    excluded: { a: side('a', 'excluded'), b: side('b', 'excluded') },
  }
}

const LEFT_OUT: Record<string, string> = {
  definition_changed: 'The test changed between the two',
  redefined: 'The test changed between the two',
  only_in_a: 'Only ran before',
  only_previous: 'Only ran before',
  only_in_b: 'Only ran after',
  only_latest: 'Only ran after',
  no_counted_run_in_a: 'No run counted before',
  not_counted_previous: 'No run counted before',
  no_counted_run_in_b: 'No run counted after',
  not_counted_latest: 'No run counted after',
  only_in_one_release: 'Ran on one release only',
  nothing_alike: 'No test in common',
  no_completed_execution: 'No finished execution',
  all_runs_infra_failed: 'All runs lost to infrastructure',
}

/** Why a test or a setup was left out, in plain words. */
export const leftOutReason = (reason: string): string => LEFT_OUT[reason] ?? reason.replace(/_/g, ' ')

/** A figure of a comparison: its name, how to write it, and which way is better. */
export const FIGURES: Record<string, { label: string; write: (v: number) => string; lowerIsBetter: boolean }> = {
  completion: {
    label: 'Completed',
    write: (v) => percent(v),
    lowerIsBetter: false,
  },
  wall_time_s: {
    label: 'Time per run',
    write: (v) => duration(v),
    lowerIsBetter: true,
  },
  processed_prompt_tokens: {
    label: 'Prompt tokens',
    write: (v) => (v >= 1000 ? `${Math.round(v / 100) / 10}K` : String(Math.round(v))),
    lowerIsBetter: true,
  },
  context_per_turn: {
    label: 'Context per turn',
    write: (v) => (v >= 1000 ? `${Math.round(v / 100) / 10}K` : String(Math.round(v))),
    lowerIsBetter: true,
  },
  peak_context_tokens: {
    label: 'Peak context',
    write: (v) => (v >= 1000 ? `${Math.round(v / 100) / 10}K` : String(Math.round(v))),
    lowerIsBetter: true,
  },
}

/** Cost as a figure, from the verdict's cost: summed over the tests. */
export const costText = (c: Cost | null): string => (c ? `${usd(c.a)} \u2192 ${usd(c.b)}` : '\u2013')

/** The tests of a comparison: every test, largest change first. */
export const movers = (tests: readonly TestDelta[]): TestDelta[] =>
  [...tests].sort((x, y) => Math.abs(y.delta) - Math.abs(x.delta) || x.test.localeCompare(y.test))

/** A change counts as moved when it is at least a point either way. */
export const moved = (t: TestDelta): boolean => Math.abs(t.delta) >= 1

/** For a test's change: success up, danger down, the margin's width either way neutral. */
export const deltaTone = (delta: number, margin: number): Tone =>
  delta >= margin ? 'success' : delta <= -margin ? 'danger' : 'secondary'

/** Every check that is not a figure the screen leaves to a sheet. */
export const unread = (value: unknown): number => arr(obj(value)?.warnings).length
