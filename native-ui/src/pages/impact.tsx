/**
 * Two sides, before and after, whatever they are (two Harness releases, two
 * models on one suite, a branch against main): the worker's verdict, how sure
 * it is, which tests moved and which criteria lost the points, what it cost,
 * and what is different between the two. The worker's sentences are one tap
 * further, in "How it was decided".
 */

import {
  Button,
  Card,
  Chart,
  Column,
  createMemo,
  createSignal,
  For,
  Icon,
  IconButton,
  iii,
  type JsonObject,
  ListRow,
  onCleanup,
  onMount,
  Page,
  Row,
  Scroll,
  Show,
  Stat,
  Text,
  usePage,
} from '@iii-dev/native-ui'
import { openCommits } from '../actions'
import { type ExecutionRow, executionTitle } from '../model/api'
import { type Change, changesBetween, confounders } from '../model/changes'
import {
  type Comparison,
  deltaTone,
  FIGURES,
  moved,
  movers,
  nextStep,
  qualifierText,
  runsPerTest,
  type Summary,
  type TestDelta,
  verdictLine,
} from '../model/verdict'
import { modelName, percentDelta, plural, points, relative, score, testName, usd, version } from '../model/words'
import { executions, primed, verdictOf, why } from '../store'
import { ChangeRow, DeltaBadge, Hint, Lead, Section, VerdictHero, Waiting } from '../ui'

/** What each side is called: the release, else the model, else before and after. */
export function sideNames(a: ExecutionRow | undefined, b: ExecutionRow | undefined): [string, string] {
  if (a && b) {
    if (a.harness && b.harness && a.harness !== b.harness) return [version(a.harness), version(b.harness)]
    const ma = a.identity.model && modelName(a.identity.model)
    const mb = b.identity.model && modelName(b.identity.model)
    if (ma && mb && ma !== mb) return [ma, mb]
  }
  return ['Before', 'After']
}

/** The tests a list shows first. */
const FIRST = 6

export function ImpactPage(props: { params: JsonObject }) {
  const page = usePage()
  const a = () => String(props.params.a ?? '')
  const b = () => String(props.params.b ?? '')
  const [rows, setRows] = createSignal<Map<string, ExecutionRow> | null>(null)
  const [verdict, setVerdict] = createSignal<Comparison | null>(null)
  const [error, setError] = createSignal<string | null>(null)
  const [rowsError, setRowsError] = createSignal<string | null>(null)
  let live = true
  onCleanup(() => {
    live = false
  })
  const load = () => {
    setError(null)
    setRowsError(null)
    executions([a(), b()]).then(
      (m) => live && setRows(m),
      (e) => live && setRowsError(why(e)),
    )
    verdictOf(a(), b()).then(
      (v) => live && setVerdict(v),
      (e) => live && setError(why(e)),
    )
  }
  onMount(load)
  const before = () => rows()?.get(a())
  const after = () => rows()?.get(b())
  const names = createMemo((): [string, string] => {
    const given = [props.params.before, props.params.after]
    if (typeof given[0] === 'string' && typeof given[1] === 'string' && given[0] !== '\u2013')
      return [given[0], given[1]]
    return sideNames(before(), after())
  })
  const summary = (): Summary | null => verdict() ?? primed(a(), b())
  const title = () =>
    typeof props.params.title === 'string' ? props.params.title : after() ? executionTitle(after()!) : 'Comparison'
  return (
    <Page
      testTag="impact"
      title={title()}
      subtitle={`${names()[0]} \u2192 ${names()[1]}${typeof props.params.detail === 'string' ? ` \u00b7 ${props.params.detail}` : ''}`}
      actions={
        <IconButton
          testTag="swap"
          icon="arrow-up-down"
          label="Swap before and after"
          onPress={() =>
            page.replace('impact', {
              ...props.params,
              a: b(),
              b: a(),
              before: names()[1],
              after: names()[0],
            })
          }
        />
      }
    >
      <Scroll gap={24} padding={[12, 0, 32, 0]}>
        <Column padding={[0, 16]}>
          <Show
            when={summary()}
            fallback={
              <Show
                when={error()}
                fallback={
                  <Card gap={8} testTag="impact-comparing">
                    <Waiting what="both sides and comparing their runs" testTag="comparing" />
                  </Card>
                }
              >
                <Waiting what="the verdict" error={error()} retry={load} testTag="verdict" />
              </Show>
            }
          >
            {(s) => (
              <VerdictHero
                testTag="impact-verdict"
                mark={s().mark}
                what={`${names()[1]} against ${names()[0]}`}
                line={verdictLine(s())}
                note={qualifierText(s())}
              />
            )}
          </Show>
        </Column>
        <Show when={summary()}>{(s) => <Sure summary={s()} pending={!verdict() && !error()} />}</Show>
        <Show when={verdict()}>
          {(v) => (
            <>
              <Moved verdict={v()} a={a()} b={b()} names={names()} />
              <Criteria verdict={v()} />
              <Costs verdict={v()} names={names()} />
            </>
          )}
        </Show>
        <Different before={before()} after={after()} error={rowsError()} />
        <Show when={verdict()?.dropped.length}>
          <LeftOut verdict={verdict()!} />
        </Show>
        <Section title="More" rows testTag="impact-more">
          <ListRow
            testTag="how-decided"
            icon="badge-check"
            title="How it was decided"
            subtitle="The worker's reasons and the rule"
            chevron
            onPress={() => void iii.nav.push('about', { topic: 'verdict', a: a(), b: b() })}
          />
          <ListRow
            testTag="open-before"
            icon="history"
            title={`Open ${names()[0]}`}
            subtitle={before() ? executionTitle(before()!) : a()}
            chevron
            onPress={() => void iii.nav.push('execution', { id: a() })}
          />
          <ListRow
            testTag="open-after"
            icon="history"
            title={`Open ${names()[1]}`}
            subtitle={after() ? executionTitle(after()!) : b()}
            chevron
            onPress={() => void iii.nav.push('execution', { id: b() })}
          />
        </Section>
      </Scroll>
    </Page>
  )
}

