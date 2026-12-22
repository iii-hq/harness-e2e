import { Skeleton, TableCell, TableRow } from '@iii-dev/console-ui'
import { Download } from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { DashboardPageActions } from '@/components/DashboardPageActions'
import { GithubImportDialog } from '@/components/GithubImportDialog'
import { ExperimentsArea } from '@/components/intelligence/ExperimentsArea'
import { FailuresArea } from '@/components/intelligence/FailuresArea'
import { HealthArea } from '@/components/intelligence/HealthArea'
import {
  AreaSection,
  NotMeasured,
  ReadingTable,
  RecommendationLabel,
} from '@/components/intelligence/parts'
import { ReleaseArea } from '@/components/intelligence/ReleaseArea'
import { ReliabilityArea } from '@/components/intelligence/ReliabilityArea'
import { LocalRunnerDialog } from '@/components/LocalRunnerDialog'
import type { HeaderAction } from '@/components/shell/HeaderActions'
import { DeltaValue } from '@/design-system'
import {
  hashForIntelligence,
  INTELLIGENCE_AREAS,
  type IntelligenceArea,
} from '@/hooks/use-hash-route'
import { useRunChanges } from '@/hooks/use-run-changes'
import {
  type DashboardDataBridge,
  getDashboardDataBridge,
} from '@/lib/dashboard-data-source'
import { formatCost, plural } from '@/lib/format'
import {
  AREA_LABELS,
  AREA_QUESTIONS,
  combinationTitle,
  executiveChange,
  executiveRows,
  executiveValue,
  type IntelligenceView,
  OWNER_LABELS,
  type Owner,
  percent,
  rateDetail,
  recommendationCounts,
} from '@/lib/intelligence'
import { liftByRole } from '@/lib/lab'
import { releaseText } from '@/lib/trends'
import { LedgerLoadFailure } from '@/pages/ExecutionsPage'
import './intelligence.css'

// Each reload reads every execution again: CI sync imports run after run.
const RELOAD_INTERVAL_MS = 60_000

function AreaNav({ area }: { area: IntelligenceArea }) {
  return (
    <nav className="in-areas" aria-label="Intelligence areas">
      <ul>
        {INTELLIGENCE_AREAS.map((item) => (
          <li key={item}>
            <a
              className="in-area"
              href={hashForIntelligence(item)}
              aria-current={item === area ? 'page' : undefined}
            >
              {AREA_LABELS[item]}
            </a>
          </li>
        ))}
      </ul>
    </nav>
  )
}

/** A card of the executive view: an area, its headline and where to go. */
function AreaCard({
  area,
  value,
  detail,
}: {
  area: IntelligenceArea
  value: string
  detail: string
}) {
  return (
    <a
      className="in-card"
      href={hashForIntelligence(area)}
      data-area-card={area}
    >
      <span className="ds-label">{AREA_LABELS[area]}</span>
      <span className="in-card-value">{value}</span>
      <span className="in-card-detail">{detail}</span>
    </a>
  )
}

function topOwner(view: IntelligenceView): string {
  const owners = Object.entries(view.failures.by_owner) as Array<
    [Owner, { runs: number }]
  >
  const top = owners.sort((a, b) => b[1].runs - a[1].runs)[0]
  return top
    ? `most on ${OWNER_LABELS[top[0]].toLowerCase()} (${top[1].runs})`
    : ''
}

function healthHeadline(view: IntelligenceView): string {
  const read = view.health.indicators.filter(
    (indicator) => indicator.target && indicator.standing !== 'not_measured',
  )
  if (read.length === 0) return '—'
  const met = read.filter((indicator) => indicator.standing === 'met').length
  return `${met} of ${read.length} met`
}

function healthDetail(view: IntelligenceView): string {
  const targets = view.health.indicators.filter((indicator) => indicator.target)
  const unread = targets.filter(
    (indicator) => indicator.standing === 'not_measured',
  ).length
  const evaluator = view.health.indicators.find(
    (indicator) => indicator.id === 'evaluator_false_success',
  )
  const parts = [`${unread} of ${targets.length} targets not measured yet`]
  if (evaluator?.reading)
    parts.unshift(`evaluator false success ${percent(evaluator.reading.rate)}`)
  return parts.join(' · ')
}

