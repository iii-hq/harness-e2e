import { TableCell, TableRow } from '@iii-dev/console-ui'
import { hashForExecution, hashForTestHistory } from '@/hooks/use-hash-route'
import { plural } from '@/lib/format'
import {
  causeLabel,
  type IntelligenceView,
  OWNER_LABELS,
  type Owner,
  percent,
  signalLabel,
  testLabel,
} from '@/lib/intelligence'
import { AreaSection, NotMeasured, RateValue, ReadingTable } from './parts'
import { LabScope } from './ReliabilityArea'

const OWNERS: Owner[] = [
  'subject',
  'provider',
  'infrastructure',
  'evaluator',
  'undetermined',
  'cancelled',
]

const WASTE: Array<{
  key:
    | 'over_delegation'
    | 'over_reading'
    | 'over_investigation'
    | 'planning_overhead'
    | 'repeated_failure'
    | 'cost_overrun'
  label: string
}> = [
  { key: 'over_delegation', label: 'Started agents where none was needed' },
  { key: 'over_reading', label: 'Read over 3× what was needed' },
  {
    key: 'over_investigation',
    label: 'Investigated too long before the first change',
  },
  { key: 'planning_overhead', label: 'Planned a task that needed no plan' },
  { key: 'repeated_failure', label: 'Repeated a call that had already failed' },
  { key: 'cost_overrun', label: 'Cost over 3× the cheapest success' },
]

export function FailuresArea({ view }: { view: IntelligenceView }) {
  const { failures, problems } = view
  if (failures.runs === 0) {
    return (
      <NotMeasured title="No execution in the last days">
        Failures are read over the newest execution of each suite, model and
        profile of the last {plural(view.window_days, 'day')}.
      </NotMeasured>
    )
  }
  const efficiency = view.insights.efficiency
  return (
    <>
      <LabScope view={view} />
      <AreaSection
        id="in-owners"
        title="Who failed"
        lead={`${plural(failures.failed, 'run')} of ${failures.runs} did not complete or did not count. A run that counts and did not complete is the Harness's or its model's; the rest leave the mean, each on the component its cause names.`}
      >
        <ReadingTable
          caption="Failed runs by owner"
          columns={['Owner', 'Runs', 'Share', 'Causes']}
          numeric={[1, 2]}
        >
          {OWNERS.filter((owner) => failures.by_owner[owner]).map((owner) => {
            const count = failures.by_owner[owner]
            if (!count) return null
            return (
              <TableRow key={owner} data-owner={owner}>
                <TableCell>{OWNER_LABELS[owner]}</TableCell>
                <TableCell className="in-num">{count.runs}</TableCell>
                <TableCell className="in-num">
                  {percent(count.runs / Math.max(failures.failed, 1))}
                </TableCell>
                <TableCell className="in-mono in-small">
                  {Object.entries(count.causes)
                    .sort((a, b) => b[1] - a[1])
                    .map(([cause, runs]) => `${causeLabel(cause)} ${runs}`)
                    .join(' · ')}
                </TableCell>
              </TableRow>
            )
          })}
        </ReadingTable>
        <NotMeasured title="Product or model, and the first divergence">
          Telling the Harness from its model, and the first step where a failed
          run left a passing one, come from the failure attribution readings;
          they land here once they read these executions.
        </NotMeasured>
      </AreaSection>

      <AreaSection
        id="in-failing-tests"
        title="Where"
        lead="Tests with a failed run, most failed runs first, with the criterion they lost most often (gates first) and the latest failure's reason."
      >
        <ReadingTable
          caption="Tests with a failed run"
          columns={['Test', 'Failed', 'Lost most often', 'Latest failure']}
          numeric={[1]}
        >
          {failures.tests.map((test) => {
            const lost = test.lost[0]
            return (
              <TableRow key={test.test} data-failing-test={test.test}>
                <TableCell>
                  <a className="in-link" href={hashForTestHistory(test.test)}>
                    {testLabel(test.test)}
                  </a>
                </TableCell>
                <TableCell className="in-num">
                  <span className="in-rate">
                    <span>
                      {test.incomplete + test.not_counted} of {test.runs}
                    </span>
                    {test.not_counted > 0 ? (
                      <span className="in-detail">
                        {test.not_counted} did not count
                      </span>
                    ) : null}
                  </span>
                </TableCell>
                <TableCell>
                  {lost ? (
                    <span className="in-rate">
                      <span>{lost.label || lost.id}</span>
                      <span className="in-detail">
                        {lost.gate ? 'gate · ' : ''}
                        {plural(lost.runs, 'run')}
                      </span>
                    </span>
                  ) : (
                    <span className="in-faint">no criterion lost</span>
                  )}
                </TableCell>
                <TableCell>
                  {test.example ? (
                    <span className="in-rate">
                      <a
                        className="in-link in-mono in-small"
                        href={hashForExecution(test.example.execution)}
                      >
                        {causeLabel(test.example.cause)}
                      </a>
                      {test.example.reason ? (
                        <span
                          className="in-detail in-clamp"
                          title={test.example.reason}
                        >
                          {test.example.reason}
                        </span>
                      ) : null}
                    </span>
                  ) : null}
                </TableCell>
              </TableRow>
            )
          })}
        </ReadingTable>
      </AreaSection>

      <AreaSection
        id="in-waste"
        title="How"
        lead={`Successful runs that got there the long way, against the leanest completed run of the same test: ${efficiency.wasteful.k} of ${efficiency.wasteful.n} successes.`}
      >
        <ReadingTable
          caption="Waste in successful runs"
          columns={['Waste', 'Successes']}
          numeric={[1]}
        >
          {WASTE.map((kind) => (
            <TableRow key={kind.key}>
              <TableCell>{kind.label}</TableCell>
              <TableCell className="in-num">
                <RateValue rate={efficiency[kind.key]} />
              </TableCell>
            </TableRow>
          ))}
        </ReadingTable>
      </AreaSection>

      <AreaSection
        id="in-problems"
        title="Problems found in sessions"
        lead={`${plural(problems.sessions, 'session')} read for the signals of frustration${problems.scripted > 0 ? `; ${problems.scripted} were scripted by a test, so only the agent's side counts in them` : ''}. A group that recurs is a candidate regression test.`}
      >
        {problems.groups.length === 0 ? (
          <NotMeasured title="No recurring problem">
            No signal recurred in these sessions.
          </NotMeasured>
        ) : (
          <ReadingTable
            caption="Recurring problems"
            columns={['Signal', 'Signature', 'Sessions', 'Occurrences']}
            numeric={[2, 3]}
          >
            {problems.groups.map((group) => (
              <TableRow key={`${group.signal}|${group.signature}`}>
                <TableCell>{signalLabel(group.signal)}</TableCell>
                <TableCell className="in-mono in-small">
                  {group.signature || '—'}
                </TableCell>
                <TableCell className="in-num">{group.sessions}</TableCell>
                <TableCell className="in-num">{group.occurrences}</TableCell>
              </TableRow>
            ))}
          </ReadingTable>
        )}
      </AreaSection>
    </>
  )
}
