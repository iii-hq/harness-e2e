/// <reference types="node" />

import { readFileSync } from 'node:fs'
import { describe, expect, it, vi } from 'vitest'
import {
  getDashboardDataBridge,
  installDashboardRuntimeConfig,
  type RuntimeConfig,
} from '@/lib/dashboard-data-source'
import {
  type DashboardIiiClient,
  installDashboardIiiClient,
} from '@/lib/iii-client'

describe('live dashboard transport', () => {
  it('carries suite, stack and execution controls through the Console client', async () => {
    const trigger = vi.fn(async () => ({ suites: [] }))
    installDashboardIiiClient({ trigger } as unknown as DashboardIiiClient)
    installDashboardRuntimeConfig({
      functions: {
        suites_list: 'suites-list',
        suite_create: 'suite-create',
        suite_update: 'suite-update',
        suite_delete: 'suite-delete',
        stacks_list: 'stacks-list',
        github_status_get: 'github-status-get',
        stack_create: 'stack-create',
        stack_update: 'stack-update',
        stack_delete: 'stack-delete',
        stack_templates_list: 'stack-templates-list',
        worker_resolve: 'worker-resolve',
        stack_preview: 'stack-preview',
        iii_releases_list: 'iii-releases-list',
        credentials_list: 'credentials-list',
        credential_set: 'credential-set',
        credential_delete: 'credential-delete',
        execution_cancel: 'execution-cancel',
      },
    } as RuntimeConfig)
    const live = await getDashboardDataBridge()
    await expect(live.listSuites()).resolves.toEqual({ suites: [] })
    expect(trigger).toHaveBeenCalledWith('suites-list', {})
    await live.createSuite('regression')
    expect(trigger).toHaveBeenCalledWith('suite-create', {
      from: 'regression',
      label: '',
    })
    await live.createSuiteOfTests(['minimal_path'], 'Picked')
    expect(trigger).toHaveBeenCalledWith('suite-create', {
      tests: ['minimal_path'],
      label: 'Picked',
    })
    await live.updateSuite('suite-1', { repetitions: 2 })
    expect(trigger).toHaveBeenCalledWith('suite-update', {
      suite_id: 'suite-1',
      repetitions: 2,
    })
    await live.deleteSuite('suite-1')
    expect(trigger).toHaveBeenCalledWith('suite-delete', {
      suite_id: 'suite-1',
    })
    await live.listStacks()
    expect(trigger).toHaveBeenCalledWith('stacks-list', {})
    await live.createStack('default')
    expect(trigger).toHaveBeenCalledWith('stack-create', {
      from: 'default',
      label: '',
    })
    await live.createStackFromYaml('Built', 'containers: {}\n')
    expect(trigger).toHaveBeenCalledWith('stack-create', {
      label: 'Built',
      yaml: 'containers: {}\n',
    })
    await live.listStackTemplates()
    expect(trigger).toHaveBeenCalledWith('stack-templates-list', {})
    await live.listStackTemplates('v1.2')
    expect(trigger).toHaveBeenCalledWith('stack-templates-list', {
      revision: 'v1.2',
    })
    await live.previewStack('containers: {}\n')
    expect(trigger).toHaveBeenCalledWith('stack-preview', {
      yaml: 'containers: {}\n',
    })
    await live.listIiiReleases()
    expect(trigger).toHaveBeenCalledWith('iii-releases-list', {})
    await live.listIiiReleases('0.24.2')
    expect(trigger).toHaveBeenCalledWith('iii-releases-list', {
      version: '0.24.2',
    })
    await live.resolveWorker('harness')
    expect(trigger).toHaveBeenCalledWith('worker-resolve', {
      worker: 'harness',
    })
    await live.updateStack('stack-1', { yaml: 'containers: {}\n' })
    expect(trigger).toHaveBeenCalledWith('stack-update', {
      stack_id: 'stack-1',
      yaml: 'containers: {}\n',
    })
    await live.deleteStack('stack-1')
    expect(trigger).toHaveBeenCalledWith('stack-delete', {
      stack_id: 'stack-1',
    })
    await live.listCredentials()
    expect(trigger).toHaveBeenCalledWith('credentials-list', {})
    await live.setCredential('OPENAI_API_KEY', 'sk-value')
    expect(trigger).toHaveBeenCalledWith('credential-set', {
      name: 'OPENAI_API_KEY',
      secret: 'sk-value',
    })
    await live.deleteCredential('OPENAI_API_KEY')
    expect(trigger).toHaveBeenCalledWith('credential-delete', {
      name: 'OPENAI_API_KEY',
    })
    await live.cancelExecution('plan-1')
    expect(trigger).toHaveBeenCalledWith('execution-cancel', {
      execution_id: 'plan-1',
    })
    installDashboardRuntimeConfig({
      functions: { execution_delete: 'execution-delete' },
    } as RuntimeConfig)
    await (await getDashboardDataBridge()).deleteExecution('execution-1')
    expect(trigger).toHaveBeenCalledWith('execution-delete', {
      execution_id: 'execution-1',
    })
    installDashboardRuntimeConfig({
      functions: { execution_start: 'execution-start' },
    } as RuntimeConfig)
    const started = {
      label: '',
      parameters: {
        scenarios: ['minimal_path'],
        runs: 1,
        technical_retries: 0,
        model: 'model',
        provider: 'provider',
        agent: null,
      },
    }
    await (await getDashboardDataBridge()).startExecution(started)
    expect(trigger).toHaveBeenCalledWith('execution-start', started)
    installDashboardRuntimeConfig({
      functions: { execution_slot_rerun: 'execution-slot-rerun' },
    } as RuntimeConfig)
    await (await getDashboardDataBridge()).rerunScenario(
      'plan-1',
      'minimal_path',
    )
    expect(trigger).toHaveBeenCalledWith('execution-slot-rerun', {
      execution_id: 'plan-1',
      scenario_id: 'minimal_path',
    })
  })

  it('asks the worker for the verdict on two executions, A first', async () => {
    const trigger = vi.fn(async () => ({ verdict: 'cannot_tell' }))
    installDashboardIiiClient({ trigger } as unknown as DashboardIiiClient)
    installDashboardRuntimeConfig({
      functions: { execution_verdict: 'execution-verdict' },
    } as RuntimeConfig)
    await expect(
      (await getDashboardDataBridge()).getExecutionVerdict('plan-a', 'plan-b'),
    ).resolves.toEqual({ verdict: 'cannot_tell' })
    expect(trigger).toHaveBeenCalledWith('execution-verdict', {
      a: 'plan-a',
      b: 'plan-b',
    })
  })

  it('asks for a series over time and looks each version range up once', async () => {
    const trigger = vi.fn(async (id: string) =>
      id === 'version-compare'
        ? { url: 'https://github.com/iii-hq/iii/compare', total_commits: 9 }
        : { series: [], selected: null, stack: 'any', stacks: [], points: [] },
    )
    installDashboardIiiClient({ trigger } as unknown as DashboardIiiClient)
    installDashboardRuntimeConfig({
      functions: {
        trends_get: 'trends-get',
        version_compare: 'version-compare',
      },
    } as RuntimeConfig)
    const live = await getDashboardDataBridge()
    const request = {
      suite: 'regression',
      provider: 'deepseek',
      model: 'deepseek-flash',
      profile: null,
      stack: 'any',
    }
    await live.getTrends(request)
    expect(trigger).toHaveBeenCalledWith('trends-get', request)
    const range = { name: 'iii', base: '0.24.2-rc.2', head: '0.24.3-rc.1' }
    await expect(live.compareVersions(range)).resolves.toEqual({
      url: 'https://github.com/iii-hq/iii/compare',
      total_commits: 9,
    })
    await live.compareVersions(range)
    expect(
      trigger.mock.calls.filter(([id]) => id === 'version-compare'),
    ).toEqual([['version-compare', range]])
  })

  it('reads the release overview and drives CI sync through the Console client', async () => {
    const trigger = vi.fn(async () => ({}))
    installDashboardIiiClient({ trigger } as unknown as DashboardIiiClient)
    installDashboardRuntimeConfig({
      functions: {
        release_overview_get: 'release-overview-get',
        intelligence_get: 'intelligence-get',
        ci_sync_status_get: 'ci-sync-status-get',
        ci_sync_set: 'ci-sync-set',
        ci_sync_check: 'ci-sync-check',
      },
    } as RuntimeConfig)
    const live = await getDashboardDataBridge()
    await live.getReleaseOverview()
    await live.getReleaseOverview()
    await live.getCiSyncStatus()
    await live.setCiSync(true)
    await live.checkCiSync()
    // Never cached: an import moves the overview.
    expect(trigger.mock.calls).toEqual([
      ['release-overview-get', {}],
      ['release-overview-get', {}],
      ['ci-sync-status-get', {}],
      ['ci-sync-set', { enabled: true }],
      ['ci-sync-check', {}],
    ])
  })

  it('lets the preview bundle read the overview and the sync status, never change the sync', () => {
    const script = readFileSync(
      new URL('../../scripts/preview-bundle.mjs', import.meta.url),
      'utf8',
    )
    const reads = script.slice(
      script.indexOf('const READS = ['),
      script.indexOf('].map('),
    )
    expect(reads).toContain("'release-overview-get'")
    expect(reads).toContain("'ci-sync-status-get'")
    expect(reads).not.toContain("'ci-sync-set'")
    expect(reads).not.toContain("'ci-sync-check'")
  })

  it('does not retry iii failures through HTTP', async () => {
    const fetch = vi.fn()
    vi.stubGlobal('fetch', fetch)
    installDashboardIiiClient({
      trigger: vi.fn().mockRejectedValue(new Error('websocket disconnected')),
    } as unknown as DashboardIiiClient)
    installDashboardRuntimeConfig({
      functions: { executions_list: 'executions' },
    } as RuntimeConfig)

    await expect(
      (await getDashboardDataBridge()).listExecutions(),
    ).rejects.toThrow('websocket disconnected')
    expect(fetch).not.toHaveBeenCalled()
    vi.unstubAllGlobals()
  })

  it('fetches fresh execution summaries and invalidates read caches on progress', async () => {
    const runtime = {
      functions: {
        executions_list: 'executions',
        tests_list: 'tests',
        changed_trigger: 'e2e::dashboard::changed',
      },
    } as RuntimeConfig
    let handler: (value: Record<string, unknown>) => void = () => {}
    const trigger = vi.fn(async (_functionId: string) => ({}))
    const offHandler = vi.fn()
    const offObserver = vi.fn()
    const on = vi.fn((_id: string, callback: typeof handler) => {
      handler = callback
      return offHandler
    })
    const observe = vi.fn(() => offObserver)
    const client = {
      browserId: 'test-browser',
      trigger,
      on,
      observe,
    } as unknown as DashboardIiiClient
    installDashboardRuntimeConfig(runtime)
    installDashboardIiiClient(client)
    const bridge = await getDashboardDataBridge()
    const seen: Record<string, unknown>[] = []
    const stop = await bridge.subscribeRunChanges((payload) =>
      seen.push(payload),
    )
    expect(on).toHaveBeenCalledWith(
      'iii::harness-e2e-dashboard::changed',
      expect.any(Function),
    )
    // The handler's full id is the target; `output` hands it the change itself.
    expect(observe.mock.calls).toEqual([
      [
        { function_id: 'e2e::dashboard::changed', deliver: 'output' },
        'iii::harness-e2e-dashboard::changed::test-browser',
      ],
    ])
    await bridge.listExecutions({ ids: ['execution-1'] })
    await bridge.listExecutions({ ids: ['execution-1'] })
    expect(
      trigger.mock.calls.filter(([id]) => id === 'executions'),
    ).toHaveLength(2)
    await bridge.listTests()
    await bridge.listTests()
    expect(trigger.mock.calls.filter(([id]) => id === 'tests')).toHaveLength(1)
    const change = {
      kind: 'progress',
      execution_id: 'execution-1',
      at: '2026-11-02T12:00:00Z',
    }
    handler(change)
    expect(seen).toEqual([change])
    await bridge.listTests()
    expect(trigger.mock.calls.filter(([id]) => id === 'tests')).toHaveLength(2)
    stop()
    expect(offObserver).toHaveBeenCalledOnce()
    expect(offHandler).toHaveBeenCalledOnce()
  })
})
