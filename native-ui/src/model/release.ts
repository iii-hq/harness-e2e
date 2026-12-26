/**
 * A Harness release against the one before it, setup by setup, from the
 * release overview. Only the latest step carries the worker's verdict; an
 * older step shows how it moved, and its comparison asks the worker for the
 * verdict when opened.
 */

import {
  completedShare,
  type Measures,
  type Overview,
  type Release,
  type Setup,
  type SetupLeftOut,
  type SetupStep,
  setupDetail,
  setupTitle,
} from './api'
import { type Change, releaseChanges } from './changes'
import { last as lastOf } from './json'
import { byConcern, LOOK, type Mark, overall, verdictLine } from './verdict'
import { percentDelta, plural, points, relative, version } from './words'

export interface SetupVerdict {
  step: SetupStep
  mark: Mark
  /** Whether `mark` is the worker's verdict (the latest step) or only a reading of the deltas. */
  judged: boolean
  title: string
  detail: string
  line: string
}

export interface ReleaseView {
  release: string
  previous: string | null
  at: number | null
  latest: boolean
  mark: Mark
  judged: boolean
  /** For a list of releases: `Worse on 1 of 2 setups · 1 not compared`. */
  line: string
  /** Under the verdict word: what moved on the most worrying setup, `Score −3.3 pts · same cost`. */
  headline: string
  /** `2 setups · 2 not compared` */
  scope: string
  setups: SetupVerdict[]
  leftOut: SetupLeftOut[]
  changes: Change[]
}

const pointOf = (r: Release, key: string) => r.firsts.find((f) => f.setup.key === key)?.point ?? null

const setupVerdict = (step: SetupStep): SetupVerdict => {
  const judged = !!step.verdict
  return {
    step,
    mark: step.verdict?.mark ?? 'none',
    judged,
    title: setupTitle(step.setup),
    detail: setupDetail(step.setup),
    line: step.verdict
      ? verdictLine(step.verdict)
      : [
          step.scoreDelta === null ? null : `Score ${points(step.scoreDelta)}`,
          step.completedDelta === null ? null : `completed ${percentDelta(step.completedDelta)}`,
        ]
          .filter(Boolean)
          .join(' \u00b7 ') || 'Nothing measured on both',
  }
}

export function releaseView(o: Overview, release: string): ReleaseView | null {
  const r = o.releases.find((x) => x.release === release)
  if (!r) return null
  const latest = release === o.latest
  const step = r.step
  const setups = (step?.compared ?? []).map(setupVerdict).sort((x, y) => byConcern(x.mark, y.mark))
  const judged = setups.some((s) => s.judged)
  const mark = judged ? overall(setups.map((s) => s.mark)) : 'none'
  const leftOut = step?.leftOut ?? []
  const same = setups.filter((s) => s.mark === mark).length
  const parts: string[] = []
  if (!step) parts.push('The first release measured: nothing to compare with')
  else if (!setups.length) parts.push('No setup ran on both releases')
  else if (judged && mark !== 'none') parts.push(`${LOOK[mark].word} on ${same} of ${plural(setups.length, 'setup')}`)
  else parts.push(`${plural(setups.length, 'setup')} compared`)
  if (leftOut.length) parts.push(`${leftOut.length} not compared`)
  const also = step?.compared.find((c) => c.alsoChanged.length)?.alsoChanged ?? []
  const first = step?.compared[0]
  const prev = step ? o.releases.find((x) => x.release === step.previous) : undefined
  const workers =
    first && prev
      ? {
          before: pointOf(prev, first.setup.key)?.workers ?? {},
          after: pointOf(r, first.setup.key)?.workers ?? {},
        }
      : undefined
  return {
    release,
    previous: step?.previous ?? null,
    at: latest ? o.latestAt : (r.firsts[0]?.point.at ?? null),
    latest,
    mark,
    judged,
    line: parts.join(' \u00b7 '),
    headline: judged && setups[0]?.step.verdict ? verdictLine(setups[0].step.verdict) : parts.join(' \u00b7 '),
    scope: [
      setups.length ? plural(setups.length, 'setup') : null,
      leftOut.length ? `${leftOut.length} not compared` : null,
    ]
      .filter(Boolean)
      .join(' \u00b7 '),
    setups,
    leftOut,
    changes: step ? releaseChanges(step.previous, release, also, workers) : [],
  }
}

export const latestView = (o: Overview): ReleaseView | null => (o.latest ? releaseView(o, o.latest) : null)

/** Every release, newest first, with its step. */
export const timeline = (o: Overview): ReleaseView[] =>
  [...o.releases]
    .reverse()
    .map((r) => releaseView(o, r.release))
    .filter((v): v is ReleaseView => v !== null)

