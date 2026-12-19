import { describe, expect, it } from 'vitest'
import { effectClears, effectText, type LiftCell, liftByRole } from './lab'

const cell = (over: Partial<LiftCell>): LiftCell => ({
  arm: 'a',
  model: 'm',
  version: 'v1.23.2',
  role: 'current',
  profile: 'full',
  budget: 'default',
  summary: null,
  lift: null,
  pareto: null,
  ...over,
})

describe('lab readings', () => {
  it('writes an effect with its interval, relative ones in percent', () => {
    expect(effectText({ value: 25, ci95: [16.7, 33.3] }, 'pp')).toBe(
      '+25.0 pp (16.7 to 33.3)',
    )
    expect(effectText({ value: -0.12, ci95: null }, 'relative')).toBe('-12.0%')
    expect(effectText(null, 'pp')).toBe('—')
    expect(effectClears({ value: 1, ci95: [-1, 3] })).toBe(false)
    expect(effectClears({ value: 5, ci95: [1, 9] })).toBe(true)
  })

  it('averages the full default lift of a role over models', () => {
    const effect = (value: number) => ({
      completion_pp: { value, ci95: null },
      cost_relative: { value: 0, ci95: null },
    })
    const lift = {
      kind: 'harness_lift' as const,
      cells: [
        cell({ model: 'a', lift: effect(20) }),
        cell({ model: 'b', lift: effect(40) }),
        cell({ model: 'c', budget: 'low', lift: effect(90) }),
        cell({ model: 'd', profile: 'minimal' }),
        cell({ model: 'e', role: 'previous', lift: effect(-10) }),
      ],
    }
    expect(liftByRole(lift, 'current')).toEqual({
      value: 30,
      models: 2,
      version: 'v1.23.2',
    })
    expect(liftByRole(lift, 'experimental').value).toBeNull()
    expect(liftByRole(undefined, 'current').models).toBe(0)
  })
})
