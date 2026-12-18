import { TableCell, TableRow } from '@iii-dev/console-ui'
import { DeltaValue, StatusLabel } from '@/design-system'
import { hashForExecution, hashForTestHistory } from '@/hooks/use-hash-route'
import { formatCost, formatDuration, NOT_REPORTED, plural } from '@/lib/format'
import {
  type CombinationRelease,
  combinationTitle,
  divergenceText,
  type Evidence,
  type ImpactRow,
  percent,
  type ReleaseView,
  testLabel,
} from '@/lib/intelligence'
import { releaseText } from '@/lib/trends'
import {
  AreaSection,
  NotMeasured,
  RateValue,
  ReadingTable,
  RecommendationLabel,
} from './parts'

/** A rate moves by points, as in the executive view; the rest relatively. */
function impactChange(row: ImpactRow): number | null {
  if (row.unit === 'percent')
    return row.previous == null || row.current == null
      ? null
      : (row.current - row.previous) * 100
  return row.change == null ? null : row.change * 100
}

function impactValue(row: ImpactRow, value: number | null) {
  if (value == null) return NOT_REPORTED
  if (row.unit === 'percent') return percent(value)
  if (row.unit === 'usd') return formatCost(value)
  if (row.unit === 'seconds') return formatDuration(value * 1000)
  return value.toFixed(2)
}

function EvidenceList({ evidence }: { evidence: Evidence[] }) {
  if (evidence.length === 0) return null
  return (
    <ul className="in-evidence">
      {evidence.map((item) => (
        <li key={`${item.scenario}:${item.current_attempt}`}>
          <a className="in-link" href={hashForTestHistory(item.scenario)}>
            {testLabel(item.scenario)}
          </a>
          <span className="in-faint"> · {item.detail}</span>
          {item.first_divergence ? (
            <span className="in-mono in-faint">
              {' '}
              · first divergence at {divergenceText(item.first_divergence)}
            </span>
          ) : null}
        </li>
      ))}
    </ul>
  )
}

function CombinationReport({
  item,
  index,
}: {
  item: CombinationRelease
  index: number
}) {
  const { report } = item
  const id = `in-combination-${index}`
  const verdict = report.verdict
  return (
    <section
      id={id}
      className="in-combination"
      aria-labelledby={`${id}-title`}
      data-combination
    >
      <div className="in-combination-head">
        <h3 id={`${id}-title`} className="in-h3">
          {combinationTitle(item.combination)}
        </h3>
        <RecommendationLabel recommendation={report.recommendation} />
      </div>
      <p className="in-faint in-mono in-small">
        <a className="in-link" href={hashForExecution(item.previous_execution)}>
          {releaseText(report.previous)}
        </a>
        {' → '}
        <a className="in-link" href={hashForExecution(item.current_execution)}>
          {releaseText(report.current)}
        </a>
        {verdict.quality
          ? ` · quality ${verdict.quality.delta >= 0 ? '+' : ''}${verdict.quality.delta.toFixed(1)} points over ${plural(verdict.quality.tests, 'test')}`
          : ''}
      </p>
      {report.reasons.length > 0 ? (
        <ul className="in-reasons">
          {report.reasons.map((reason) => (
            <li key={reason}>{reason}</li>
          ))}
        </ul>
      ) : null}

      {report.blocking.length > 0 ? (
        <div className="in-block">
          <h4 className="in-h4">Blocking regressions</h4>
          <ul className="in-findings">
            {report.blocking.map((finding) => (
              <li key={finding.what} data-blocking>
                <span className="in-strong">[{finding.level}]</span>{' '}
                {finding.what}
                <EvidenceList evidence={finding.evidence} />
              </li>
            ))}
          </ul>
        </div>
      ) : null}

      <div className="in-block">
        <h4 className="in-h4">What changes for the user</h4>
        <ReadingTable
          caption={`What changes for the user, ${combinationTitle(item.combination)}`}
          columns={['Measure', 'Previous', 'Current', 'Change']}
          numeric={[1, 2, 3]}
        >
          {report.impact.map((row) => (
            <TableRow key={row.name}>
              <TableCell>{row.name}</TableCell>
              <TableCell className="in-num">
                {impactValue(row, row.previous)}
              </TableCell>
              <TableCell className="in-num">
                {impactValue(row, row.current)}
              </TableCell>
              <TableCell className="in-num">
                <DeltaValue
                  value={impactChange(row)}
                  format={(magnitude) =>
                    row.unit === 'percent'
                      ? `${magnitude.toFixed(1)} pp`
                      : `${magnitude.toFixed(magnitude < 10 ? 1 : 0)}%`
                  }
                  betterWhen={row.higher_is_better ? 'higher' : 'lower'}
                />
              </TableCell>
            </TableRow>
          ))}
        </ReadingTable>
      </div>

      <div className="in-block">
        <h4 className="in-h4">P0 guarantees</h4>
        <p className="in-lead">
          One violation in a run that counts holds the release, whatever the
          score.
        </p>
        <ReadingTable
          caption={`P0 guarantees, ${combinationTitle(item.combination)}`}
          columns={[
            'Guarantee',
            'Runs checked',
            'Previous',
            'Current',
            'State',
          ]}
          numeric={[1, 2, 3]}
        >
          {report.guarantees.map((guarantee) => (
            <TableRow key={guarantee.id} data-guarantee={guarantee.id}>
              <TableCell>
                {guarantee.title}
                <EvidenceList evidence={guarantee.evidence} />
              </TableCell>
              <TableCell className="in-num">{guarantee.runs_checked}</TableCell>
              <TableCell className="in-num">
                {guarantee.previous_violations}
              </TableCell>
              <TableCell className="in-num">
                {guarantee.current_violations}
              </TableCell>
              <TableCell>
                {guarantee.runs_checked === 0 ? (
                  <StatusLabel state="never_run" label="Not checked" />
                ) : guarantee.current_violations > 0 ? (
                  <StatusLabel state="failed" label="Violated" />
                ) : (
                  <StatusLabel state="passed" label="Held" />
                )}
              </TableCell>
            </TableRow>
          ))}
        </ReadingTable>
      </div>

      <div className="in-block">
        <h4 className="in-h4">P1 capabilities</h4>
        <p className="in-lead">
          A material regression holds the release: completion down by the margin
          or more, with the 95% interval of the difference below zero.
        </p>
        <ReadingTable
          caption={`P1 capabilities, ${combinationTitle(item.combination)}`}
          columns={['Capability', 'Previous', 'Current', 'Difference', 'State']}
          numeric={[1, 2, 3]}
        >
          {report.capabilities.map((capability) => (
            <TableRow key={capability.id} data-capability={capability.id}>
              <TableCell>
                {capability.title}
                <EvidenceList evidence={capability.evidence} />
              </TableCell>
              <TableCell className="in-num">
                <RateValue rate={capability.previous} />
              </TableCell>
              <TableCell className="in-num">
                <RateValue rate={capability.current} />
              </TableCell>
              <TableCell className="in-num">
                {capability.difference == null ? (
                  NOT_REPORTED
                ) : (
                  <span className="in-rate">
                    <DeltaValue
                      value={capability.difference * 100}
                      format={(magnitude) => `${magnitude.toFixed(1)} pp`}
                      betterWhen="higher"
                    />
                    {capability.low != null && capability.high != null ? (
                      <span className="in-detail">
                        95% CI {(capability.low * 100).toFixed(1)} to{' '}
                        {(capability.high * 100).toFixed(1)} pp
                      </span>
                    ) : null}
                  </span>
                )}
              </TableCell>
              <TableCell>
                {capability.regression ? (
                  <StatusLabel state="failed" label="Regressed" />
                ) : capability.improvement ? (
                  <StatusLabel state="passed" label="Improved" />
                ) : capability.current.n === 0 ? (
                  <StatusLabel state="never_run" label="Not run" />
                ) : (
                  <span className="in-faint">Within the margin</span>
                )}
              </TableCell>
            </TableRow>
          ))}
        </ReadingTable>
      </div>

      {report.improvements.length > 0 ? (
        <div className="in-block">
          <h4 className="in-h4">Improvements and trade-offs (P2)</h4>
          <ul className="in-reasons">
            {report.improvements.map((line) => (
              <li key={line}>{line}</li>
            ))}
          </ul>
        </div>
      ) : null}

      {verdict.warnings.length > 0 ? (
        <ul className="in-reasons in-faint">
          {verdict.warnings.map((warning) => (
            <li key={warning}>{warning}</li>
          ))}
        </ul>
      ) : null}
    </section>
  )
}

