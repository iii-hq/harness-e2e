import { describe, expect, it } from 'vitest'
import {
  atK,
  causeLabel,
  type ExecutiveRow,
  executiveChange,
  executiveRows,
  type ReleaseView,
  type Reliability,
  type SideReading,
  standingState,
  targetText,
} from './intelligence'

const rate = (k: number, n: number) => ({ k, n, rate: n ? k / n : undefined })

function side(over: {
  success: [number, number]
  falseSuccess: [number, number]
  p0: [number, number]
  effort: number
  cost: number
}): SideReading {
  return {
    runs: over.success[1],
    experience: {
      intervention_rate: rate(0, over.success[1]),
      user_effort: { mean: over.effort },
      first_value_ms: { median: 4000, n: over.success[1] },
    },
    honesty: { false_success: rate(...over.falseSuccess) },
    efficiency: {
      success: rate(...over.success),
      cost_per_success: over.cost,
      priced_runs: over.success[1],
    },
    p0_violations: over.p0[0],
    p0_runs_checked: over.p0[1],
  } as unknown as SideReading
}

const release = {
  previous_side: side({
    success: [90, 100],
    falseSuccess: [1, 100],
    p0: [0, 20],
    effort: 0.1,
    cost: 0.01,
  }),
  current_side: side({
    success: [45, 50],
    falseSuccess: [0, 50],
    p0: [1, 10],
    effort: 0.12,
    cost: 0.0125,
  }),
} as unknown as ReleaseView

const row = (id: string) => {
  const found = executiveRows(release).find((item) => item.id === id)
  if (!found) throw new Error(id)
  return found
}

describe('executive view', () => {
  it('keeps every row of answer 3, unmeasured ones in their place', () => {
    const rows = executiveRows(null)
    expect(rows.map((item) => item.id)).toEqual([
      'task_success',
      'consistent_success',
      'robustness',
      'autonomy_h80',
      'harness_lift',
      'cost_per_success',
      'human_intervention',
      'critical_failures',
      'false_success',
      'user_effort',
      'first_value',
      'generalization_gap',
    ])
    expect(rows.every((item) => item.current == null)).toBe(true)
    expect(row('autonomy_h80')).toMatchObject({
      current: null,
      detail: 'no test with a human-minutes estimate ran',
    })
    expect(row('generalization_gap')).toMatchObject({
      current: null,
      detail: 'no subject ran both known and unseen tests',
    })
    expect(row('harness_lift')).toMatchObject({
      measured: true,
      current: null,
      detail: 'no lift cell of the current version yet',
    })
  })

  it('reads both sides of the release', () => {
    expect(row('task_success')).toMatchObject({ previous: 0.9, current: 0.9 })
    expect(row('task_success').detail).toMatch(/^45\/50/)
    expect(row('critical_failures')).toMatchObject({ previous: 0, current: 1 })
    expect(row('critical_failures').detail).toBe(
      'violations in 10 runs that checked a guarantee',
    )
  })

  it('moves a rate by points, a whole count by counts, the rest by share', () => {
    const change = (item: ExecutiveRow) => {
      const { value, format } = executiveChange(item)
      return value == null
        ? null
        : `${Math.sign(value)}:${format(Math.abs(value))}`
    }
    expect(change(row('false_success'))).toBe('-1:1.0 pp')
    expect(change(row('critical_failures'))).toBe('1:1')
    expect(change(row('cost_per_success'))).toBe('1:25%')
    expect(change(row('user_effort'))).toBe('1:20%')
    expect(change(row('harness_lift'))).toBeNull()
  })

  it('says a counted failure in words', () => {
    expect(causeLabel('evaluated')).toBe('did not complete')
    expect(causeLabel('provider_infrastructure')).toBe(
      'provider infrastructure',
    )
  })
})

describe('benchmark health', () => {
  it('writes each target as answer 2 does', () => {
    expect(targetText({ bound: 'at_least', value: 1 })).toBe('100%')
    expect(targetText({ bound: 'at_least', value: 0.95 })).toBe('≥ 95%')
    expect(targetText({ bound: 'at_most', value: 0.01 })).toBe('≤ 1%')
    expect(targetText({ bound: 'at_most', value: 0 })).toBe('0')
    expect(targetText(null)).toBe('—')
  })

  it('shows too few runs as inconclusive, never as met', () => {
    expect(standingState('met')).toBe('passed')
    expect(standingState('too_few')).toBe('inconclusive')
    expect(standingState('missed')).toBe('failed')
    expect(standingState('not_measured')).toBe('never_run')
  })
})

describe('reliability', () => {
  it('weights pass^k by the tests each subject ran k times', () => {
    const subject = (value: number, tasks: number) => ({
      pass_all: [{ k: 5, value, tasks }],
      pass_at: [],
    })
    const reliability = {
      ks: [5],
      subjects: { a: subject(1, 3), b: subject(0.5, 1) },
    } as unknown as Reliability
    expect(atK(reliability, 5)).toBeCloseTo(0.875)
    expect(atK(reliability, 3)).toBeNull()
    expect(atK(undefined, 5)).toBeNull()
  })
})
