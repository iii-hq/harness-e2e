/**
 * The worker's answers the app reads, each turned into the few fields a screen
 * shows. Only the cheap reads: the release overview (cached by the worker),
 * execution summaries, the verdict of two executions, the test catalogue and a
 * test's history. Never `execution-get`, which carries whole reports.
 */

import { arr, bool, each, instant, last, num, type Obj, obj, str, strMap, strs } from './json'
import { readSummary, type Summary } from './verdict'
import { modelName } from './words'

export const FN = {
  overview: 'e2e::dashboard::release-overview-get',
  executions: 'e2e::dashboard::executions-list',
  verdict: 'e2e::dashboard::execution-verdict',
  tests: 'e2e::dashboard::tests-list',
  history: 'e2e::dashboard::test-history-get',
  start: 'e2e::dashboard::execution-start',
  commits: 'e2e::dashboard::version-compare',
  changed: 'e2e::dashboard::changed',
} as const

/* ------------------------------------------------------------ setups */

/** What a group of runs is: one suite, on one model and profile, on one stack. */
export interface Setup {
  key: string
  suite: string
  suiteLabel: string
  provider: string
  model: string
  profile: string | null
  stack: string
}

export function readSetup(value: unknown): Setup | null {
  const o = obj(value)
  const suite = str(o?.suite)
  const model = str(o?.model)
  if (!o || !suite || !model) return null
  const provider = str(o.provider) ?? ''
  const profile = str(o.profile)
  const stack = str(o.stack) ?? 'default'
  return {
    key: [suite, provider, model, profile ?? '', stack].join('|'),
    suite,
    suiteLabel: str(o.suite_label) || suite,
    provider,
    model,
    profile,
    stack,
  }
}

/** `Core runtime regression` */
export const setupTitle = (s: Setup): string => s.suiteLabel
/** `deepseek-flash · tech-lead · stack docker` */
export const setupDetail = (s: Setup): string =>
  [
    modelName(s.model),
    s.profile,
    s.stack !== 'default' && s.stack !== 'not_recorded' && s.stack !== 'any' ? `stack ${s.stack}` : null,
  ]
    .filter(Boolean)
    .join(' \u00b7 ')

/* ------------------------------------------------------------ releases */

export interface Measures {
  score: number | null
  completed: number | null
  planned: number | null
  costPerRun: number | null
  durationMs: number | null
  tokens: number | null
  turns: number | null
}

const readMeasures = (value: unknown): Measures | null => {
  const m = obj(value)
  if (!m) return null
  const input = num(m.input_tokens_mean)
  const output = num(m.output_tokens_mean)
  return {
    score: num(m.score_mean),
    completed: num(m.completed),
    planned: num(m.planned),
    costPerRun: num(m.cost_usd_mean),
    durationMs: num(m.duration_ms_mean),
    tokens: input === null && output === null ? null : (input ?? 0) + (output ?? 0),
    turns: num(m.turns_mean),
  }
}

/** Completed over counted runs, 0..1. */
export const completedShare = (m: Measures | null, counted?: number | null): number | null => {
  if (!m || m.completed === null) return null
  const of = counted ?? m.planned
  return of ? m.completed / of : null
}

export interface PointTest {
  id: string
  state: string
  score: number | null
}

/** One execution as the release overview places it. */
export interface Point {
  execution: string
  at: number | null
  release: string | null
  engine: string | null
  workers: Record<string, string>
  url: string | null
  counted: number
  measures: Measures | null
  tests: PointTest[]
}

const readPoint = (value: unknown): Point | null => {
  const p = obj(value)
  const execution = str(p?.execution_id)
  if (!p || !execution) return null
  return {
    execution,
    at: instant(p.started_at),
    release: str(p.release),
    engine: str(p.engine),
    workers: strMap(p.workers),
    url: str(obj(p.source)?.url),
    counted: num(p.counted) ?? 0,
    measures: readMeasures(p.measures),
    tests: each(p.tests, (t) => {
      const id = str(t.id)
      return id ? { id, state: str(t.state) ?? 'not_run', score: num(t.score) } : null
    }),
  }
}

export interface Side {
  execution: string
  measures: Measures | null
  counted: number
}

const readSide = (value: unknown): Side | null => {
  const o = obj(value)
  const execution = str(o?.execution)
  return o && execution
    ? {
        execution,
        measures: readMeasures(o.measures),
        counted: num(o.counted_runs) ?? 0,
      }
    : null
}

export interface VersionChange {
  name: string
  from: string
  to: string
}

const readChanges = (value: unknown): VersionChange[] =>
  each(value, (c) => {
    const name = str(c.name)
    const from = str(c.from)
    const to = str(c.to)
    return name && from && to ? { name, from, to } : null
  })

