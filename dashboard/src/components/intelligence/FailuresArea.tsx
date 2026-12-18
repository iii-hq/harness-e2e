import { TableCell, TableRow } from '@iii-dev/console-ui'
import { useState } from 'react'
import { DisclosureLayer } from '@/components/DisclosureLayer'
import { hashForExecution, hashForTestHistory } from '@/hooks/use-hash-route'
import { plural } from '@/lib/format'
import {
  COMPONENT_LABELS,
  COMPONENTS,
  causeLabel,
  firstDivergenceText,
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

/** The failures attributed one by one: most a reader opens is the latest. */
const MAX_ATTRIBUTED = 60

function AttributionSection({ view }: { view: IntelligenceView }) {
  const [open, setOpen] = useState(false)
  const attribution = view.insights.attribution
  if (attribution.failures === 0) return null
  const confidence = (component: string) => {
    const counts = { high: 0, medium: 0, low: 0 }
    for (const run of attribution.runs)
      if (run.component === component) counts[run.confidence] += 1
    return Object.entries(counts)
      .filter(([, count]) => count > 0)
      .map(([level, count]) => `${level} ${count}`)
      .join(' · ')
  }
  const runs = attribution.runs.slice(0, MAX_ATTRIBUTED)
  return (
    <AreaSection
      id="in-attribution"
      title="Which component"
      lead={`${plural(attribution.failures, 'run')} below 100, incomplete or not counted, each on the component that failed: the runner's cause first, then the first step where it left the runs of the same test that scored 100, then the history of the same configuration.`}
    >
      <ReadingTable
        caption="Failed runs by component"
        columns={['Component', 'Runs', 'Share', 'Confidence']}
        numeric={[1, 2]}
      >
        {COMPONENTS.filter(
          (component) => attribution.by_component[component],
        ).map((component) => {
          const runs = attribution.by_component[component] ?? 0
          return (
            <TableRow key={component} data-component={component}>
              <TableCell>{COMPONENT_LABELS[component]}</TableCell>
              <TableCell className="in-num">{runs}</TableCell>
              <TableCell className="in-num">
                {percent(runs / Math.max(attribution.failures, 1))}
              </TableCell>
              <TableCell className="in-small">
                {confidence(component)}
              </TableCell>
            </TableRow>
          )
        })}
      </ReadingTable>
      <DisclosureLayer
        id="in-attributed"
        label="Each failure"
        scent={`${plural(runs.length, 'run')}${attribution.runs.length > runs.length ? ` of ${attribution.runs.length}` : ''}: expected, observed and the first divergence`}
        open={open}
        onToggle={setOpen}
      >
        <ReadingTable
          caption="Failed runs, attributed"
          columns={['Test', 'Component', 'Why', 'Expected and observed']}
        >
          {runs.map((run) => {
            const execution = view.attempt_executions[run.attempt]
            const lost = run.evidence.filter((item) => item.passed === false)
            return (
              <TableRow key={run.attempt} data-attributed={run.attempt}>
                <TableCell>
                  <span className="in-rate">
                    {execution ? (
                      <a className="in-link" href={hashForExecution(execution)}>
                        {testLabel(run.scenario)}
                      </a>
                    ) : (
                      <span>{testLabel(run.scenario)}</span>
                    )}
                    <span className="in-detail">{run.subject}</span>
                  </span>
                </TableCell>
                <TableCell>
                  <span className="in-rate">
                    <span>{COMPONENT_LABELS[run.component]}</span>
                    <span className="in-detail">
                      {run.confidence} confidence
                    </span>
                  </span>
                </TableCell>
                <TableCell>
                  <span className="in-rate">
                    <span className="in-clamp" title={run.reason}>
                      {run.reason}
                    </span>
                    {run.first_divergence ? (
                      <span className="in-detail">
                        {firstDivergenceText(run.first_divergence)}
                      </span>
                    ) : null}
                  </span>
                </TableCell>
                <TableCell>
                  <span className="in-rate">
                    {run.expected ? (
                      <span className="in-clamp" title={run.expected}>
                        {run.expected}
                      </span>
                    ) : null}
                    {lost.length > 0 ? (
                      <span className="in-detail">
                        lost{' '}
                        {lost
                          .map((item) => item.label ?? item.criterion)
                          .join(', ')}
                      </span>
                    ) : null}
                    {run.observed ? (
                      <span className="in-detail in-clamp" title={run.observed}>
                        {run.observed}
                      </span>
                    ) : null}
                  </span>
                </TableCell>
              </TableRow>
            )
          })}
        </ReadingTable>
      </DisclosureLayer>
    </AreaSection>
  )
}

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
  const trajectory = view.insights.trajectory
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
                <TableCell className="in-small">
                  {Object.entries(count.causes)
                    .sort((a, b) => b[1] - a[1])
                    .map(([cause, runs]) => `${causeLabel(cause)} ${runs}`)
                    .join(' · ')}
                </TableCell>
              </TableRow>
            )
          })}
        </ReadingTable>
      </AreaSection>

      <AttributionSection view={view} />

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
                        className="in-link in-small"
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

      {trajectory && trajectory.runs > 0 ? (
        <AreaSection
          id="in-trajectory"
          title="What fed the delivery"
          lead={`Each run with a transcript as a causal graph (${plural(trajectory.runs, 'run')}): a call contributes when a path leads from it to the final answer or a write that stood. The rest is waste: the same call again after it worked, a read whose result led nowhere, a write overwritten before the end, a failed call, or a call made a turn later than it could have been.`}
        >
          <ReadingTable
            caption="Share of calls by what they fed, per subject"
            columns={[
              'Subject',
              'Runs',
              'Calls per run',
              'Contributed',
              'Repeated',
              'Dead ends',
              'Discarded',
              'Failed',
              'A turn late',
            ]}
            numeric={[1, 2, 3, 4, 5, 6, 7, 8]}
          >
            {Object.entries(trajectory.subjects).map(([subject, read]) => (
              <TableRow key={subject} data-trajectory={subject}>
                <TableCell className="in-mono in-small">{subject}</TableCell>
                <TableCell className="in-num">{read.runs}</TableCell>
                <TableCell className="in-num">
                  {read.calls_mean?.toFixed(1) ?? '—'}
                </TableCell>
                {(
                  [
                    'contributing',
                    'redundant',
                    'dead_ends',
                    'discarded',
                    'failed_calls',
                    'artificial_dependencies',
                  ] as const
                ).map((key) => (
                  <TableCell key={key} className="in-num">
                    {read[key] == null ? '—' : percent(read[key])}
                  </TableCell>
                ))}
              </TableRow>
            ))}
          </ReadingTable>
        </AreaSection>
      ) : null}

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
