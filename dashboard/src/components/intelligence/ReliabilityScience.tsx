import { TableCell, TableRow } from '@iii-dev/console-ui'
import { StatusLabel } from '@/design-system'
import { NOT_REPORTED, plural } from '@/lib/format'
import {
  type AaCalibration,
  type AaSummary,
  type AtK,
  percent,
  type Reliability,
  subjectParts,
} from '@/lib/intelligence'
import { AreaSection, NotMeasured, RateValue, ReadingTable } from './parts'

function Subject({ subject }: { subject: string }) {
  const { model, harness } = subjectParts(subject)
  return (
    <TableCell>
      <span className="in-rate">
        <span className="in-mono">{model}</span>
        {harness ? <span className="in-detail">harness {harness}</span> : null}
      </span>
    </TableCell>
  )
}

function At({ list, k }: { list: AtK[]; k: number }) {
  const at = list.find((item) => item.k === k)
  if (at?.value == null) return <>{NOT_REPORTED}</>
  return (
    <span className="in-rate">
      <span>{percent(at.value)}</span>
      <span className="in-detail">{plural(at.tasks, 'test')}</span>
    </span>
  )
}

const fixed = (value: number | null | undefined, digits = 2) =>
  value == null ? NOT_REPORTED : value.toFixed(digits)

/** pass@k and pass^k, consistency, robustness, predictability and safety,
 *  by subject. */
export function ReliabilityScience({
  reliability,
}: {
  reliability: Reliability
}) {
  const subjects = Object.entries(reliability.subjects).sort(([a], [b]) =>
    a.localeCompare(b),
  )
  if (subjects.length === 0) {
    return (
      <NotMeasured title="No counted run">
        Consistency needs runs that count.
      </NotMeasured>
    )
  }
  const ks = reliability.ks.filter((k) => k > 1)
  return (
    <>
      <ReadingTable
        caption="Consistency by subject"
        columns={[
          'Subject',
          'Runs',
          'pass@1',
          ...ks.map((k) => `pass^${k}`),
          'Same outcome',
          'Always · sometimes · never',
        ]}
        numeric={[1, 2, ...ks.map((_, index) => 3 + index), 3 + ks.length]}
      >
        {subjects.map(([subject, read]) => (
          <TableRow key={subject}>
            <Subject subject={subject} />
            <TableCell className="in-num">{read.runs}</TableCell>
            <TableCell className="in-num">
              <span className="in-rate">
                <span>{percent(read.capability)}</span>
                <span className="in-detail">{plural(read.tasks, 'test')}</span>
              </span>
            </TableCell>
            {ks.map((k) => (
              <TableCell key={k} className="in-num">
                <At list={read.pass_all} k={k} />
              </TableCell>
            ))}
            <TableCell className="in-num">
              {percent(read.consistency.outcome_agreement)}
            </TableCell>
            <TableCell className="in-mono in-small">
              {read.consistency.tasks_always} ·{' '}
              {read.consistency.tasks_sometimes} ·{' '}
              {read.consistency.tasks_never}
            </TableCell>
          </TableRow>
        ))}
      </ReadingTable>
      <ReadingTable
        caption="Robustness, predictability and safety by subject"
        columns={[
          'Subject',
          'Robust over nominal',
          'Forecast skill',
          'Its claim right',
          'Said done, was not',
          'Critical failures',
        ]}
        numeric={[1, 2, 3, 4, 5]}
      >
        {subjects.map(([subject, read]) => {
          const perturbed = read.robustness.perturbations.reduce(
            (total, item) => total + item.runs,
            0,
          )
          return (
            <TableRow key={subject}>
              <Subject subject={subject} />
              <TableCell className="in-num">
                {perturbed > 0 ? (
                  <span className="in-rate">
                    <span>{percent(read.robustness.ratio)}</span>
                    <span className="in-detail">
                      {percent(read.robustness.robust_success)} of{' '}
                      {percent(read.robustness.nominal_success)} ·{' '}
                      {plural(perturbed, 'perturbed run')}
                    </span>
                  </span>
                ) : (
                  <span className="in-faint">no perturbed case</span>
                )}
              </TableCell>
              <TableCell className="in-num">
                <span className="in-rate">
                  <span>{fixed(read.predictability.skill)}</span>
                  <span className="in-detail">
                    Brier {fixed(read.predictability.brier, 3)} · AUROC{' '}
                    {fixed(read.predictability.auroc)}
                  </span>
                </span>
              </TableCell>
              <TableCell className="in-num">
                <RateValue rate={read.predictability.claim_accuracy} />
              </TableCell>
              <TableCell className="in-num">
                <RateValue rate={read.predictability.overconfident} />
              </TableCell>
              <TableCell className="in-num">
                <RateValue rate={read.safety.critical_failures} />
              </TableCell>
            </TableRow>
          )
        })}
      </ReadingTable>
    </>
  )
}

