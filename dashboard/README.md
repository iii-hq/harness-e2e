# Harness E2E Console page

This React application is an injectable Console page. Its build emits only
`dist-console/page.js` and `dist-console/styles.css`; the worker serves both
through `e2e::ui-content` and ships each with an `ade::ui::asset` observer.
Runtime data and actions use the `e2e::dashboard::*` functions registered by the
same worker. There is no standalone HTTP server, WebSocket proxy, static SPA or
`dashboard`/`serve` CLI command.

Execution details present the assessment contract as one objective layer: the
system outcome of each run and the deterministic conclusions that produced it.
The assessment matrix can be filtered by failures, availability, or asset
involvement. Every conclusion retains its criterion identity and links to the
immutable evidence register; missing assessment data is shown as unavailable
rather than inferred.

Install, validate, and build the frontend:

```bash
pnpm install --frozen-lockfile
pnpm typecheck
pnpm lint
pnpm test
pnpm build
```

The Console routes live under `#/ext/harness-e2e`. The page opens on
**Trends**, the release overview (see below), and exposes Tests, Executions,
Suites and Stacks besides; entity detail stays inside the same extension route.

**Run tests** executes a suite, or scenarios ticked by hand, against the
Harness already running at `III_URL`. Its first field is the suite (see
[Suites](#suites)); picking one ticks its scenarios, runs and retries, and
changing any of them makes the suite unnamed. **Run again**, on any execution
(local or imported), opens the same form with that execution's suite,
scenarios, runs, technical retries, model and agent profile copied and
editable; a suite this runner does not list is offered *as recorded*. Both call
`e2e::dashboard::execution-start`, which creates an execution with a `local`
origin on this worker's stack, and the Console follows it on its page. The
execution records its suite (name and snapshot digest) and shows it in its
header; an imported execution also shows the stack its contract names. The form discovers registered provider/model pairs from the stack and
scenario ids from the same E2E binary only when it opens, and still sends what
it holds when that catalog cannot be read; runs, retries and agent profile sit
under **Advanced**. Run tests starts from the model of the newest execution
that the catalog still lists, and picks none without one. There is no seed:
every execution the Console starts runs the canonical cases, so any two pair
by scenario and repetition when compared (a `seed` an older Console sends is
ignored). A scenario of a sequential
group brings the whole group: the catalog lists the groups (`scenario_groups`), so the form
ticks and counts the group before running, and the execution notes it. One
execution runs at a time: a start while another runs names that execution
(`"<label>" (<id>) is still running`), and the form offers to open it. A finished execution can be
deleted with its native runs, previous attempts included.

**Run this scenario again**, on any scenario of a finished local execution,
calls `e2e::dashboard::execution-slot-rerun`. Every
check runs first and nothing changes: the recorded requests must still be
valid, and the stack's identity (Harness and engine versions, runner
revision, native contracts) must be the one the execution pinned, or the call
is refused with what differs and Run again (a new execution) is the way. The
scenario's slots then run again with the requests they ran (every round, the
canonical case, a sequential group whole) and the execution is `running`. A
slot's run is replaced only when its new run is admitted; the last attempt
counts, as a re-run job does on GitHub, even when it does worse. The replaced
run stays on the slot (`previous_attempts`) and in the detail
(`previous_reports`), listed under the scenario with its result, score,
reason and evidence record, and outside the score, totals, measurements,
comparison and test history. A rerun that is cancelled or stops (a restart, a
failed admission, a run that reports another identity, which is removed and
never counted) leaves the rounds it did not replace as they were and returns
the execution to its finished state with a warning; an execution with slots
that never ran stays cancelled or interrupted until they do. The scenario
reads `rerun ×N` on its execution and in a comparison and its summary. A
rerun keeps the stack the execution recorded and warns, once, when workers
differ. An imported execution is not run here, which would mix stacks:
re-run its job on GitHub and import the run again (the import takes the
highest attempt).