function experimentsHeadline(view: IntelligenceView): string {
  const lift = liftByRole(view.health.lab.harness_lift, 'current')
  return lift.value == null
    ? '—'
    : `${lift.value >= 0 ? '+' : ''}${lift.value.toFixed(1)} pp`
}

function experimentsDetail(view: IntelligenceView): string {
  const read = [
    view.health.lab.ablation && 'ablation',
    view.health.lab.harness_lift && 'lift',
    view.health.lab.execution_forking && 'forking',
  ].filter(Boolean)
  if (read.length === 0) return 'no experiment read yet'
  const lift = liftByRole(view.health.lab.harness_lift, 'current')
  return `${lift.value == null ? 'no lift yet' : 'Harness Lift over the minimal loop'} · read: ${read.join(', ')}`
}

function Overview({ view }: { view: IntelligenceView }) {
  const release = view.release
  const rows = executiveRows(release, view.health.lab)
  const efficiency = view.insights.efficiency
  return (
    <>
      <section className="in-verdict" aria-labelledby="in-verdict">
        {release ? (
          <>
            <div className="in-verdict-head">
              <h2 id="in-verdict" className="in-h2">
                Harness {releaseText(release.previous)} →{' '}
                {releaseText(release.latest)}
              </h2>
              <RecommendationLabel recommendation={release.recommendation} />
            </div>
            <p className="in-lead">
              {plural(
                release.combinations.length,
                'suite, model and profile',
                'suites, models and profiles',
              )}{' '}
              ran on both releases: {recommendationCounts(release)}.{' '}
              <a className="in-link" href={hashForIntelligence('release')}>
                Read the evidence
              </a>
            </p>
            <ul className="in-combinations">
              {release.combinations.map((item) => (
                <li
                  key={`${item.previous_execution}:${item.current_execution}`}
                >
                  <span className="in-combination-line">
                    <span className="in-strong">
                      {combinationTitle(item.combination)}
                    </span>
                    <RecommendationLabel
                      recommendation={item.report.recommendation}
                    />
                  </span>
                  {item.report.reasons[0] ? (
                    <span className="in-faint in-small">
                      {item.report.reasons[0]}
                    </span>
                  ) : null}
                </li>
              ))}
            </ul>
          </>
        ) : (
          <NotMeasured title="No release to recommend yet">
            The recommendation compares the latest Harness release with the
            previous one. Turn on CI sync to import Release Control's runs.
          </NotMeasured>
        )}
      </section>

      <AreaSection
        id="in-intelligence"
        title={
          release
            ? `Harness ${releaseText(release.previous)} against ${releaseText(release.latest)}`
            : 'The latest release against the previous one'
        }
        lead={
          release
            ? `The runs of both releases together, every suite, model and profile they share: ${release.previous_side.runs} runs before, ${release.current_side.runs} now. Harness Lift comes from the lab's matrix.`
            : 'Previous against current, once two releases ran.'
        }
      >
        <ReadingTable
          caption="Harness intelligence, previous against current"
          columns={['Measure', 'Previous', 'Current', 'Change', 'Based on']}
          numeric={[1, 2, 3]}
        >
          {rows.map((row) => {
            const change = executiveChange(row)
            return (
              <TableRow
                key={row.id}
                data-row={row.id}
                data-measured={row.measured}
              >
                <TableCell>{row.label}</TableCell>
                <TableCell className="in-num">
                  {executiveValue(row.previous, row.unit)}
                </TableCell>
                <TableCell className="in-num in-strong">
                  {executiveValue(row.current, row.unit)}
                </TableCell>
                <TableCell className="in-num">
                  <DeltaValue
                    value={change.value}
                    format={change.format}
                    betterWhen={row.betterWhen}
                  />
                </TableCell>
                <TableCell className="in-faint in-small">
                  {row.detail}
                </TableCell>
              </TableRow>
            )
          })}
        </ReadingTable>
      </AreaSection>

      <section className="in-cards" aria-label="Areas">
        <AreaCard
          area="release"
          value={release ? releaseText(release.latest) : '—'}
          detail={
            release ? recommendationCounts(release) : 'no release step yet'
          }
        />
        <AreaCard
          area="reliability"
          value={percent(view.insights.honesty.false_success.rate)}
          detail={`false success · ${rateDetail(view.insights.honesty.false_success)}`}
        />
        <AreaCard
          area="experiments"
          value={experimentsHeadline(view)}
          detail={experimentsDetail(view)}
        />
        <AreaCard
          area="failures"
          value={`${view.failures.failed} of ${view.failures.runs}`}
          detail={`runs failed · ${topOwner(view)}`}
        />
        <AreaCard
          area="health"
          value={healthHeadline(view)}
          detail={healthDetail(view)}
        />
      </section>

      <p className="in-lead in-faint" data-lab-cost>
        Over the newest execution of each series of the last{' '}
        {plural(view.window_days, 'day')}, not only the two releases: cost per
        success{' '}
        {efficiency.cost_per_success == null
          ? 'not priced'
          : formatCost(efficiency.cost_per_success)}{' '}
        ({rateDetail(efficiency.success)} completed).
      </p>
    </>
  )
}

