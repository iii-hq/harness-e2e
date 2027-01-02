/**
 * Harness E2E in the iii app: did the latest change make the Harness better?
 *
 * Layers, from the answer to the evidence:
 *   root       the latest release's verdict, its setups, three numbers, what changed
 *   release    one release against the one before, setup by setup
 *   impact     two sides: verdict, how sure, tests that moved, criteria, cost, what's different
 *   test       one test on both sides: every run's criteria
 *   run        one run: each criterion with the grader's reason
 * and the lists: executions, execution, tests; `pick` and `about` are modals.
 */

import { defineApp } from '@iii-dev/native-ui'
import { AboutPage } from './pages/about'
import { ExecutionPage } from './pages/execution'
import { ExecutionsPage, PickPage } from './pages/executions'
import { HomePage } from './pages/home'
import { ImpactPage } from './pages/impact'
import { ReleasePage } from './pages/release'
import { RunPage } from './pages/run'
import { TestPage } from './pages/test'
import { TestsPage } from './pages/tests'

defineApp({
  catalog: 7,
  pages: {
    root: HomePage,
    release: ReleasePage,
    impact: ImpactPage,
    test: TestPage,
    run: RunPage,
    executions: ExecutionsPage,
    execution: ExecutionPage,
    tests: TestsPage,
    pick: { component: PickPage, modal: true },
    about: { component: AboutPage, modal: true },
  },
})