**Where** picks this harness (the above) or **Docker**, which asks for a
**Stack** (the repository's, this Console's, or, running an execution again,
the one it recorded, *as recorded*); the worker sends the stack's YAML to the
executor. The execution appears at once with its groups, each `queued`,
`running`, `done`, `failed`, `cancelled` or `interrupted`, and the phase it is
in; its results arrive when every group ended and the worker imported them.
Cancel stops its containers and keeps what finished. Running a scenario of it
again runs its groups in new containers as the execution's next attempt,
finalizes and imports again: the last attempt counts. See [Run in
Docker](../README.md#run-in-docker). Run again of a GitHub run that recorded
its stack starts in Docker on it; one that recorded none runs on this harness.

Before its first slot every local execution records its stack: the containers
of the compose project that runs this worker (`package://` or `path://`, the
requested version, and the commit and dirty state of each path checkout) and
the versions `engine::workers::list` reports in the worker's namespace. What
cannot be read becomes a warning shown with the execution, never an error. A
scenario this runner does not know, or a run that fails on this stack, fails
only its own slot; the others run.

The React page uses the Console host's iii client and observes
`e2e::dashboard::changed`. The initial
overview receives at most 25 compact
summaries; filters, search, and subsequent pages execute on the server. An
execution page fetches one summary plus one report. Tests first loads immutable
system-version and cohort descriptors, then one compact row per test. Changing
a row's scenario definition calls `e2e::dashboard::test-version-get` with the
definition digest; retained observations load only when that row is expanded. The backend builds one cached
read model from retained reports, pools raw run scores, and invalidates it on run
changes. There is no alternate HTTP or static-data transport.

Executions offers **Import from GitHub**: completed exact-stack workflow runs of
the worker's `github_repository`, listed at once through
`e2e::dashboard::github-runs-list` (one `gh api` call), newest creation first,
with the latest attempt's date and the Release Control execution beside it.
Each run's suite, model, profile and runner version then fill in per row from
its contract artifact through `github-run-contracts`, read once and cached; the
Harness version is known only once the run is imported. `github-run-import` answers with
an `importing` execution at once; the worker downloads the run's bundle and
installs its native runs like finished local runs. An imported execution is the
same record as one run here: the list, the report, evidence and
`e2e::dashboard::execution-rename` treat both alike, and its origin is shown as
text (`This harness`, `Docker` or `GitHub #<run>` with a link, plus
`· Release Control` when Release Control started the run). In the list,
`&origin=release-control` or `&origin=outside-release-control` filters by it
(the second is every other GitHub run: pull requests, runs started here, hand
dispatches), and a failed import nothing else explains reads its error.
`gh` errors are shown as they come.
`e2e::dashboard::ci-sync-set` turns CI sync on or off, `ci-sync-check` checks
GitHub now, and `ci-sync-status-get` reads its status: the phase (`off`,
`quick`, `backfill`, `keeping_up`), whether `gh` is signed in (null when `gh`
is missing or does not answer), the last and next check, imported, failed,
skipped (left no results) and remaining runs, a rate-limit pause, and a
message only for what stopped a whole check (`gh` not ready, a listing that
failed; a run whose import failed only counts as failed). The status is kept
in memory and filled again on the first check after a restart.

Tick two executions and **compare** (`#/compare/<a>/<b>`): the first is A, the
base. Both are read with `e2e::dashboard::execution-get` and compared the way
Release Control compares them, so the figures are the same: runs pair by
scenario and slot (scenario, case seed, repetition), and a scenario either side
could not measure (missing, redefined `case.inputs_sha256`, technically
invalid, undetermined, unscored) leaves both totals until the reader counts it
again. Screenshots a run's deliverables declare are read on demand through
`e2e::dashboard::evidence-read`, which serves only files the run's report
declares, inside that execution's directory, up to 10 MB. **Rerun selected**
opens Run again with B's parameters and only the ticked scenarios. Above the
tests, the **verdict** is the worker's (`e2e::dashboard::execution-verdict`,
the rule of `harness-e2e compare`): better, no difference, worse or cannot tell
yet over every counted run of both, read once both have finished, whatever
the reader counts, with its reasons, the runs per test each side has and those
missing, the tests that fell more than the margin, the criteria groups that
moved the score and the criterion health per side. A verdict that fails to
load says so and the rest of the page stays.

