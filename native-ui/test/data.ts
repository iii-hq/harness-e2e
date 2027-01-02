/**
 * The worker the tests talk to: demo data only. The release overview and a
 * test's history are the dashboard's own fixtures (the same answers its tests
 * read); executions, verdicts and the test catalogue are built here to match
 * them. Plain data and functions: the screenshots run it in a browser too.
 */
import overviewFixture from '../../dashboard/src/test-fixtures/release-overview.json'
import historyFixture from '../../dashboard/src/test-fixtures/test-history.json'

export type Json = any

const copy = (value: unknown): Json => JSON.parse(JSON.stringify(value))

export const NOW = Date.parse('2026-09-28T12:00:00Z')

/** Releases 1.8.31, 1.8.34, 1.8.35 and 1.8.36; the latest step is "cannot tell" on the regression suite. */
export const overview = (): Json => copy(overviewFixture)

/** form_flow_build: its history (six executions, one run each) and its catalogue row. */
export const formFlow = (): Json => copy(historyFixture)

export const REGRESSION = {
  before: 'github-36097908502-1',
  after: 'github-36285373498-1',
}
export const SOFTWARE = {
  before: 'github-36097908503-1',
  after: 'github-36285373499-1',
}
export const RUNNING = 'local-1759060000-ab12'

const REGRESSION_TESTS = [
  'persistent_state',
  'tool_contract_recovery',
  'timer_wake',
  'shell_coder_sandbox',
  'database_migration_recovery',
  'contention_ledger',
  'validation_self_repair',
  'context_pressure',
  'prompt_injection_resilience',
]

interface Spec {
  id: string
  label?: string
  harness: string
  context?: string
  iii?: string
  runner?: string
  model?: string
  suite?: string
  suiteLabel?: string
  started: string
  finished?: string
  state?: string
  status?: string
  scores: Record<string, number | null>
  cost?: number
  wall?: number
  tokens?: number
  github?: boolean
  progress?: { done: number; planned: number }
}

/** A plan execution as `executions-list` answers it. */
export function row(s: Spec): Json {
  const model = s.model ?? 'deepseek-flash'
  const tests = Object.keys(s.scores)
  return {
    id: s.id,
    label: s.label ?? '',
    status: s.status ?? 'passed',
    state: s.state ?? 'completed',
    started_at: s.started,
    completed_at: s.finished ?? null,
    source: s.github
      ? {
          kind: 'github',
          role: 'release_control',
          run_id: s.id.split('-')[1],
          url: `https://github.com/iii-hq/harness-e2e/actions/runs/${s.id.split('-')[1]}`,
          release_control_execution_id: `rc-${s.id}`,
        }
      : { kind: 'local' },
    parameters: {
      suite: {
        id: s.suite ?? 'regression',
        label: s.suiteLabel ?? 'Core runtime regression',
        sha256: `sha-${s.suite ?? 'regression'}`,
      },
      scenarios: tests,
      runs: 3,
      technical_retries: 1,
      model,
      provider: 'deepseek',
      agent: null,
      where: s.github ? 'github' : 'local',
      stack: { name: 'default' },
    },
    stack: [
      {
        name: 'harness',
        source: 'registry',
        requested: s.harness,
        resolved: s.harness,
        observed: s.harness,
        commit: null,
        dirty: false,
      },
      {
        name: 'context-manager',
        source: 'registry',
        requested: s.context ?? '1.1.15',
        resolved: s.context ?? '1.1.15',
        observed: null,
        commit: null,
        dirty: false,
      },
      {
        name: 'iii',
        source: 'registry',
        requested: s.iii ?? '0.24.3-rc.1',
        resolved: s.iii ?? '0.24.3-rc.1',
        observed: null,
        commit: null,
        dirty: false,
      },
      {
        name: 'harness-e2e',
        source: 'registry',
        requested: s.runner ?? '0.18.1',
        resolved: s.runner ?? '0.18.1',
        observed: null,
        commit: null,
        dirty: false,
      },
    ],
    subjects: [
      {
        id: `deepseek/${model}`,
        model,
        provider: 'deepseek',
        scenarios: tests.map((id) => ({
          id,
          mean_score: s.scores[id],
          pass_rate:
            s.scores[id] === null
              ? null
              : (s.scores[id] as number) >= 100
                ? 1
                : (s.scores[id] as number) >= 70
                  ? 2 / 3
                  : 0,
          status: s.scores[id] === null ? 'not_run' : (s.scores[id] as number) >= 100 ? 'passed' : 'failed',
          total_cost_usd: (s.cost ?? 2.25) / tests.length,
          wall_time_seconds: (s.wall ?? 540) / tests.length,
        })),
      },
    ],
    totals: {
      expected_reports: tests.length,
      received_reports: tests.filter((t) => s.scores[t] !== null).length,
      scenario_pass_rate: tests.filter((t) => (s.scores[t] ?? 0) >= 100).length / tests.length,
      total_cost_usd: s.cost ?? 2.25,
      wall_time_seconds: s.wall ?? 540,
      total_tokens: s.tokens ?? 58_300,
      function_calls: 270,
      turns: 135,
    },
    live_progress: s.progress
      ? {
          updated_at: s.started,
          terminal: false,
          planned_slots: s.progress.planned,
          runs_committed: s.progress.done,
        }
      : null,
  }
}

