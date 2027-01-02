# Harness E2E in the iii app

The worker's native app: the iii app (iPhone, iPad, Mac, Android) lists it in the engine's Home while
`harness-e2e` runs. It answers one question first, *did the latest change make the Harness better?*, and
keeps every detail one layer down:

| Layer | Page | What it shows |
|---|---|---|
| 0 | `root` | The latest release's verdict in one word, what moved, what would settle it; the setups, three numbers over the releases, what changed, what is running |
| 1 | `release` | One release against the one before, setup by setup, and the numbers over every release |
| 1 | `impact` | Any two executions: the verdict, how sure, the tests that moved, where the points went, cost and speed, what is different (with the commits) |
| 2 | `test` | One test on both sides: every run's criteria as a grid, each criterion's change, the score over time |
| 3 | `run` | One run: each criterion with the grader's reason, calls by worker |
| | `executions`, `execution`, `tests` | The lists, and one execution (compare it, run it again) |
| | `about`, `pick` | Modals: what a part means and the worker's own reasons; pick an execution |

One vocabulary everywhere, from the worker's verdict (`src/verdict.rs`): **Better**, **Worse**, **No change**,
**Not sure yet**, **Can't compare**. A number is coloured only when the verdict says it moved.

The app reads only cheap functions: `release-overview-get`, `executions-list` (by ids), `execution-verdict`,
`tests-list` and `test-history-get` (25 executions). It never calls `execution-get`. It observes
`e2e::dashboard::changed` to refresh, and *Run again* asks before it calls `execution-start` (real API keys).

## Develop

```sh
pnpm --dir native-ui install
pnpm --dir native-ui build      # type-check, bundle (dist/native.js, at most 256 KiB) and a smoke run
pnpm --dir native-ui test       # the pages in the SDK's test host, against demo data (test/data.ts)
pnpm --dir native-ui typecheck
```

`cargo build` builds the bundle when it is stale (`build.rs`) and embeds it; `src/native_ui.rs` registers
`e2e::native-ui` with the descriptor and serves the bundle. With `SKIP_NATIVE_UI_BUILD` (or
`SKIP_CONSOLE_UI_BUILD`, as the release does) and no `dist/native.js`, the worker builds without the app.

`vendor/native-ui` is the SDK, copied from `github.com/iii-hq/workers` (`packages/native-ui`, see its
`SOURCE`); it is not on npm yet.