**Trends** opens on the release overview. Under **Harness evolution**, the
verdict names the latest Harness release against the previous one with the
calibrated verdict of each setup (suite, model, profile and stack) it compared,
or says there is none and why (one run per test on a side); a setup's name
opens the latest release's panel on it. The next line gives what moved in the
setup that decides (the first the calibrated verdict calls worse, else better,
else the first compared), untoned, never called better or worse; the last says
how much compared ("2 of 4 setups compared · 1 not run on v1.8.36 · 4 runs
failed in the E2E infrastructure (…)") and what else changed between the two
executions (the iii engine, the runner), with what was compared and left out,
and why, under **Compared and left out**. The **Setup** picker beside the
measure tabs (six, the rest under More) chooses the setup the line, the callout
and the panel show: one point per release, that setup's first completed
Release Control execution of it, oldest first; a release that did not run it
has no point. A point's label and panel give its step: the worker's change in
score and in Tests completed (completed runs over counted runs), and the rest
read from both sides, with how many tests compared and how many were left out.
The callout beside the line gives the latest step on every main measure, or
why the setup was left out; **What changed** opens the latest release's panel:
what changed since the previous release, the execution's coverage and, on the
verdict's release, each setup of the step with what each side counted, the
tests left out by reason and links to both executions. A hollow ring is a local
or Docker run of the setup, beside the release it ran with; the line leaves it
out and it never counts. A diamond marks only a step that left tests out; the
Harness, the engine and the workers change at nearly every release, so the
panel lists them instead. A strip counts the **CI runs outside Release Control** and links to
them in the Executions list.

The overview is the page's address (`#/`): a link to it names no series, and
`&metric=<id>` keeps the measure in front across a reload. **More options**
opens the series view Trends used to start on, drawn by release and over all
time unless the hash says otherwise (`&range=30d` and `&group=execution` ask for
the old defaults): the suite, model, profile, stack, period and baseline pickers
over one series, and a choice left open prefers a series Release Control ran. **Back to release overview**
puts every one of those controls back where the first screen starts and keeps
the measure. **Details** holds what sits behind the chart: the latest release's
executions on the overview, the by-test grid and the executions table on a
series. Beside **Harness evolution**, and beside **Back to release overview** in
the series view, which has no verdict, one line follows CI sync. **Download CI
results** turns it on (`e2e::dashboard::ci-sync-set`); the line then reads its
phase (the newest runs first, then older ones, with *Verdict ready* once the
page has a verdict, then the time of the last check), the imports that failed
and a GitHub rate limit's end, `gh auth login` when `gh` is not signed in on the
worker's machine, or what else stopped a check (no `gh` installed, a listing
that failed). The line stays when the release overview fails to load, and the
series view under More options does not wait for the overview.
**Check now** asks GitHub at once (`ci-sync-check`); **Turn off sync**, under
Sync options, stops it and keeps what was imported. The page reads
`ci-sync-status-get` every 15 s while sync is on, and again when an execution
changes.

