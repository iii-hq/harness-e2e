import { describe, expect, it } from 'vitest'
import { REGRESSION, RUNNING } from './data'
import { lead, on, shown, tagged, text, top, WIDE, world } from './fake'

describe('home', () => {
  it('answers first: the latest release against the one before, in one word', async () => {
    const host = await on('root')
    expect(text(host, 'verdict-word')).toBe('Not sure yet')
    expect(host.prop('verdict', 'testTag')).toBe('verdict')
    // under the word, what moved: never the word again
    expect(text(host, 'verdict-line')).toBe('Score \u22123.3 pts \u00b7 same cost')
    // the most worrying setup says what would settle it
    expect(text(host, 'verdict-note')).toBe('Over 30 runs per test would be needed: the difference is too small to see')
  })

  it('lists the setups worst first, each with its mark and why', async () => {
    const host = await on('root')
    const rows = tagged(host, 'setup-').filter((n) => n.type === 'ListRow')
    expect(rows.map((r) => r.props?.title)).toEqual(['Core runtime regression', 'Application builds and changes'])
    expect(rows[0].props?.subtitle).toBe('deepseek-flash \u00b7 Score \u22123.3 pts \u00b7 same cost')
    // the worker could not judge it: one run per test, said plainly
    // only the mark carries the colour
    expect(lead(rows[0])).toEqual({ icon: 'circle-dashed', tone: 'warning' })
    expect(rows[0].props?.tone).toBeUndefined()
    expect(lead(rows[1]).icon).toBe('ban')
    expect(rows[1].props?.subtitle).toBe('deepseek-flash \u00b7 One run per test: too few to compare')
    expect(shown(host, 'setups-left-out')).toBe(true)
  })

  it('shows score, completed and cost over the releases of the deciding setup', async () => {
    const host = await on('root')
    expect(host.prop('stat-score', 'value')).toBe('96.7')
    expect(host.prop('stat-score', 'delta')).toBe('\u22123.3 pts')
    // inside the noise: the verdict is not sure, so the change stays grey
    expect(host.prop('stat-score', 'deltaTone')).toBe('secondary')
    // the chart starts at zero: three points look like three points
    expect(host.prop('stat-score-chart', 'series')).toEqual([96.66666666666667, 100, 100, 96.66666666666667])
    expect([host.prop('stat-score-chart', 'min'), host.prop('stat-score-chart', 'max')]).toEqual([0, 100])
    expect(host.prop('stat-completed', 'value')).toBe('89')
    expect(host.prop('stat-cost', 'value')).toBe('$0.25')
    expect(host.prop('stat-cost', 'delta')).toBe('same')
  })

  it('says what changed since the release before, the Harness first', async () => {
    const host = await on('root')
    const rows = tagged(host, 'change-').filter((n) => n.type === 'ListRow')
    expect(rows.map((r) => [r.props?.title, r.props?.subtitle])).toEqual([
      ['Harness', 'v1.8.35 \u2192 v1.8.36'],
      ['iii engine', 'v0.24.2-rc.2 \u2192 v0.24.3-rc.1'],
      ['E2E runner', 'v0.18.0 \u2192 v0.18.1'],
      ['context-manager', 'v1.1.14 \u2192 v1.1.15'],
    ])
  })

  it('shows what is running and the latest executions', async () => {
    const host = await on('root')
    expect(host.prop(`running-${RUNNING}`, 'subtitle')).toBe('11 of 27 runs \u00b7 This machine')
    expect(host.prop(`recent-${REGRESSION.after}`, 'subtitle')).toBe('v1.8.36 \u00b7 GitHub')
  })

  it('opens the release, then a setup, then its comparison', async () => {
    const host = await on('root')
    await host.press('verdict')
    expect(top(host)).toMatchObject({
      name: 'release',
      params: { release: '1.8.36' },
    })
    await host.press(`setup-regression|deepseek|deepseek-flash||default`)
    expect(top(host)).toMatchObject({
      name: 'impact',
      params: {
        a: REGRESSION.before,
        b: REGRESSION.after,
        before: 'v1.8.35',
        after: 'v1.8.36',
      },
    })
  })

  it('lays out in two columns on a wide window', async () => {
    const host = await on('root', {}, world(), WIDE)
    expect(text(host, 'verdict-word')).toBe('Not sure yet')
    expect(shown(host, 'releases')).toBe(true)
  })

  it('says why when the worker does not answer, and tries again', async () => {
    const w = world()
    w.broken['e2e::dashboard::release-overview-get'] = new Error('worker restarting')
    const host = await on('root', {}, w)
    expect(host.prop('error', 'title')).toBe("Couldn't read the releases")
    delete w.broken['e2e::dashboard::release-overview-get']
    await host.press('retry')
    await host.tick(50)
    expect(text(host, 'verdict-word')).toBe('Not sure yet')
  })
})
