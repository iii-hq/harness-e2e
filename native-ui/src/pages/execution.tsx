/**
 * One execution: how it did (the score, a block per test), what it cost, what
 * it ran on, and the ways on: compare it with the one before, with any other,
 * or run it again.
 */

import {
  Blocks,
  Button,
  Card,
  Column,
  createEffect,
  createMemo,
  createSignal,
  For,
  Gauge,
  iii,
  type JsonObject,
  ListRow,
  on,
  onCleanup,
  onMount,
  Page,
  Progress,
  Row,
  Scroll,
  Show,
  Stat,
  Text,
} from '@iii-dev/native-ui'
import { openRun, runAgain } from '../actions'
import { type ExecutionRow, executionTitle, FN, ORIGIN, readExecutions } from '../model/api'
import { workerName } from '../model/changes'
import { count, duration, modelName, plural, score, testName, usd, version } from '../model/words'
import { call, executions, revision, why } from '../store'
import { Hint, Lead, Section, Waiting } from '../ui'

const STATE: Record<ExecutionRow['state'], string> = {
  running: 'Running',
  importing: 'Importing',
  passed: 'Finished',
  failed: 'Failed',
  incomplete: 'Incomplete',
  cancelled: 'Cancelled',
  unknown: 'Finished',
}

const band = (s: number | null): 'green' | 'amber' | 'rose' | 'none' =>
  s === null ? 'none' : s >= 80 ? 'green' : s >= 50 ? 'amber' : 'rose'

export function ExecutionPage(props: { params: JsonObject }) {
  const id = () => String(props.params.id ?? '')
  const [row, setRow] = createSignal<ExecutionRow | null>(null)
  const [error, setError] = createSignal<string | null>(null)
  let live = true
  onCleanup(() => {
    live = false
  })
  const load = () => {
    setError(null)
    executions([id()]).then(
      (m) => {
        if (!live) return
        const found = m.get(id())
        if (found) setRow(found)
        else setError('The worker has no execution with this id')
      },
      (e) => live && setError(why(e)),
    )
  }
  onMount(load)
  createEffect(on(revision, load, { defer: true }))
  return (
    <Page
      testTag="execution"
      title={row() ? executionTitle(row()!) : 'Execution'}
      subtitle={
        row()
          ? [row()!.harness ? `Harness ${version(row()!.harness)}` : null, ORIGIN[row()!.origin]]
              .filter(Boolean)
              .join(' \u00b7 ')
          : undefined
      }
    >
      <Scroll gap={24} padding={[12, 0, 32, 0]}>
        <Show when={row()} fallback={<Waiting what="the execution" error={error()} retry={load} />}>
          {(r) => <Body row={r()} />}
        </Show>
      </Scroll>
    </Page>
  )
}

