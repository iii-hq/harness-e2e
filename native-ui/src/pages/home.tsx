/**
 * The first page: did the latest Harness get better or worse. The verdict,
 * the setups it is made of, three numbers over the releases, what changed,
 * what is running, and the way to every release and execution.
 */

import {
  Button,
  Chart,
  Column,
  createMemo,
  For,
  IconButton,
  iii,
  type JSX,
  ListRow,
  onMount,
  Page,
  Progress,
  Row,
  Scroll,
  Show,
  Stat,
} from '@iii-dev/native-ui'
import { openCommits } from '../actions'
import { executionTitle, ORIGIN, setupDetail, setupTitle } from '../model/api'
import { decidingSetup, latestView, metrics, type ReleaseView, timeline } from '../model/release'
import { LOOK, nextStep, qualifierText } from '../model/verdict'
import { plural, version } from '../model/words'
import { loadOverview, loadRecent, overview, recent, watch } from '../store'
import { ChangeRow, Hint, isWide, Lead, Section, VerdictHero, Waiting } from '../ui'
import { openImpactOfStep } from './release'

export function HomePage() {
  onMount(watch)
  const view = createMemo(() => {
    const o = overview().value
    return o ? latestView(o) : null
  })
  const refreshing = () => overview().loading || recent().loading
  const refresh = () => {
    void loadOverview()
    void loadRecent()
  }
  const actions = (): JSX.Element => (
    <Row gap={4} align="center">
      <IconButton
        testTag="go-executions"
        icon="history"
        label="Executions"
        onPress={() => void iii.nav.push('executions')}
      />
      <IconButton testTag="go-tests" icon="flask-conical" label="Tests" onPress={() => void iii.nav.push('tests')} />
      <IconButton
        testTag="go-compare"
        icon="git-compare"
        label="Compare two executions"
        onPress={() => void compareAny()}
      />
    </Row>
  )
  return (
    <Page testTag="home" title="Harness E2E" subtitle="Did the latest change make it better?" actions={actions()}>
      <Scroll gap={24} padding={[12, 0, 32, 0]} refreshing={refreshing()} onRefresh={refresh}>
        <Show
          when={overview().value}
          fallback={<Waiting what="the releases" error={overview().error} retry={() => void loadOverview()} />}
        >
          <Show when={isWide()} fallback={<Narrow view={view()} />}>
            <Row gap={24} align="start" padding={[0, 8]}>
              <Column gap={24} weight={3}>
                <Verdict view={view()} />
                <Setups view={view()} />
                <Numbers view={view()} />
              </Column>
              <Column gap={24} weight={2}>
                <Running />
                <Changed view={view()} />
                <Releases />
                <Recent />
              </Column>
            </Row>
          </Show>
        </Show>
      </Scroll>
    </Page>
  )
}

function Narrow(props: { view: ReleaseView | null }) {
  return (
    <>
      <Verdict view={props.view} />
      <Running />
      <Setups view={props.view} />
      <Numbers view={props.view} />
      <Changed view={props.view} />
      <Releases />
      <Recent />
    </>
  )
}

/** The answer, the first thing read. */
function Verdict(props: { view: ReleaseView | null }) {
  const deciding = () => props.view?.setups[0]?.step.verdict ?? null
  const note = () => {
    const d = deciding()
    return d ? (qualifierText(d) ?? nextStep(d)) : null
  }
  return (
    <Show
      when={props.view}
      fallback={
        <Column padding={[0, 16]}>
          <Hint testTag="no-release">
            No Release Control run has a Harness release yet. Executions run here are below.
          </Hint>
        </Column>
      }
    >
      {(v) => (
        <Column padding={[0, 16]}>
          <VerdictHero
            testTag="verdict"
            mark={v().mark}
            word={v().judged ? undefined : v().previous ? 'Measured' : 'First release'}
            what={[
              v().previous
                ? `Harness ${version(v().release)} vs ${version(v().previous)}`
                : `Harness ${version(v().release)}`,
              v().scope,
            ]
              .filter(Boolean)
              .join(' \u00b7 ')}
            line={v().headline}
            note={note()}
            onPress={() => void iii.nav.push('release', { release: v().release })}
          />
        </Column>
      )}
    </Show>
  )
}

/** Each setup the verdict is made of, worst first: one tap to its comparison. */
function Setups(props: { view: ReleaseView | null }) {
  return (
    <Show when={(props.view?.setups.length ?? 0) > 1 || (props.view?.leftOut.length ?? 0) > 0}>
      <Section
        title="Setups"
        aside={plural(props.view?.setups.length ?? 0, 'compared', 'compared')}
        about="setups"
        rows
        testTag="setups"
      >
        <For each={props.view?.setups ?? []}>
          {(s) => (
            <ListRow
              testTag={`setup-${s.step.setup.key}`}
              leading={
                <Lead
                  icon={s.judged ? LOOK[s.mark].icon : 'git-compare'}
                  tone={s.judged ? LOOK[s.mark].tone : 'muted'}
                />
              }
              title={s.title}
              subtitle={`${s.detail} \u00b7 ${s.line}`}
              chevron
              onPress={() => openImpactOfStep(props.view!, s.step)}
            />
          )}
        </For>
        <Show when={props.view?.leftOut.length}>
          <ListRow
            testTag="setups-left-out"
            icon="circle-minus"
            tone="muted"
            title={`${plural(props.view?.leftOut.length ?? 0, 'setup')} not compared`}
            subtitle={props.view?.leftOut.map((l) => setupTitle(l.setup)).join(', ') ?? ''}
            chevron
            onPress={() => void iii.nav.push('release', { release: props.view!.release })}
          />
        </Show>
      </Section>
    </Show>
  )
}

