/**
 * The text a page keeps one tap away: what a part of a screen means, the
 * worker's own reasons for a verdict and its rule, or a test's prompt and
 * criteria. A modal, so it never takes the place of the page under it.
 */

import {
  Column,
  createSignal,
  For,
  Icon,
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
import { strs } from '../model/json'
import { type Comparison, LOOK, ruleText } from '../model/verdict'
import { verdictOf, why } from '../store'
import { Section, Waiting } from '../ui'

const TOPICS: Record<string, { title: string; body: string[] }> = {
  setups: {
    title: 'Setups',
    body: [
      'A setup is one suite of tests run on one model, with one agent profile, on one stack. Two executions are compared only when they share the setup, so a change of model is never read as a change of the Harness.',
      'A release has a verdict per setup; the release takes the most worrying one: worse on any setup makes the release worse.',
    ],
  },
  numbers: {
    title: 'The three numbers',
    body: [
      'Score: the mean of every counted run, 0 to 100, from the criteria each test defines.',
      'Completed: the share of counted runs that reached the end of their task. A run lost to the test infrastructure is not counted.',
      'Cost per run: what the model calls of one run cost, on average.',
      'Each point of the line is a Harness release; the badge is the change from the release before.',
    ],
  },
  sure: {
    title: 'How sure',
    body: [
      'Agents do not do the same thing twice. A difference counts only when it is larger than how much the same setup moves from one run to the next.',
      'When the runs so far cannot tell, the worker says how many more runs per test would settle it.',
    ],
  },
  movers: {
    title: 'Tests that moved',
    body: [
      'Each bar is one test: its score after minus its score before, in points. Green and red bars moved by more than the margin; grey ones did not.',
      'A warning mark means that test, on its own, got clearly worse.',
    ],
  },
  criteria: {
    title: 'Where the points went',
    body: [
      'A test scores its criteria. These are the criteria whose points changed the most between the two sides, with the runs in which each failed.',
      'Criteria that always fail together are shown as one.',
    ],
  },
  'left-out': {
    title: 'Left out',
    body: [
      'A test is left out of the verdict when it cannot be compared fairly: it changed between the two sides, it ran on one side only, or none of its runs counted.',
    ],
  },
  grid: {
    title: 'Each run',
    body: [
      'A column per run, before (A) then after (B); a row per criterion. A full cell got all its points, an empty red one got none.',
      'Tap a column to open that run: each criterion with the grader\u2019s reason.',
    ],
  },
  heat: {
    title: 'Recent scores',
    body: [
      'A row per test and its last eight scores, the newest on the right. A dark cell is a high score; a red border, under 50.',
    ],
  },
}

export function AboutPage(props: { params: JsonObject }) {
  const topic = () => (typeof props.params.topic === 'string' ? props.params.topic : '')
  const known = () => TOPICS[topic()]
  return (
    <Show
      when={topic() === 'verdict'}
      fallback={
        <Page testTag="about" title={known()?.title ?? String(props.params.title ?? 'About')}>
          <Scroll gap={20} padding={[12, 0, 32, 0]}>
            <Column gap={12} padding={[0, 16]}>
              <For each={known()?.body ?? (typeof props.params.body === 'string' ? [props.params.body] : [])}>
                {(p) => (
                  <Text testTag="about-text" selectable>
                    {p}
                  </Text>
                )}
              </For>
            </Column>
            <Show when={strs(props.params.criteria).length}>
              <Section title="Criteria" rows testTag="about-criteria">
                <For each={strs(props.params.criteria)}>
                  {(c) => <ListRow icon="circle-check" title={c} titleLines={4} />}
                </For>
              </Section>
            </Show>
          </Scroll>
        </Page>
      }
    >
      <Decided a={String(props.params.a ?? '')} b={String(props.params.b ?? '')} />
    </Show>
  )
}

/** The worker's own sentences for a verdict, and the rule it applied. */
function Decided(props: { a: string; b: string }) {
  const [verdict, setVerdict] = createSignal<Comparison | null>(null)
  const [error, setError] = createSignal<string | null>(null)
  let live = true
  onCleanup(() => {
    live = false
  })
  const load = () => {
    setError(null)
    verdictOf(props.a, props.b).then(
      (v) => live && setVerdict(v),
      (e) => live && setError(why(e)),
    )
  }
  onMount(load)
  return (
    <Page testTag="decided" title="How it was decided">
      <Scroll gap={24} padding={[12, 0, 32, 0]}>
        <Show when={verdict()} fallback={<Waiting what="the verdict" error={error()} retry={load} />}>
          {(v) => (
            <>
              <Section title={LOOK[v().mark].word} testTag="decided-reasons">
                <For each={v().reasons.length ? v().reasons : [v().unavailable ?? LOOK[v().mark].meaning]}>
                  {(reason) => (
                    <Text testTag="decided-reason" selectable>
                      {reason}
                    </Text>
                  )}
                </For>
              </Section>
              <Show when={v().warnings.length}>
                <Section title="Worth knowing" testTag="decided-warnings">
                  <For each={v().warnings}>
                    {(w) => (
                      <Row gap={10} align="start">
                        <Icon name="triangle-alert" tone="warning" size={18} />
                        <Text testTag="decided-warning" weight={1} selectable>
                          {w}
                        </Text>
                      </Row>
                    )}
                  </For>
                </Section>
              </Show>
              <Section title="The rule" testTag="decided-rule">
                <Text tone="secondary" selectable>
                  {ruleText(v())}
                </Text>
                <Text role="small" tone="muted">
                  {`Runs counted: ${v().counted.a} before, ${v().counted.b} after; left out: ${v().excluded.a} and ${v().excluded.b}.`}
                </Text>
              </Section>
            </>
          )}
        </Show>
      </Scroll>
    </Page>
  )
}
