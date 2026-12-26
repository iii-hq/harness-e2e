/**
 * Every execution, newest first: what it ran (the Harness version, the model,
 * where) and how it did, a row each. The same list picks a side for a
 * comparison when the page is opened as `pick`.
 */

import {
  Badge,
  createEffect,
  createList,
  createSignal,
  EmptyState,
  Icon,
  iii,
  type JsonObject,
  List,
  ListRow,
  on,
  onCleanup,
  onMount,
  Page,
  TextField,
  usePage,
} from '@iii-dev/native-ui'
import { type ExecutionRow, executionTitle, FN, ORIGIN, readExecutions } from '../model/api'
import { modelName, score, version } from '../model/words'
import { call, revision, why } from '../store'

const PAGE = 40

interface Item {
  id: string
  title: string
  subtitle: string
  time: number
  icon: string
  tone: string
  score: string
  scoreVariant: string
  hasScore: boolean
}

const ICON: Record<ExecutionRow['state'], [string, string]> = {
  running: ['loader-circle', 'accent'],
  importing: ['download', 'accent'],
  passed: ['circle-check', 'success'],
  failed: ['circle-x', 'danger'],
  incomplete: ['circle-alert', 'warning'],
  cancelled: ['circle-minus', 'muted'],
  unknown: ['circle', 'muted'],
}

export function itemOf(row: ExecutionRow): Item {
  const [icon, tone] = ICON[row.state]
  const parts = [
    row.harness ? `Harness ${version(row.harness)}` : null,
    row.identity.model ? modelName(row.identity.model) : null,
    ORIGIN[row.origin],
  ].filter(Boolean)
  const s = row.score
  return {
    id: row.id,
    title: executionTitle(row),
    subtitle: parts.join(' \u00b7 '),
    time: row.finishedAt ?? row.at ?? 0,
    icon,
    tone,
    score: s === null ? '' : score(s),
    scoreVariant: s === null ? 'default' : s >= 80 ? 'ok' : s >= 50 ? 'warn' : 'alert',
    hasScore: s !== null,
  }
}

function ExecutionList(props: { exclude?: string; onChoose: (id: string) => void; testTag: string }) {
  const items = createList<Item>({ key: 'id' })
  const [query, setQuery] = createSignal('')
  const [loading, setLoading] = createSignal(false)
  let cursor: string | null = null
  let ask = 0
  let live = true
  onCleanup(() => {
    live = false
  })
  const load = async (more: boolean) => {
    if (more && !cursor) return
    const mine = ++ask
    setLoading(true)
    try {
      const page = readExecutions(
        await call(FN.executions, {
          limit: PAGE,
          cursor: more ? cursor : undefined,
          query: query().trim() || undefined,
        }),
      )
      if (!live || mine !== ask) return
      cursor = page.next
      const rows = page.rows.filter((r) => r.id !== props.exclude).map(itemOf)
      items.set(more ? [...items.items(), ...rows.filter((r) => !items.get(r.id))] : rows)
    } catch (e) {
      if (live && mine === ask) iii.ui.toast(`Couldn't read the executions: ${why(e)}`, 'error')
    } finally {
      if (live && mine === ask) setLoading(false)
    }
  }
  onMount(() => void load(false))
  createEffect(on(revision, () => void load(false), { defer: true }))
  return (
    <List
      testTag={props.testTag}
      weight={1}
      dividers
      source={items}
      refreshing={loading()}
      onRefresh={() => void load(false)}
      onEndReached={() => void load(true)}
      header={
        <TextField
          testTag="executions-search"
          padding={[8, 16]}
          leadingIcon="search"
          placeholder="Search by label, model or id"
          clearable
          value={query()}
          onChange={setQuery}
          onSubmit={() => void load(false)}
        />
      }
      templates={[
        (row) => (
          <ListRow
            title={row.title}
            subtitle={row.subtitle}
            leading={<Icon name={row.icon} tone={row.tone} size={20} />}
            time={row.time}
            chevron
            onPress={(item: Item) => props.onChoose(item.id)}
            trailing={<Badge text={row.score} variant={row.scoreVariant} visible={row.hasScore} />}
          />
        ),
      ]}
      empty={
        <EmptyState
          icon="history"
          title={loading() ? 'Reading the executions\u2026' : query() ? 'Nothing matches' : 'Nothing ran yet'}
          description={query() ? 'Try a label, a model or part of an id.' : ''}
        />
      }
    />
  )
}

export function ExecutionsPage() {
  return (
    <Page testTag="executions" title="Executions" subtitle="Newest first">
      <ExecutionList testTag="executions-list" onChoose={(id) => void iii.nav.push('execution', { id })} />
    </Page>
  )
}

/** A modal: the execution picked, popped back to whoever asked. */
export function PickPage(props: { params: JsonObject }) {
  const page = usePage()
  return (
    <Page testTag="pick" title={String(props.params.title ?? 'Pick an execution')}>
      <ExecutionList
        testTag="pick-list"
        exclude={typeof props.params.exclude === 'string' ? props.params.exclude : undefined}
        onChoose={(id) => page.pop(id)}
      />
    </Page>
  )
}
