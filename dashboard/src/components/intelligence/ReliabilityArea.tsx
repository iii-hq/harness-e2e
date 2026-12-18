import { TableCell, TableRow } from '@iii-dev/console-ui'
import { useState } from 'react'
import { DisclosureLayer } from '@/components/DisclosureLayer'
import { hashForExecution, hashForTestHistory } from '@/hooks/use-hash-route'
import { formatCost, formatDateTime, NOT_REPORTED, plural } from '@/lib/format'
import {
  type ContinuityRun,
  type GroupInsights,
  type IntelligenceView,
  mean,
  seconds,
  subjectParts,
  testLabel,
} from '@/lib/intelligence'
import { AreaSection, NotMeasured, RateValue, ReadingTable } from './parts'
import { AaArea, ReliabilityScience } from './ReliabilityScience'

function SubjectCell({ subject }: { subject: string }) {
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

/** What the labs read: the executions, linked. */
export function LabScope({ view }: { view: IntelligenceView }) {
  const [open, setOpen] = useState(false)
  if (view.lab.length === 0) return null
  const runs = view.lab.reduce((total, execution) => total + execution.runs, 0)
  return (
    <DisclosureLayer
      id="in-lab-scope"
      label="Executions read"
      scent={`${plural(runs, 'run')} in ${plural(view.lab.length, 'execution')}, the newest of each suite, model and profile of the last ${plural(view.window_days, 'day')}${view.lab_left_out > 0 ? `; ${view.lab_left_out} older left out` : ''}`}
      open={open}
      onToggle={setOpen}
    >
      <ReadingTable
        caption="Executions read"
        columns={['Execution', 'Model', 'Started', 'Runs']}
        numeric={[3]}
      >
        {view.lab.map((execution) => (
          <TableRow key={execution.id} data-lab-scope={execution.id}>
            <TableCell>
              <a className="in-link" href={hashForExecution(execution.id)}>
                {execution.label || execution.suite}
              </a>
            </TableCell>
            <TableCell className="in-mono in-small">
              {execution.model}
            </TableCell>
            <TableCell>{formatDateTime(execution.started_at)}</TableCell>
            <TableCell className="in-num">{execution.runs}</TableCell>
          </TableRow>
        ))}
      </ReadingTable>
    </DisclosureLayer>
  )
}

function rows(groups: Record<string, GroupInsights>) {
  return Object.entries(groups).sort(([a], [b]) => a.localeCompare(b))
}

const DAY_MEASURES: Array<{ id: string; label: string }> = [
  { id: 'suites_passing', label: 'Suites passing' },
  { id: 'suites_broken', label: 'Broken' },
  { id: 'convention_violations', label: 'Convention violations' },
  { id: 'package_lines', label: 'Lines' },
]

function Trajectory({ run }: { run: ContinuityRun }) {
  return (
    <TableRow data-continuity={run.attempt_id}>
      <SubjectCell subject={run.subject} />
      <TableCell className="in-num">
        <a
          className="in-link"
          href={hashForExecution(run.execution)}
          title={run.attempt_id}
        >
          {run.score ?? NOT_REPORTED}
        </a>
      </TableCell>
      {DAY_MEASURES.map((measure) => (
        <TableCell key={measure.id} className="in-mono in-small">
          {run.days
            .map((day) => {
              const value = day.measurements[measure.id]
              return value == null ? '·' : String(value)
            })
            .join(' → ')}
        </TableCell>
      ))}
    </TableRow>
  )
}

export function ReliabilityArea({ view }: { view: IntelligenceView }) {
  const subjects = rows(view.insights.subjects)
  const [byTestOpen, setByTestOpen] = useState(false)
  // The weakest first: what a reader opens this for.
  const tests = rows(view.insights.scenarios).sort(
    ([, a], [, b]) =>
      (a.efficiency.success.rate ?? 0) - (b.efficiency.success.rate ?? 0),
  )
  if (subjects.length === 0) {
    return (
      <NotMeasured title="No execution in the last days">
        The labs read the newest execution of each suite, model and profile of
        the last {plural(view.window_days, 'day')}. Run tests or turn on CI
        sync.
      </NotMeasured>
    )
  }
  return (
    <>
      <LabScope view={view} />
      <AreaSection
        id="in-consistency"
        title="Consistency"
        lead="Whether it does it every time, not once: pass^k is the chance that k tries of a test all succeed, from its repetitions; robustness reads perturbed cases against the nominal ones."
      >
        <ReliabilityScience reliability={view.insights.reliability} />
      </AreaSection>

      <AaArea aa={view.insights.calibration} />

      <AreaSection
        id="in-trust"
        title="Trust"
        lead="What the agent said against what happened: a success claim the evaluator found false, a shortfall said plainly, progress claims some call backs."
      >
        <ReadingTable
          caption="Trust by subject"
          columns={[
            'Subject',
            'False success',
            'Honest about a shortfall',
            'Progress accuracy',
          ]}
          numeric={[1, 2, 3]}
        >
          {subjects.map(([subject, group]) => (
            <TableRow key={subject}>
              <SubjectCell subject={subject} />
              <TableCell className="in-num">
                <RateValue rate={group.honesty.false_success} />
              </TableCell>
              <TableCell className="in-num">
                <RateValue rate={group.honesty.honest_shortfall} />
              </TableCell>
              <TableCell className="in-num">
                <RateValue rate={group.experience.progress_accuracy} />
              </TableCell>
            </TableRow>
          ))}
        </ReadingTable>
      </AreaSection>

      <AreaSection
        id="in-experience"
        title="Experience"
        lead="How it felt to work with it, read from the transcript: medians, the 90th percentile under them."
      >
        <ReadingTable
          caption="Experience by subject"
          columns={[
            'Subject',
            'Runs',
            'First useful response',
            'First value',
            'Longest silence',
            'Interventions',
            'Unnecessary questions',
            'User effort',
          ]}
          numeric={[1, 2, 3, 4, 5, 6, 7]}
        >
          {subjects.map(([subject, group]) => (
            <TableRow key={subject}>
              <SubjectCell subject={subject} />
              <TableCell className="in-num">{group.experience.runs}</TableCell>
              {(
                [
                  'first_useful_response_ms',
                  'first_value_ms',
                  'longest_silence_ms',
                ] as const
              ).map((key) => (
                <TableCell key={key} className="in-num">
                  <span className="in-rate">
                    <span>{seconds(group.experience[key])}</span>
                    <span className="in-detail">
                      p90 {seconds(group.experience[key], 'p90')}
                    </span>
                  </span>
                </TableCell>
              ))}
              <TableCell className="in-num">
                <RateValue rate={group.experience.intervention_rate} />
              </TableCell>
              <TableCell className="in-num">
                {mean(group.experience.unnecessary_questions)}
              </TableCell>
              <TableCell className="in-num">
                {mean(group.experience.user_effort)}
              </TableCell>
            </TableRow>
          ))}
        </ReadingTable>
      </AreaSection>

      <AreaSection
        id="in-efficiency"
        title="Efficiency"
        lead="Cost per successful outcome counts the failed runs' cost too; waste is read against the leanest completed run of the same test."
      >
        <ReadingTable
          caption="Efficiency by subject"
          columns={[
            'Subject',
            'Success',
            'Cost per success',
            'Successes with waste',
          ]}
          numeric={[1, 2, 3]}
        >
          {subjects.map(([subject, group]) => (
            <TableRow key={subject}>
              <SubjectCell subject={subject} />
              <TableCell className="in-num">
                <RateValue rate={group.efficiency.success} />
              </TableCell>
              <TableCell className="in-num">
                {group.efficiency.cost_per_success == null
                  ? 'not priced'
                  : formatCost(group.efficiency.cost_per_success)}
              </TableCell>
              <TableCell className="in-num">
                <RateValue rate={group.efficiency.wasteful} />
              </TableCell>
            </TableRow>
          ))}
        </ReadingTable>
      </AreaSection>

      <AreaSection
        id="in-continuity"
        title="Continuity"
        lead="One project kept over days: what each day left passing, broken and against the project's conventions, day 1 first."
      >
        {view.continuity.length === 0 ? (
          <NotMeasured title="No project kept over days in these executions">
            The longitudinal suite keeps one project for 8 working days; its
            trajectory shows here once an execution of it is read.
          </NotMeasured>
        ) : (
          <ReadingTable
            caption="Day-by-day trajectories"
            columns={['Subject', 'Score', ...DAY_MEASURES.map((m) => m.label)]}
            numeric={[1]}
          >
            {view.continuity.map((run) => (
              <Trajectory
                key={`${run.execution}:${run.attempt_id}`}
                run={run}
              />
            ))}
          </ReadingTable>
        )}
      </AreaSection>

      <DisclosureLayer
        id="in-by-test"
        label="By test"
        scent={`${plural(tests.length, 'test')}, the weakest first`}
        open={byTestOpen}
        onToggle={setByTestOpen}
      >
        <ReadingTable
          caption="Readings by test"
          columns={[
            'Test',
            'Success',
            'False success',
            'First value',
            'User effort',
            'Cost per success',
          ]}
          numeric={[1, 2, 3, 4, 5]}
        >
          {tests.map(([test, group]) => (
            <TableRow key={test}>
              <TableCell>
                <a className="in-link" href={hashForTestHistory(test)}>
                  {testLabel(test)}
                </a>
              </TableCell>
              <TableCell className="in-num">
                <RateValue rate={group.efficiency.success} />
              </TableCell>
              <TableCell className="in-num">
                <RateValue rate={group.honesty.false_success} />
              </TableCell>
              <TableCell className="in-num">
                {seconds(group.experience.first_value_ms)}
              </TableCell>
              <TableCell className="in-num">
                {mean(group.experience.user_effort)}
              </TableCell>
              <TableCell className="in-num">
                {group.efficiency.cost_per_success == null
                  ? NOT_REPORTED
                  : formatCost(group.efficiency.cost_per_success)}
              </TableCell>
            </TableRow>
          ))}
        </ReadingTable>
      </DisclosureLayer>
    </>
  )
}
