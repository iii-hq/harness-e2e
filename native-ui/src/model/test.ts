/**
 * One test on two sides: every run's criteria as a grid, and each criterion's
 * points before and after. The grid is what a developer reads to see where a
 * score went: a column per run, a row per criterion, empty where it failed.
 */

import type { Tone } from '@iii-dev/native-ui'
import type { History, HistoryRun, Observation } from './api'

export interface SideRuns {
  observation: Observation | null
  runs: HistoryRun[]
}

export interface Sides {
  a: SideRuns
  b: SideRuns
}

/** The observations of a test that belong to an execution: its plan id or its own. */
export function sideOf(history: History, execution: string | undefined): SideRuns {
  if (!execution) return { observation: null, runs: [] }
  const matches = history.observations.filter((o) => o.plan === execution || o.execution === execution)
  return {
    observation: matches[0] ?? null,
    runs: matches.flatMap((o) => o.runs),
  }
}

export interface Column {
  side: 'a' | 'b'
  run: HistoryRun
  label: string
}

export interface Grid {
  rows: string[]
  columns: Column[]
  cells: { r: number; c: number; level: number; tone?: Tone; label: string }[]
}

/** Criteria in the order the test defines them, then any a run graded that the definition no longer has. */
function criteriaOrder(history: History, runs: readonly HistoryRun[]): string[] {
  const out = history.criteria.map((c) => c.id)
  for (const run of runs) for (const c of run.criteria) if (!out.includes(c.id)) out.push(c.id)
  return out
}

/** A row per criterion, a column per run (before, then after); a cell is the share of its points awarded. */
export function grid(history: History, a: SideRuns, b: SideRuns): Grid {
  const columns: Column[] = [
    ...a.runs.map((run, i) => ({
      side: 'a' as const,
      run,
      label: `A${i + 1}`,
    })),
    ...b.runs.map((run, i) => ({
      side: 'b' as const,
      run,
      label: `B${i + 1}`,
    })),
  ]
  const rows = criteriaOrder(
    history,
    columns.map((c) => c.run),
  )
  const cells: Grid['cells'] = []
  columns.forEach((col, c) => {
    rows.forEach((id, r) => {
      const found = col.run.criteria.find((x) => x.id === id)
      if (!found?.possible) return
      const share = Math.max(0, Math.min(1, found.awarded / found.possible))
      cells.push({
        r,
        c,
        level: share,
        tone: share === 0 ? 'danger' : share < 1 ? 'warning' : undefined,
        label: `${col.label}, ${id}: ${found.awarded} of ${found.possible}`,
      })
    })
  })
  return { rows, columns, cells }
}

export interface CriterionChange {
  id: string
  possible: number
  /** Mean points awarded on each side; null where no run graded it. */
  a: number | null
  b: number | null
  delta: number
  /** Runs in which it got none of its points, on each side. */
  failed: { a: number; b: number }
  what: string
}

const mean = (xs: readonly number[]): number | null => (xs.length ? xs.reduce((s, x) => s + x, 0) / xs.length : null)

/** Each criterion's points on both sides, the ones that lost the most first. */
export function criterionChanges(history: History, a: SideRuns, b: SideRuns): CriterionChange[] {
  const ids = criteriaOrder(history, [...a.runs, ...b.runs])
  return ids
    .map((id) => {
      const pick = (runs: readonly HistoryRun[]) => runs.flatMap((r) => r.criteria.filter((c) => c.id === id))
      const ca = pick(a.runs)
      const cb = pick(b.runs)
      const ma = mean(ca.map((c) => c.awarded))
      const mb = mean(cb.map((c) => c.awarded))
      const def = history.criteria.find((c) => c.id === id)
      return {
        id,
        possible: def?.points ?? ca[0]?.possible ?? cb[0]?.possible ?? 0,
        a: ma,
        b: mb,
        delta: ma !== null && mb !== null ? mb - ma : 0,
        failed: {
          a: ca.filter((c) => c.possible > 0 && c.awarded === 0).length,
          b: cb.filter((c) => c.possible > 0 && c.awarded === 0).length,
        },
        what: def?.what ?? '',
      }
    })
    .sort((x, y) => x.delta - y.delta || x.id.localeCompare(y.id))
}

/** The test's score over time, oldest first: one point per execution it ran in. */
export function scoreOverTime(history: History): {
  at: number | null
  score: number | null
  execution: string
  plan: string | null
}[] {
  return [...history.observations]
    .sort((x, y) => (x.at ?? 0) - (y.at ?? 0))
    .map((o) => ({
      at: o.at,
      score: o.score,
      execution: o.execution,
      plan: o.plan,
    }))
}
