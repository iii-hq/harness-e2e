import { TableCell, TableRow } from '@iii-dev/console-ui'
import type { ReactNode } from 'react'
import { formatCost, formatDateTime, NOT_REPORTED, plural } from '@/lib/format'
import type { IntelligenceView } from '@/lib/intelligence'
import {
  type AblationSummary,
  type Campaign,
  effectClears,
  effectText,
  type ForkingSummary,
  type LiftSummary,
  modelName,
} from '@/lib/lab'
import { AreaSection, NotMeasured, RateValue, ReadingTable } from './parts'

function Faint({ children }: { children: ReactNode }) {
  return <span className="in-faint">{children}</span>
}

function campaignText(campaign: Campaign | undefined, at?: string): string {
  const parts = []
  if (campaign?.runs) parts.push(plural(campaign.runs, 'run'))
  if (campaign?.cost_usd != null) parts.push(formatCost(campaign.cost_usd))
  if (at) parts.push(`read ${formatDateTime(at)}`)
  return parts.join(' · ')
}

/** An effect whose interval leaves zero is set apart: the reader acts on it. */
function EffectValue({
  effect,
  unit,
}: {
  effect: Parameters<typeof effectText>[0]
  unit: Parameters<typeof effectText>[1]
}) {
  return (
    <span className={effectClears(effect) ? 'in-strong' : undefined}>
      {effectText(effect, unit)}
    </span>
  )
}

function Ablation({ ablation }: { ablation: AblationSummary }) {
  const titles = Object.fromEntries(
    (ablation.components ?? []).map((component) => [
      component.id,
      component.title,
    ]),
  )
  const pending = ablation.configs.filter((config) => !config.summary).length
  return (
    <>
      <p className="in-lead">
        {modelName(ablation.model)},{' '}
        {plural(ablation.scenarios?.length ?? 0, 'test')} ×{' '}
        {ablation.runs_per_scenario ?? '—'} runs per configuration;{' '}
        {campaignText(ablation.campaign, ablation.generated_at)}
        {pending > 0 ? `; ${pending} configurations still to run` : ''}.
      </p>
      <ReadingTable
        caption="Each component off against everything on"
        columns={[
          'Configuration',
          'Completed',
          'Score',
          'Cost per run',
          'Completion change',
          'Cost change',
          'Verdict',
        ]}
        numeric={[1, 2, 3, 4, 5]}
      >
        {ablation.configs.map((config) => (
          <TableRow key={config.id} data-ablation={config.id}>
            <TableCell className="in-wrap">
              <span className="in-rate">
                <span>
                  {config.off.length === 0
                    ? 'Everything on'
                    : `${config.off.join(' + ')} off`}
                </span>
                <span className="in-faint in-small">
                  {config.off.length === 0
                    ? 'the reference'
                    : config.off.map((id) => titles[id] ?? id).join('; ')}
                </span>
              </span>
            </TableCell>
            {config.summary ? (
              <>
                <TableCell className="in-num">
                  <RateValue rate={config.summary.completion} />
                </TableCell>
                <TableCell className="in-num">
                  {config.summary.score?.toFixed(1) ?? NOT_REPORTED}
                </TableCell>
                <TableCell className="in-num">
                  {config.summary.cost_usd == null ? (
                    <Faint>not priced</Faint>
                  ) : (
                    formatCost(config.summary.cost_usd)
                  )}
                </TableCell>
                <TableCell className="in-num">
                  {config.effect ? (
                    <EffectValue
                      effect={config.effect.completion_pp}
                      unit="pp"
                    />
                  ) : (
                    <Faint>reference</Faint>
                  )}
                </TableCell>
                <TableCell className="in-num">
                  {config.effect ? (
                    <EffectValue
                      effect={config.effect.cost_relative}
                      unit="relative"
                    />
                  ) : (
                    <Faint>{NOT_REPORTED}</Faint>
                  )}
                </TableCell>
                <TableCell className="in-small">
                  {config.verdict?.verdict ?? <Faint>{NOT_REPORTED}</Faint>}
                </TableCell>
              </>
            ) : (
              <TableCell colSpan={6} className="in-faint">
                not run yet
              </TableCell>
            )}
          </TableRow>
        ))}
      </ReadingTable>
      {(ablation.interactions ?? []).length > 0 ? (
        <ReadingTable
          caption="Components that interact"
          columns={['Pair', 'Interaction']}
          numeric={[1]}
        >
          {(ablation.interactions ?? []).map((pair) => (
            <TableRow key={pair.components.join('+')}>
              <TableCell>{pair.components.join(' × ')}</TableCell>
              <TableCell className="in-num">
                {pair.interaction_pp ? (
                  <EffectValue effect={pair.interaction_pp} unit="pp" />
                ) : (
                  <span className="in-faint">
                    {pair.outcome === 'not_run' ? 'not run yet' : NOT_REPORTED}
                  </span>
                )}
              </TableCell>
            </TableRow>
          ))}
        </ReadingTable>
      ) : null}
    </>
  )
}

