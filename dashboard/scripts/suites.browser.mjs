// Deterministic browser coverage for suites: list, copy, edit and delete
// them, run tests from one, see it on the execution and run it again. The
// suites of the master plan come from the built runner. No models run.
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { chromium } from 'playwright'
import { createConsoleTestHost } from './console-test-host.mjs'

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..')
const master = JSON.parse(
  execFileSync(
    process.env.HARNESS_E2E_BIN ?? path.join(root, 'target/debug/harness-e2e'),
    ['test-plan', 'list'],
    { encoding: 'utf8' },
  ),
)
const repository = master.suites.map((suite) => ({
  id: suite.id,
  label: suite.label,
  source: 'repository',
  purpose: suite.purpose,
  scenarios: suite.scenario_ids,
  repetitions: suite.repetitions,
  technical_retries: suite.technical_retries,
  sha256: suite.sha256,
  updated_at: null,
}))
const local = []
const calls = { create: [], update: [], remove: [], start: [] }
// A refusal the next suite-create answers with, once.
let refuseCreate = null
// The same for the next suites-list and catalog-get.
let refuseSuites = null
let refuseCatalog = null
const once = (message) => {
  throw new Error(message)
}
const executions = new Map()

// The catalog: every test the master plan runs, one with a current run, one
// whose definition changed since its run, the rest never run.
const catalogRows = [...new Set(repository.flatMap((suite) => suite.scenarios))]
  .sort()
  .map((id) => {
    const ran = id === 'minimal_path' || id === 'kanban_c1_foundation'
    const current = id === 'minimal_path'
    return {
      test_id: id,
      lifecycle: 'active',
      current_version: `sha256:${id}`,
      available_versions: [],
      selected_version: null,
      result: null,
      last_run: ran
        ? {
            at: current ? '2026-09-24T10:00:00Z' : '2026-09-08T10:00:00Z',
            score: current ? 80 : 100,
            status: 'passed',
            completion: 'completed',
            definition: current ? 'current' : 'previous',
          }
        : null,
      recent_scores: ran ? [100, null, current ? 80 : 100] : [],
      runs_current: current ? 3 : 0,
      runs_total: ran ? 3 : 0,
    }
  })

/** What the runner records for a start: the suite with the digest it
 *  materialized (the reviewed one for a master plan suite as it is). */
function start(request) {
  const id = `plan-${String(executions.size + 1).padStart(32, '0')}`
  const reviewed = repository.find(
    (suite) => suite.id === request.parameters.suite?.id,
  )
  const parameters = {
    ...request.parameters,
    suite: request.parameters.suite
      ? {
          ...request.parameters.suite,
          sha256: reviewed?.sha256 ?? 'sha256:local',
        }
      : { label: '', sha256: 'sha256:unnamed' },
  }
  const execution = {
    id,
    label: request.label,
    status: 'passed',
    state: 'completed',
    started_at: '2026-09-24T10:00:00Z',
    completed_at: '2026-09-24T10:05:00Z',
    availability: 'aggregate',
    parameters,
    subjects: [
      {
        id: parameters.model,
        model: parameters.model,
        provider: parameters.provider,
        scenarios: [],
      },
    ],
    reports: [],
    totals: {},
    plan_execution: {
      id,
      label: request.label || null,
      parameters,
      source: { kind: 'local' },
      stack: [],
      warnings: [],
      state: 'completed',
      started_at: '2026-09-24T10:00:00Z',
      finished_at: '2026-09-24T10:05:00Z',
      error: null,
      slots: [],
      measurements: null,
    },
  }
  executions.set(id, execution)
  return { execution_id: id }
}

