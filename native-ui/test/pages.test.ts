import { describe, expect, it } from 'vitest'
import { REGRESSION, RUNNING } from './data'
import { lead, on, shown, tagged, text, top, world } from './fake'

/** form_flow_build's history: plan-684b… scored 0, plan-bc06… scored 100. */
const A = 'plan-684b8f754aa50b61006e2415b061b254'
const B = 'plan-bc0664bbbcff463cfe00bbecfce283f9'

describe('test', () => {
  it('shows both scores, and every run\u2019s criteria as a grid', async () => {
    const host = await on('test', {
      test: 'form_flow_build',
      a: A,
      b: B,
      before: 'v1.8.35',
      after: 'v1.8.36',
    })
    expect(text(host, 'test-score-a')).toBe('0')
    expect(text(host, 'test-score-b')).toBe('100')
    expect(host.prop('test-delta', 'text')).toBe('+100 pts')
    const grid = host.find('runs-grid')
    expect(grid.props?.columns).toEqual(['A1', 'B1'])
    expect((grid.props!.rows as string[])[0]).toBe('Runtime contract')
    const cells = grid.props?.cells as {
      r: number
      c: number
      level: number
      tone?: string
    }[]
    expect(cells.filter((c) => c.c === 0).every((c) => c.level === 0 && c.tone === 'danger')).toBe(true)
    expect(cells.filter((c) => c.c === 1).every((c) => c.level === 1)).toBe(true)
  })

  it('lists the criteria that moved, and opens a run from the grid', async () => {
    const host = await on('test', { test: 'form_flow_build', a: A, b: B })
    const rows = tagged(host, 'test-criterion-').filter((n) => n.type === 'ListRow')
    expect(rows.length).toBeGreaterThan(1)
    expect(rows.every((r) => lead(r).tone === 'success')).toBe(true)
    await host.select('runs-grid', 0, 1)
    expect(top(host)).toMatchObject({
      name: 'run',
      params: { test: 'form_flow_build' },
    })
    await host.tick(50)
    expect(text(host, 'run-status')).toBe('Completed')
    expect(
      tagged(host, 'run-criterion-').filter((n) => n.type === 'ListRow' && lead(n).icon === 'circle-check').length,
    ).toBeGreaterThan(1)
    expect(shown(host, 'run-workers-meter')).toBe(true)
  })

  it('keeps the prompt and the criteria one tap away', async () => {
    const host = await on('test', { test: 'form_flow_build' })
    await host.press('test-task')
    expect(top(host)?.name).toBe('about')
    expect(String((top(host)?.params as { body?: string })?.body ?? '').length).toBeGreaterThan(50)
  })

  it('says why when the worker has no history', async () => {
    const host = await on('test', {
      test: 'contention_ledger',
      a: REGRESSION.before,
      b: REGRESSION.after,
      sa: 100,
      sb: 70,
    })
    // the scores the comparison already had show at once
    expect(text(host, 'test-score-b')).toBe('70')
    expect(host.prop('error', 'description')).toBe("unknown test 'contention_ledger'")
  })
})

describe('execution', () => {
  it('shows the score, a block per test and what it ran on', async () => {
    const host = await on('execution', { id: REGRESSION.after })
    expect(host.prop('execution-score', 'text')).toBe('96.7')
    expect(text(host, 'execution-passed')).toBe('8 of 9 tests passed every criterion')
    expect((host.prop('execution-blocks', 'items') as unknown[]).length).toBe(9)
    const tests = tagged(host, 'execution-test-').filter((n) => n.type === 'ListRow')
    expect(tests[0].props?.title).toBe('Contention ledger')
    expect(host.findAll({ type: 'ListRow', title: 'Harness' })[0].props?.subtitle).toBe('v1.8.36')
  })

  it('compares with the one before on the same suite and model', async () => {
    const host = await on('execution', { id: REGRESSION.after })
    await host.press('compare-previous')
    await host.tick(50)
    expect(top(host)).toMatchObject({
      name: 'impact',
      params: { a: REGRESSION.before, b: REGRESSION.after },
    })
  })

  it('runs again only after a yes, saying it uses real keys', async () => {
    const w = world()
    let asked: any = null
    const host = await on('execution', { id: REGRESSION.after }, w, {
      ui: {
        confirm: (args) => {
          asked = args
          return false
        },
      },
    })
    await host.press('run-again')
    await host.tick(50)
    expect(String(asked?.message)).toMatch(/real API keys/)
    expect(w.asked['e2e::dashboard::execution-start']).toBeUndefined()
  })

  it('starts it on a yes and opens the new one', async () => {
    const w = world()
    const host = await on('execution', { id: REGRESSION.after }, w, {
      ui: { confirm: () => true },
    })
    await host.press('run-again')
    await host.tick(50)
    expect(w.asked['e2e::dashboard::execution-start']?.[0]).toMatchObject({
      parameters: { model: 'deepseek-flash' },
    })
    expect(top(host)).toMatchObject({
      name: 'execution',
      params: { id: 'local-1759070000-ef56' },
    })
  })

  it('cannot run again while it is running', async () => {
    const host = await on('execution', { id: RUNNING })
    expect(host.prop('run-again', 'enabled')).toBe(false)
  })
})

describe('lists', () => {
  it('lists the executions with the Harness each ran, and searches', async () => {
    const w = world()
    const host = await on('executions', {}, w)
    expect(host.keys('executions-list')).toHaveLength(6)
    const first = host.items('executions-list')[0] as any
    expect(first.subtitle).toBe('Harness @5f2c9e1 \u00b7 deepseek-flash \u00b7 This machine')
    // the state colours the row's icon, never its title
    expect(first.icon).toBe('loader-circle')
    await host.type('executions-search', 'opus')
    await host.submit('executions-search')
    await host.tick(50)
    expect(host.keys('executions-list')).toEqual(['local-1758400000-cd34'])
  })

  it('picks two executions and compares them', async () => {
    const host = await on('root')
    await host.press('go-compare')
    expect(top(host)).toMatchObject({ name: 'pick' })
    await host.tick(50)
    await host.itemPress('pick-list', REGRESSION.before)
    await host.tick(10)
    expect(top(host)).toMatchObject({
      name: 'pick',
      params: { exclude: REGRESSION.before },
    })
    await host.tick(50)
    expect(host.keys('pick-list')).not.toContain(REGRESSION.before)
    await host.itemPress('pick-list', REGRESSION.after)
    await host.tick(10)
    expect(top(host)).toMatchObject({
      name: 'impact',
      params: { a: REGRESSION.before, b: REGRESSION.after },
    })
  })

  it('shows the tests worst first, with their recent scores as a grid', async () => {
    const host = await on('tests')
    const rows = tagged(host, 'tests-row-').filter((n) => n.type === 'ListRow')
    expect(rows[0].props?.title).toBe('Contention ledger')
    expect(host.findAll({ type: 'Text', text: '1 test fell in the last run' }).length).toBe(1)
    await host.select('tests-grid', 0, 7)
    expect(top(host)?.name).toBe('test')
  })
})