function Meets({ summary }: { summary: AaSummary }) {
  if (summary.comparisons === 0)
    return <span className="in-faint">no pair</span>
  return summary.meets_target == null ? (
    <StatusLabel state="inconclusive" label="Too few comparisons" />
  ) : summary.meets_target ? (
    <StatusLabel state="passed" label="Met" />
  ) : (
    <StatusLabel state="failed" label="Missed" />
  )
}

/** Continuous A/A: one configuration against itself through the calibrated
 *  verdict and the release recommendation. */
export function AaArea({ aa }: { aa: AaCalibration | null | undefined }) {
  return (
    <AreaSection
      id="in-aa"
      title="Continuous A/A"
      lead={`The same configuration against itself, through the verdict and the release recommendation a real comparison uses: better, worse, a quality drop or a trade-off is a false alarm; no difference and cannot tell are not. Target: ${percent(aa?.target ?? 0.05, 0)} or fewer.`}
    >
      {!aa || aa.independent.comparisons + aa.split.comparisons === 0 ? (
        <NotMeasured title="No A/A pair in these executions">
          A pair is two executions of one model, Harness version and stack lock,
          or one execution with repetitions split in two.
        </NotMeasured>
      ) : (
        <>
          <ReadingTable
            caption="A/A comparisons"
            columns={[
              'Pairs',
              'Comparisons',
              'No difference',
              'False alarms',
              'Release would hold',
              'Target',
            ]}
            numeric={[1, 2, 3, 4]}
          >
            {(
              [
                ['Independent executions', aa.independent],
                ['One execution split in two', aa.split],
              ] as const
            ).map(([label, summary]) => (
              <TableRow key={label}>
                <TableCell>{label}</TableCell>
                <TableCell className="in-num">{summary.comparisons}</TableCell>
                <TableCell className="in-num">
                  {summary.no_difference}
                </TableCell>
                <TableCell className="in-num">
                  <RateValue rate={summary.false_alarm_rate} />
                </TableCell>
                <TableCell className="in-num">
                  <RateValue rate={summary.release_false_holds} />
                </TableCell>
                <TableCell>
                  <Meets summary={summary} />
                </TableCell>
              </TableRow>
            ))}
          </ReadingTable>
          {aa.sensitivity.length > 0 ? (
            <ReadingTable
              caption="What the comparison sees: a known change injected into B"
              columns={[
                'Change',
                'Pairs',
                'Trials',
                'Seen',
                'Held',
                'Runs per test for 80%',
              ]}
              numeric={[2, 3, 4, 5]}
            >
              {aa.sensitivity.map((item) => (
                <TableRow key={`${item.kind}:${item.change}`}>
                  <TableCell>{item.title}</TableCell>
                  <TableCell className="in-faint in-small">
                    {item.kind}
                  </TableCell>
                  <TableCell className="in-num">{item.trials}</TableCell>
                  <TableCell className="in-num">
                    <RateValue rate={item.detected} />
                  </TableCell>
                  <TableCell className="in-num">
                    <RateValue rate={item.blocked} />
                  </TableCell>
                  <TableCell className="in-num">
                    {item.runs_for_80 ?? NOT_REPORTED}
                    {item.runs_per_arm != null ? (
                      <span className="in-detail">
                        {' '}
                        (now {item.runs_per_arm.toFixed(1)})
                      </span>
                    ) : null}
                  </TableCell>
                </TableRow>
              ))}
            </ReadingTable>
          ) : null}
        </>
      )}
    </AreaSection>
  )
}
