/** The pieces every page shares: a section, the verdict, a change, and what shows while waiting. */

import {
  Badge,
  Button,
  Card,
  Column,
  EmptyState,
  Icon,
  IconButton,
  type IconName,
  iii,
  type JSX,
  type KnownIcon,
  ListRow,
  Row,
  Show,
  Spinner,
  Text,
  type Tone,
} from '@iii-dev/native-ui'
import type { Change } from './model/changes'
import { changeText } from './model/changes'
import { LOOK, type Mark } from './model/verdict'

export const isWide = (): boolean => iii.env.windowClass === 'wide'

/** The badge of a tone. */
export const badgeOf = (tone: Tone): 'ok' | 'alert' | 'warn' | 'default' =>
  tone === 'success' ? 'ok' : tone === 'danger' ? 'alert' : tone === 'warning' ? 'warn' : 'default'

/**
 * A part of a page: a small heading and, at its end, a few words or a button
 * that opens what explains it. Rows go from edge to edge; the rest keeps 16.
 */
export function Section(props: {
  title: string
  aside?: string | null
  /** Opens the explanation of this part. */
  about?: string
  rows?: boolean
  testTag?: string
  children?: JSX.Element
}) {
  return (
    <Column gap={6} testTag={props.testTag}>
      <Row gap={8} align="center" padding={[0, 16]}>
        <Text role="micro" tone="muted" maxLines={1} weight={1}>
          {props.title.toUpperCase()}
        </Text>
        <Text role="small" tone="muted" maxLines={1} visible={!!props.aside}>
          {props.aside ?? ''}
        </Text>
        <Show when={props.about}>
          {(topic) => (
            <IconButton
              testTag={props.testTag && `${props.testTag}-about`}
              icon="info"
              label="What this means"
              size={16}
              tone="muted"
              onPress={() => void iii.nav.push('about', { topic: topic() })}
            />
          )}
        </Show>
      </Row>
      <Column gap={8} padding={props.rows ? 0 : [0, 16]}>
        {props.children}
      </Column>
    </Column>
  )
}

/** The verdict as the first thing on a page: the mark, the word, what moved and what it is of. */
export function VerdictHero(props: {
  mark: Mark
  /** What the verdict is on: `v1.8.36 vs v1.8.35`. */
  what: string
  line: string
  /** A plain qualifier or the next step, under the line. */
  note?: string | null
  /** The word when the mark is only a reading, not the worker's verdict. */
  word?: string
  testTag?: string
  onPress?: () => void
}) {
  const look = () => LOOK[props.mark]
  return (
    <Card testTag={props.testTag} gap={10} tone={props.mark === 'worse' ? 'danger' : undefined} onPress={props.onPress}>
      <Text role="small" tone="muted" maxLines={1}>
        {props.what}
      </Text>
      <Row gap={10} align="center">
        <Icon name={look().icon} size={30} tone={look().tone} />
        <Text role="display" tone={look().tone} testTag={props.testTag && `${props.testTag}-word`} weight={1}>
          {props.word ?? look().word}
        </Text>
        <Show when={props.onPress}>
          <Icon name="chevron-right" size={18} tone="muted" />
        </Show>
      </Row>
      <Text role="strong" testTag={props.testTag && `${props.testTag}-line`}>
        {props.line}
      </Text>
      <Text role="small" tone="secondary" visible={!!props.note} testTag={props.testTag && `${props.testTag}-note`}>
        {props.note ?? ''}
      </Text>
    </Card>
  )
}

/** A verdict as a badge: one word, its mark and its colour. */
export function VerdictBadge(props: { mark: Mark; testTag?: string }) {
  return (
    <Badge
      testTag={props.testTag}
      icon={LOOK[props.mark].icon}
      variant={LOOK[props.mark].badge}
      text={LOOK[props.mark].word}
    />
  )
}

/** A change of a number as a badge: `−38 pts`, toned by which way is better. */
export function DeltaBadge(props: { text: string; tone: Tone; testTag?: string }) {
  return <Badge testTag={props.testTag} variant={badgeOf(props.tone)} text={props.text} />
}

const CHANGE_ICON: Record<Change['kind'], KnownIcon> = {
  model: 'bot',
  profile: 'user',
  suite: 'list',
  runs: 'layers',
  harness: 'box',
  engine: 'cpu',
  runner: 'flask-conical',
  worker: 'boxes',
}

/** One difference between the sides; a version change opens its commits on GitHub. */
export function ChangeRow(props: { change: Change; testTag?: string; onPress?: () => void }) {
  return (
    <ListRow
      testTag={props.testTag}
      icon={CHANGE_ICON[props.change.kind]}
      title={props.change.name}
      subtitle={changeText(props.change)}
      subtitleMono
      chevron={!!props.onPress}
      onPress={props.onPress}
      trailing={props.change.yourCode ? <Badge variant="accent" text="your code" /> : undefined}
    />
  )
}

/** Before there is anything to show: reading, or why not, with a way to try again. */
export function Waiting(props: { what: string; error?: string | null; retry?: () => void; testTag?: string }) {
  return (
    <Show
      when={props.error}
      fallback={
        <Row gap={10} align="center" justify="center" padding={32} testTag={props.testTag ?? 'waiting'}>
          <Spinner size={18} />
          <Text tone="muted">{`Reading ${props.what}\u2026`}</Text>
        </Row>
      }
    >
      <EmptyState
        testTag={props.testTag ? `${props.testTag}-error` : 'error'}
        icon="unplug"
        title={`Couldn't read ${props.what}`}
        description={props.error ?? ''}
        actions={
          <Show when={props.retry}>
            <Button testTag="retry" kind="outline" small icon="refresh-cw" onPress={() => props.retry?.()}>
              Try again
            </Button>
          </Show>
        }
      />
    </Show>
  )
}

/** A short explanation, one line, quiet. */
export const Hint = (props: { children: string; testTag?: string }) => (
  <Text role="small" tone="muted" testTag={props.testTag}>
    {props.children}
  </Text>
)

/** A row's mark: only the icon carries the colour, so a list of results stays calm to read. */
export const Lead = (props: { icon: IconName; tone?: Tone; testTag?: string }) => (
  <Icon testTag={props.testTag} name={props.icon} size={20} tone={props.tone} />
)
