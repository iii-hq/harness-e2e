import {
  Table,
  TableBody,
  TableCaption,
  TableFrame,
  TableHead,
  TableHeader,
  TableRow,
  TableViewport,
} from '@iii-dev/console-ui'
import { CircleDashed } from 'lucide-react'
import type { ReactNode } from 'react'
import { EmptyState, StatusLabel } from '@/design-system'
import {
  percent,
  type Rate,
  RECOMMENDATION_WORDS,
  type Recommendation,
  rateDetail,
} from '@/lib/intelligence'
import type { ResultState } from '@/lib/result-status'

/** A section of an area: an h2, a line on what it reads, its body. */
export function AreaSection({
  id,
  title,
  lead,
  children,
}: {
  id: string
  title: string
  lead?: ReactNode
  children: ReactNode
}) {
  return (
    <section className="in-section" aria-labelledby={id}>
      <h2 id={id} className="in-h2">
        {title}
      </h2>
      {lead ? <p className="in-lead">{lead}</p> : null}
      {children}
    </section>
  )
}

/** The host table, compact, with its columns named once. */
export function ReadingTable({
  caption,
  columns,
  numeric = [],
  children,
}: {
  caption: string
  columns: string[]
  /** Indexes of the columns that hold numbers: right-aligned. */
  numeric?: number[]
  children: ReactNode
}) {
  return (
    <TableViewport className="in-table-viewport">
      <TableFrame>
        <Table density="compact" className="in-table">
          <TableCaption className="ds-visually-hidden">{caption}</TableCaption>
          <TableHeader>
            <TableRow>
              {columns.map((column, index) => (
                <TableHead
                  key={column}
                  scope="col"
                  data-numeric={numeric.includes(index) || undefined}
                >
                  {column}
                </TableHead>
              ))}
            </TableRow>
          </TableHeader>
          <TableBody>{children}</TableBody>
        </Table>
      </TableFrame>
    </TableViewport>
  )
}

/** A rate and what it rests on, `3.1%` over `3/96 · 95% CI 1.1–8.8%`. */
export function RateValue({ rate }: { rate: Rate | null | undefined }) {
  if (!rate || rate.n === 0) return <span className="in-faint">—</span>
  return (
    <span className="in-rate">
      <span className="in-num">{percent(rate.rate)}</span>
      <span className="in-detail">{rateDetail(rate)}</span>
    </span>
  )
}

const RECOMMENDATION_STATES: Record<Recommendation, ResultState> = {
  ship: 'passed',
  hold: 'failed',
  cannot_tell: 'inconclusive',
}

export function RecommendationLabel({
  recommendation,
}: {
  recommendation: Recommendation
}) {
  return (
    <StatusLabel
      state={RECOMMENDATION_STATES[recommendation]}
      label={RECOMMENDATION_WORDS[recommendation]}
      data-recommendation={recommendation}
    />
  )
}

/** A reading another part of the work has not published yet: said plainly,
 *  never a zero. */
export function NotMeasured({
  title,
  children,
}: {
  title: string
  children: ReactNode
}) {
  return (
    <EmptyState
      data-not-measured
      headingLevel={3}
      icon={<CircleDashed size={20} />}
      title={title}
      description={children}
    />
  )
}