/** A setup that ran on both releases, and how it moved. */
export interface SetupStep {
  setup: Setup
  before: Side
  after: Side
  comparedTests: number
  scoreDelta: number | null
  completedDelta: number | null
  alsoChanged: VersionChange[]
  testsLeftOut: { test: string; reason: string }[]
  /** The worker's verdict on the step: only the latest step carries one. */
  verdict: Summary | null
}

export interface SetupLeftOut {
  setup: Setup
  reason: string
  onlyIn: string | null
}

export interface ReleaseStep {
  previous: string
  compared: SetupStep[]
  leftOut: SetupLeftOut[]
}

export interface Release {
  release: string
  executions: string[]
  /** Each setup's first finished Release Control execution of the release. */
  firsts: {
    setup: Setup
    point: Point
    infraFailed: number
    harnessFailed: number
    notRun: number
  }[]
  step: ReleaseStep | null
}

export interface Overview {
  /** Oldest first. */
  releases: Release[]
  latest: string | null
  previous: string | null
  latestAt: number | null
  /** Local and Docker runs placed beside a release: they never count. */
  locals: {
    execution: string
    release: string | null
    setup: Setup
    at: number | null
    point: Point | null
  }[]
  outside: number
  unversioned: number
}

export function readOverview(value: unknown): Overview {
  const o = obj(value) ?? {}
  const releases = each(o.releases, (r): Release | null => {
    const release = str(r.release)
    if (!release) return null
    const s = obj(r.step)
    const step: ReleaseStep | null =
      s && str(s.previous)
        ? {
            previous: str(s.previous) ?? '',
            compared: each(s.compared, (c) => {
              const setup = readSetup(c.combination)
              const after = readSide(c.latest)
              const before = readSide(c.previous)
              if (!setup || !after || !before) return null
              return {
                setup,
                before,
                after,
                comparedTests: num(c.compared_tests) ?? 0,
                scoreDelta: num(c.score_delta),
                completedDelta: num(c.completed_delta),
                alsoChanged: readChanges(c.also_changed),
                testsLeftOut: each(c.tests_left_out, (t) => {
                  const test = str(t.test)
                  return test ? { test, reason: str(t.reason) ?? '' } : null
                }),
                verdict: readSummary(c.calibrated),
              }
            }),
            leftOut: each(s.left_out, (l) => {
              const setup = readSetup(l.combination)
              return setup ? { setup, reason: str(l.reason) ?? '', onlyIn: str(l.only_in) } : null
            }),
          }
        : null
    return {
      release,
      executions: arr(r.executions).flatMap((e) => (typeof e === 'string' ? [e] : [])),
      firsts: each(r.firsts, (f) => {
        const setup = readSetup(f.combination)
        const point = readPoint(f.point)
        if (!setup || !point) return null
        return {
          setup,
          point,
          infraFailed: num(f.infra_failed_runs) ?? 0,
          harnessFailed: num(f.harness_failed_runs) ?? 0,
          notRun: num(f.not_run) ?? 0,
        }
      }),
      step,
    }
  })
  const v = obj(o.verdict)
  return {
    releases,
    latest: str(v?.latest) ?? last(releases)?.release ?? null,
    previous: str(v?.previous),
    latestAt: instant(v?.latest_started_at),
    locals: each(o.locals, (l) => {
      const execution = str(l.execution_id)
      const setup = readSetup(l.combination)
      if (!execution || !setup) return null
      return {
        execution,
        release: str(l.release),
        setup,
        at: instant(l.started_at),
        point: readPoint(l.point),
      }
    }),
    outside: num(obj(o.outside_release_control)?.executions) ?? 0,
    unversioned: num(o.unversioned) ?? 0,
  }
}

/* ------------------------------------------------------------ executions */

export type RunState = 'running' | 'passed' | 'failed' | 'incomplete' | 'cancelled' | 'importing' | 'unknown'

export interface ScenarioRow {
  id: string
  score: number | null
  passRate: number | null
  status: string | null
}

/** What an execution is: the request it ran and the stack it ran on. */
export interface Identity {
  model: string | null
  provider: string | null
  profile: string | null
  suite: string | null
  suiteDigest: string | null
  runs: number | null
  where: string | null
  stackName: string | null
  /** Worker → the build it ran: a version, `@sha7` (a `*` when dirty) or a version a lock resolved. */
  workers: Record<string, string>
}