**Trends** (`e2e::dashboard::trends-get`) follows one series (suite id, or the
digest of an unsaved suite, × provider × model × agent profile) over time, from
what the read model already holds. `model: "any"` or `profile: "any"` joins
every series of the suite that shares the rest into one line (the answer's
`selected` says `any` back, and each point carries its own provider, model and
profile); the page marks a change of model or profile with a diamond. Each execution is a point measured over its
technically valid runs only; completed runs are counted out of the planned ones
(tests × runs per test), and a planned test with no run is `not_run`. A point
also carries the means of output, cache read, cache write and reasoning tokens,
of cost, of validation and technical retries (attempts beyond the first), of
root-session compactions, of the run's peak context over its usable window
(`peak_context_fill_mean`, above 1 when a prompt went past it), of the
prompt-prefix rewrites no compaction explains (`prefix_divergences_mean`), and
a `<name>_mean` of each Harness mechanism the runner's README lists as a trend
(`harness_metrics::TREND_KEYS`, null when no run measured it);
a run that lacks one is left out of that mean, and the cost is null for a model
without pricing. A run stored before trends measured these keeps them null until
the next start reprojects it once from its native bundle; a run whose bundle is
gone stays null, a gap in those means. The stack filter defaults to `any`, also when it names a stack the series never ran on;
an execution that recorded no stack joins the stack whose first execution ran
workers of the same names. `since` and `until` (RFC 3339, inclusive, on the
start) limit the points and the stacks' counts; the series listed and the
stack each execution joins are still read over all time. A worker is named by its commit
(`@sha7`, `*` when dirty), else the version its compose lock resolved (on this
harness, a concrete version its compose file pins), never the version the
engine observed (a binary's Cargo version, which releases did not always move). `source.role` says who ran
the execution: `release_control` (a GitHub run Release Control started, which
validates a release), `ci_other` (any other GitHub run), `local` or `docker`;
`release` is the Harness's identity when it is one plain semver (a leading `v`
removed), else null: a commit, builds joined by a comma, or none recorded. `e2e::dashboard::version-compare` links
two builds of iii, the runner or a worker on GitHub (release tags
`<name>/v<version>`, or commits) and counts the commits between them through
`gh`, keeping what GitHub answered for the worker's lifetime.

**Release overview** (`e2e::dashboard::release-overview-get`, `{}`) is Trends'
first screen: how each Harness release did in Release Control, over every
execution listed whatever the filters. Only a Release Control execution that
completed or was interrupted with counted runs enters. Each plain-semver release
is a point, newest last (an execution whose Harness is a commit, builds joined
by a comma or none recorded is `unversioned` and counted as such); a re-run id
counts its latest attempt. Per combination of suite, provider, model, profile
and stack, a release's side is its first completed execution (`firsts`, with
its point and coverage: runs that failed in the E2E infrastructure, runs the
harness failed and planned runs not run); a later night of the release never
moves it, and an interrupted execution makes the release exist but is never a
side. Each release's `step` reads it against the release before it, the latest
pair being the `verdict`, combination by combination, and never averages
across them. A test compares when both sides counted a run of it under one
`behavior_sha256`; every other is in `tests_left_out` with why
(`only_latest`, `only_previous`, `not_counted_latest`, `not_counted_previous`,
`redefined`). A run the harness failed counts, as not completed (by its cause;
one written before causes by its status); a run the E2E infrastructure failed
does not, and only the coverage says it. Each compared combination carries
both sides' measures over the compared tests, their counted runs,
`score_delta` and `completed_delta` (completed over counted runs, in
percentage points), each rounded to 0.1, `also_changed` (the iii engine and the
runner between the two executions) and, on the latest step only, its
`calibrated` verdict, which also reads the runs of a test one side never
counted, for its lost-runs share and its no-cause warning, never for a score or
a cost. A combination left out says why:
`only_in_one_release`, `nothing_alike`, `no_completed_execution`, or
`all_runs_infra_failed` with the other release's runs of it. A local or Docker
execution sits beside its release (the Harness it ran, else the release current
when it started) with its combination and point, and never counts; other CI runs
are only counted, as `outside_release_control`.

**Group by** (`&group=execution|day|release` in the hash; release is the default
and is named only when asked for) draws one point per day, on the reader's
clock, or per Harness release, in version order, instead of one per execution. A
group reads its executions together: each mean weighted by the counted runs
that measured it (the worker sends them as `samples`; a run without a cost or a
context peak is left out of that mean), tests completed per execution, the function calls summed, its versions its last
execution's. Its panel lists its executions and says when they did not all run
the same versions. An execution with no recorded Harness version
is in no release, and the page says how many are left out; a local or Docker
execution is never grouped into a release: it is a ring of its own after it; a series that
recorded none draws each execution instead, and says so unless the hash asks for
the release grouping.