const trigger = (name, request = {}) => {
  const id = name.replace('e2e::dashboard::', '')
  if (id === 'suites-list') {
    if (refuseSuites) {
      const message = refuseSuites
      refuseSuites = null
      once(message)
    }
    return { suites: [...repository, ...local] }
  }
  if (id === 'suite-create') {
    if (refuseCreate) {
      const message = refuseCreate
      refuseCreate = null
      throw new Error(message)
    }
    calls.create.push(request)
    // A copy of a suite, or the tests given (one run, one retry each).
    const from = request.tests
      ? { scenarios: request.tests, repetitions: 1, technical_retries: 1 }
      : [...repository, ...local].find((suite) => suite.id === request.from)
    const suite = {
      ...from,
      id: `suite-${local.length + 1}`,
      label: request.label || `${from.label} copy`,
      source: 'local',
      purpose: '',
      sha256: 'sha256:local',
      updated_at: '2026-09-24T09:00:00Z',
    }
    local.push(suite)
    return request.tests
      ? {
          ...suite,
          warnings: ['This runner does not know the test; it was left out.'],
        }
      : suite
  }
  if (id === 'tests-list')
    return {
      revision: 'catalog-r1',
      rows: catalogRows,
      total: catalogRows.length,
      next_cursor: null,
    }
  if (id === 'suite-update') {
    calls.update.push(request)
    const suite = local.find((entry) => entry.id === request.suite_id)
    const { suite_id: _, ...changes } = request
    return Object.assign(suite, changes)
  }
  if (id === 'suite-delete') {
    calls.remove.push(request)
    local.splice(
      local.findIndex((entry) => entry.id === request.suite_id),
      1,
    )
    return {}
  }
  if (id === 'catalog-get' && refuseCatalog) {
    const message = refuseCatalog
    refuseCatalog = null
    once(message)
  }
  if (id === 'catalog-get')
    return {
      scenarios: [...new Set(repository.flatMap((suite) => suite.scenarios))],
      scenario_groups: [['registry_implementation', 'registry_verification']],
      models: [{ provider: 'deepseek', model: 'deepseek-v4-flash' }],
    }
  if (id === 'executions-list') {
    const listed = [...executions.values()].filter(
      (execution) => !request.ids?.length || request.ids.includes(execution.id),
    )
    return { executions: listed, total: listed.length }
  }
  if (id === 'execution-get')
    return { detail: executions.get(request.execution_id) }
  if (id === 'execution-start') {
    calls.start.push(request)
    return start(request)
  }
  throw new Error(`Unexpected RPC ${name}`)
}

