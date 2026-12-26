/**
 * Reading what the worker sends, field by field: a value of the wrong type
 * reads as missing, and one bad entry of a list is skipped, never the list.
 */

export type Obj = Record<string, unknown>

export const obj = (value: unknown): Obj | null =>
  value !== null && typeof value === 'object' && !Array.isArray(value) ? (value as Obj) : null

export const arr = (value: unknown): readonly unknown[] => (Array.isArray(value) ? value : [])

export const str = (value: unknown): string | null => (typeof value === 'string' ? value : null)

export const num = (value: unknown): number | null =>
  typeof value === 'number' && Number.isFinite(value) ? value : null

export const bool = (value: unknown): boolean | null => (typeof value === 'boolean' ? value : null)

/** The strings of a list, the rest skipped. */
export const strs = (value: unknown): string[] => arr(value).flatMap((item) => (typeof item === 'string' ? [item] : []))

/** An instant from an RFC 3339 text, or null. */
export const instant = (value: unknown): number | null => {
  const text = str(value)
  if (!text) return null
  const ms = Date.parse(text)
  return Number.isFinite(ms) ? ms : null
}

/** Each entry read by `read`; the ones it returns null for are left out. */
export function each<T>(value: unknown, read: (item: Obj) => T | null): T[] {
  const out: T[] = []
  for (const item of arr(value)) {
    const o = obj(item)
    if (!o) continue
    const got = read(o)
    if (got !== null) out.push(got)
  }
  return out
}

/** A string map (`{name: version}`), the non-string values left out. */
export const strMap = (value: unknown): Record<string, string> => {
  const out: Record<string, string> = {}
  for (const [key, item] of Object.entries(obj(value) ?? {})) if (typeof item === 'string') out[key] = item
  return out
}

/** The last element, or undefined (the VM's library has no `Array.prototype.at`). */
export const last = <T>(xs: readonly T[]): T | undefined => xs[xs.length - 1]

/** The one before the last, or undefined. */
export const penultimate = <T>(xs: readonly T[]): T | undefined => xs[xs.length - 2]