export interface ExecutionRow {
  id: string
  label: string | null
  state: RunState
  at: number | null
  finishedAt: number | null
  origin: 'local' | 'docker' | 'github' | 'unknown'
  releaseControl: boolean
  url: string | null
  identity: Identity
  harness: string | null
  score: number | null
  passRate: number | null
  costUsd: number | null
  durationS: number | null
  tokens: number | null
  testsDone: number | null
  testsPlanned: number | null
  scenarios: ScenarioRow[]
  progress: { done: number; planned: number } | null
  failure: string | null
  /** The request it ran, verbatim: Run again sends it back. */
  parameters: unknown
}

const stateOf = (o: Obj): RunState => {
  const state = str(o.state) ?? ''
  const status = str(o.status) ?? ''
  if (state === 'running' || status === 'running' || state === 'cancelling') return 'running'
  if (state === 'importing') return 'importing'
  if (state === 'cancelled' || status === 'cancelled') return 'cancelled'
  if (status === 'passed') return 'passed'
  if (status === 'incomplete' || state === 'interrupted') return 'incomplete'
  if (/fail|error/.test(status)) return 'failed'
  return state === 'completed' ? 'passed' : 'unknown'
}

/** The build a stack worker ran, the way people name it. */
const buildOf = (w: Obj): string | null => {
  const commit = str(w.commit)
  if (commit) return `@${commit.slice(0, 7)}${bool(w.dirty) ? '*' : ''}`
  return str(w.resolved) ?? str(w.requested) ?? str(w.observed)
}

/** A plan execution lists its workers; a native run says the versions of its lock. */
export function readWorkers(stack: unknown): Record<string, string> {
  const out: Record<string, string> = {}
  if (Array.isArray(stack)) {
    for (const item of stack) {
      const w = obj(item)
      const name = str(w?.name)
      const build = w && buildOf(w)
      if (name && build) out[name] = build
    }
    return out
  }
  return strMap(obj(stack)?.versions)
}

export function readExecution(value: unknown): ExecutionRow | null {
  const o = obj(value)
  const id = str(o?.id)
  if (!o || !id) return null
  const p = obj(o.parameters)
  const suite = obj(p?.suite)
  const source = obj(o.source)
  const kind = str(source?.kind)
  const totals = obj(o.totals)
  const workers = readWorkers(o.stack)
  const subjects = arr(o.subjects)
  const subject = obj(subjects[0])
  const scenarios = each(subject?.scenarios, (s) => {
    const sid = str(s.id)
    return sid
      ? {
          id: sid,
          score: num(s.mean_score),
          passRate: num(s.pass_rate),
          status: str(s.status),
        }
      : null
  })
  const scored = scenarios.filter((s) => s.score !== null)
  const plan = obj(o.plan_execution)
  const live = obj(o.live_progress)
  const planned = num(plan?.planned) ?? num(live?.planned_slots)
  const finished = num(plan?.finished) ?? num(live?.runs_committed)
  const release = obj(o.release)
  return {
    id,
    label: str(o.label) || null,
    state: stateOf(o),
    at: instant(o.started_at),
    finishedAt: instant(o.completed_at),
    origin: kind === 'local' || kind === 'docker' || kind === 'github' ? kind : 'unknown',
    releaseControl: !!str(source?.release_control_execution_id),
    url: str(source?.url),
    identity: {
      model: str(p?.model) ?? str(subject?.model),
      provider: str(p?.provider) ?? str(subject?.provider),
      profile: str(p?.agent),
      suite: str(suite?.label) || str(suite?.id),
      suiteDigest: str(suite?.sha256),
      runs: num(p?.runs),
      where: str(p?.where),
      stackName: str(obj(p?.stack)?.name),
      workers,
    },
    harness: workers.harness ?? str(release?.harness_version) ?? str(release?.version),
    score: scored.length ? scored.reduce((sum, s) => sum + (s.score ?? 0), 0) / scored.length : null,
    passRate: num(totals?.scenario_pass_rate),
    costUsd: num(totals?.total_cost_usd),
    durationS: num(totals?.wall_time_seconds),
    tokens: num(totals?.total_tokens),
    testsDone: num(totals?.received_reports),
    testsPlanned: num(totals?.expected_reports) ?? (strs(p?.scenarios).length || null),
    scenarios,
    progress: planned ? { done: finished ?? 0, planned } : null,
    failure: str(obj(o.first_failure)?.message),
    parameters: o.parameters ?? null,
  }
}

export interface ExecutionPage {
  rows: ExecutionRow[]
  total: number
  next: string | null
}

export const readExecutions = (value: unknown): ExecutionPage => {
  const o = obj(value) ?? {}
  return {
    rows: each(o.executions, readExecution),
    total: num(o.total) ?? 0,
    next: str(o.next_cursor),
  }
}

