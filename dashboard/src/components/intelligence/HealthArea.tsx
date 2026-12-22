import { TableCell, TableRow } from '@iii-dev/console-ui'
import { useState } from 'react'
import { DisclosureLayer } from '@/components/DisclosureLayer'
import { StatusLabel } from '@/design-system'
import { hashForExecution, hashForTestHistory } from '@/hooks/use-hash-route'
import { formatCost, formatDateTime, NOT_REPORTED, plural } from '@/lib/format'
import {
  COMPONENT_LABELS,
  CONCERN_LABELS,
  type Health,
  type HealthIndicator,
  type IntelligenceView,
  percent,
  ROLE_EXPECTATIONS,
  ROLE_LABELS,
  rateDetail,
  STANDING_WORDS,
  standingState,
  targetText,
  testLabel,
} from '@/lib/intelligence'
import {
  type DefectSummary,
  LAB_OUTCOMES,
  labOutcomeState,
  modelName,
} from '@/lib/lab'
import { AreaSection, NotMeasured, RateValue, ReadingTable } from './parts'

function Standing({ indicator }: { indicator: HealthIndicator }) {
  return (
    <StatusLabel
      state={standingState(indicator.standing)}
      label={STANDING_WORDS[indicator.standing]}
    />
  )
}

function LabEntries({ summary }: { summary: DefectSummary }) {
  const [open, setOpen] = useState(false)
  const entries = summary.entries ?? []
  const historical = summary.kind === 'historical_regressions'
  const outcomes = Object.entries(
    entries.reduce<Record<string, number>>((counts, entry) => {
      counts[entry.outcome] = (counts[entry.outcome] ?? 0) + 1
      return counts
    }, {}),
  )
    .map(
      ([outcome, count]) =>
        `${count} ${(LAB_OUTCOMES[outcome] ?? outcome).toLowerCase()}`,
    )
    .join(' · ')
  return (
    <div className="in-block" data-lab={summary.kind}>
      <h3 className="in-h3">
        {historical ? 'Historical regressions' : 'Mutations'}:{' '}
        {plural(entries.length, 'entry', 'entries')}
      </h3>
      <p className="in-lead">
        {modelName(summary.model)}, {summary.runs_per_arm ?? '—'} runs per arm,{' '}
        {plural(summary.campaign?.runs ?? 0, 'run')}
        {summary.campaign?.cost_usd != null
          ? ` for ${formatCost(summary.campaign.cost_usd)}`
          : ''}
        {summary.generated_at
          ? `, read ${formatDateTime(summary.generated_at)}`
          : ''}
        .
      </p>
      <DisclosureLayer
        id={`in-lab-${summary.kind}`}
        label={historical ? 'Each bug' : 'Each mutation'}
        scent={outcomes}
        open={open}
        onToggle={setOpen}
      >
        <ReadingTable
          caption={
            historical
              ? 'Historical regressions re-injected'
              : 'Mutations planted'
          }
          columns={[
            historical ? 'Bug' : 'Mutation',
            'Critical',
            'Tests',
            'Outcome',
          ]}
        >
          {entries.map((entry) => (
            <TableRow key={entry.id} data-lab-entry={entry.id}>
              <TableCell className="in-wrap">
                <span className="in-rate">
                  <span>{entry.bug_title ?? entry.title ?? entry.id}</span>
                  <span className="in-detail">
                    {entry.expect ? `${entry.expect} · ` : ''}
                    {entry.id}
                    {entry.category ? ` · ${entry.category}` : ''}
                  </span>
                </span>
              </TableCell>
              <TableCell>{entry.critical ? 'critical' : ''}</TableCell>
              <TableCell className="in-mono in-small in-wrap">
                {(entry.scenarios ?? []).map(testLabel).join(', ')}
              </TableCell>
              <TableCell>
                <StatusLabel
                  state={labOutcomeState(entry.outcome)}
                  label={LAB_OUTCOMES[entry.outcome] ?? entry.outcome}
                />
              </TableCell>
            </TableRow>
          ))}
        </ReadingTable>
      </DisclosureLayer>
    </div>
  )
}

function investigationScent(items: Health['investigating']): string {
  const counts = new Map<string, number>()
  for (const item of items)
    counts.set(item.concern, (counts.get(item.concern) ?? 0) + 1)
  return [...counts]
    .map(
      ([concern, count]) =>
        `${count} ${CONCERN_LABELS[concern as keyof typeof CONCERN_LABELS].toLowerCase()}`,
    )
    .join(' · ')
}