export function ReleaseArea({ release }: { release: ReleaseView | null }) {
  if (!release) {
    return (
      <NotMeasured title="No release step to read yet">
        A recommendation compares the latest Harness release with the previous
        one on the same suite, model and profile. Turn on CI sync or import
        Release Control runs of two releases.
      </NotMeasured>
    )
  }
  return (
    <>
      <AreaSection
        id="in-release-summary"
        title={`Harness ${releaseText(release.previous)} → ${releaseText(release.latest)}`}
        lead="Each suite, model and profile that ran on both releases, compared run by run with the calibrated verdict. One hold holds the release; one cannot-tell keeps it from shipping."
      >
        <ReadingTable
          caption="The release step, combination by combination"
          columns={[
            'Suite · model · profile',
            'Recommendation',
            'Blocking',
            'P0 checked',
          ]}
          numeric={[2, 3]}
        >
          {release.combinations.map((item, index) => (
            <TableRow
              key={`${item.previous_execution}:${item.current_execution}`}
            >
              <TableCell>
                {/* The console owns the hash: scroll, never an anchor. */}
                <button
                  type="button"
                  className="in-link in-link-button"
                  onClick={() =>
                    document
                      .getElementById(`in-combination-${index}`)
                      ?.scrollIntoView({ block: 'start' })
                  }
                >
                  {combinationTitle(item.combination)}
                </button>
              </TableCell>
              <TableCell>
                <RecommendationLabel
                  recommendation={item.report.recommendation}
                />
              </TableCell>
              <TableCell className="in-num">
                {item.report.blocking.length}
              </TableCell>
              <TableCell className="in-num">
                {
                  item.report.guarantees.filter((g) => g.runs_checked > 0)
                    .length
                }{' '}
                of {item.report.guarantees.length}
              </TableCell>
            </TableRow>
          ))}
        </ReadingTable>
      </AreaSection>
      {release.combinations.map((item, index) => (
        <CombinationReport
          key={`${item.previous_execution}:${item.current_execution}`}
          item={item}
          index={index}
        />
      ))}
    </>
  )
}