/** How sure the verdict is, and what would make it sure. */
function Sure(props: { summary: Summary; pending: boolean }) {
  const step = () => nextStep(props.summary)
  return (
    <Section title="How sure" about="sure" testTag="sure">
      <Row gap={12} align="center">
        <Icon name={step() ? 'circle-dashed' : 'shield-check'} size={22} tone={step() ? 'warning' : 'success'} />
        <Column gap={2} weight={1}>
          <Text role="strong" testTag="sure-runs">
            {runsPerTest(props.summary)}
          </Text>
          <Text role="small" tone="secondary" testTag="sure-next">
            {props.pending ? 'Reading every run of both sides\u2026' : (step() ?? 'Enough runs to tell')}
          </Text>
        </Column>
      </Row>
    </Section>
  )
}

/** The tests, largest change first: a bar each, then the ones that moved. */
function Moved(props: { verdict: Comparison; a: string; b: string; names: [string, string] }) {
  const all = createMemo(() => movers(props.verdict.tests))
  const changed = createMemo(() => all().filter(moved))
  const bars = createMemo(() => [...changed()].sort((x, y) => x.delta - y.delta))
  const [open, setOpen] = createSignal(false)
  const shown = () => (open() ? all() : changed().slice(0, FIRST))
  const same = () => all().length - changed().length
  const openTest = (t: TestDelta) =>
    void iii.nav.push('test', {
      test: t.test,
      a: props.a,
      b: props.b,
      before: props.names[0],
      after: props.names[1],
      sa: t.a,
      sb: t.b,
    })
  return (
    <Section
      title="Tests that moved"
      aside={`${changed().length} of ${plural(all().length, 'test')}`}
      about="movers"
      rows
      testTag="moved"
    >
      <Show when={bars().length > 1}>
        <Column padding={[0, 16]}>
          <Chart
            testTag="moved-chart"
            kind="bar"
            height={132}
            series={bars().map((t) => Math.round(t.delta * 10) / 10)}
            labels={bars().map((t) => testName(t.test))}
            tones={bars().map((t) => deltaTone(t.delta, props.verdict.margin))}
            thresholds={[{ value: 0 }]}
            unit="pts"
            onSelect={(i: number) => {
              const t = bars()[i]
              if (t) openTest(t)
            }}
          />
        </Column>
      </Show>
      <Show
        when={changed().length || open()}
        fallback={
          <Column padding={[0, 16]}>
            <Hint testTag="moved-none">No test moved by a point or more.</Hint>
          </Column>
        }
      >
        <For each={shown()}>
          {(t) => (
            <ListRow
              testTag={`moved-${t.test}`}
              icon={t.clearlyWorse ? 'triangle-alert' : undefined}
              tone={t.clearlyWorse ? 'danger' : undefined}
              title={testName(t.test)}
              subtitle={`${score(t.a)} \u2192 ${score(t.b)} \u00b7 ${t.runs.a} and ${plural(t.runs.b, 'run')}`}
              chevron
              trailing={<DeltaBadge text={points(t.delta)} tone={deltaTone(t.delta, props.verdict.margin)} />}
              onPress={() => openTest(t)}
            />
          )}
        </For>
      </Show>
      <Show when={same() > 0 || changed().length > FIRST}>
        <Row padding={[0, 16]}>
          <Button testTag="moved-all" kind="ghost" small onPress={() => setOpen(!open())}>
            {open()
              ? 'Only the tests that moved'
              : `All ${plural(all().length, 'test')}${same() ? ` \u00b7 ${same()} the same` : ''}`}
          </Button>
        </Row>
      </Show>
    </Section>
  )
}