/** The setup a summary reads: the most worrying one of the latest step, else the one with most runs. */
export function decidingSetup(view: ReleaseView | null, o: Overview): Setup | null {
  if (view?.setups.length) return view.setups[0].step.setup
  const newest = lastOf(o.releases)
  return newest?.firsts.slice().sort((x, y) => y.point.counted - x.point.counted)[0]?.setup ?? null
}

export interface Metric {
  id: 'score' | 'completed' | 'cost'
  label: string
  value: string
  unit: string
  delta: string
  deltaTone: 'success' | 'danger' | 'secondary'
  /** One per release, oldest first; null where the setup did not run. */
  series: (number | null)[]
  labels: string[]
  /** The chart's scale: from zero, so a small change looks small. */
  min: number
  max: number
}

/** Score, completed and cost per run of a setup across the releases, with the latest step's change. */
export function metrics(o: Overview, setup: Setup | null): Metric[] {
  if (!setup) return []
  const releases = o.releases
  const points_ = releases.map((r) => pointOf(r, setup.key))
  const labels = releases.map((r) => version(r.release))
  const last = lastOf(points_)?.measures ?? null
  const step = lastOf(releases)?.step?.compared.find((c) => c.setup.key === setup.key) ?? null
  const before: Measures | null = step?.before.measures ?? null
  // Colour only what the worker's verdict says moved: a change inside the noise stays grey.
  const v = step?.verdict ?? null
  const scoreTone: Metric['deltaTone'] =
    v?.quality?.state === 'improved' || v?.mark === 'better'
      ? 'success'
      : v?.quality?.state === 'inferior' ||
          v?.quality?.state === 'fell' ||
          v?.qualifier === 'quality_fell' ||
          v?.qualifier === 'test_inferior'
        ? 'danger'
        : 'secondary'
  const completedTone: Metric['deltaTone'] = v?.qualifier === 'fewer_completed' ? 'danger' : 'secondary'
  const costTone: Metric['deltaTone'] =
    v?.cost?.state === 'more_expensive' ? 'danger' : v?.cost?.state === 'cheaper' ? 'success' : 'secondary'
  const costRatio = before?.costPerRun && last?.costPerRun != null ? last.costPerRun / before.costPerRun - 1 : null
  const completed = (m: Measures | null, counted?: number) => completedShare(m, counted)
  return [
    {
      id: 'score',
      label: 'Score',
      value: last?.score == null ? '\u2013' : String(Math.round(last.score * 10) / 10),
      unit: '',
      delta: step?.scoreDelta == null ? '' : points(step.scoreDelta),
      deltaTone: scoreTone,
      series: points_.map((p) => p?.measures?.score ?? null),
      labels,
      min: 0,
      max: 100,
    },
    {
      id: 'completed',
      label: 'Completed',
      value: (() => {
        const share = completed(last, lastOf(points_)?.counted)
        return share === null ? '\u2013' : String(Math.round(share * 100))
      })(),
      unit: '%',
      delta: step?.completedDelta == null ? '' : percentDelta(step.completedDelta),
      deltaTone: completedTone,
      series: points_.map((p) => {
        const share = completed(p?.measures ?? null, p?.counted)
        return share === null ? null : Math.round(share * 1000) / 10
      }),
      labels,
      min: 0,
      max: 100,
    },
    {
      id: 'cost',
      label: 'Cost per run',
      value:
        last?.costPerRun == null
          ? '\u2013'
          : `$${last.costPerRun < 10 ? last.costPerRun.toFixed(2) : Math.round(last.costPerRun)}`,
      unit: '',
      delta: costRatio === null ? '' : relative(costRatio),
      deltaTone: costTone,
      series: points_.map((p) => p?.measures?.costPerRun ?? null),
      labels,
      min: 0,
      max: Math.max(0.01, ...points_.map((p) => p?.measures?.costPerRun ?? 0)) * 1.5,
    },
  ]
}

/** Each test of a setup on both sides of a step: the scores the overview carries, for the tests that moved most. */
export function stepTests(
  o: Overview,
  release: string,
  key: string,
): { test: string; a: number | null; b: number | null }[] {
  const i = o.releases.findIndex((r) => r.release === release)
  const r = o.releases[i]
  const prev = r?.step ? o.releases.find((x) => x.release === r.step?.previous) : undefined
  const after = r ? pointOf(r, key) : null
  const before = prev ? pointOf(prev, key) : null
  if (!after || !before) return []
  const ids = new Set([...after.tests.map((t) => t.id), ...before.tests.map((t) => t.id)])
  return [...ids].map((test) => ({
    test,
    a: before.tests.find((t) => t.id === test)?.score ?? null,
    b: after.tests.find((t) => t.id === test)?.score ?? null,
  }))
}
