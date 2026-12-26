/**
 * One run of a test, the evidence: its score, how it ended, each criterion
 * with the grader's own reason, and where its function calls went.
 */

import {
  Card,
  Column,
  createMemo,
  createSignal,
  For,
  Gauge,
  type JsonObject,
  ListRow,
  Meter,
  onCleanup,
  onMount,
  Page,
  Row,
  Scroll,
  Show,
  Stat,
  Text,
} from '@iii-dev/native-ui'
import type { History, HistoryRun, Observation } from '../model/api'
import { count, duration, modelName, plural, score, testName } from '../model/words'
import { historyOf, why } from '../store'
import { Lead, Section, Waiting } from '../ui'

const HUES = ['blue', 'purple', 'teal', 'green', 'amber', 'rose'] as const

export function RunPage(props: { params: JsonObject }) {
  const test = () => String(props.params.test ?? '')
  const runId = () => String(props.params.run ?? '')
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
  const found = createMemo((): { o: Observation; r: HistoryRun } | null => {
    for (const o of history()?.observations ?? []) {
      const r = o.runs.find((x) => x.run === runId())
      if (r) return { o, r }
    }
    return null
  })
  return (
    <Page
      testTag="run"
      title={testName(test())}
      subtitle={found() ? `${modelName(found()!.o.model)} \u00b7 one run` : 'One run'}
    >
      <Scroll gap={24} padding={[12, 0, 32, 0]}>
        <Show
          when={found()}
          fallback={
            <Waiting
              what="the run"
              error={history() ? 'This run is no longer in the test\u2019s recent history' : error()}
              retry={load}
            />
          }
        >
          {(f) => <Body o={f().o} r={f().r} />}
        </Show>
      </Scroll>
    </Page>
  )
}

function Body(props: { o: Observation; r: HistoryRun }) {
  const r = () => props.r
  const criteria = createMemo(() =>
    [...r().criteria].sort((x, y) => x.awarded / (x.possible || 1) - y.awarded / (y.possible || 1)),
  )
  const workers = createMemo(() => [...r().byWorker].sort((x, y) => y.calls - x.calls).slice(0, 6))
  return (
    <>
      <Column padding={[0, 16]}>
        <Card gap={12} testTag="run-summary">
          <Row gap={16} align="center">
            <Gauge
              testTag="run-score"
              kind="ring"
              size={80}
              value={(r().score ?? 0) / 100}
              text={score(r().score)}
              label="Score"
              hue={(r().score ?? 0) >= 80 ? 'green' : (r().score ?? 0) >= 50 ? 'amber' : 'rose'}
            />
            <Column gap={4} weight={1}>
              <Text role="heading" testTag="run-status">
                {r().completion === 'completed' ? 'Completed' : (r().completion ?? r().status)}
              </Text>
              <Text role="small" tone="secondary">
                {[props.o.system, props.o.profile].filter(Boolean).join(' \u00b7 ')}
              </Text>
            </Column>
          </Row>
        </Card>
      </Column>
      <Section
        title="Criteria"
        aside={`${criteria().filter((c) => c.awarded < c.possible).length} lost points`}
        rows
        testTag="run-criteria"
      >
        <For each={criteria()}>
          {(c) => (
            <ListRow
              testTag={`run-criterion-${c.id}`}
              leading={
                <Lead
                  icon={c.awarded >= c.possible ? 'circle-check' : c.awarded === 0 ? 'circle-x' : 'circle-alert'}
                  tone={c.awarded >= c.possible ? 'success' : c.awarded === 0 ? 'danger' : 'warning'}
                />
              }
              title={`${testName(c.id)} \u00b7 ${c.awarded} of ${c.possible}`}
              subtitle={c.reason ?? undefined}
              titleLines={2}
            />
          )}
        </For>
      </Section>
      <Section title="How it went" testTag="run-figures">
        <Row gap={8} wrap>
          <Stat
            width={150}
            label="Time"
            icon="timer"
            value={r().durationS === null ? '\u2013' : duration(r().durationS!)}
          />
          <Stat
            width={150}
            label="Turns"
            icon="messages-square"
            value={r().turns === null ? '\u2013' : String(r().turns)}
          />
          <Stat
            width={150}
            label="Function calls"
            icon="zap"
            value={r().functionCalls === null ? '\u2013' : String(r().functionCalls)}
            delta={r().callErrors ? `${plural(r().callErrors!, 'error')}` : ''}
            deltaTone="warning"
          />
          <Stat
            width={150}
            label="Tokens out"
            icon="hash"
            value={r().tokens.output === null ? '\u2013' : count(r().tokens.output!)}
            detail={r().tokens.input === null ? undefined : `${count(r().tokens.input!)} in`}
          />
        </Row>
      </Section>
      <Show when={workers().length}>
        <Section
          title="Calls by worker"
          aside={r().sessions ? plural(r().sessions, 'session') : null}
          testTag="run-workers"
        >
          <Meter
            testTag="run-workers-meter"
            values={workers().map((w) => w.calls)}
            labels={workers().map((w) => `${w.worker} ${w.calls}`)}
            hues={workers().map((_, i) => HUES[i % HUES.length])}
            legend
          />
        </Section>
      </Show>
    </>
  )
}