/** The criteria that lost (or won) points, failing together. */
function Criteria(props: { verdict: Comparison }) {
  const moves = createMemo(() =>
    [...props.verdict.criteria]
      .filter((c) => Math.abs(c.delta) >= 0.5)
      .sort((x, y) => x.delta - y.delta)
      .slice(0, 8),
  )
  return (
    <Show when={moves().length}>
      <Section title="Where the points went" about="criteria" rows testTag="criteria">
        <For each={moves()}>
          {(c) => (
            <ListRow
              testTag={`criterion-${c.test}-${c.criteria.join('+')}`}
              leading={
                <Lead icon={c.delta < 0 ? 'circle-x' : 'circle-check'} tone={c.delta < 0 ? 'danger' : 'success'} />
              }
              title={c.criteria.map(testName).join(' + ')}
              subtitle={`${testName(c.test)} \u00b7 failed ${c.failing.a}/${c.runs.a} \u2192 ${c.failing.b}/${c.runs.b} runs`}
              trailing={<DeltaBadge text={points(c.delta)} tone={c.delta < 0 ? 'danger' : 'success'} />}
            />
          )}
        </For>
      </Section>
    </Show>
  )
}

/** Two by two: tiles in a row share it evenly. */
const pairs = <T,>(xs: readonly T[]): T[][] => {
  const rows: T[][] = []
  xs.forEach((x, i) => {
    if (i % 2) rows[rows.length - 1].push(x)
    else rows.push([x])
  })
  return rows
}

