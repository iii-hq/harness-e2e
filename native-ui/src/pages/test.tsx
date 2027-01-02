/**
 * One test, before and after: the two scores, every run's criteria as a grid
 * (where the points went), each criterion's change, the score over time, and
 * what the test asks, one tap away.
 */

import {
  Card,
  Chart,
  Column,
  createMemo,
  createSignal,
  For,
  HeatGrid,
  iii,
  type JsonObject,
  ListRow,
  onCleanup,
  onMount,
  Page,
  Row,
  Scroll,
  Show,
  Text,
} from '@iii-dev/native-ui'
import type { History, HistoryRun } from '../model/api'
import { criterionChanges, grid, type Sides, scoreOverTime, sideOf } from '../model/test'
import { deltaTone } from '../model/verdict'
import { duration, plural, points, score, testName } from '../model/words'
import { historyOf, why } from '../store'
import { DeltaBadge, Hint, Lead, Section, Waiting } from '../ui'

const MARGIN = 5

export function TestPage(props: { params: JsonObject }) {
  const test = () => String(props.params.test ?? '')
  const a = () => (typeof props.params.a === 'string' ? props.params.a : undefined)
  const b = () => (typeof props.params.b === 'string' ? props.params.b : undefined)
  const names = (): [string, string] => [
    typeof props.params.before === 'string' ? props.params.before : 'Before',
    typeof props.params.after === 'string' ? props.params.after : 'After',
  ]
  const [history, setHistory] = createSignal<History | null>(null)
  const [error, setError] = createSignal<string | null>(null)
  let live = true
  onCleanup(() => {
    live = false
  })
  const load = () => {
    setError(null)
    historyOf(test()).then(
      (h) => live && setHistory(h),
      (e) => live && setError(why(e)),
    )
  }
  onMount(load)
  const sides = createMemo((): Sides | null => {
    const h = history()
    return h ? { a: sideOf(h, a()), b: sideOf(h, b()) } : null
  })
  /** The verdict's scores when it came from a comparison; else the history's. */
  const scores = createMemo(() => {
    const given = [props.params.sa, props.params.sb]
    if (typeof given[0] === 'number' && typeof given[1] === 'number') return { a: given[0], b: given[1] }
    const s = sides()
    const sa = s?.a.observation?.score ?? null
    const sb = s?.b.observation?.score ?? null
    return sa !== null && sb !== null ? { a: sa, b: sb } : null
  })
  const pair = () => !!(a() && b())
  return (
    <Page
      testTag="test"
      title={testName(test())}
      subtitle={pair() ? `${names()[0]} \u2192 ${names()[1]}` : 'Every recent run'}
    >
      <Scroll gap={24} padding={[12, 0, 32, 0]}>
        <Show when={scores()}>
          {(s) => (
            <Column padding={[0, 16]}>
              <Card gap={12} testTag="test-scores">
                <Row gap={16} align="center">
                  <Column gap={2} weight={1}>
                    <Text role="small" tone="muted">
                      {names()[0]}
                    </Text>
                    <Text role="display" tone="secondary" testTag="test-score-a">
                      {score(s().a)}
                    </Text>
                  </Column>
                  <Text role="title" tone="muted">
                    {'\u2192'}
                  </Text>
                  <Column gap={2} weight={1}>
                    <Text role="small" tone="muted">
                      {names()[1]}
                    </Text>
                    <Text role="display" tone={deltaTone(s().b - s().a, MARGIN)} testTag="test-score-b">
                      {score(s().b)}
                    </Text>
                  </Column>
                  <DeltaBadge
                    testTag="test-delta"
                    text={points(s().b - s().a)}
                    tone={deltaTone(s().b - s().a, MARGIN)}
                  />
                </Row>
              </Card>
            </Column>
          )}
        </Show>
        <Show when={history()} fallback={<Waiting what="the runs of this test" error={error()} retry={load} />}>
          {(h) => (
            <>
              <Show when={pair()}>
                <Runs history={h()} sides={sides()!} test={test()} />
                <Criteria history={h()} sides={sides()!} />
              </Show>
              <OverTime history={h()} a={a()} b={b()} />
              <Asks history={h()} test={test()} />
              <Show when={!pair()}>
                <Recent history={h()} test={test()} />
              </Show>
            </>
          )}
        </Show>
      </Scroll>
    </Page>
  )
}