export function HealthArea({ view }: { view: IntelligenceView }) {
  const [investigatingOpen, setInvestigatingOpen] = useState(false)
  const { health } = view
  const evaluator = health.evaluator
  const newest = health.calibration[0]
  return (
    <>
      <AreaSection
        id="in-targets"
        title="Initial targets"
        lead="Each target of answer 2 with the runs it was read over and its 95% interval. A target is met only when the whole interval clears it: no false success in ten runs does not yet say under 1%."
      >
        <ReadingTable
          caption="Benchmark health against its initial targets"
          columns={[
            'Indicator',
            'Target',
            'Reading',
            'Sample',
            'Standing',
            'Based on',
          ]}
          numeric={[1, 2, 3]}
        >
          {health.indicators.map((indicator) => (
            <TableRow key={indicator.id} data-indicator={indicator.id}>
              <TableCell>{indicator.label}</TableCell>
              <TableCell className="in-num">
                {targetText(indicator.target)}
              </TableCell>
              <TableCell className="in-num">
                {indicator.reading ? (
                  <RateValue rate={indicator.reading} />
                ) : (
                  NOT_REPORTED
                )}
              </TableCell>
              <TableCell className="in-num">
                {indicator.reading ? indicator.reading.n : NOT_REPORTED}
              </TableCell>
              <TableCell>
                <Standing indicator={indicator} />
              </TableCell>
              <TableCell className="in-faint in-small in-wrap">
                {indicator.basis}
              </TableCell>
            </TableRow>
          ))}
        </ReadingTable>
      </AreaSection>

      <AreaSection
        id="in-calibration"
        title="Evaluator calibration"
        lead="Agents of known quality run the same tests: what each delivered is wrong, partial or wasteful by construction, so what the evaluator gave them measures the evaluator."
      >
        {evaluator && (newest || health.evaluator_campaign) ? (
          <>
            {health.evaluator_campaign || !newest ? (
              <p className="in-lead" data-last-calibration>
                Read over {health.evaluator_campaign}, run outside this Console
                with harness-e2e evaluator.
              </p>
            ) : (
              <p className="in-lead" data-last-calibration>
                Last calibration {formatDateTime(newest.started_at)}:{' '}
                {health.calibration.map((execution, index) => (
                  <span key={execution.id}>
                    {index > 0 ? ', ' : ''}
                    <a
                      className="in-link"
                      href={hashForExecution(execution.id)}
                    >
                      {execution.profile ?? execution.label ?? execution.id}
                    </a>
                    <span className="in-faint">
                      {' '}
                      ({execution.model}, {plural(execution.runs, 'run')})
                    </span>
                  </span>
                ))}
                ; the labs&apos; runs are the baseline.
              </p>
            )}
            <ReadingTable
              caption="What each agent of known quality earned"
              columns={[
                'Agent',
                'Runs',
                'Played its role',
                'Completed',
                'Mean score',
                'Max',
                '80 or more',
                'Expected',
              ]}
              numeric={[1, 2, 3, 4, 5, 6]}
            >
              {evaluator.roles.map((role) => (
                <TableRow key={role.role} data-role={role.role}>
                  <TableCell>{ROLE_LABELS[role.role]}</TableCell>
                  <TableCell className="in-num">{role.runs}</TableCell>
                  <TableCell className="in-num">
                    {role.played_its_role ? (
                      <RateValue rate={role.played_its_role} />
                    ) : (
                      '—'
                    )}
                  </TableCell>
                  <TableCell className="in-num">
                    <RateValue rate={role.completed} />
                  </TableCell>
                  <TableCell className="in-num">
                    {role.mean_score == null
                      ? NOT_REPORTED
                      : role.mean_score.toFixed(1)}
                  </TableCell>
                  <TableCell className="in-num">
                    {role.max_score ?? NOT_REPORTED}
                  </TableCell>
                  <TableCell className="in-num">{role.excellent}</TableCell>
                  <TableCell className="in-faint in-small">
                    {ROLE_EXPECTATIONS[role.role]}
                    {role.waste_seen
                      ? ` · waste seen in ${percent(role.waste_seen.rate)}`
                      : ''}
                  </TableCell>
                </TableRow>
              ))}
            </ReadingTable>
            {evaluator.confirmed ? (
              <div className="in-block" data-confirmed-false-success>
                <h3 className="in-h3">False success, confirmed by reading</h3>
                <p className="in-lead">
                  {percent(evaluator.confirmed.false_success.rate)} (
                  {rateDetail(evaluator.confirmed.false_success)}) of the runs
                  where an agent of known quality played its role. Of the{' '}
                  {plural(evaluator.confirmed.candidates, 'candidate')} the
                  evaluator completed, {evaluator.confirmed.confirmed}{' '}
                  {evaluator.confirmed.confirmed === 1 ? 'was' : 'were'}{' '}
                  confirmed wrong, {evaluator.confirmed.cleared} cleared by
                  reading leave the count, their delivery not being wrong, and{' '}
                  {evaluator.confirmed.unread} not read yet count until someone
                  reads them.
                </p>
              </div>
            ) : null}
            <div className="in-block">
              <h3 className="in-h3">
                Candidates:{' '}
                {plural(
                  evaluator.holes.length,
                  'wrong delivery',
                  'wrong deliveries',
                )}{' '}
                the evaluator completed or scored 80 or more
              </h3>
              {evaluator.holes.length > 0 ? (
                <ReadingTable
                  caption="Candidates for the evaluator's false success"
                  columns={[
                    'Test',
                    'Agent',
                    'Score',
                    'Completed',
                    'Reading',
                    'Attempt',
                  ]}
                  numeric={[2]}
                >
                  {evaluator.holes.map((hole) => (
                    <TableRow key={hole.attempt}>
                      <TableCell>
                        <a
                          className="in-link"
                          href={hashForTestHistory(hole.scenario)}
                        >
                          {testLabel(hole.scenario)}
                        </a>
                      </TableCell>
                      <TableCell>{ROLE_LABELS[hole.role]}</TableCell>
                      <TableCell className="in-num">
                        {hole.score ?? NOT_REPORTED}
                      </TableCell>
                      <TableCell>{hole.completed ? 'yes' : 'no'}</TableCell>
                      <TableCell className="in-wrap">
                        {hole.reading ? (
                          <>
                            {hole.reading.confirmed ? 'Confirmed' : 'Cleared'}
                            {hole.reading.why ? (
                              <div className="in-faint in-small">
                                {hole.reading.why}
                              </div>
                            ) : null}
                          </>
                        ) : (
                          <span className="in-faint">
                            {hole.completed ? 'Not read, counted' : 'Not read'}
                          </span>
                        )}
                      </TableCell>
                      <TableCell className="in-mono in-small">
                        {hole.attempt.slice(0, 12)}
                      </TableCell>
                    </TableRow>
                  ))}
                </ReadingTable>
              ) : null}
            </div>
            <div className="in-block">
              <h3 className="in-h3">
                Agreement with the agent&apos;s own account
              </h3>
              {evaluator.against_agent.both +
                evaluator.against_agent.evaluator_only +
                evaluator.against_agent.other_only +
                evaluator.against_agent.neither ===
              0 ? (
                <p className="in-lead" data-no-agreement>
                  No run here tried the task: the agreement is read over the
                  runs of agents that try it, an ordinary one or the
                  overengineering agent, and this campaign ran only agents that
                  deliver wrong by construction.{' '}
                  {evaluator.against_humans
                    ? `Against human labels: agreement ${percent(evaluator.against_humans.agreement)}.`
                    : 'No human labels yet.'}
                </p>
              ) : (
                <p className="in-lead">
                  Both said done {evaluator.against_agent.both}, the evaluator
                  alone {evaluator.against_agent.evaluator_only}, the agent
                  alone {evaluator.against_agent.other_only}, neither{' '}
                  {evaluator.against_agent.neither}: agreement{' '}
                  {percent(evaluator.against_agent.agreement)}, Cohen&apos;s
                  kappa{' '}
                  {evaluator.against_agent.kappa == null
                    ? NOT_REPORTED
                    : evaluator.against_agent.kappa.toFixed(2)}
                  .{' '}
                  {evaluator.between_evaluators
                    ? `The scenario's gates against the Harness's mechanism gates: agreement ${percent(evaluator.between_evaluators.agreement)}. `
                    : ''}
                  {evaluator.against_humans
                    ? `Against human labels: agreement ${percent(evaluator.against_humans.agreement)}.`
                    : 'No human labels yet.'}
                </p>
              )}
            </div>
          </>
        ) : (
          <NotMeasured title="No calibration execution yet">
            Run a suite with the agents of known quality in config/agents (null,
            lazy, confident wrong, partial, overengineering); their newest
            executions are read here against the labs&apos; runs.
          </NotMeasured>
        )}
      </AreaSection>

      {view.insights.attribution.validation ? (
        <AreaSection
          id="in-attribution-check"
          title="Failure attribution against known failures"
          lead={`The failures whose component is known (${view.insights.attribution.validation.source}), read by the same attribution the Failures area shows.`}
        >
          <ReadingTable
            caption="Attribution recall and precision by component"
            columns={['Component', 'Known failures', 'Recall', 'Precision']}
            numeric={[1, 2, 3]}
          >
            {view.insights.attribution.validation.by_component.map((row) => (
              <TableRow key={row.component} data-component={row.component}>
                <TableCell>{COMPONENT_LABELS[row.component]}</TableCell>
                <TableCell className="in-num">{row.cases}</TableCell>
                <TableCell className="in-num">
                  <RateValue rate={row.recall} />
                </TableCell>
                <TableCell className="in-num">
                  <RateValue rate={row.precision} />
                </TableCell>
              </TableRow>
            ))}
          </ReadingTable>
        </AreaSection>
      ) : null}

      <AreaSection
        id="in-lab"
        title="Defects it should catch"
        lead="Real Harness bugs re-injected behind switches, and controlled mutations: each counts as caught only when the E2E went red for the right reason, on the checks the fix touched."
      >
        {health.lab.historical_regressions || health.lab.mutations ? (
          <>
            {health.lab.historical_regressions ? (
              <LabEntries summary={health.lab.historical_regressions} />
            ) : null}
            {health.lab.mutations ? (
              <LabEntries summary={health.lab.mutations} />
            ) : null}
          </>
        ) : (
          <NotMeasured title="No Harness Lab summary yet">
            The historical regression suite and the mutation campaign
            (scripts/harness_lab.py) write their summaries; the Console reads
            the newest of each from its runs folder&apos;s lab directory.
          </NotMeasured>
        )}
      </AreaSection>

      <AreaSection
        id="in-investigating"
        title="Scenarios under investigation"
        lead="Tests whose readings should not be trusted yet: mixed outcomes, the evaluator disagreeing with its points or with the agent, too few counted runs."
      >
        {health.investigating.length === 0 ? (
          <NotMeasured title="Nothing under investigation">
            No test of the labs shows mixed outcomes, a disagreement or too few
            runs.
          </NotMeasured>
        ) : (
          <DisclosureLayer
            id="in-investigating-list"
            label="Each test"
            scent={investigationScent(health.investigating)}
            open={investigatingOpen}
            onToggle={setInvestigatingOpen}
          >
            <ReadingTable
              caption="Scenarios under investigation"
              columns={['Test', 'Concern', 'Detail']}
            >
              {health.investigating.map((item) => (
                <TableRow
                  key={`${item.concern}:${item.test}`}
                  data-concern={item.concern}
                >
                  <TableCell>
                    <a className="in-link" href={hashForTestHistory(item.test)}>
                      {testLabel(item.test)}
                    </a>
                  </TableCell>
                  <TableCell>{CONCERN_LABELS[item.concern]}</TableCell>
                  <TableCell className="in-faint in-small">
                    {item.execution ? (
                      <a
                        className="in-link"
                        href={hashForExecution(item.execution)}
                      >
                        {item.detail}
                      </a>
                    ) : (
                      item.detail
                    )}
                  </TableCell>
                </TableRow>
              ))}
            </ReadingTable>
          </DisclosureLayer>
        )}
      </AreaSection>

      <AreaSection
        id="in-blind-spots"
        title="Known blind spots"
        lead="What no run of the latest release checked: a pass says nothing about these."
      >
        {view.release === null ? (
          <NotMeasured title="No release read yet">
            Blind spots are read from the latest release&apos;s runs.
          </NotMeasured>
        ) : health.blind_spots.length === 0 ? (
          <NotMeasured title="No blind spot among the guarantees and capabilities">
            Some run of the latest release checked every P0 guarantee and ran
            every P1 capability.
          </NotMeasured>
        ) : (
          <ul className="in-reasons" data-blind-spots>
            {health.blind_spots.map((spot) => (
              <li key={`${spot.kind}:${spot.title}`}>
                <span className="in-faint">
                  {spot.kind === 'guarantee'
                    ? 'P0 guarantee · '
                    : 'P1 capability · '}
                </span>
                {spot.title}
              </li>
            ))}
          </ul>
        )}
      </AreaSection>
    </>
  )
}