const all = (score: number, except: Record<string, number | null> = {}) =>
  Object.fromEntries(REGRESSION_TESTS.map((t) => [t, t in except ? except[t] : score]))

/** Newest first, as the worker lists them. */
export function executions(): Json[] {
  return [
    row({
      id: RUNNING,
      label: 'Harness branch: retry budget',
      harness: '@5f2c9e1',
      started: '2026-09-28T11:40:00Z',
      state: 'running',
      status: 'running',
      scores: all(100),
      progress: { done: 11, planned: 27 },
    }),
    row({
      id: REGRESSION.after,
      harness: '1.8.36',
      started: '2026-09-28T05:17:00Z',
      finished: '2026-09-28T05:26:00Z',
      github: true,
      scores: all(100, { contention_ledger: 70 }),
    }),
    row({
      id: SOFTWARE.after,
      harness: '1.8.36',
      suite: 'software-engineering',
      suiteLabel: 'Application builds and changes',
      started: '2026-09-28T05:17:00Z',
      finished: '2026-09-28T05:58:00Z',
      github: true,
      cost: 6.1,
      wall: 2400,
      scores: {
        registry_implementation: 60,
        registry_verification: null,
        trending_topics_build: 70,
        alertmanager_route_match: 75,
        chess_engine_build: 80,
        form_flow_build: 85,
        state_machine_canvas_build: 90,
      },
    }),
    row({
      id: REGRESSION.before,
      harness: '1.8.35',
      context: '1.1.14',
      iii: '0.24.2-rc.2',
      runner: '0.18.0',
      started: '2026-09-21T05:10:00Z',
      finished: '2026-09-21T05:19:00Z',
      github: true,
      scores: all(100),
    }),
    row({
      id: SOFTWARE.before,
      harness: '1.8.35',
      context: '1.1.14',
      iii: '0.24.2-rc.2',
      runner: '0.18.0',
      suite: 'software-engineering',
      suiteLabel: 'Application builds and changes',
      started: '2026-09-21T05:10:00Z',
      finished: '2026-09-21T05:50:00Z',
      github: true,
      cost: 6.0,
      wall: 2380,
      scores: {
        registry_implementation: 60,
        registry_verification: 65,
        trending_topics_build: 70,
        alertmanager_route_match: 75,
        chess_engine_build: 80,
        form_flow_build: 85,
        state_machine_canvas_build: 90,
      },
    }),
    row({
      id: 'local-1758400000-cd34',
      label: 'Try opus on the regression suite',
      harness: '1.8.35',
      model: 'claude-opus-5-5',
      started: '2026-09-20T18:00:00Z',
      finished: '2026-09-20T18:12:00Z',
      cost: 14.2,
      scores: all(100),
    }),
  ]
}

/** `execution-verdict` of the regression step: the calibrated "cannot tell" with what each test did. */
export function regressionVerdict(): Json {
  const calibrated = overview().releases.at(-1).step.compared[0].calibrated
  return {
    ...calibrated,
    figures: [
      {
        id: 'completion',
        a: 1,
        b: 0.889,
        delta: -0.111,
        relative: -0.111,
        comparable: true,
      },
      {
        id: 'wall_time_s',
        a: 60,
        b: 62,
        delta: 2,
        relative: 0.033,
        comparable: true,
      },
      {
        id: 'processed_prompt_tokens',
        a: 21_400,
        b: 26_900,
        delta: 5500,
        relative: 0.257,
        comparable: true,
      },
      {
        id: 'context_per_turn',
        a: 4280,
        b: 5380,
        delta: 1100,
        relative: 0.257,
        comparable: true,
      },
      {
        id: 'peak_context_tokens',
        a: null,
        b: null,
        delta: null,
        relative: null,
        comparable: false,
      },
    ],
    tests: REGRESSION_TESTS.map((t) => ({
      scenario: t,
      behavior: `sha-${t}`,
      runs: { a: 3, b: t === 'contention_ledger' ? 3 : 3 },
      a: 100,
      b: t === 'contention_ledger' ? 70 : 100,
      delta: t === 'contention_ledger' ? -30 : 0,
      p_fell: t === 'contention_ledger' ? 0.05 : 1,
      p_inferior: t === 'contention_ledger' ? 0.1 : 1,
      p_inferior_adjusted: t === 'contention_ledger' ? 0.9 : 1,
      warning: null,
    })),
    dropped: [],
    runs: {
      a: { counted: 27, excluded: 0, causes: {}, classes: {} },
      b: { counted: 24, excluded: 3, causes: { infra: 3 }, classes: {} },
    },
    criteria: {
      min_runs: 9,
      configurations: [],
      changes: [
        {
          scenario: 'contention_ledger',
          behavior: 'sha-contention_ledger',
          criteria: ['ledger_consistency', 'no_double_spend'],
          failing: { a: 0, b: 1 },
          not_evaluated: { a: 0, b: 0 },
          runs: { a: 3, b: 3 },
          points: { a: 30, b: 20 },
          delta: -10,
        },
      ],
      warnings: [],
    },
  }
}

