import { Skeleton, TableCell, TableRow } from '@iii-dev/console-ui'
import { useCallback, useEffect, useState } from 'react'
import { DashboardPageActions } from '@/components/DashboardPageActions'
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
import { DeltaValue } from '@/design-system'
import {
  hashForIntelligence,
  INTELLIGENCE_AREAS,
  type IntelligenceArea,
} from '@/hooks/use-hash-route'
import { useLatestRequest } from '@/hooks/use-latest-request'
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
      <span className="in-eyebrow">{AREA_LABELS[area]}</span>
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

function Overview({ view }: { view: IntelligenceView }) {
  const release = view.release
  const rows = executiveRows(release)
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
        title="Harness intelligence"
        lead={
          release
            ? `The runs of both releases together, every suite, model and profile they share: ${release.previous_side.runs} runs before, ${release.current_side.runs} now.`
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
          value="—"
          detail="no experiment read yet"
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
        Cost per success over the last {plural(view.window_days, 'day')}:{' '}
        {efficiency.cost_per_success == null
          ? 'not priced'
          : formatCost(efficiency.cost_per_success)}{' '}
        ({rateDetail(efficiency.success)} completed).
      </p>
    </>
  )
}

function ExperimentsArea() {
  return (
    <>
      <AreaSection
        id="in-ablation"
        title="Ablation Lab"
        lead="The same tests and model with one Harness component off at a time, and the pairs that interact."
      >
        <NotMeasured title="No ablation read yet">
          Each component's effect on success and cost lands here once an
          ablation campaign publishes its results.
        </NotMeasured>
      </AreaSection>
      <AreaSection
        id="in-lift"
        title="Harness Lift"
        lead="Model × Harness version × profile × budget against a fair minimal loop, and the Pareto frontier of quality, latency and cost."
      >
        <NotMeasured title="No lift matrix read yet">
          The matrix and its frontier land here once the Harness Lift campaign
          publishes its results.
        </NotMeasured>
      </AreaSection>
      <AreaSection
        id="in-forking"
        title="Execution Forking"
        lead="A failed run forked at a turn boundary, one variable changed, the continuations compared."
      >
        <NotMeasured title="No fork read yet">
          Forks and their outcomes land here once forking publishes its results.
        </NotMeasured>
      </AreaSection>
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
  const begin = useLatestRequest()

  const load = useCallback(async () => {
    const pending = begin()
    try {
      const next = await getDashboardDataBridge()
      if (!pending.isCurrent()) return
      setBridge(next)
      const answer = await next.getIntelligence()
      if (!pending.isCurrent()) return
      setView(answer)
      setError(null)
    } catch (cause) {
      if (pending.isCurrent())
        setError(cause instanceof Error ? cause.message : String(cause))
    }
  }, [begin])

  useEffect(() => {
    void load()
  }, [load])
  useRunChanges(bridge, load, 400, RELOAD_INTERVAL_MS)

  return (
    <div className="ds-root ex-page in-page" data-area={area}>
      <DashboardPageActions
        active="intelligence"
        actionsLabel="Intelligence actions"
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
        <ExperimentsArea />
      ) : area === 'failures' ? (
        <FailuresArea view={view} />
      ) : (
        <HealthArea view={view} />
      )}
    </div>
  )
}