/** `Core runtime regression · deepseek-flash`, or the label it was given. */
export const executionTitle = (e: ExecutionRow): string =>
  e.label ||
  [e.identity.suite, e.identity.model && modelName(e.identity.model)].filter(Boolean).join(' \u00b7 ') ||
  e.id

export const ORIGIN: Record<ExecutionRow['origin'], string> = {
  local: 'This machine',
  docker: 'Docker',
  github: 'GitHub',
  unknown: 'Imported',
}

/* ------------------------------------------------------------ tests */

export interface TestRow {
  id: string
  family: string
  /** Newest last, up to 8. */
  recent: number[]
  last: {
    at: number | null
    score: number | null
    status: string | null
    current: boolean
  } | null
  runsCurrent: number
  runsTotal: number
  task: string | null
}

export const readTests = (value: unknown): { rows: TestRow[]; total: number } => {
  const o = obj(value) ?? {}
  const rows = each(o.rows, (r): TestRow | null => {
    const id = str(r.test_id)
    if (!id) return null
    const last = obj(r.last_run)
    const recent = arr(r.recent_scores).flatMap((s) => {
      const n = num(s) ?? num(obj(s)?.score)
      return n === null ? [] : [n]
    })
    return {
      id,
      family: id.includes('_') ? id.slice(0, id.indexOf('_')) : id,
      recent,
      last: last
        ? {
            at: instant(last.at),
            score: num(last.score),
            status: str(last.status),
            current: str(last.definition) !== 'previous',
          }
        : null,
      runsCurrent: num(r.runs_current) ?? 0,
      runsTotal: num(r.runs_total) ?? 0,
      task: str(obj(r.spec)?.summary) ?? str(obj(obj(r.spec)?.execution)?.task),
    }
  })
  return { rows, total: num(o.total) ?? rows.length }
}

export interface CriterionResult {
  id: string
  possible: number
  awarded: number
  /** The grader's reason, as it wrote it. */
  reason: string | null
}

export interface HistoryRun {
  run: string
  score: number | null
  status: string
  completion: string | null
  durationS: number | null
  turns: number | null
  functionCalls: number | null
  callErrors: number | null
  tokens: { input: number | null; output: number | null }
  byWorker: { worker: string; calls: number }[]
  sessions: number
  criteria: CriterionResult[]
}

export interface Observation {
  execution: string
  plan: string | null
  at: number | null
  model: string
  profile: string | null
  system: string | null
  score: number | null
  runs: HistoryRun[]
}

export interface History {
  test: string
  observations: Observation[]
  /** The criteria the score counts, with their points, from the test's definition. */
  criteria: { id: string; points: number; what: string }[]
  task: string | null
  prompt: string | null
}

export const readHistory = (value: unknown, spec?: unknown): History => {
  const o = obj(value) ?? {}
  const sp = obj(spec)
  return {
    test: str(o.test_id) ?? '',
    observations: each(o.observations, (ob) => {
      const execution = str(ob.execution_id)
      if (!execution) return null
      return {
        execution,
        plan: str(ob.plan_execution_id),
        at: instant(ob.completed_at),
        model: str(ob.subject_model) ?? '',
        profile: str(ob.agent_profile),
        system: str(ob.system_label),
        score: num(ob.mean_score),
        runs: each(ob.runs, (r) => {
          const run = str(r.run_id)
          if (!run) return null
          return {
            run,
            score: num(r.score),
            status: str(r.status) ?? 'unknown',
            completion: str(r.completion),
            durationS: num(r.duration_seconds),
            turns: num(r.turns),
            functionCalls: num(r.function_calls),
            callErrors: num(r.function_call_errors),
            tokens: {
              input: num(obj(r.details)?.input_tokens),
              output: num(obj(r.details)?.output_tokens),
            },
            byWorker: each(obj(r.details)?.calls_by_worker, (w) => {
              const worker = str(w.worker)
              return worker ? { worker, calls: num(w.calls) ?? 0 } : null
            }),
            sessions: arr(obj(r.details)?.sessions).length,
            criteria: each(obj(r.details)?.criteria, (c) => {
              const id = str(c.id)
              return id
                ? {
                    id,
                    possible: num(c.possible) ?? 0,
                    awarded: num(c.awarded) ?? 0,
                    reason: str(c.reason),
                  }
                : null
            }),
          }
        }),
      }
    }),
    criteria: each(sp?.criteria, (c) => {
      const id = str(c.id)
      return id
        ? {
            id,
            points: num(c.weight) ?? num(c.points) ?? 0,
            what: str(c.description) ?? '',
          }
        : null
    }),
    task: str(sp?.summary),
    prompt: str(sp?.prompt),
  }
}
