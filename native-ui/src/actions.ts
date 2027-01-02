/** What the app does besides reading: open the commits of a change, and run an execution again. */

import { iii } from '@iii-dev/native-ui'
import { type ExecutionRow, executionTitle, FN } from './model/api'
import type { Change } from './model/changes'
import { obj, str } from './model/json'
import { modelName, plural } from './model/words'
import { call, why } from './store'

/** Only GitHub, over https: the address the worker answers is the one opened, after the person agrees. */
const github = (url: string | null): string | null =>
  url && /^https:\/\/github\.com\/[\w.-]+\/[\w.-]+\//.test(url) ? url : null

/** The commits between the two builds of a change, on GitHub. */
export async function openCommits(change: Change): Promise<void> {
  if (!change.commits) return
  try {
    const answer = obj(await call(FN.commits, change.commits, 20_000))
    const url = github(str(answer?.url))
    if (!url) {
      iii.ui.toast(`GitHub has no comparison for ${change.name}`, 'info')
      return
    }
    await iii.openUrl(url)
  } catch (e) {
    iii.ui.toast(`Couldn't find the commits of ${change.name}: ${why(e)}`, 'error')
  }
}

/** Opens an execution's run on GitHub, when it came from there. */
export async function openRun(row: ExecutionRow): Promise<void> {
  const url = github(row.url)
  if (url) await iii.openUrl(url)
}

/**
 * Runs the same tests, on the same model, profile and stack, again. It calls
 * real models with real keys: the person says yes to exactly that first.
 */
export async function runAgain(row: ExecutionRow): Promise<string | null> {
  const p = obj(row.parameters)
  if (!p) {
    iii.ui.toast('This execution did not record what it ran', 'error')
    return null
  }
  const tests = row.testsPlanned ?? 0
  const runs = row.identity.runs ?? 1
  const model = row.identity.model ? modelName(row.identity.model) : 'its model'
  const yes = await iii.ui.confirm({
    title: `Run ${executionTitle(row)} again?`,
    message: `${plural(tests, 'test')} \u00d7 ${plural(runs, 'run')} on ${model}. It calls the model with real API keys.`,
    confirm: 'Run',
  })
  if (!yes) return null
  try {
    const answer = obj(await call(FN.start, { parameters: p, label: `${executionTitle(row)} \u00b7 again` }, 60_000))
    const id = str(answer?.execution_id)
    iii.ui.toast('Started', 'success')
    return id
  } catch (e) {
    iii.ui.toast(`Couldn't start it: ${why(e)}`, 'error')
    return null
  }
}
