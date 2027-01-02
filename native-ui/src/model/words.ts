/**
 * How numbers and names read on the screen. The VM has no Intl: every format
 * here is plain arithmetic, and times of day are left to the host
 * (Timestamp, ListRow.time).
 */

/** The minus sign, not a hyphen. */
const MINUS = '\u2212'

const signed = (value: number, text: string): string => (value > 0 ? `+${text}` : value < 0 ? `${MINUS}${text}` : text)

/** One decimal, without a trailing `.0`. */
export const one = (value: number): string => {
  const rounded = Math.round(value * 10) / 10
  return Number.isInteger(rounded) ? String(rounded) : rounded.toFixed(1)
}

/** A score out of 100: `96.7`. */
export const score = (value: number | null | undefined): string => (value == null ? '\u2013' : one(value))

/** A change of score: `+2.1 pts`, `−38 pts`, `same`. */
export const points = (delta: number | null | undefined): string => {
  if (delta == null) return '\u2013'
  if (Math.abs(delta) < 0.05) return 'same'
  return `${signed(delta, one(Math.abs(delta)))} pts`
}

/** A share 0..1 as a percent: `89%`. */
export const percent = (share: number | null | undefined): string =>
  share == null ? '\u2013' : `${Math.round(share * 100)}%`

/** A change in percentage points: `−11%`. */
export const percentDelta = (delta: number | null | undefined): string => {
  if (delta == null) return '\u2013'
  if (Math.abs(delta) < 0.05) return 'same'
  return `${signed(delta, one(Math.abs(delta)))}%`
}

/** A relative change, B / A − 1: `+12%`. */
export const relative = (ratio: number | null | undefined): string => {
  if (ratio == null) return '\u2013'
  const pct = ratio * 100
  if (Math.abs(pct) < 0.5) return 'same'
  return `${signed(pct, String(Math.round(Math.abs(pct))))}%`
}

/** US dollars: `$0.25`, `$12`, `<$0.01`. */
export const usd = (value: number | null | undefined): string => {
  if (value == null) return '\u2013'
  if (value === 0) return '$0'
  if (value < 0.01) return '<$0.01'
  if (value < 10) return `$${value.toFixed(2)}`
  return `$${Math.round(value)}`
}

/** A duration: `45s`, `2m 05s`, `1h 02m`. */
export const duration = (seconds: number | null | undefined): string => {
  if (seconds == null) return '\u2013'
  const s = Math.round(seconds)
  if (s < 60) return `${s}s`
  const m = Math.floor(s / 60)
  if (m < 60) return `${m}m ${String(s % 60).padStart(2, '0')}s`
  return `${Math.floor(m / 60)}h ${String(m % 60).padStart(2, '0')}m`
}

/** A count: `980`, `58.3K`, `1.2M`. */
export const count = (value: number | null | undefined): string => {
  if (value == null) return '\u2013'
  const abs = Math.abs(value)
  if (abs < 1000) return String(Math.round(value))
  if (abs < 1_000_000) return `${one(value / 1000)}K`
  return `${one(value / 1_000_000)}M`
}

/** `form_flow_build` → `Form flow build`. */
export const testName = (id: string): string => {
  const words = id.replace(/[_-]+/g, ' ').trim()
  return words ? words[0].toUpperCase() + words.slice(1) : id
}

/** `claude-code/claude-opus-5-5` → `claude-opus-5-5`. */
export const modelName = (model: string): string => {
  const slash = model.lastIndexOf('/')
  return slash >= 0 ? model.slice(slash + 1) : model
}

/** A version as people say it: `v1.8.36`; a commit stays as it is. */
export const version = (value: string | null | undefined): string => {
  if (!value) return '\u2013'
  return /^\d+\.\d+/.test(value) ? `v${value}` : value
}

/** `1 test`, `3 tests`. */
export const plural = (n: number, word: string, many = `${word}s`): string => `${n} ${n === 1 ? word : many}`

/** The first `max` characters, with an ellipsis. */
export const clip = (text: string, max: number): string =>
  text.length > max ? `${text.slice(0, max - 1)}\u2026` : text

/** `10,000`: a whole number with its thousands marked (the VM has no Intl). */
export const grouped = (value: number): string => String(Math.round(value)).replace(/\B(?=(\d{3})+(?!\d))/g, ',')