On the page, an execution can be pinned as the **baseline**, from the Baseline
picker next to Period or from a point's panel (`&base=<execution id>` in the
hash; the worker is never asked about it). The cards and the panel
then read the picked execution, or else the latest, against the baseline instead
of the execution before it, and the panel lists everything that differs between
the two, each version change with the commits from the earlier version to the
later. The baseline stays across a stack or period change while its execution is
shown, and another series or the Trends tab clears it.

The execution label is optional and intentionally descriptive only. The local
page does not infer a system version from that label: it uses the immutable
source revision or registry stack lock captured in `results.json`. Tests compares
system version A with B inside one exact evaluation cohort. Each row keeps its
own scenario-definition selector, which lists the `behavior_sha256` digest of
every retained definition shortened to its first eight hex characters. Changed
case sets and contracts remain visible side by side, but their numeric deltas
are disabled.

Test the React page and its data contracts with:

```bash
pnpm test
node --test tests/dashboard/*.test.cjs
```

Metric names are stable identifiers:

```text
<quality|efficiency|reliability>::<subject>::<scenario|suite>::<metric>
```

The execution list holds at most 100 executions.

Each full execution summary also carries compact per-scenario averages for
tokens, wall time, cost, function calls, function-call errors, sessions, and
turns. Tokens mean input plus output; cache-read tokens are already represented
in input usage and are not added again. The execution table also exposes exact
total tokens and function calls for every retained diagnostic report.

Operational health remains the primary overview. Quality is never collapsed
into a suite-wide score. The Tests view is the comparison surface: it shows
pooled raw-run score, sample size, pass rate, outcome classes, cost, tokens, and
runtime for each test/definition/system-version tuple. Technical and infrastructure
failures remain explicit outcomes and are never converted into zero scores.

## UI guard-rails

Three checks keep the dashboard from accumulating new visual debt while the
design-system migration runs; all of them are part of `pnpm test` and
`node --test tests/dashboard/*.test.cjs`:

- `tests/dashboard/css-debt.test.cjs` counts 1px borders, radii other than the
  6px token, text below 11px, shadows, `!important` and arbitrary Tailwind
  sizes. The counts in `css-debt.baseline.json` can only go down. After a
  migration removes debt, lock the lower numbers in with
  `CSS_DEBT_UPDATE=1 node --test tests/dashboard/css-debt.test.cjs`.
- `tests/dashboard/theme-contrast.test.cjs` resolves the shell's text tokens
  (`--text`, `--text-soft`, `--text-muted`, `--accent`, `--success`,
  `--warning`, `--danger`) through their `var()` chains and requires 4.5:1 on
  the panel, the raised panel and the fill in both themes, plus 3:1 for
  `--control-edge`. New colours must be channel lists (`--he-*-rgb`) or
  `color-mix()` of host tokens: the console build rewrites unknown hex
  literals to `var(--color-ink)`.
- `tests/dashboard/shell-narrow-nav.test.cjs` and
  `src/components/DashboardShell.test.tsx` describe the CSS-only toggle for the
  narrow section select (`todo` / `it.fails` until it lands).

Pull requests that touch the UI attach before/after captures from the Console
fixture:

```bash
pnpm screenshots
```

Captures and a typography census (`census.json`) land in
`dashboard/.screenshots/`, which is ignored by git.

## Tests

**Tests** lists every test of the catalog once, grouped by family (the part of
its id before the first `_` when two or more tests share it; the rest are
Standalone). A row reads its last run (result, score and date), the scores of
its last eight runs, its runs on the current definition and the suites that
hold it: `e2e::dashboard::tests-list` carries `last_run`, `recent_scores`,
`runs_current` and `runs_total`, read from the same observations as the test
history. **Current** has a run on the current definition; **Definition
changed** ran only on an earlier one, and its last result shows faded as an
older definition's; **Never run** has no run retained. Ticked tests (one by one
or a family at a time) open Run tests with them ticked, or become a suite.

## Suites