/** Score, completed and cost of the setup the verdict reads, one point per release. */
function Numbers(props: { view: ReleaseView | null }) {
  const setup = createMemo(() => {
    const o = overview().value
    return o ? decidingSetup(props.view, o) : null
  })
  const shown = createMemo(() => {
    const o = overview().value
    return o ? metrics(o, setup()) : []
  })
  return (
    <Show when={shown().length ? setup() : null}>
      {(s) => (
        <Section title={setupTitle(s())} aside={setupDetail(s())} about="numbers" testTag="numbers">
          <Row gap={8} align="stretch">
            <For each={shown()}>
              {(m) => (
                <Stat
                  testTag={`stat-${m.id}`}
                  weight={1}
                  label={m.label}
                  value={m.value}
                  unit={m.unit}
                  delta={m.delta}
                  deltaTone={m.deltaTone}
                  footer={
                    <Chart
                      testTag={`stat-${m.id}-chart`}
                      kind="area"
                      height={44}
                      series={m.series}
                      min={m.min}
                      max={m.max}
                      hues={[m.id === 'score' ? 'blue' : m.id === 'completed' ? 'teal' : 'purple']}
                    />
                  }
                  onPress={() =>
                    void iii.nav.push('release', {
                      release: props.view?.release ?? '',
                      metric: m.id,
                    })
                  }
                />
              )}
            </For>
          </Row>
        </Section>
      )}
    </Show>
  )
}

/** What is different from the release before: the Harness first. */
function Changed(props: { view: ReleaseView | null }) {
  return (
    <Show when={props.view?.changes.length}>
      <Section
        title="What changed"
        aside={props.view?.previous ? `since ${version(props.view.previous)}` : null}
        rows
        testTag="changed"
      >
        <For each={props.view?.changes ?? []}>
          {(c) => (
            <ChangeRow
              testTag={`change-${c.kind}`}
              change={c}
              onPress={c.commits ? () => void openCommits(c) : undefined}
            />
          )}
        </For>
      </Section>
    </Show>
  )
}

/** An execution in progress, with how far it is. */
function Running() {
  const running = () => recent().value?.rows.filter((r) => r.state === 'running' || r.state === 'importing') ?? []
  return (
    <Show when={running().length}>
      <Section title="Running now" rows testTag="running">
        <For each={running()}>
          {(r) => (
            <Column gap={4}>
              <ListRow
                testTag={`running-${r.id}`}
                icon="loader-circle"
                tone="accent"
                title={executionTitle(r)}
                subtitle={
                  r.progress
                    ? `${r.progress.done} of ${plural(r.progress.planned, 'run')} \u00b7 ${ORIGIN[r.origin]}`
                    : ORIGIN[r.origin]
                }
                time={r.at ?? undefined}
                chevron
                onPress={() => void iii.nav.push('execution', { id: r.id })}
              />
              <Show when={r.progress}>
                {(p) => <Progress padding={[0, 16]} value={p().planned ? p().done / p().planned : 0} />}
              </Show>
            </Column>
          )}
        </For>
      </Section>
    </Show>
  )
}

/** Every release, newest first: one line each. */
function Releases() {
  const all = createMemo(() => {
    const o = overview().value
    return o ? timeline(o) : []
  })
  return (
    <Show when={all().length > 1}>
      <Section title="Releases" aside={plural(all().length, 'release')} rows testTag="releases">
        <For each={all().slice(0, 5)}>
          {(r) => (
            <ListRow
              testTag={`release-${r.release}`}
              leading={
                <Lead
                  icon={r.judged ? LOOK[r.mark].icon : 'git-commit-horizontal'}
                  tone={r.judged ? LOOK[r.mark].tone : 'muted'}
                />
              }
              title={version(r.release)}
              subtitle={r.line}
              time={r.at ?? undefined}
              chevron
              onPress={() => void iii.nav.push('release', { release: r.release })}
            />
          )}
        </For>
      </Section>
    </Show>
  )
}

/** The latest executions, of any origin. */
function Recent() {
  const rows = () =>
    recent()
      .value?.rows.filter((r) => r.state !== 'running' && r.state !== 'importing')
      .slice(0, 5) ?? []
  return (
    <Section title="Recent executions" rows testTag="recent">
      <Show
        when={recent().value}
        fallback={<Waiting what="the executions" error={recent().error} retry={() => void loadRecent()} />}
      >
        <Show when={rows().length} fallback={<Hint testTag="recent-none">Nothing ran yet.</Hint>}>
          <For each={rows()}>
            {(r) => (
              <ListRow
                testTag={`recent-${r.id}`}
                title={executionTitle(r)}
                subtitle={[version(r.harness), ORIGIN[r.origin]].filter((x) => x !== '\u2013').join(' \u00b7 ')}
                time={r.finishedAt ?? r.at ?? undefined}
                chevron
                onPress={() => void iii.nav.push('execution', { id: r.id })}
              />
            )}
          </For>
        </Show>
        <Row padding={[4, 16]}>
          <Button
            testTag="all-executions"
            kind="ghost"
            small
            trailingIcon="chevron-right"
            onPress={() => void iii.nav.push('executions')}
          >
            All executions
          </Button>
        </Row>
      </Show>
    </Section>
  )
}

/** Pick two executions, the earlier as the one before, and compare them. */
export async function compareAny(): Promise<void> {
  const a = (await iii.nav.push('pick', {
    title: 'Compare: the one before',
  })) as string | null
  if (!a) return
  const b = (await iii.nav.push('pick', {
    title: 'Compare: the one after',
    exclude: a,
  })) as string | null
  if (!b) return
  void iii.nav.push('impact', { a, b })
}
