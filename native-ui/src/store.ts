/**
 * What the pages read, kept while the app runs: the release overview, the
 * latest executions, and each verdict asked for. One observer of the worker's
 * `changed` event reads them again when an execution starts, moves or ends.
 */

import { createSignal, iii } from '@iii-dev/native-ui'
import {
  type ExecutionPage,
  type ExecutionRow,
  FN,
  type History,
  type Overview,
  readExecutions,
  readHistory,
  readOverview,
} from './model/api'
import { arr, obj, str } from './model/json'
import { type Comparison, readComparison, type Summary } from './model/verdict'

/** The verdict reads two executions and shuffles their runs 10,000 times: it takes a while. */
const VERDICT_MS = 120_000
const READ_MS = 30_000

export const why = (e: unknown): string => {
  const message = (e as { message?: unknown })?.message
  return typeof message === 'string' && message ? message : 'The worker did not answer'
}

export const call = (fn: string, payload: unknown = {}, timeoutMs = READ_MS): Promise<unknown> =>
  iii.call(fn, payload as never, { timeoutMs })

/* ------------------------------------------------------------ the overview */

export interface Loaded<T> {
  value: T | null
  error: string | null
  loading: boolean
}

const [overview, setOverview] = createSignal<Loaded<Overview>>({
  value: null,
  error: null,
  loading: false,
})

export { overview }

let overviewAsk = 0
export async function loadOverview(): Promise<void> {
  const ask = ++overviewAsk
  setOverview((was) => ({ ...was, loading: true }))
  try {
    const value = readOverview(await call(FN.overview, {}))
    if (ask === overviewAsk) setOverview({ value, error: null, loading: false })
  } catch (e) {
    if (ask === overviewAsk)
      setOverview((was) => ({
        value: was.value,
        error: why(e),
        loading: false,
      }))
  }
}

/* ------------------------------------------------------------ executions */

const [recent, setRecent] = createSignal<Loaded<ExecutionPage>>({
  value: null,
  error: null,
  loading: false,
})

export { recent }

let recentAsk = 0
export async function loadRecent(limit = 25): Promise<void> {
  const ask = ++recentAsk
  setRecent((was) => ({ ...was, loading: true }))
  try {
    const value = readExecutions(await call(FN.executions, { limit }))
    if (ask === recentAsk) setRecent({ value, error: null, loading: false })
  } catch (e) {
    if (ask === recentAsk) setRecent((was) => ({ value: was.value, error: why(e), loading: false }))
  }
}

/** The summaries of a few executions, by id: cheap, from the worker's read model. */
export async function executions(ids: readonly string[]): Promise<Map<string, ExecutionRow>> {
  const page = readExecutions(
    await call(FN.executions, {
      ids: [...ids],
      limit: Math.max(1, ids.length),
    }),
  )
  return new Map(page.rows.map((row) => [row.id, row]))
}

/* ------------------------------------------------------------ verdicts */

const verdicts = new Map<string, Promise<Comparison>>()

/** The worker's verdict of B against A; asked once per pair while the app runs, unless an execution changes. */
export function verdictOf(a: string, b: string): Promise<Comparison> {
  const key = `${a}\u0000${b}`
  let found = verdicts.get(key)
  if (!found) {
    found = call(FN.verdict, { a, b }, VERDICT_MS).then((raw) => {
      const read = readComparison(raw)
      if (!read) throw new Error('The worker sent a verdict this app cannot read')
      return read
    })
    found.catch(() => verdicts.delete(key))
    verdicts.set(key, found)
  }
  return found
}

/** A verdict the page that opens a comparison already has (a release step's): shown while the full one is read. */
const primedSummaries = new Map<string, Summary>()
export const prime = (a: string, b: string, summary: Summary): void => {
  primedSummaries.set(`${a}\u0000${b}`, summary)
}
export const primed = (a: string, b: string): Summary | null => primedSummaries.get(`${a}\u0000${b}`) ?? null

/* ------------------------------------------------------------ tests */

const histories = new Map<string, Promise<History>>()

/**
 * A test's recent history with its definition. The worker reads every run's
 * files for it, so it is asked for the last 25 executions only, once per test
 * while the app runs, unless something changes.
 */
export function historyOf(test: string): Promise<History> {
  let found = histories.get(test)
  if (!found) {
    found = Promise.all([
      call(FN.history, { test_id: test, test_version: 'all', limit: 25 }, 60_000),
      call(FN.tests, { query: test, limit: 10 }).catch(() => null),
    ]).then(([history, catalog]) => {
      const row = arr(obj(catalog)?.rows).find((r) => str(obj(r)?.test_id) === test)
      return readHistory(history, obj(row)?.spec)
    })
    found.catch(() => histories.delete(test))
    histories.set(test, found)
  }
  return found
}

/* ------------------------------------------------------------ changes */

/** Bumped on every change the worker announces: pages that read something else follow it. */
const [revision, setRevision] = createSignal(0)

export { revision }

let watching: (() => void) | null = null
let pending: ReturnType<typeof setTimeout> | null = null

/** Observe first, then read: nothing that changes in between is missed. Once per app. */
export function watch(): void {
  if (watching) return
  const stop = iii.on(FN.changed, {}, (event: unknown) => {
    const id = (event as { execution_id?: unknown } | null)?.execution_id
    if (typeof id === 'string') for (const key of [...verdicts.keys()]) if (key.includes(id)) verdicts.delete(key)
    histories.clear()
    // A run in progress says so every few seconds: one read per second is enough.
    if (pending) return
    pending = setTimeout(() => {
      pending = null
      setRevision((n) => n + 1)
      void loadOverview()
      void loadRecent()
    }, 1000)
  })
  watching = stop
  void stop.ready.then(
    () => {
      void loadOverview()
      void loadRecent()
    },
    () => {
      void loadOverview()
      void loadRecent()
    },
  )
}