/** Cost, time and how many runs completed, before and after. */
function Costs(props: { verdict: Comparison; names: [string, string] }) {
  const tiles = createMemo(() => {
    const out: {
      id: string
      label: string
      /** The side after, large; the side before under it. */
      value: string
      was: string
      delta: string
      tone: 'success' | 'danger' | 'secondary'
    }[] = []
    const c = props.verdict.cost
    if (c)
      out.push({
        id: 'cost',
        label: 'Cost',
        value: usd(c.b),
        was: `was ${usd(c.a)}`,
        delta: relative(c.relative),
        tone: c.state === 'more_expensive' ? 'danger' : c.state === 'cheaper' ? 'success' : 'secondary',
      })
    for (const f of props.verdict.figures) {
      const known = FIGURES[f.id]
      if (!known || f.a === null || f.b === null || out.length >= 4) continue
      const r = f.relative ?? (f.a ? f.b / f.a - 1 : null)
      const worse = r !== null && Math.abs(r) >= 0.05 && r > 0 === known.lowerIsBetter
      const better = r !== null && Math.abs(r) >= 0.05 && !worse
      out.push({
        id: f.id,
        label: known.label,
        value: known.write(f.b),
        was: `was ${known.write(f.a)}`,
        delta: f.id === 'completion' ? percentDelta((f.b - f.a) * 100) : relative(r),
        // Completion is the verdict's to judge (`fewer_completed`); time and tokens are hints, coloured past 5%.
        tone:
          f.id === 'completion'
            ? props.verdict.qualifier === 'fewer_completed'
              ? 'danger'
              : 'secondary'
            : worse
              ? 'danger'
              : better
                ? 'success'
                : 'secondary',
      })
    }
    return out
  })
  return (
    <Show when={tiles().length}>
      <Section title="Cost and speed" aside={`${props.names[0]} \u2192 ${props.names[1]}`} testTag="costs">
        <For each={pairs(tiles())}>
          {(two) => (
            <Row gap={8} align="stretch">
              <For each={two}>
                {(t) => (
                  <Stat
                    testTag={`cost-${t.id}`}
                    weight={1}
                    label={t.label}
                    value={t.value}
                    detail={t.was}
                    delta={t.delta}
                    deltaTone={t.tone}
                  />
                )}
              </For>
            </Row>
          )}
        </For>
      </Section>
    </Show>
  )
}

/** What is different between the two sides: the model or the suite first, said out loud. */
function Different(props: { before?: ExecutionRow; after?: ExecutionRow; error: string | null }) {
  const changes = createMemo((): Change[] =>
    props.before && props.after ? changesBetween(props.before.identity, props.after.identity) : [],
  )
  const unfair = () => confounders(changes())
  return (
    <Section
      title="What's different"
      aside={props.before && props.after ? plural(changes().length, 'change') : null}
      rows
      testTag="different"
    >
      <Show
        when={props.before && props.after}
        fallback={
          <Show when={props.error} fallback={<Waiting what="both executions" testTag="different-waiting" />}>
            <Column padding={[0, 16]}>
              <Hint testTag="different-error">{`Couldn't read the two executions: ${props.error}`}</Hint>
            </Column>
          </Show>
        }
      >
        <Show when={unfair().length}>
          <Column padding={[0, 16]}>
            <Text role="small" tone="warning" testTag="different-unfair">
              {`Not only the Harness changed: the ${unfair()
                .map((c) => c.name.toLowerCase())
                .join(' and ')} ${unfair().length === 1 ? 'differs' : 'differ'} too.`}
            </Text>
          </Column>
        </Show>
        <Show
          when={changes().length}
          fallback={
            <Column padding={[0, 16]}>
              <Hint testTag="different-none">The same model, suite and stack.</Hint>
            </Column>
          }
        >
          <For each={changes()}>
            {(c) => (
              <ChangeRow
                testTag={`diff-${c.name}`}
                change={c}
                onPress={c.commits ? () => void openCommits(c) : undefined}
              />
            )}
          </For>
        </Show>
      </Show>
    </Section>
  )
}

/** Tests the verdict could not read on both sides, and why. */
function LeftOut(props: { verdict: Comparison }) {
  const [open, setOpen] = createSignal(false)
  return (
    <Section
      title="Left out"
      aside={plural(props.verdict.dropped.length, 'test')}
      about="left-out"
      rows
      testTag="left-out"
    >
      <For each={open() ? props.verdict.dropped : props.verdict.dropped.slice(0, 3)}>
        {(d) => <ListRow icon="circle-minus" tone="muted" title={testName(d.test)} subtitle={d.reason} />}
      </For>
      <Show when={props.verdict.dropped.length > 3}>
        <Row padding={[0, 16]}>
          <Button testTag="left-out-all" kind="ghost" small onPress={() => setOpen(!open())}>
            {open() ? 'Fewer' : `All ${props.verdict.dropped.length}`}
          </Button>
        </Row>
      </Show>
    </Section>
  )
}
