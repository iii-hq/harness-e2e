/**
 * One Harness release against the one before it: the verdict, each setup with
 * its own (one tap to why), the numbers over every release, what changed and
 * what could not be compared.
 */

import {
  Chart,
  Column,
  createMemo,
  createSignal,
  For,
  iii,
  type JsonObject,
  ListRow,
  onMount,
  Page,
  Scroll,
  Segmented,
  Show,
  usePage,
} from '@iii-dev/native-ui'
import { openCommits } from '../actions'
import { type SetupStep, setupDetail, setupTitle } from '../model/api'
import { metrics, type ReleaseView, releaseView } from '../model/release'
import { LOOK, leftOutReason, nextStep, qualifierText } from '../model/verdict'
import { plural, version } from '../model/words'
import { loadOverview, overview, prime, watch } from '../store'
import { ChangeRow, Hint, Lead, Section, VerdictHero, Waiting } from '../ui'

/** Opens the comparison of one setup of a release step, with the worker's verdict on it shown at once. */
export function openImpactOfStep(view: ReleaseView, step: SetupStep): void {
  const a = step.before.execution
  const b = step.after.execution
  if (step.verdict) prime(a, b, step.verdict)
  void iii.nav.push('impact', {
    a,
    b,
    before: version(view.previous),
    after: version(view.release),
    title: setupTitle(step.setup),
    detail: setupDetail(step.setup),
  })
}

const METRICS = ['score', 'completed', 'cost'] as const

export function ReleasePage(props: { params: JsonObject }) {
  onMount(watch)
  const release = () => String(props.params.release ?? '')
  const view = createMemo(() => {
    const o = overview().value
    return o ? releaseView(o, release()) : null
  })
  return (
    <Page
      testTag="release"
      title={`Harness ${version(release())}`}
      subtitle={view()?.previous ? `against ${version(view()!.previous)}` : 'the first release measured'}
    >
      <Scroll gap={24} padding={[12, 0, 32, 0]} refreshing={overview().loading} onRefresh={() => void loadOverview()}>
        <Show
          when={view()}
          fallback={
            <Waiting
              what={`release ${version(release())}`}
              error={
                overview().value ? `${version(release())} is not in the releases the worker knows` : overview().error
              }
              retry={() => void loadOverview()}
            />
          }
        >
          {(v) => <Body view={v()} metric={String(props.params.metric ?? 'score')} />}
        </Show>
      </Scroll>
    </Page>
  )
}

function Body(props: { view: ReleaseView; metric: string }) {
  const v = () => props.view
  const deciding = () => v().setups[0]?.step.verdict ?? null
  return (
    <>
      <Column padding={[0, 16]}>
        <VerdictHero
          testTag="release-verdict"
          mark={v().mark}
          word={v().judged ? undefined : 'Measured'}
          what={[v().previous ? `${version(v().release)} vs ${version(v().previous)}` : version(v().release), v().scope]
            .filter(Boolean)
            .join(' \u00b7 ')}
          line={v().headline}
          note={
            v().judged
              ? deciding()
                ? (qualifierText(deciding()!) ?? nextStep(deciding()!))
                : null
              : 'Only the latest release has a verdict. Open a setup to have the worker judge it.'
          }
        />
      </Column>
      <Section
        title="Setups"
        aside={plural(v().setups.length, 'compared', 'compared')}
        about="setups"
        rows
        testTag="release-setups"
      >
        <Show when={v().setups.length} fallback={<Hint>No setup ran on both releases.</Hint>}>
          <For each={v().setups}>
            {(s) => (
              <ListRow
                testTag={`release-setup-${s.step.setup.key}`}
                leading={
                  <Lead
                    icon={s.judged ? LOOK[s.mark].icon : 'git-compare'}
                    tone={s.judged ? LOOK[s.mark].tone : 'muted'}
                  />
                }
                title={s.title}
                subtitle={`${s.detail} \u00b7 ${s.line}`}
                chevron
                onPress={() => openImpactOfStep(v(), s.step)}
              />
            )}
          </For>
        </Show>
      </Section>
      <Evolution view={v()} metric={props.metric} />
      <Show when={v().changes.length}>
        <Section title="What changed" rows testTag="release-changed">
          <For each={v().changes}>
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
      <Show when={v().leftOut.length}>
        <Section title="Not compared" aside={plural(v().leftOut.length, 'setup')} rows testTag="release-left-out">
          <For each={v().leftOut}>
            {(l) => (
              <ListRow
                icon="circle-minus"
                tone="muted"
                title={setupTitle(l.setup)}
                subtitle={`${setupDetail(l.setup)} \u00b7 ${leftOutReason(l.reason)}${l.onlyIn ? ` (${version(l.onlyIn)})` : ''}`}
              />
            )}
          </For>
        </Section>
      </Show>
    </>
  )
}

/** One measure of one setup over every release, the step in view marked. */
function Evolution(props: { view: ReleaseView; metric: string }) {
  const page = usePage()
  const setups = () => props.view.setups.map((s) => s.step.setup)
  const [picked, setPicked] = createSignal(0)
  const [measure, setMeasure] = createSignal(Math.max(0, METRICS.indexOf(props.metric as (typeof METRICS)[number])))
  const shown = createMemo(() => {
    const o = overview().value
    const setup = setups()[picked()] ?? null
    return o && setup ? metrics(o, setup)[measure()] : null
  })
  const at = () => {
    const o = overview().value
    return o ? o.releases.findIndex((r) => r.release === props.view.release) : -1
  }
  return (
    <Show when={shown()}>
      {(m) => (
        <Section
          title="Over the releases"
          aside={m().delta ? `${m().label} ${m().delta}` : m().label}
          testTag="evolution"
        >
          <Segmented
            testTag="evolution-measure"
            compact
            options={['Score', 'Completed', 'Cost']}
            selected={measure()}
            onSelect={setMeasure}
          />
          <Show when={setups().length > 1}>
            <Segmented
              testTag="evolution-setup"
              compact
              options={setups().map((s) => setupTitle(s))}
              selected={picked()}
              onSelect={setPicked}
            />
          </Show>
          <Chart
            testTag="evolution-chart"
            kind="line"
            height={168}
            series={m().series}
            labels={m().labels}
            selected={at() >= 0 ? at() : undefined}
            unit={m().unit || undefined}
            axes
            hues={[m().id === 'score' ? 'blue' : m().id === 'completed' ? 'teal' : 'purple']}
            onSelect={(i: number) => {
              const r = overview().value?.releases[i]
              if (r && r.release !== props.view.release) page.replace('release', { release: r.release, metric: m().id })
            }}
          />
        </Section>
      )}
    </Show>
  )
}
