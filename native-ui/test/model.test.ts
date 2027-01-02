import { describe, expect, it } from 'vitest'
import { readExecution, readOverview } from '../src/model/api'
import { changesBetween, changeText } from '../src/model/changes'
import { latestView, metrics, timeline } from '../src/model/release'
import { nextStep, overall, readComparison, readSummary, verdictLine } from '../src/model/verdict'
import { duration, grouped, modelName, points, relative, testName, usd, version } from '../src/model/words'
import { executions, overview, regressionVerdict, softwareVerdict } from './data'

describe('words', () => {
  it('write numbers the way people read them', () => {
    expect(points(-3.333)).toBe('\u22123.3 pts')
    expect(points(2)).toBe('+2 pts')
    expect(points(0.01)).toBe('same')
    expect(relative(0.257)).toBe('+26%')
    expect(relative(0.001)).toBe('same')
    expect(usd(0.004)).toBe('<$0.01')
    expect(usd(2.25)).toBe('$2.25')
    expect(duration(125)).toBe('2m 05s')
    expect(testName('contention_ledger')).toBe('Contention ledger')
    expect(modelName('deepseek/deepseek-flash')).toBe('deepseek-flash')
    expect(version('1.8.36')).toBe('v1.8.36')
    expect(version('@5f2c9e1')).toBe('@5f2c9e1')
    expect(grouped(10000)).toBe('10,000')
  })
})

describe('verdict', () => {
  it('reads a group as its most worrying verdict', () => {
    expect(overall(['better', 'no_difference'])).toBe('better')
    expect(overall(['better', 'cannot_tell'])).toBe('cannot_tell')
    expect(overall(['better', 'worse', 'cannot_tell'])).toBe('worse')
    expect(overall(['none', 'no_difference'])).toBe('no_difference')
    expect(overall(['none'])).toBe('none')
    expect(overall([])).toBe('none')
  })

  it('says what moved and what would settle it', () => {
    const s = readSummary(regressionVerdict())!
    expect(s.mark).toBe('cannot_tell')
    expect(verdictLine(s)).toBe('Score \u22123.3 pts \u00b7 same cost')
    expect(nextStep(s)).toBe('Over 30 runs per test would be needed: the difference is too small to see')
    expect(
      nextStep({
        ...s,
        repetitions: { ...s.repetitions, missing: 4, moreThan: null },
      }),
    ).toBe('4 more runs per test on each side would settle it')
    expect(nextStep(readSummary(softwareVerdict())!)).toBeNull()
  })

  it('reads every test, criterion and figure of a comparison, skipping what it cannot', () => {
    const raw = regressionVerdict()
    raw.tests.push({ scenario: 'broken' }, null, 'x')
    const c = readComparison(raw)!
    expect(c.tests).toHaveLength(9)
    expect(c.figures.map((f) => f.id)).toEqual([
      'completion',
      'wall_time_s',
      'processed_prompt_tokens',
      'context_per_turn',
    ])
    expect(c.criteria[0]).toMatchObject({
      test: 'contention_ledger',
      delta: -10,
      failing: { a: 0, b: 1 },
    })
    expect(c.counted).toEqual({ a: 27, b: 24 })
  })

  it('reads a verdict the worker could not give', () => {
    const s = readSummary({
      verdict: null,
      unavailable: 'No test ran on both sides the same way.',
      reasons: [],
    })!
    expect(s.mark).toBe('none')
    expect(verdictLine(s)).toBe('No test ran on both sides the same way')
  })
})

describe('changes', () => {
  it('lists what differs between two executions, the model and the Harness first', () => {
    const rows = executions()
    const opus = readExecution(rows.find((r) => r.id === 'local-1758400000-cd34'))!
    const latest = readExecution(rows.find((r) => r.id === 'github-36285373498-1'))!
    const changes = changesBetween(opus.identity, latest.identity)
    expect(changes.map((c) => [c.name, changeText(c)])).toEqual([
      ['Model', 'claude-opus-5-5 \u2192 deepseek-flash'],
      ['Harness', 'v1.8.35 \u2192 v1.8.36'],
    ])
  })

  it('marks a build from a commit as your code, and asks GitHub only for clean builds', () => {
    const rows = executions()
    const branch = readExecution(rows[0])!
    const latest = readExecution(rows[1])!
    const [harness] = changesBetween(latest.identity, branch.identity)
    expect(harness).toMatchObject({
      name: 'Harness',
      yourCode: true,
      commits: { name: 'harness', base: '1.8.36', head: '@5f2c9e1' },
    })
    const dirty = {
      ...branch.identity,
      workers: { ...branch.identity.workers, harness: '@5f2c9e1*' },
    }
    expect(changesBetween(latest.identity, dirty)[0].commits).toBeNull()
  })
})

describe('releases', () => {
  it('reads the overview and answers for the latest release', () => {
    const o = readOverview(overview())
    expect(o.releases.map((r) => r.release)).toEqual(['1.8.31', '1.8.34', '1.8.35', '1.8.36'])
    const v = latestView(o)!
    expect(v).toMatchObject({
      release: '1.8.36',
      previous: '1.8.35',
      mark: 'cannot_tell',
      judged: true,
    })
    expect(timeline(o).map((r) => [r.release, r.judged])).toEqual([
      ['1.8.36', true],
      ['1.8.35', false],
      ['1.8.34', false],
      ['1.8.31', false],
    ])
    expect(metrics(o, v.setups[0].step.setup).map((m) => m.series.length)).toEqual([4, 4, 4])
  })

  it('reads an empty overview without failing', () => {
    const o = readOverview({})
    expect(o.releases).toEqual([])
    expect(latestView(o)).toBeNull()
  })
})