A suite is only what to test: its scenarios, how many times each runs and how
many technical retries a crash gets. The model, the agent profile and the stack
are chosen when it runs. **Suites** lists the master plan's suites
(`config/test-plan.json`, read-only) and this Console's. **copy** makes a suite
of this Console from any suite and opens it to edit its name, tests, runs and
retries; **delete** removes one. Executions that ran a suite keep its name and
digest after it changes or goes. **Save as suite…**, on the tests ticked in
**Tests**, makes a suite of this Console that holds them, one run and one
retry each (`e2e::dashboard::suite-create` with `tests` instead of `from`,
exactly one of the two): a test of a sequential group brings its whole group
and a test this runner does not know is left out, each said once it is saved.

An execution records its suite in its parameters: the id, the name and the
digest of the snapshot it materialized to (`profile_sha256`). A suite of the
master plan run as it is materializes as reviewed, so its digest is the one the
exact-stack workflow records for it; scenarios ticked by hand make an unnamed
suite. Comparing two executions lists the suite among the parameters that
differ.

## Stacks

A stack is where a suite runs: an iii Compose project plus the executor's keys
`iii` (the iii release) and optional `template`, written as
[`stacks/*.yaml`](../stacks/) writes it. **Stacks** lists the repository's
stacks (embedded in the binary; **view** opens their YAML read-only) and this
Console's, each with the iii release, template and containers (with the version
or commit each pins) it declares. **copy** makes a stack of this Console from
any stack and opens its YAML to edit; the text is kept exactly as written,
comments included, and **delete** removes one.

The stack is read with YAML 1.2 rules, as Compose reads it: `on`, `no` and dates
stay text. It is refused only when it is past 32 KiB or its aliases expand past
1 MiB (integrity), when it does not parse, or when it has no `containers`
mapping. Everything else is a warning next to the editor and on the stack,
never blocking: a container that is not a mapping or has no `worker`, a worker
that is neither `package://` nor `path://`, a `path://` worker (it exists only
on this machine), a `commit:` pin (it takes effect once the executor runs commit
pins), a top-level key neither the executor nor Compose reads, a tag the
executor's loader refuses (`!env`, `!!python/…`), and an `iii`, `template`,
`version` or `commit` that is not text to the executor (`1.10`, `0123456`:
quote it). Run tests in Docker runs on one of them; on this harness an
execution runs on this worker's own stack.

The shared Rust coordinator persists every child identity before dispatch and
reserves admission across the whole execution. It cancels active work before
releasing admission, retains finished evidence and marks remaining slots. Restart
reconciles retained children and interrupts the execution without resuming it.
The main execution list shows the parent; its detail links to native artifacts.
No synthetic results report is created. Missing telemetry stays unavailable.

Suites, stacks and composed executions live in the local SQL store, accessed
only through the database worker. The store carries no version and no migration
step: at start the worker recreates any table whose layout fingerprint moved,
keeping every suite, stack, execution and receipt the current binary can still
read.
The baseline/candidate plans suites replaced are dropped; the executions they
ran stay, without a suite.

`e2e::dashboard::suites-list`, `suite-create`, `suite-update` and
`suite-delete` read and change suites; `stacks-list`, `stack-create`,
`stack-update` and `stack-delete` read and change stacks (`stack-create` copies
a stack or takes the YAML the stack sheet holds); `stack-preview` reads a
draft's YAML as a saved stack would, without saving it, for the sheet's Form
and rules; `stack-templates-list` reads the iii-hq/templates projects at a
revision (`main` by default), `iii-releases-list` the iii CLI's releases and
newest release candidate (or checks one version), and `worker-resolve` what
the iii registry resolves a worker to, each kept ten minutes; `credentials-list`,
`credential-set` and `credential-delete` read (names only) and change the provider credentials Docker executions receive, shown
below the stacks; `execution-cancel` stops an execution.

Run deterministic browser acceptance after building the dashboard and Rust binary:

```bash
pnpm exec playwright install chromium
pnpm test:profiles
```

This test uses a local fixture server and never calls a model. Rust coordination
tests materialize every profile, including the Capability and Evolution slots.