/** Every run's criteria, a column each: full where it got its points, empty where it failed. */
function Runs(props: { history: History; sides: Sides; test: string }) {
  const g = createMemo(() => grid(props.history, props.sides.a, props.sides.b))
  const open = (run: HistoryRun) => void iii.nav.push('run', { test: props.test, run: run.run })
  return (
    <Show
      when={g().columns.length && g().rows.length}
      fallback={
        <Column padding={[0, 16]}>
          <Hint testTag="runs-none">The worker has no graded runs of this test for these executions.</Hint>
        </Column>
      }
    >
      <Section
        title="Each run"
        aside={`${props.sides.a.runs.length} \u2192 ${plural(props.sides.b.runs.length, 'run')}`}
        about="grid"
        testTag="runs"
      >
        <HeatGrid
          testTag="runs-grid"
          rows={g().rows.map(testName)}
          columns={g().columns.map((c) => c.label)}
          cells={g().cells}
          hue="blue"
          onSelect={(_r: number, c: number) => {
            const col = g().columns[c]
            if (col) open(col.run)
          }}
        />
      </Section>
    </Show>
  )
}

/** The criteria whose points moved, the ones that lost most first. */
function Criteria(props: { history: History; sides: Sides }) {
  const changes = createMemo(() => criterionChanges(props.history, props.sides.a, props.sides.b))
  const moved = () => changes().filter((c) => Math.abs(c.delta) >= 0.5)
  return (
    <Show when={changes().length}>
      <Section title="Criteria" aside={`${moved().length} of ${changes().length} moved`} rows testTag="test-criteria">
        <For each={moved().length ? moved() : changes().slice(0, 3)}>
          {(c) => (
            <ListRow
              testTag={`test-criterion-${c.id}`}
              leading={
                <Lead
                  icon={c.delta < 0 ? 'circle-x' : c.delta > 0 ? 'circle-check' : 'circle'}
                  tone={c.delta < 0 ? 'danger' : c.delta > 0 ? 'success' : 'muted'}
                />
              }
              title={testName(c.id)}
              subtitle={`${c.a === null ? '\u2013' : Math.round(c.a * 10) / 10} \u2192 ${c.b === null ? '\u2013' : Math.round(c.b * 10) / 10} of ${c.possible} pts \u00b7 failed in ${c.failed.a} \u2192 ${c.failed.b}`}
              trailing={
                <DeltaBadge
                  text={points(c.delta)}
                  tone={c.delta < 0 ? 'danger' : c.delta > 0 ? 'success' : 'secondary'}
                />
              }
              onPress={
                c.what
                  ? () =>
                      void iii.nav.push('about', {
                        title: testName(c.id),
                        body: c.what,
                      })
                  : undefined
              }
            />
          )}
        </For>
      </Section>
    </Show>
  )
}

/** The test's score in each recent execution, the two in view marked. */
function OverTime(props: { history: History; a?: string; b?: string }) {
  const series = createMemo(() => scoreOverTime(props.history))
  const at = () => series().findIndex((p) => p.plan === props.b || p.execution === props.b)
  return (
    <Show when={series().length > 1}>
      <Section title="Over time" aside={plural(series().length, 'execution')} testTag="test-over-time">
        <Chart
          testTag="test-chart"
          kind="line"
          height={140}
          min={0}
          max={100}
          series={series().map((p) => p.score)}
          selected={at() >= 0 ? at() : undefined}
          hues={['blue']}
          axes
        />
      </Section>
    </Show>
  )
}

/** What the test asks the agent, in a line, and all of it one tap away. */
function Asks(props: { history: History; test: string }) {
  return (
    <Show when={props.history.task || props.history.prompt}>
      <Section title="What it asks" rows testTag="test-asks">
        <ListRow
          testTag="test-task"
          icon="file-text"
          title={props.history.task ?? 'The prompt'}
          titleLines={3}
          subtitle={
            props.history.criteria.length ? plural(props.history.criteria.length, 'criterion', 'criteria') : undefined
          }
          chevron={!!props.history.prompt}
          onPress={
            props.history.prompt
              ? () =>
                  void iii.nav.push('about', {
                    title: testName(props.test),
                    body: props.history.prompt ?? '',
                    criteria: props.history.criteria.map((c) => `${testName(c.id)} (${c.points} pts): ${c.what}`),
                  })
              : undefined
          }
        />
      </Section>
    </Show>
  )
}

/** Without a pair: the latest runs, each to its evidence. */
function Recent(props: { history: History; test: string }) {
  const runs = createMemo(() => props.history.observations.slice(0, 8).flatMap((o) => o.runs.map((r) => ({ o, r }))))
  return (
    <Section title="Recent runs" rows testTag="test-recent">
      <For each={runs()}>
        {({ o, r }) => (
          <ListRow
            testTag={`test-run-${r.run}`}
            title={`${score(r.score)} \u00b7 ${o.model}`}
            subtitle={[o.system, r.durationS === null ? null : duration(r.durationS)].filter(Boolean).join(' \u00b7 ')}
            time={o.at ?? undefined}
            chevron
            onPress={() => void iii.nav.push('run', { test: props.test, run: r.run })}
          />
        )}
      </For>
    </Section>
  )
}