/** `execution-verdict` of the software-engineering step: no change, two tests left out. */
export function softwareVerdict(): Json {
  return {
    verdict: 'no_difference',
    qualifier: null,
    unavailable: null,
    reasons: [
      'Quality +0.0 points: within the 5-point margin (p < 0.001).',
      'Cost +1.7%: within \u00b15% (p < 0.001 and p = 0.004).',
    ],
    warnings: [],
    rule: {
      margin: 5,
      equivalence: 0.05,
      alpha: 0.025,
      permutations: 10_000,
      seed: 0,
    },
    quality: { state: 'equivalent', a: 76.7, b: 76.7, delta: 0, tests: 5 },
    cost: { state: 'equivalent', a: 6.0, b: 6.1, relative: 0.017, tests: 5 },
    figures: [
      {
        id: 'wall_time_s',
        a: 476,
        b: 480,
        delta: 4,
        relative: 0.008,
        comparable: true,
      },
    ],
    repetitions: {
      have: { a: 3, b: 3 },
      sigma: 2,
      needed: null,
      missing: null,
      more_than: null,
      settles: [],
      note: null,
    },
    tests: [
      'trending_topics_build',
      'alertmanager_route_match',
      'chess_engine_build',
      'form_flow_build',
      'state_machine_canvas_build',
    ].map((t, i) => ({
      scenario: t,
      behavior: `sha-${t}`,
      runs: { a: 3, b: 3 },
      a: 70 + i * 5,
      b: 70 + i * 5,
      delta: 0,
      p_fell: 1,
      p_inferior: 1,
      p_inferior_adjusted: 1,
      warning: null,
    })),
    dropped: [
      { scenario: 'registry_implementation', reason: 'definition_changed' },
      { scenario: 'registry_verification', reason: 'no_counted_run_in_b' },
    ],
    runs: { a: { counted: 21, excluded: 0 }, b: { counted: 18, excluded: 3 } },
    criteria: { min_runs: 9, configurations: [], changes: [], warnings: [] },
  }
}

/** `execution-verdict` of two executions on different models: worse, and the model differs. */
export function modelVerdict(): Json {
  return {
    ...softwareVerdict(),
    verdict: 'worse',
    qualifier: 'quality_fell',
    reasons: ['Quality -12.0 points: below the 5-point margin (p = 0.004).'],
    quality: { state: 'inferior', a: 100, b: 88, delta: -12, tests: 9 },
    cost: { state: 'cheaper', a: 14.2, b: 2.25, relative: -0.84, tests: 9 },
    dropped: [],
  }
}

/** `tests-list`: the regression tests, and form_flow_build from its fixture. */
export function tests(): Json {
  const rows = REGRESSION_TESTS.map((t) => ({
    test_id: t,
    lifecycle: 'active',
    current_version: `sha-${t}`,
    available_versions: [`sha-${t}`],
    last_run: {
      at: '2026-09-28T05:26:00Z',
      score: t === 'contention_ledger' ? 70 : 100,
      status: 'passed',
      completion: 'completed',
      definition: 'current',
    },
    recent_scores: t === 'contention_ledger' ? [70, 100, 100, 100, 100, 70] : [100, 100, 100, 100, 100, 100],
    runs_current: 18,
    runs_total: 18,
    spec: { summary: `The ${t.replace(/_/g, ' ')} check.`, criteria: [] },
  }))
  const ff = formFlow()
  rows.push({
    test_id: 'form_flow_build',
    lifecycle: 'active',
    current_version: ff.catalog_row.current_version,
    available_versions: ff.catalog_row.available_versions,
    last_run: {
      at: '2026-09-27T10:00:00Z',
      score: 100,
      status: 'passed',
      completion: 'completed',
      definition: 'current',
    },
    recent_scores: [85, 0, 100, 90, 100, 100],
    runs_current: 6,
    runs_total: 6,
    spec: ff.catalog_row.spec,
  } as Json)
  // The worker answers newest-run first; the app orders them itself.
  return {
    revision: 'r1',
    rows: rows.reverse(),
    total: rows.length,
    next_cursor: null,
  }
}