function Lift({ lift }: { lift: LiftSummary }) {
  const ran = lift.cells.filter((cell) => cell.summary)
  const frontier = new Set(lift.pareto?.frontier ?? [])
  const unpriced = new Set(lift.pareto?.unpriced ?? [])
  return (
    <>
      <p className="in-lead">
        {plural(lift.models?.length ?? 0, 'model')} ×{' '}
        {plural(
          new Set(lift.cells.map((cell) => cell.version)).size,
          'version',
        )}{' '}
        × profile × budget, {plural(lift.scenarios?.length ?? 0, 'test')} ×{' '}
        {lift.runs_per_scenario ?? '—'} runs per cell;{' '}
        {campaignText(lift.campaign, lift.generated_at)}
        {ran.length < lift.cells.length
          ? `; ${lift.cells.length - ran.length} of ${lift.cells.length} cells still to run`
          : ''}
        . Lift is a cell against the minimal loop of the same model and budget:
        the same tools, stack and limits with every Harness mechanism off.
      </p>
      {ran.length === 0 ? (
        <NotMeasured title="No cell ran yet">
          The matrix fills as the campaign runs.
        </NotMeasured>
      ) : (
        <ReadingTable
          caption="Harness Lift by model, version, profile and budget"
          columns={[
            'Model',
            'Harness',
            'Profile · budget',
            'Completed',
            'Cost per run',
            'Lift',
            'Frontier',
          ]}
          numeric={[3, 4, 5]}
        >
          {ran.map((cell) => (
            <TableRow key={cell.arm} data-lift={cell.arm}>
              <TableCell className="in-mono in-small">{cell.model}</TableCell>
              <TableCell>
                <span className="in-rate">
                  <span>{cell.version}</span>
                  <span className="in-detail">{cell.role}</span>
                </span>
              </TableCell>
              <TableCell>
                {cell.profile} · {cell.budget}
              </TableCell>
              <TableCell className="in-num">
                {cell.summary ? (
                  <RateValue rate={cell.summary.completion} />
                ) : null}
              </TableCell>
              <TableCell className="in-num">
                {cell.summary?.cost_usd == null ? (
                  <Faint>not priced</Faint>
                ) : (
                  formatCost(cell.summary.cost_usd)
                )}
              </TableCell>
              <TableCell className="in-num">
                {cell.lift ? (
                  <EffectValue effect={cell.lift.completion_pp} unit="pp" />
                ) : (
                  <span className="in-faint">reference</span>
                )}
              </TableCell>
              <TableCell className="in-small">
                {frontier.has(cell.arm) ? (
                  'on the frontier'
                ) : (
                  <Faint>
                    {unpriced.has(cell.arm) ? 'unpriced' : NOT_REPORTED}
                  </Faint>
                )}
              </TableCell>
            </TableRow>
          ))}
        </ReadingTable>
      )}
      {lift.pareto ? (
        <p className="in-lead in-faint">
          Frontier over {lift.pareto.keys.join(', ')}: a cell is on it when no
          other is at least as good on all three and better on one.
        </p>
      ) : null}
    </>
  )
}

function Forking({ forking }: { forking: ForkingSummary }) {
  return (
    <>
      <p className="in-lead">
        {modelName(forking.model)},{' '}
        {plural(forking.campaign?.trunks ?? 0, 'trunk')},{' '}
        {plural(forking.campaign?.continuations ?? 0, 'continuation')}
        {forking.campaign?.cost_usd != null
          ? ` for ${formatCost(forking.campaign.cost_usd)}`
          : ''}
        . {forking.task?.description ?? forking.task?.name} Each variant changes
        one thing at the same snapshot and is read against the original
        continuation.
      </p>
      <ReadingTable
        caption="Variants forked from the same snapshots"
        columns={[
          'Variant',
          'Fork point',
          'Succeeded',
          'Against the original',
          'Answer',
        ]}
        numeric={[2, 3]}
      >
        {forking.variants.map((variant) => (
          <TableRow key={variant.id} data-fork={variant.id}>
            <TableCell className="in-wrap">
              <span className="in-rate">
                <span>{variant.question}</span>
                <span className="in-faint in-small">
                  {variant.id} · {variant.model}
                </span>
              </span>
            </TableCell>
            <TableCell className="in-mono in-small">
              {variant.fork_point}
            </TableCell>
            <TableCell className="in-num">
              <RateValue rate={variant.success} />
            </TableCell>
            <TableCell className="in-num">
              {variant.vs_original_pp ? (
                <EffectValue effect={variant.vs_original_pp} unit="pp" />
              ) : (
                <span className="in-faint">reference</span>
              )}
            </TableCell>
            <TableCell className="in-small">
              {variant.answer ?? <Faint>{NOT_REPORTED}</Faint>}
            </TableCell>
          </TableRow>
        ))}
      </ReadingTable>
      {forking.shared_bank_pass?.note ? (
        <p className="in-lead in-faint">{forking.shared_bank_pass.note}</p>
      ) : null}
    </>
  )
}

export function ExperimentsArea({ view }: { view: IntelligenceView }) {
  const { ablation, harness_lift, execution_forking } = view.health.lab
  return (
    <>
      <AreaSection
        id="in-ablation"
        title="Ablation Lab"
        lead="The same tests and model with one Harness component off at a time, and the pairs that interact."
      >
        {ablation ? (
          <Ablation ablation={ablation} />
        ) : (
          <NotMeasured title="No ablation read yet">
            Each component&apos;s effect on success and cost lands here once an
            ablation campaign publishes its results.
          </NotMeasured>
        )}
      </AreaSection>
      <AreaSection
        id="in-lift"
        title="Harness Lift"
        lead="Model × Harness version × profile × budget against a fair minimal loop, and the Pareto frontier of quality, latency and cost."
      >
        {harness_lift ? (
          <Lift lift={harness_lift} />
        ) : (
          <NotMeasured title="No lift matrix read yet">
            The matrix and its frontier land here once the Harness Lift campaign
            publishes its results.
          </NotMeasured>
        )}
      </AreaSection>
      <AreaSection
        id="in-forking"
        title="Execution Forking"
        lead="A real conversation forked at a turn boundary, one variable changed, the continuations compared."
      >
        {execution_forking ? (
          <Forking forking={execution_forking} />
        ) : (
          <NotMeasured title="No fork read yet">
            Forks and their outcomes land here once forking publishes its
            results.
          </NotMeasured>
        )}
      </AreaSection>
    </>
  )
}