const server = await createConsoleTestHost()
const browser = await chromium.launch({ headless: true })
try {
  const page = await browser.newPage({ viewport: { width: 1280, height: 900 } })
  await server.install(page, trigger)
  page.setDefaultTimeout(10_000)
  const errors = []
  page.on('pageerror', (error) => errors.push(error.message))

  // The Suites tab lists the master plan's suites apart, read-only: each
  // opens beside the list, to copy and run, never to edit or delete.
  await page.goto(`${server.url}#/ext/harness-e2e/executions`)
  await page.getByRole('link', { name: 'Suites', exact: true }).first().click()
  await page.locator('[data-suites]').waitFor()
  const inRepository = page.locator('[data-suite-group="repository"]')
  const detail = page.locator('[data-suite-detail]')
  for (const suite of repository) {
    const item = inRepository.locator(`[data-suite="${suite.id}"]`)
    await item.getByText(suite.label, { exact: true }).waitFor()
    await item.click()
    const open = page.locator(`[data-suite-detail="${suite.id}"]`)
    await open.getByText('repository · read-only', { exact: true }).waitFor()
    await open
      .getByText(suite.sha256.replace(/^sha256:/, '').slice(0, 12))
      .waitFor()
    assert.equal(await item.getAttribute('aria-current'), 'true')
    assert.equal(
      await open.getByRole('button', { name: 'Edit', exact: true }).count(),
      0,
    )
    assert.equal(
      await open.getByRole('button', { name: /^Delete / }).count(),
      0,
    )
  }
  // This Console holds none yet: it says how to make one.
  await page
    .locator('[data-suite-group="local"] p', {
      hasText: 'to make one you can edit',
    })
    .waitFor()

  // A suite's tests with their last result here: a test that changed since
  // it ran is said, and a sequential group runs whole, in order.
  // The fixture's run is from 2026, so its day carries the year.
  await inRepository.locator('[data-suite="software-engineering"]').click()
  await detail
    .locator('[data-test-id="kanban_c1_foundation"]')
    .getByText('Sep 8, 2026 · older definition')
    .waitFor()
  await detail
    .getByText('1 of these 14 tests changed definition', { exact: false })
    .waitFor()
  await detail
    .locator('[data-test-id="registry_verification"]')
    .getByText('2 of 2 · in order')
    .waitFor()
  await inRepository
    .locator('[data-suite="software-engineering"]')
    .getByText('1 of 14 changed since their last run')
    .waitFor()
  const regression = repository.find((suite) => suite.id === 'regression')

  // A hash naming a suite that is not here says so, and opens no other one.
  await page.goto(`${server.url}#/ext/harness-e2e/suites?suite=suite-gone`)
  const gone = page.locator('[data-suite-missing]')
  await gone.getByText('That suite is not here any more').waitFor()
  assert.equal(await detail.count(), 0)
  assert.equal(await page.locator('[data-suites] [aria-current]').count(), 0)
  await gone.getByRole('link', { name: 'All the suites' }).click()
  await page.locator('[data-suite-detail="regression"]').waitFor()

  // Copy to edit: the copy is a suite of this Console, saved, and opened in
  // place to edit. A suite holds no model.
  await inRepository.locator('[data-suite="regression"]').click()
  await detail
    .getByRole('button', { name: 'Copy to edit', exact: true })
    .click()
  const suiteName = page.locator('#st-name')
  await suiteName.waitFor()
  assert.deepEqual(calls.create, [{ from: 'regression', label: '' }])
  assert.equal(await suiteName.inputValue(), `${regression.label} copy`)
  assert.equal(await page.evaluate(() => document.activeElement?.id), 'st-name')
  assert.ok(
    (await page.evaluate(() => location.hash)).endsWith('?suite=suite-1'),
  )
  assert.equal(await detail.getByText('Choose the model').count(), 0)
  await suiteName.fill('Regression, fast')
  // Two runs, whatever the copied suite starts with.
  const runs = async () => Number(await page.locator('#st-runs').textContent())
  while ((await runs()) < 2)
    await detail.getByRole('button', { name: 'More runs' }).click()
  while ((await runs()) > 2)
    await detail.getByRole('button', { name: 'Fewer runs' }).click()
  await detail.getByText('Unsaved changes', { exact: true }).waitFor()
  // An unticked test stays listed until the suite is saved.
  const dropped = regression.scenarios[0]
  await detail
    .getByRole('checkbox', { name: `Keep ${dropped} in the suite` })
    .uncheck()
  assert.equal(
    await detail
      .locator(`[data-test-id="${dropped}"]`)
      .getAttribute('data-off'),
    'true',
  )
  // Add tests searches the catalog; an added test can be taken out again.
  await page.locator('#st-add').fill('minimal')
  await detail.getByRole('button', { name: 'Add minimal_path' }).click()
  // The suggestion goes; focus is back in the search.
  assert.equal(await page.evaluate(() => document.activeElement?.id), 'st-add')
  await detail
    .getByRole('checkbox', { name: 'Keep minimal_path in the suite' })
    .uncheck()
  // Another suite, with changes unsaved, asks first; Keep editing is in
  // focus and keeps them.
  await inRepository.locator('[data-suite="pr"]').click()
  const discard = page.getByRole('alertdialog', {
    name: `Discard changes to ${regression.label} copy?`,
  })
  await discard.waitFor()
  assert.equal(
    await page.evaluate(() => document.activeElement?.textContent),
    'Keep editing',
  )
  await discard.getByRole('button', { name: 'Keep editing' }).click()
  await discard.waitFor({ state: 'hidden' })
  assert.equal(await suiteName.inputValue(), 'Regression, fast')
  // A navigation it cannot hold back (a pasted hash, Back) keeps the draft:
  // the suite reopens in it.
  await page.evaluate(() => {
    location.hash = '#/ext/harness-e2e/suites?suite=pr'
  })
  await page.locator('[data-suite-detail="pr"]').waitFor()
  await page.goBack()
  await suiteName.waitFor()
  assert.equal(await suiteName.inputValue(), 'Regression, fast')
  await detail.getByText('Unsaved changes', { exact: true }).waitFor()
  await detail.getByRole('button', { name: 'Save suite', exact: true }).click()
  await detail.getByRole('button', { name: 'Edit', exact: true }).waitFor()
  assert.deepEqual(calls.update, [
    {
      suite_id: 'suite-1',
      label: 'Regression, fast',
      scenarios: regression.scenarios.slice(1),
      repetitions: 2,
      technical_retries: regression.technical_retries,
    },
  ])
  const copy = page.locator('[data-suite-group="local"] [data-suite="suite-1"]')
  await copy.getByText('Regression, fast', { exact: true }).waitFor()
  await detail.getByText('this Console', { exact: true }).waitFor()
  await detail
    .getByText(`${regression.scenarios.length - 1} tests · 2 runs each`, {
      exact: false,
    })
    .waitFor()
  // Discard drops what was not saved.
  await detail.getByRole('button', { name: 'Edit', exact: true }).click()
  await suiteName.fill('Thrown away')
  await detail.getByRole('button', { name: 'Discard', exact: true }).click()
  await detail.getByRole('heading', { name: 'Regression, fast' }).waitFor()
  assert.equal(calls.update.length, 1)
  // New suite, with changes unsaved, asks too; discarding them leaves.
  await detail.getByRole('button', { name: 'Edit', exact: true }).click()
  await suiteName.fill('Doomed')
  await page.getByRole('button', { name: 'New suite', exact: true }).click()
  await page
    .getByRole('alertdialog', { name: 'Discard changes to Regression, fast?' })
    .getByRole('button', { name: 'Discard changes' })
    .click()
  await page.waitForFunction(() => location.hash.endsWith('/tests'))
  assert.equal(calls.update.length, 1)

  // Editing waits for the catalog's sequential groups: when it fails, the
  // editor says why, Save waits, and Try again reads it.
  refuseCatalog = 'the running Harness has no registered models'
  await page.goto(`${server.url}#/ext/harness-e2e/suites?suite=suite-1`)
  await detail.getByRole('button', { name: 'Edit', exact: true }).click()
  await detail.getByText('Which tests run together could not be read').waitFor()
  await detail
    .getByText('the running Harness has no registered models.', {
      exact: false,
    })
    .waitFor()
  const save = detail.getByRole('button', { name: 'Save suite', exact: true })
  assert.equal(await save.isDisabled(), true)
  await detail.getByRole('button', { name: 'Try again' }).click()
  await detail.locator('#st-save-blocked').waitFor({ state: 'detached' })
  assert.equal(await save.isDisabled(), false)
  await detail.getByRole('button', { name: 'Discard', exact: true }).click()

  // Run this suite opens Run tests on it; when the suites fail to load, a
  // refresh of the catalog picks it.
  refuseSuites = 'suites unavailable'
  await detail
    .getByRole('button', { name: 'Run this suite', exact: true })
    .click()
  const fromSuite = page.getByRole('dialog', { name: 'Run tests' })
  await fromSuite.getByText('catalog ready').waitFor()
  assert.equal(
    await fromSuite.locator('#run-dialog-suite').getAttribute('data-value'),
    '',
  )
  await fromSuite.getByRole('button', { name: 'Refresh catalog' }).click()
  await page.waitForFunction(
    () =>
      document
        .querySelector('#run-dialog-suite')
        ?.getAttribute('data-value') === 'suite-1',
  )
  await fromSuite.getByRole('button', { name: 'Close', exact: true }).click()
  await fromSuite.waitFor({ state: 'hidden' })

  // Run tests: the suite is the first field. Picking one ticks what it
  // holds; changing that makes it unnamed until it is picked again.
  const pr = repository.find((suite) => suite.id === 'pr')
  await page.goto(`${server.url}#/ext/harness-e2e/executions`)
  await page
    .getByRole('button', { name: 'Run tests', exact: true })
    .first()
    .click()
  const run = page.getByRole('dialog', { name: 'Run tests' })
  await run.getByText('catalog ready').waitFor()
  const suiteField = run.locator('#run-dialog-suite')
  const pickSuite = async (dialog, name) => {
    await dialog.locator('#run-dialog-suite').click()
    const escaped = name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
    await dialog
      .getByRole('option', { name: new RegExp(`^${escaped}(\\s|$)`) })
      .click()
  }
  await pickSuite(run, pr.label)
  for (const scenario of pr.scenarios)
    assert.ok(
      await run
        .getByRole('checkbox', { name: scenario, exact: true })
        .isChecked(),
    )
  await run
    .getByText(`${pr.scenarios.length} tests ·`, { exact: false })
    .first()
    .waitFor()
  await run
    .getByRole('checkbox', { name: pr.scenarios[0], exact: true })
    .click()
  await run
    .getByText(`Changed from ${pr.label}. Runs as a custom selection.`)
    .waitFor()
  await run.getByRole('button', { name: 'Reset', exact: true }).click()
  assert.equal(await suiteField.getAttribute('data-value'), 'pr')
  await run
    .getByText(`${pr.scenarios.length} tests ·`, { exact: false })
    .first()
    .waitFor()
  await run.getByLabel('Model').selectOption('deepseek::deepseek-v4-flash')
  await run
    .getByRole('button', {
      name: `Run ${pr.scenarios.length} tests`,
      exact: true,
    })
    .click()
  await page.waitForFunction(() => location.hash.includes('/execution/plan-'))
  assert.deepEqual(calls.start[0], {
    label: '',
    parameters: {
      suite: { id: 'pr', label: pr.label },
      scenarios: pr.scenarios,
      runs: pr.repetitions,
      technical_retries: pr.technical_retries,
      model: 'deepseek-v4-flash',
      provider: 'deepseek',
      agent: null,
      where: 'harness',
    },
  })

  // The execution names its suite in the header, with its digest.
  const band = page.locator('[data-execution-facts]')
  await band
    .getByText(
      `${pr.label} · ${pr.sha256.replace(/^sha256:/, '').slice(0, 12)}`,
      {
        exact: true,
      },
    )
    .waitFor()

  // Run again keeps the suite.
  await page.getByRole('button', { name: 'Run again', exact: true }).click()
  const again = page.getByRole('dialog', { name: 'Run again' })
  await again.getByText('catalog ready').waitFor()
  assert.equal(
    await again.locator('#run-dialog-suite').getAttribute('data-value'),
    'pr',
  )
  await again
    .getByRole('button', {
      name: `Run ${pr.scenarios.length} tests`,
      exact: true,
    })
    .click()
  await page.waitForFunction(() => location.hash.endsWith('0002'))
  assert.deepEqual(calls.start[1].parameters, calls.start[0].parameters)

  // Run tests from the suite of this Console (the model of the last
  // execution comes along), then edit the suite: Run again keeps the suite
  // as the execution ran it, under its name, not what it holds now.
  const fast = regression.scenarios.length - 1
  await page.goto(`${server.url}#/ext/harness-e2e/executions`)
  await page
    .getByRole('button', { name: 'Run tests', exact: true })
    .first()
    .click()
  const fromLocal = page.getByRole('dialog', { name: 'Run tests' })
  await fromLocal.getByText('catalog ready').waitFor()
  await pickSuite(fromLocal, 'Regression, fast')
  await fromLocal
    .getByRole('button', { name: `Run ${fast} tests`, exact: true })
    .click()
  await page.waitForFunction(() => location.hash.endsWith('0003'))
  const ranLocal = calls.start[2].parameters
  assert.deepEqual(ranLocal.suite, { id: 'suite-1', label: 'Regression, fast' })
  assert.equal(ranLocal.runs, 2)
  await band.getByText('Regression, fast · local', { exact: true }).waitFor()
  const localExecution = await page.evaluate(() => location.hash)
  // The suite lists the executions that ran it.
  await page.goto(`${server.url}#/ext/harness-e2e/suites?suite=suite-1`)
  await detail
    .locator('[data-suite-run="plan-00000000000000000000000000000003"]')
    .waitFor()
  await detail.getByRole('button', { name: 'Edit', exact: true }).click()
  await detail.getByRole('button', { name: 'More runs' }).click()
  await detail.getByRole('button', { name: 'Save suite', exact: true }).click()
  await detail.getByRole('button', { name: 'Edit', exact: true }).waitFor()
  assert.equal(calls.update.at(-1).repetitions, 3)
  await page.goto(`${server.url}${localExecution}`)
  await page.getByRole('button', { name: 'Run again', exact: true }).click()
  await again.getByText('catalog ready').waitFor()
  assert.equal(
    await again.locator('#run-dialog-suite').getAttribute('data-value'),
    'recorded:suite-1',
  )
  await again
    .locator('#run-dialog-suite')
    .getByText('Regression, fast · as recorded')
    .waitFor()
  await again
    .getByRole('button', { name: `Run ${fast} tests`, exact: true })
    .click()
  await page.waitForFunction(() => location.hash.endsWith('0004'))
  assert.deepEqual(calls.start[3].parameters, ranLocal)

  // A suite of this Console is deleted after a confirmation.
  await page.goto(`${server.url}#/ext/harness-e2e/suites?suite=suite-1`)
  await page
    .getByRole('button', { name: 'Delete Regression, fast', exact: true })
    .click()
  const confirm = page.getByRole('alertdialog', {
    name: 'Delete Regression, fast?',
  })
  await confirm.getByRole('button', { name: 'Cancel', exact: true }).click()
  assert.deepEqual(calls.remove, [])
  await page
    .getByRole('button', { name: 'Delete Regression, fast', exact: true })
    .click()
  await confirm
    .getByRole('button', { name: 'Delete suite', exact: true })
    .click()
  await copy.waitFor({ state: 'detached' })
  assert.deepEqual(calls.remove, [{ suite_id: 'suite-1' }])
  // Its buttons are gone: focus is on the page's heading.
  await page.waitForFunction(() => document.activeElement?.id === 'st-heading')
  // New suite leads to the catalog, where ticked tests are saved as one.
  await page.getByRole('link', { name: 'New suite', exact: true }).click()
  await page.waitForFunction(() => location.hash.endsWith('/tests'))

  // The Tests catalog: families as blocks, ticks by family or test, and the
  // ticked tests saved as a suite of this Console or run.
  await page.goto(`${server.url}#/ext/harness-e2e/tests`)
  await page.locator('[data-catalog-rows]').waitFor()
  const kanban = page.locator('[data-catalog-group="kanban"]')
  await kanban.getByText('none current', { exact: true }).waitFor()
  await page
    .locator('[data-test-id="kanban_c1_foundation"]')
    .getByText('Sep 8, 2026 · older definition')
    .waitFor()
  await page
    .getByRole('checkbox', { name: 'Select every test in registry' })
    .check()
  await page.getByRole('checkbox', { name: 'Select minimal_path' }).check()
  const selection = page.getByRole('toolbar', { name: 'Selected tests' })
  await selection.getByText('4 tests selected', { exact: true }).waitFor()
  await selection
    .getByRole('button', { name: 'Save as suite…', exact: true })
    .click()
  const name = page.getByRole('dialog', { name: 'Save as suite' })
  await name.getByRole('button', { name: 'Save suite', exact: true }).click()
  await name.getByText('Name the suite.').waitFor()
  const nameField = name.getByRole('textbox', { name: 'Suite name' })
  assert.equal(await nameField.getAttribute('aria-invalid'), 'true')
  assert.equal(
    await name
      .locator(`#${await nameField.getAttribute('aria-describedby')}`)
      .textContent(),
    'Name the suite.',
  )
  await name.getByRole('textbox', { name: 'Suite name' }).fill('Picked')
  // The worker's refusal is said in the dialog, which stays open.
  refuseCreate = 'The suite store is read-only.'
  await name.getByRole('button', { name: 'Save suite', exact: true }).click()
  await name.getByText('The suite store is read-only.').waitFor()
  await name.getByRole('button', { name: 'Save suite', exact: true }).click()
  await name.waitFor({ state: 'hidden' })
  assert.equal(local.filter((suite) => suite.label === 'Picked').length, 1)
  assert.deepEqual(calls.create.at(-1), {
    tests: [
      'registry_implementation',
      'registry_planning',
      'registry_verification',
      'minimal_path',
    ],
    label: 'Picked',
  })
  // Read out as it appears: the save and what it changed.
  const said = page.locator('[aria-live="polite"]').filter({ hasText: 'Saved' })
  await said.getByText('Saved “Picked” with 4 tests.').waitFor()
  assert.equal(
    await said
      .getByRole('link', { name: 'Open it in Suites' })
      .getAttribute('href'),
    `#/ext/harness-e2e/suites?suite=${local.at(-1).id}`,
  )
  await said.getByText('it was left out').waitFor()
  // The new suite is a chip on its tests and a filter.
  await page
    .locator('[data-test-id="minimal_path"]')
    .getByText('Picked', { exact: true })
    .waitFor()
  await page.getByLabel('Filter by suite').selectOption({ label: 'Picked' })
  assert.equal(await page.locator('tr[data-test-id]').count(), 4)
  await page.getByLabel('Filter by suite').selectOption('all')
  await page.getByRole('radio', { name: /^Definition changed/ }).click()
  await page
    .getByText('These tests ran, but their definition changed')
    .waitFor()
  assert.deepEqual(
    await page
      .locator('tr[data-test-id]')
      .evaluateAll((rows) => rows.map((row) => row.dataset.testId)),
    ['kanban_c1_foundation'],
  )
  await page.getByRole('radio', { name: /^All/ }).click()
  // Run 4 tests opens Run tests with them ticked.
  await selection
    .getByRole('button', { name: 'Run 4 tests', exact: true })
    .click()
  const fromCatalog = page.getByRole('dialog', { name: 'Run tests' })
  await fromCatalog.getByText('catalog ready').waitFor()
  for (const scenario of [
    'registry_implementation',
    'registry_planning',
    'registry_verification',
    'minimal_path',
  ])
    assert.ok(
      await fromCatalog
        .getByRole('checkbox', { name: scenario, exact: true })
        .isChecked(),
    )
  await page.keyboard.press('Escape')
  await fromCatalog.waitFor({ state: 'hidden' })
  // Each opening starts from its own ticks: another selection replaces the
  // last one, and Run tests in the header opens with none.
  const tickedIn = (dialog) =>
    dialog
      .locator('input[type="checkbox"]:checked')
      .evaluateAll((boxes) =>
        boxes.map((box) => box.getAttribute('aria-label')).sort(),
      )
  await selection.getByRole('button', { name: 'Clear selection' }).click()
  await page.getByRole('checkbox', { name: 'Select timer_wake' }).check()
  await selection
    .getByRole('button', { name: 'Run 1 test', exact: true })
    .click()
  await fromCatalog.getByText('catalog ready').waitFor()
  assert.deepEqual(await tickedIn(fromCatalog), ['timer_wake'])
  await page.keyboard.press('Escape')
  await fromCatalog.waitFor({ state: 'hidden' })
  await page
    .getByRole('button', { name: 'Run tests', exact: true })
    .first()
    .click()
  await fromCatalog.getByText('catalog ready').waitFor()
  assert.deepEqual(await tickedIn(fromCatalog), [])
  await page.keyboard.press('Escape')
  await fromCatalog.waitFor({ state: 'hidden' })

  // Narrow: the list, then a suite drilled into, with the way back; both fit.
  await page.goto(`${server.url}#/ext/harness-e2e/suites`)
  await page.locator('[data-suites]').waitFor()
  await page.setViewportSize({ width: 390, height: 844 })
  await detail.waitFor({ state: 'detached' })
  const fits = () =>
    page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)
  assert.equal(await fits(), true)
  await page.locator('[data-suite="software-engineering"]').click()
  await detail.waitFor()
  assert.equal(await page.locator('[data-suites]').count(), 0)
  assert.equal(await fits(), true)
  await detail.getByRole('link', { name: 'Suites', exact: true }).click()
  await page.locator('[data-suites]').waitFor()
  // Narrow: the catalog keeps the test and its last result, and fits.
  await page.goto(`${server.url}#/ext/harness-e2e/tests`)
  await page.locator('[data-catalog-rows][data-narrow]').waitFor()
  assert.equal(
    await page.evaluate(
      () => document.documentElement.scrollWidth <= innerWidth,
    ),
    true,
  )
  assert.deepEqual(errors, [])
  console.log(
    "Suites browser flow passed: repository suites listed apart and read-only, a suite's tests with their last results, changed definitions and sequential steps, a missing suite said, Copy to edit and edit in place (name, runs, untick, add tests, discard), unsaved changes asked before leaving and kept across Back, the catalog failure in the editor with Try again, Run this suite (picked once the suites load), the executions of a suite, delete a suite of this Console, New suite to the catalog, Run tests from a suite (changed makes it unnamed), the suite in the execution header, Run again keeps it, even after its suite was edited (as recorded), the Tests catalog saves ticked tests as a suite and runs them, narrow drill-in.",
  )
} catch (error) {
  console.error(
    await browser.contexts()[0]?.pages()[0]?.locator('body').innerText(),
  )
  throw error
} finally {
  await browser.close()
  await server.close()
}