function IntelligenceSkeleton() {
  return (
    <div className="in-skeleton" aria-busy="true">
      <Skeleton className="in-skeleton-line" />
      <Skeleton className="in-skeleton-block" />
      <Skeleton className="in-skeleton-block" />
    </div>
  )
}

export function IntelligencePage({ area }: { area: IntelligenceArea }) {
  const [bridge, setBridge] = useState<DashboardDataBridge | null>(null)
  const [view, setView] = useState<IntelligenceView | null>(null)
  const [error, setError] = useState<string | null>(null)
  // One reading at a time: it takes seconds, and while an execution runs
  // every finished run asks again. Dropping the slower answer for the newer
  // request would keep the page on its skeleton until the runs stop, so a
  // change during a reading asks once more after it lands instead.
  const reading = useRef(false)
  const again = useRef(false)

  const load = useCallback(async (): Promise<void> => {
    if (reading.current) {
      again.current = true
      return
    }
    reading.current = true
    try {
      const next = await getDashboardDataBridge()
      setBridge(next)
      setView(await next.getIntelligence())
      setError(null)
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      reading.current = false
      if (again.current) {
        again.current = false
        void load()
      }
    }
  }, [])

  useEffect(() => {
    void load()
  }, [load])
  useRunChanges(bridge, load, 400, RELOAD_INTERVAL_MS)
  const [runnerOpen, setRunnerOpen] = useState(false)
  const [importOpen, setImportOpen] = useState(false)
  // The same actions as the other pages: import CI runs, run tests.
  const actions = useMemo(
    (): HeaderAction[] | undefined =>
      bridge
        ? [
            {
              id: 'import',
              label: 'Import from GitHub',
              icon: Download,
              onSelect: () => setImportOpen(true),
            },
            {
              id: 'run',
              label: 'Run tests',
              primary: true,
              onSelect: () => setRunnerOpen(true),
            },
          ]
        : undefined,
    [bridge],
  )

  return (
    <div className="ds-root ex-page in-page" data-area={area}>
      <DashboardPageActions
        active="intelligence"
        actionsLabel="Intelligence actions"
        actions={actions}
      />
      <header className="ex-header">
        <h1>{area === 'overview' ? 'Intelligence' : AREA_LABELS[area]}</h1>
        <p>{AREA_QUESTIONS[area]}</p>
      </header>
      <AreaNav area={area} />
      {error ? (
        <LedgerLoadFailure
          what="intelligence readings"
          reload={view !== null}
          message={error}
          onRetry={() => void load()}
        />
      ) : null}
      {view === null ? (
        error ? null : (
          <IntelligenceSkeleton />
        )
      ) : area === 'overview' ? (
        <Overview view={view} />
      ) : area === 'release' ? (
        <ReleaseArea release={view.release} />
      ) : area === 'reliability' ? (
        <ReliabilityArea view={view} />
      ) : area === 'experiments' ? (
        <ExperimentsArea view={view} />
      ) : area === 'failures' ? (
        <FailuresArea view={view} />
      ) : (
        <HealthArea view={view} />
      )}
      <LocalRunnerDialog
        bridge={bridge}
        open={runnerOpen}
        parameters={null}
        label=""
        onClose={() => setRunnerOpen(false)}
      />
      <GithubImportDialog
        bridge={bridge}
        open={importOpen}
        onClose={() => setImportOpen(false)}
        onImported={() => void load()}
      />
    </div>
  )
}
