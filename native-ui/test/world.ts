/** The demo world the fake worker answers from: the tests' and the screenshots'. */
import {
  executions,
  formFlow,
  type Json,
  modelVerdict,
  overview,
  REGRESSION,
  regressionVerdict,
  SOFTWARE,
  softwareVerdict,
  tests,
} from './data'

export interface World {
  overview: Json
  executions: Json[]
  verdicts: Record<string, Json>
  /** Functions that fail, with what they throw. */
  broken: Record<string, Error>
  /** Functions that never answer. */
  hung: string[]
  /** What each function was asked, in order. */
  asked: Record<string, Json[]>
}

const pair = (a: string, b: string) => `${a}|${b}`

export function world(): World {
  return {
    overview: overview(),
    executions: executions(),
    verdicts: {
      [pair(REGRESSION.before, REGRESSION.after)]: regressionVerdict(),
      [pair(SOFTWARE.before, SOFTWARE.after)]: softwareVerdict(),
      [pair('local-1758400000-cd34', REGRESSION.after)]: modelVerdict(),
    },
    broken: {},
    hung: [],
    asked: {},
  }
}

/** Every function's answer from a world; `fail` makes the error a host would answer. */
export function answers(
  w: World,
  fail: (code: string, message: string) => Error,
): Record<string, (payload: Json) => Json> {
  return {
    'e2e::dashboard::release-overview-get': () => w.overview,
    'e2e::dashboard::executions-list': (p) => {
      let rows = w.executions
      if (Array.isArray(p?.ids)) rows = rows.filter((r) => p.ids.includes(r.id))
      if (typeof p?.query === 'string' && p.query) {
        const q = p.query.toLowerCase()
        rows = rows.filter((r) => JSON.stringify([r.id, r.label, r.parameters?.model]).toLowerCase().includes(q))
      }
      const start = p?.cursor ? Number(p.cursor) : 0
      const limit = p?.limit ?? 25
      const page = rows.slice(start, start + limit)
      return {
        mode: 'local',
        last_update: '2026-09-28T11:59:00Z',
        repo_url: 'https://github.com/iii-hq/harness-e2e',
        retention: {},
        executions: page,
        total: rows.length,
        next_cursor: start + limit < rows.length ? String(start + limit) : null,
      }
    },
    'e2e::dashboard::execution-verdict': (p) => {
      const found = w.verdicts[pair(p.a, p.b)]
      if (!found) throw fail('invocation_failed', `no verdict for ${p.a} and ${p.b}`)
      return found
    },
    'e2e::dashboard::tests-list': (p) => {
      const all = tests()
      if (typeof p?.query === 'string' && p.query) all.rows = all.rows.filter((r: Json) => r.test_id.includes(p.query))
      return all
    },
    'e2e::dashboard::test-history-get': (p) => {
      if (p.test_id !== 'form_flow_build') throw fail('invocation_failed', `unknown test '${p.test_id}'`)
      return formFlow().history
    },
    'e2e::dashboard::version-compare': (p) => ({
      url: `https://github.com/iii-hq/workers/compare/${p.name}/v${p.base}...${p.name}/v${p.head}`,
      total_commits: 7,
    }),
    'e2e::dashboard::execution-start': () => ({
      execution_id: 'local-1759070000-ef56',
    }),
  }
}
