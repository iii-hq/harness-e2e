/**
 * What is different between two sides, in the order a developer looks for it:
 * the model and the profile first (they change everything), then the Harness,
 * the engine and the runner, then every other worker of the stack. Kits and
 * skills reach the stack as workers built from a commit, so they show here too.
 */

import type { Identity, VersionChange } from './api'
import { modelName, version } from './words'

export type ChangeKind = 'model' | 'profile' | 'suite' | 'harness' | 'engine' | 'runner' | 'worker' | 'runs'

export interface Change {
  kind: ChangeKind
  /** What changed: `Model`, `Harness`, `llm-router`. */
  name: string
  before: string | null
  after: string | null
  /** A worker built from a commit on either side: code that is not released. */
  yourCode: boolean
  /** For `version-compare`: the worker's name and both builds, when both are versions or commits. */
  commits: { name: string; base: string; head: string } | null
}

/** Workers the app names on their own, and what it calls them. */
const NAMED: Record<string, { kind: ChangeKind; name: string }> = {
  harness: { kind: 'harness', name: 'Harness' },
  compose: { kind: 'engine', name: 'iii engine' },
  iii: { kind: 'engine', name: 'iii engine' },
  'harness-e2e': { kind: 'runner', name: 'E2E runner' },
}

/** What the app calls a worker of the stack: `Harness`, `iii engine`, or its own name. */
export const workerName = (name: string): string => NAMED[name]?.name ?? name

const ORDER: ChangeKind[] = ['model', 'profile', 'suite', 'runs', 'harness', 'engine', 'runner', 'worker']

const isBuild = (value: string): boolean => /^v?\d+\.\d+/.test(value) || /^@[0-9a-f]{7,}/.test(value)

function change(kind: ChangeKind, name: string, before: string | null, after: string | null, worker?: string): Change {
  const yourCode = !!(before?.startsWith('@') || after?.startsWith('@'))
  return {
    kind,
    name,
    before,
    after,
    yourCode,
    commits:
      worker && before && after && isBuild(before) && isBuild(after) && !before.endsWith('*') && !after.endsWith('*')
        ? { name: worker, base: before, head: after }
        : null,
  }
}

/** Every difference between two executions' identities, most telling first. */
export function changesBetween(a: Identity, b: Identity): Change[] {
  const out: Change[] = []
  const model = (i: Identity) => (i.model ? modelName(i.model) : null)
  if (model(a) !== model(b) || (a.provider ?? '') !== (b.provider ?? ''))
    out.push(change('model', 'Model', model(a), model(b)))
  if ((a.profile ?? null) !== (b.profile ?? null)) out.push(change('profile', 'Profile', a.profile, b.profile))
  if ((a.suiteDigest ?? a.suite) !== (b.suiteDigest ?? b.suite))
    out.push(change('suite', 'Suite', a.suite ?? 'unnamed', b.suite ?? 'unnamed'))
  if (a.runs !== null && b.runs !== null && a.runs !== b.runs)
    out.push(change('runs', 'Runs per test', String(a.runs), String(b.runs)))
  const names = new Set([...Object.keys(a.workers), ...Object.keys(b.workers)])
  for (const name of [...names].sort()) {
    const before = a.workers[name] ?? null
    const after = b.workers[name] ?? null
    if (before === after) continue
    const named = NAMED[name]
    out.push(change(named?.kind ?? 'worker', named?.name ?? name, before, after, name))
  }
  return sortChanges(out)
}

/**
 * A release step's changes: the Harness release first, then the engine and the
 * runner (`also_changed`), then every other worker whose version differs
 * between the two points (`workers` of each).
 */
export function releaseChanges(
  before: string,
  after: string,
  also: readonly VersionChange[],
  workers?: { before: Record<string, string>; after: Record<string, string> },
): Change[] {
  const out = [change('harness', 'Harness', before, after, 'harness')]
  const seen = new Set(['harness'])
  for (const c of also) {
    const named = NAMED[c.name]
    seen.add(c.name)
    out.push(change(named?.kind ?? 'worker', named?.name ?? c.name, c.from, c.to, c.name))
  }
  if (workers) {
    const names = new Set([...Object.keys(workers.before), ...Object.keys(workers.after)])
    for (const name of [...names].sort()) {
      if (seen.has(name)) continue
      const from = workers.before[name] ?? null
      const to = workers.after[name] ?? null
      if (from === to) continue
      const named = NAMED[name]
      out.push(change(named?.kind ?? 'worker', named?.name ?? name, from, to, name))
    }
  }
  return sortChanges(out)
}

export const sortChanges = (changes: Change[]): Change[] =>
  changes.sort((x, y) => ORDER.indexOf(x.kind) - ORDER.indexOf(y.kind) || x.name.localeCompare(y.name))

/** `v1.8.35 → v1.8.36`, `added`, `removed`. */
export function changeText(c: Change): string {
  if (c.before === null) return `added \u00b7 ${version(c.after)}`
  if (c.after === null) return `removed \u00b7 was ${version(c.before)}`
  return `${version(c.before)} \u2192 ${version(c.after)}`
}

/** The changes that make a comparison unfair, said once at the top: the model or the suite. */
export const confounders = (changes: readonly Change[]): Change[] =>
  changes.filter((c) => c.kind === 'model' || c.kind === 'suite' || c.kind === 'profile')

/** One line for a list of changes: `Harness v1.8.35 → v1.8.36 · 2 workers`. */
export function changesLine(changes: readonly Change[]): string {
  if (!changes.length) return 'Same stack'
  const first = changes[0]
  const rest = changes.length - 1
  return `${first.name} ${changeText(first)}${rest ? ` \u00b7 ${rest} more` : ''}`
}