function Body(props: { row: ExecutionRow }) {
  const r = () => props.row
  const tests = createMemo(() => [...r().scenarios].sort((x, y) => (x.score ?? -1) - (y.score ?? -1)))
  const passed = () => r().scenarios.filter((s) => s.status === 'passed').length
  const [busy, setBusy] = createSignal(false)
  const previous = async () => {
    setBusy(true)
    try {
      const before = await previousOf(r())
      if (before) void iii.nav.push('impact', { a: before, b: r().id })
      else iii.ui.toast('No earlier execution ran the same suite on the same model', 'info')
    } catch (e) {
      iii.ui.toast(`Couldn't find the one before: ${why(e)}`, 'error')
    } finally {
      setBusy(false)
    }
  }
  const other = async () => {
    const a = (await iii.nav.push('pick', {
      title: 'Compare with',
      exclude: r().id,
    })) as string | null
    if (a) void iii.nav.push('impact', { a, b: r().id })
  }
  const again = async () => {
    const started = await runAgain(r())
    if (started) void iii.nav.push('execution', { id: started })
  }
  return (
    <>
      <Column padding={[0, 16]}>
        <Card gap={14} testTag="execution-summary">
          <Row gap={16} align="center">
            <Gauge
              testTag="execution-score"
              kind="ring"
              size={88}
              value={(r().score ?? 0) / 100}
              text={r().score === null ? '\u2013' : score(r().score)}
              label="Score"
              hue={
                band(r().score) === 'none'
                  ? 'none'
                  : band(r().score) === 'green'
                    ? 'green'
                    : band(r().score) === 'amber'
                      ? 'amber'
                      : 'rose'
              }
            />
            <Column gap={4} weight={1}>
              <Text role="heading" testTag="execution-state">
                {STATE[r().state]}
              </Text>
              <Text role="small" tone="secondary" testTag="execution-passed">
                {r().scenarios.length
                  ? `${passed()} of ${plural(r().scenarios.length, 'test')} passed every criterion`
                  : 'No test finished yet'}
              </Text>
              <Text role="small" tone="muted" visible={!!r().failure} maxLines={2}>
                {r().failure ?? ''}
              </Text>
            </Column>
          </Row>
          <Show when={r().progress && r().state === 'running'}>
            {(_) => (
              <Column gap={4}>
                <Progress value={r().progress!.planned ? r().progress!.done / r().progress!.planned : 0} />
                <Text
                  role="small"
                  tone="muted"
                >{`${r().progress!.done} of ${plural(r().progress!.planned, 'run')}`}</Text>
              </Column>
            )}
          </Show>
          <Show when={r().scenarios.length}>
            <Blocks
              testTag="execution-blocks"
              label="One block per test, coloured by its score"
              items={tests().map((t) => ({
                state: t.score === null ? 'todo' : 'done',
                hue: band(t.score),
              }))}
            />
          </Show>
        </Card>
      </Column>
      <Row gap={8} padding={[0, 16]} wrap>
        <Button
          testTag="compare-previous"
          kind="primary"
          small
          icon="git-compare"
          loading={busy()}
          onPress={() => void previous()}
        >
          Compare with the one before
        </Button>
        <Button testTag="compare-other" kind="secondary" small icon="arrow-up-down" onPress={() => void other()}>
          Compare with…
        </Button>
        <Button
          testTag="run-again"
          kind="ghost"
          small
          icon="rotate-ccw"
          enabled={r().state !== 'running' && !!r().parameters}
          onPress={() => void again()}
        >
          Run again
        </Button>
      </Row>
      <Section title="Cost and speed" testTag="execution-costs">
        <Row gap={8} align="stretch">
          <Stat
            testTag="execution-cost"
            weight={1}
            label="Cost"
            value={r().costUsd === null ? '\u2013' : usd(r().costUsd!)}
            icon="tag"
          />
          <Stat
            testTag="execution-time"
            weight={1}
            label="Time"
            value={r().durationS === null ? '\u2013' : duration(r().durationS!)}
            icon="timer"
          />
          <Stat
            testTag="execution-tokens"
            weight={1}
            label="Tokens"
            value={r().tokens === null ? '\u2013' : count(r().tokens!)}
            icon="hash"
          />
        </Row>
      </Section>
      <Section title="Tests" aside={r().scenarios.length ? 'worst first' : null} rows testTag="execution-tests">
        <Show
          when={tests().length}
          fallback={
            <Column padding={[0, 16]}>
              <Hint>No test has a result yet.</Hint>
            </Column>
          }
        >
          <For each={tests()}>
            {(t) => (
              <ListRow
                testTag={`execution-test-${t.id}`}
                leading={
                  <Lead
                    icon={t.status === 'passed' ? 'circle-check' : t.score === null ? 'circle-dashed' : 'circle-x'}
                    tone={t.status === 'passed' ? 'success' : t.score === null ? 'muted' : 'danger'}
                  />
                }
                title={testName(t.id)}
                subtitle={t.passRate === null ? undefined : `${Math.round(t.passRate * 100)}% of runs passed`}
                trailing={
                  <Text role="strong" tone={band(t.score) === 'rose' ? 'danger' : 'default'}>
                    {score(t.score)}
                  </Text>
                }
                chevron
                onPress={() =>
                  void iii.nav.push('test', {
                    test: t.id,
                    b: r().id,
                    after: executionTitle(r()),
                  })
                }
              />
            )}
          </For>
        </Show>
      </Section>
      <Section title="What it ran" rows testTag="execution-identity">
        <ListRow
          icon="bot"
          title="Model"
          subtitle={r().identity.model ? modelName(r().identity.model!) : 'not recorded'}
        />
        <Show when={r().identity.profile}>
          <ListRow icon="user" title="Profile" subtitle={r().identity.profile!} />
        </Show>
        <Show when={r().identity.suite}>
          <ListRow
            icon="list"
            title="Suite"
            subtitle={`${r().identity.suite}${r().identity.runs ? ` \u00b7 ${plural(r().identity.runs!, 'run')} per test` : ''}`}
          />
        </Show>
        <For
          each={Object.entries(r().identity.workers).sort(([x], [y]) =>
            x === 'harness' ? -1 : y === 'harness' ? 1 : x.localeCompare(y),
          )}
        >
          {([name, build]) => (
            <ListRow
              icon={name === 'harness' ? 'box' : 'boxes'}
              title={workerName(name)}
              subtitle={version(build)}
              subtitleMono
            />
          )}
        </For>
        <Show when={r().url}>
          <ListRow icon="external-link" title="Open the run on GitHub" chevron onPress={() => void openRun(r())} />
        </Show>
      </Section>
    </>
  )
}

/** The newest finished execution before this one that ran the same suite on the same model. */
async function previousOf(row: ExecutionRow): Promise<string | null> {
  const page = readExecutions(await call(FN.executions, { limit: 100 }))
  const at = row.at ?? Number.MAX_SAFE_INTEGER
  const same = page.rows.filter(
    (r) =>
      r.id !== row.id &&
      r.state !== 'running' &&
      r.state !== 'importing' &&
      (r.at ?? 0) < at &&
      r.identity.model === row.identity.model &&
      (r.identity.suiteDigest ?? r.identity.suite) === (row.identity.suiteDigest ?? row.identity.suite),
  )
  same.sort((x, y) => (y.at ?? 0) - (x.at ?? 0))
  return same[0]?.id ?? null
}
