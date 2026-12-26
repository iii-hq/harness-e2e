import { describe, expect, it } from 'vitest'
import { REGRESSION, SOFTWARE } from './data'
import { on, shown, tagged, text, top, world } from './fake'

const regression = {
  a: REGRESSION.before,
  b: REGRESSION.after,
  before: 'v1.8.35',
  after: 'v1.8.36',
  title: 'Core runtime regression',
  detail: 'deepseek-flash',
}

describe('impact', () => {
  it('gives the verdict, what moved, and how sure it is', async () => {
    const host = await on('impact', regression)
    expect(text(host, 'impact-verdict-word')).toBe('Not sure yet')
    expect(text(host, 'impact-verdict-line')).toBe('Score \u22123.3 pts \u00b7 same cost')
    expect(text(host, 'sure-runs')).toBe('3 runs per test on each side')
    expect(text(host, 'sure-next')).toBe('Over 30 runs per test would be needed: the difference is too small to see')
  })

  it('names the one test that moved and where its points went', async () => {
    const host = await on('impact', regression)
    const moved = tagged(host, 'moved-').filter((n) => n.type === 'ListRow')
    expect(moved.map((r) => [r.props?.title, r.props?.subtitle])).toEqual([
      ['Contention ledger', '100 \u2192 70 \u00b7 3 and 3 runs'],
    ])
    // a bar chart only when more than one test moved; the rest are one tap away
    expect(shown(host, 'moved-chart')).toBe(false)
    expect(text(host, 'moved-all')).toBe('All 9 tests \u00b7 8 the same')
    const criteria = tagged(host, 'criterion-').filter((n) => n.type === 'ListRow')
    expect(criteria.map((r) => [r.props?.title, r.props?.subtitle])).toEqual([
      ['Ledger consistency + No double spend', 'Contention ledger \u00b7 failed 0/3 \u2192 1/3 runs'],
    ])
  })

  it('shows cost and speed, coloured only where they moved', async () => {
    const host = await on('impact', regression)
    // the side after, large; the side before under it
    expect([host.prop('cost-cost', 'value'), host.prop('cost-cost', 'detail')]).toEqual(['$2.25', 'was $2.25'])
    expect(host.prop('cost-cost', 'deltaTone')).toBe('secondary')
    expect([host.prop('cost-completion', 'value'), host.prop('cost-completion', 'delta')]).toEqual([
      '89%',
      '\u221211.1%',
    ])
    expect(host.prop('cost-completion', 'deltaTone')).toBe('secondary')
    expect(host.prop('cost-processed_prompt_tokens', 'deltaTone')).toBe('danger')
  })

  it('lists what is different between the two, the Harness first', async () => {
    const host = await on('impact', regression)
    const rows = tagged(host, 'diff-').filter((n) => n.type === 'ListRow')
    expect(rows.map((r) => [r.props?.title, r.props?.subtitle])).toEqual([
      ['Harness', 'v1.8.35 \u2192 v1.8.36'],
      ['iii engine', 'v0.24.2-rc.2 \u2192 v0.24.3-rc.1'],
      ['E2E runner', 'v0.18.0 \u2192 v0.18.1'],
      ['context-manager', 'v1.1.14 \u2192 v1.1.15'],
    ])
    expect(shown(host, 'different-unfair')).toBe(false)
  })

  it('opens the commits of a change on GitHub', async () => {
    const host = await on('impact', regression)
    await host.press('diff-Harness')
    await host.tick(50)
    expect(host.opened).toEqual(['https://github.com/iii-hq/workers/compare/harness/v1.8.35...harness/v1.8.36'])
  })

  it('says so when more than the Harness changed', async () => {
    const host = await on('impact', {
      a: 'local-1758400000-cd34',
      b: REGRESSION.after,
    })
    expect(text(host, 'impact-verdict-word')).toBe('Worse')
    expect(text(host, 'impact-verdict-note')).toBe('The score fell')
    expect(text(host, 'different-unfair')).toBe('Not only the Harness changed: the model differs too.')
    // sides named by what tells them apart
    expect(host.prop('impact', 'subtitle')).toBe('v1.8.35 \u2192 v1.8.36')
  })

  it('lists the tests it left out, and why', async () => {
    const host = await on('impact', { a: SOFTWARE.before, b: SOFTWARE.after })
    expect(text(host, 'impact-verdict-word')).toBe('No change')
    const rows = host.findAll({ type: 'ListRow', icon: 'circle-minus' })
    expect(rows.map((r) => [r.props?.title, r.props?.subtitle])).toEqual([
      ['Registry implementation', 'The test changed between the two'],
      ['Registry verification', 'No run counted after'],
    ])
  })

  it('keeps the worker\u2019s reasons and the rule one tap away', async () => {
    const host = await on('impact', regression)
    await host.press('how-decided')
    expect(top(host)).toMatchObject({
      name: 'about',
      params: { topic: 'verdict', a: REGRESSION.before, b: REGRESSION.after },
    })
    await host.tick(50)
    expect(host.findAll('decided-reason').map((n) => n.props?.text)).toEqual([
      'Quality -3.3 points: neither within the 5-point margin (p = 0.146) nor below it (p = 0.916).',
      'Cost +0.0%: within \u00b15% (p < 0.001 and p < 0.001).',
    ])
    // a warning is read whole here: this is the layer of full text
    const warnings = host.findAll('decided-warning').map((n) => String(n.props?.text))
    expect(warnings.length).toBeGreaterThan(0)
    expect(warnings[0]).toMatch(/^54 runs carry no cause/)
    expect(warnings[0].length).toBeGreaterThan(60)
  })

  it('opens a test with both sides', async () => {
    const host = await on('impact', regression)
    await host.press('moved-contention_ledger')
    expect(top(host)).toMatchObject({
      name: 'test',
      params: {
        test: 'contention_ledger',
        a: REGRESSION.before,
        b: REGRESSION.after,
        sa: 100,
        sb: 70,
      },
    })
  })

  it('swaps before and after', async () => {
    const w = world()
    w.verdicts[`${REGRESSION.after}|${REGRESSION.before}`] = {
      ...w.verdicts[`${REGRESSION.before}|${REGRESSION.after}`],
    }
    const host = await on('impact', regression, w)
    await host.press('swap')
    expect(top(host)).toMatchObject({
      name: 'impact',
      params: {
        a: REGRESSION.after,
        b: REGRESSION.before,
        before: 'v1.8.36',
        after: 'v1.8.35',
      },
    })
  })

  it('says why when the verdict cannot be read, and tries again', async () => {
    const w = world()
    w.broken['e2e::dashboard::execution-verdict'] = new Error('report missing')
    const host = await on('impact', { a: SOFTWARE.before, b: SOFTWARE.after }, w)
    expect(host.prop('verdict-error', 'title')).toBe("Couldn't read the verdict")
    delete w.broken['e2e::dashboard::execution-verdict']
    await host.press('retry')
    await host.tick(50)
    expect(text(host, 'impact-verdict-word')).toBe('No change')
  })

  it('waits without blocking when the verdict takes long', async () => {
    const w = world()
    w.hung.push('e2e::dashboard::execution-verdict')
    const host = await on('impact', { a: SOFTWARE.before, b: SOFTWARE.after }, w)
    expect(shown(host, 'comparing')).toBe(true)
    // the identity diff does not wait for the verdict
    expect(tagged(host, 'diff-').filter((n) => n.type === 'ListRow').length).toBeGreaterThan(0)
    await host.tick(121_000)
    expect(host.prop('verdict-error', 'description')).toMatch(/didn't answer in time/)
  })
})
