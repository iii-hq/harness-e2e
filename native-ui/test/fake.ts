/**
 * The e2e worker as the tests fake it: each function answers from a world of
 * demo data, can be broken or held, and records what it was asked.
 */
import { createTestHost, HostError, type TestHost, type TestHostOptions } from '@iii-dev/native-ui/testing'
import { afterEach, expect, inject } from 'vitest'
import { type Json, NOW } from './data'
import { answers, type World, world } from './world'

export { type World, world } from './world'

export type Options = Partial<TestHostOptions>

export async function app(w: World = world(), options: Options = {}): Promise<TestHost> {
  const calls = Object.fromEntries(
    Object.entries(answers(w, (code, message) => new HostError(code, message))).map(([fn, answer]) => [
      fn,
      (payload: unknown) => {
        w.asked[fn] = [...(w.asked[fn] ?? []), payload]
        if (w.broken[fn]) throw w.broken[fn]
        if (w.hung.includes(fn)) return new Promise(() => {})
        return JSON.parse(JSON.stringify(answer(payload as Json)))
      },
    ]),
  )
  return createTestHost({
    bundle: inject('bundle'),
    ns: 'e2e',
    now: NOW,
    ...options,
    env: { width: 390, height: 844, ...options.env },
    calls: { ...calls, ...options.calls } as TestHostOptions['calls'],
  })
}

/* ------------------------------------------------------------ the kit every page test uses */

let open: TestHost | null = null
afterEach(() => {
  if (!open) return
  const { exceptions, violations } = open
  const logged = open.logs.filter((l) => l.level === 'error' || l.level === 'warn')
  open.dispose()
  open = null
  expect([exceptions, violations, logged]).toEqual([[], [], []])
})

export const WIDE: Options = {
  env: { windowClass: 'wide', width: 1440, height: 900 },
}

/** Mounts a page on a fresh host and lets its first reads answer. */
export async function on(
  page: string,
  params: object = {},
  w: World = world(),
  options: Options = {},
): Promise<TestHost> {
  open = await app(w, options)
  await open.mount(page, params as never)
  await open.tick(50)
  return open
}

/** The text of a node, as it was given. */
export const text = (host: TestHost, tag: string): string => String(host.prop(tag, 'text') ?? '')
export const shown = (host: TestHost, tag: string): boolean => host.findAll(tag).length > 0
/** The nodes whose tag begins with these words, in order. */
export const tagged = (host: TestHost, start: string) =>
  host.findAll({}).filter((n) => String(n.props?.testTag ?? '').startsWith(start))
export const top = (host: TestHost) => host.deck[host.deck.length - 1]
/** A row's mark: the icon in its leading slot, and its tone. */
export const lead = (row: { slots?: Record<string, { props?: Record<string, unknown> }[]> }) => ({
  icon: row.slots?.leading?.[0]?.props?.name,
  tone: row.slots?.leading?.[0]?.props?.tone,
})
