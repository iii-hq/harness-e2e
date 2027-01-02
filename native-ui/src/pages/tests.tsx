/**
 * Every test: its last eight scores as a heat grid (a column per run, newest
 * on the right), so a test that started failing stands out at a glance, and
 * a row each below, worst first.
 */

import {
  Column,
  createMemo,
  createSignal,
  For,
  HeatGrid,
  iii,
  ListRow,
  onCleanup,
  onMount,
  Page,
  Scroll,
  Segmented,
  Show,
  Text,
} from '@iii-dev/native-ui'
import { FN, readTests, type TestRow } from '../model/api'
import { last as lastOf, penultimate } from '../model/json'
import { plural, score, testName } from '../model/words'
import { call, why } from '../store'
import { Section, Waiting } from '../ui'

const WIDTH = 8

type Order = 'worst' | 'name'

const last = (t: TestRow): number | null => lastOf(t.recent) ?? t.last?.score ?? null

/** Fell by 10 points or more between its two latest runs. */
const fell = (t: TestRow): boolean =>
  t.recent.length > 1 && (lastOf(t.recent) ?? 0) - (penultimate(t.recent) ?? 0) <= -10

export function TestsPage() {
  const [rows, setRows] = createSignal<TestRow[] | null>(null)
  const [error, setError] = createSignal<string | null>(null)
  const [order, setOrder] = createSignal<Order>('worst')
  let live = true
  onCleanup(() => {
    live = false
  })
  const load = () => {
    setError(null)
    call(FN.tests, { limit: 200 }).then(
      (v) => live && setRows(readTests(v).rows),
      (e) => live && setError(why(e)),
    )
  }
  onMount(load)
  const sorted = createMemo(() => {
    const all = [...(rows() ?? [])]
    if (order() === 'name') return all.sort((x, y) => x.id.localeCompare(y.id))
    return all.sort((x, y) => (last(x) ?? 101) - (last(y) ?? 101) || x.id.localeCompare(y.id))
  })
  const shown = createMemo(() => sorted().filter((t) => t.recent.length))
  const falling = () => sorted().filter(fell).length
  return (
    <Page testTag="tests" title="Tests" subtitle={rows() ? plural(rows()!.length, 'test') : undefined}>
      <Scroll gap={24} padding={[12, 0, 32, 0]}>
        <Show when={rows()} fallback={<Waiting what="the tests" error={error()} retry={load} />}>
          <Column padding={[0, 16]}>
            <Segmented
              testTag="tests-order"
              compact
              options={['Worst first', 'By name']}
              selected={order() === 'worst' ? 0 : 1}
              onSelect={(i: number) => setOrder(i === 0 ? 'worst' : 'name')}
            />
          </Column>
          <Show when={shown().length}>
            <Section
              title="Recent scores"
              aside={falling() ? `${plural(falling(), 'test')} fell in the last run` : 'newest on the right'}
              about="heat"
              testTag="tests-heat"
            >
              <HeatGrid
                testTag="tests-grid"
                rows={shown().map((t) => testName(t.id))}
                columns={Array.from({ length: WIDTH }, (_, i) => (i === WIDTH - 1 ? 'Last' : ''))}
                cells={shown().flatMap((t, r) => {
                  const pad = WIDTH - Math.min(WIDTH, t.recent.length)
                  return t.recent.slice(-WIDTH).map((s, i) => ({
                    r,
                    c: pad + i,
                    level: Math.max(0, Math.min(1, s / 100)),
                    tone: s < 50 ? ('danger' as const) : undefined,
                    label: `${testName(t.id)}: ${score(s)}`,
                  }))
                })}
                hue="blue"
                onSelect={(r: number) => {
                  const t = shown()[r]
                  if (t) void iii.nav.push('test', { test: t.id })
                }}
              />
            </Section>
          </Show>
          <Section title="All tests" rows testTag="tests-all">
            <For each={sorted()}>
              {(t) => (
                <ListRow
                  testTag={`tests-row-${t.id}`}
                  icon={fell(t) ? 'arrow-down' : last(t) === null ? 'circle-dashed' : undefined}
                  tone={fell(t) ? 'danger' : undefined}
                  title={testName(t.id)}
                  subtitle={[
                    t.family,
                    plural(t.runsTotal, 'run'),
                    t.last && !t.last.current ? 'definition changed since' : null,
                  ]
                    .filter(Boolean)
                    .join(' \u00b7 ')}
                  time={t.last?.at ?? undefined}
                  trailing={
                    <Text role="strong" tone={(last(t) ?? 100) < 50 ? 'danger' : 'default'}>
                      {score(last(t))}
                    </Text>
                  }
                  chevron
                  onPress={() => void iii.nav.push('test', { test: t.id })}
                />
              )}
            </For>
          </Section>
        </Show>
      </Scroll>
    </Page>
  )
}
