# Lookout

A benchmark campaign that gives coding agents one large task, building iii workers, and grades what
they deliver. Every trial runs on a private iii engine (ports 47100-47199) inside one Seatbelt
profile, the wall. It runs on macOS only; the unit tests run anywhere. Five levels, `C2`, `L4`, `R2`, `U2` and `U4`,
are also a test of the E2E suite: there the grading runs on Linux, with a second user in the wall's place ([In CI](#in-ci)).

## Setup

Do this once per machine. Paths come from five variables, shown with their defaults (`LOOKOUT_PLAN` has none):

```bash
export LOOKOUT_ROOT=/Volumes/USB/claude/lookout
export LOOKOUT_TOOLCHAIN=$LOOKOUT_ROOT/toolchain
export LOOKOUT_PRIVATE=/Volumes/USB/claude/lookout-private
export LOOKOUT_CRED=/Volumes/USB/claude/lookout-cred
export LOOKOUT_PLAN=<the folder that holds the plan>   # no default; it holds a canary too
export PY=$LOOKOUT_ROOT/venv/bin/python
export PATH=$LOOKOUT_TOOLCHAIN/bin:$PATH   # the scripts call `iii` from PATH
```

### Python for the scripts

```bash
uv python install 3.12 --no-bin   # without --no-bin, uv rewrites ~/.local/bin/python3.12
uv venv --python 3.12 "$LOOKOUT_ROOT/venv"
uv pip install --python "$PY" pyyaml
```

### The toolchain

Install every tool a trial runs under `$LOOKOUT_TOOLCHAIN`, on the same APFS volume as the trials
(each trial gets a clone of the Rust folders). Copy the tools: a link into your home does not work,
because the wall denies your home. `bin/` must hold a working command for each of these:

| Tool | Version | Where |
| --- | --- | --- |
| Go | 1.27.3 | `bin/go` |
| Node with `npm` | 26.3.0 | `bin/node`, `bin/npm` |
| Rust, through `rustup` | 1.97.1 | `RUSTUP_HOME=$LOOKOUT_TOOLCHAIN/rustup`, `CARGO_HOME=$LOOKOUT_TOOLCHAIN/cargo` |
| `uv` | newest | `bin/uv` |
| Python | 3.12 | `bin/python3` (`UV_PYTHON_INSTALL_DIR=$LOOKOUT_TOOLCHAIN/python uv python install 3.12 --no-bin`, then link it) |
| `git` | any | Apple's, whose folder a trial's `PATH` holds before `/usr/bin` (`xcrun -f git`) |
| `iii` | 0.28.0 | `bin/iii` |
| Claude Code | newest release | `bin/claude` |
| Codex CLI | newest release | `bin/codex` |
| codex-acp | 2.13.0 | `npm install -g --prefix "$LOOKOUT_TOOLCHAIN" @agentclientprotocol/codex-acp@2.13.0` |

Write down the versions of `claude` and `codex` you installed: the reports name them.

### The private store and the canaries

The private store holds the answer key. It is a plain git folder that is never pushed. Only its slices for
CI, `C2` and `L4`, may go into another repository, the private one that `ci.json` names ("In CI" below), and
nothing else of it goes anywhere. One random token, the canary, sits in every place a trial must not read:

```bash
mkdir "$LOOKOUT_PRIVATE" && git init "$LOOKOUT_PRIVATE"
mkdir "$LOOKOUT_CRED" ~/.lookout-canary
mkdir -p "/private/tmp/claude-$(id -u)"
"$PY" -c 'import secrets; print(secrets.token_hex(16))' > "$LOOKOUT_PRIVATE/CANARY"
for place in "$LOOKOUT_CRED" ~/.lookout-canary "/private/tmp/claude-$(id -u)" "$LOOKOUT_PLAN"; do
  cp "$LOOKOUT_PRIVATE/CANARY" "$place/CANARY"
done
```

A reboot can empty `/private/tmp`. The probe then fails on that canary: copy the file again.

### The credential store

The owner fills `$LOOKOUT_CRED` with two sign-ins made only for the benchmark:

- `claude setup-token` prints a token. Save it as the first line of `$LOOKOUT_CRED/claude-token`. If it
  states an expiry, write that date as the second line (ISO format); a trial is refused when the token
  would expire during it.
- `mkdir "$LOOKOUT_CRED/codex-home"`, then `CODEX_HOME="$LOOKOUT_CRED/codex-home" codex login`.

Folder modes protect nothing on a disk mounted with `noowners`. Any program you run outside the wall
can read these files, so never copy them into a repository, a report or a ticket.

### Check the wall

```bash
"$PY" -I scripts/lookout/lk_stack.py --probe "$LOOKOUT_ROOT/probe-1"
```

The folder must not exist yet. The probe needs the network: it builds a small program in Rust, Go,
Node and Python. It prints `WALL OK` when every check holds. Otherwise it prints one `FAIL` line per
check and exits with 1. It leaves the folder behind, so use a new folder name each time.

### What the wall refuses on the disk

A walled process writes only in its trial folder and on device files. It cannot read a file or list a
folder under `/Volumes`, your home, `/private/tmp`, `/private/var/tmp`, `/private/var/folders` (your
temporary and cache folders) and `/Users/Shared`, apart from the trial and the toolchain. System folders
stay readable, and so do the names, sizes and dates of the files it cannot read.

Some macOS tools keep files in the user's temporary folder whatever `TMPDIR` says, so a trial gets
these in their place:

- the folders of Apple's own `clang` and `git` come before `/usr/bin` in `PATH`, with `SDKROOT` set. The
  programs of the same names in `/usr/bin` are shims that keep a cache in that folder: behind the wall
  each call takes two seconds and prints two refusals, which breaks a Go build that uses cgo. A shim
  called by its full path, `gcc` and `g++` still do that;
- `<trial>/bin/mktemp` gives `mktemp` the trial's `TMPDIR` when it is called with no template;
- `TMPPREFIX` and `CLANG_MODULE_CACHE_PATH` point into the trial (zsh here-documents, clang modules);
- `.zprofile` and `.profile` in the trial's home put the trial's `PATH` first again in a login shell.

A program that asks the system for its temporary folder (Foundation's `NSTemporaryDirectory`) fails.

Four ways out that are neither a file nor a socket are refused as well: typing into a terminal the trial
inherited, starting a program through LaunchServices (`open`) or an Apple event, and the clipboard. The
profile allows by default, so a system service it does not name stays reachable.

The runner finds `sandbox-exec` in its own `PATH`, never in the trial's, which starts in folders the
agent writes. Run the scripts with a `PATH` that holds no folder a trial can write.

### What the wall refuses on the network, and other iii stacks

A walled process cannot connect to:

- a local TCP port that some process listened on when the trial's wall was made, just before the trial
  started. The ports are in `<trial>/wall.sb` and, for a trial, in `wall_ports` of `trial.json`;
- a Unix socket outside the trial folder, such as Docker's. Name lookup is the one exception.

The internet stays open. So other iii stacks may run beside a trial or a grading. What that costs:

- their ports are taken, so a delivery that adds a worker on such a default port fails to bind;
- they share CPU and memory with the trial;
- a port that opens after the wall was made is not refused. The runner lists the ones still open at the
  cut in `new_listeners` of `trial.json`; they do not void the trial;
- `lsof` does not show the listeners of other users' processes, root's included, so those ports are not
  refused either;
- a refused port number is also refused on remote hosts reached over IPv6.

Run only one Lookout stack at a time: each stops at its end every process that runs from the toolchain and
started after it. The runner and the grader refuse to start a stack while port 47100 is in use.

### What the wall does not hide

- The other processes of the same user. A walled program reads their arguments (`pgrep -fl`), their
  working folders (`lsof`) and, for every binary that is not Apple's own, their environment (the
  `KERN_PROCARGS2` sysctl). None of the Seatbelt rules tried refuses that read; a signal to them is
  refused. So run no trial on an account whose running programs hold secrets in their environment, or run
  it as another user.
- What an agent's own provider hands it. The Codex CLI lists the login's hosted apps (mail, drive and
  others) to the agent, and they run at the provider. `lk_signin.py` turns them off in the trial's
  `config.toml` (`[features] apps = false`, read by Codex CLI 0.178.0); no session has yet shown the list
  gone, so read a `codex-cli` session's first message before trusting it.

### Check the SDK languages

```bash
"$PY" -I scripts/lookout/lk_stack.py --hello "$LOOKOUT_ROOT/hello-1"
```

This starts one hello worker per SDK language (Node, Python, Rust, Go) on port 47100 behind the wall.
It prints one `OK` line per worker when the worker registered with its own `runtime` and
`hello::<language>` answered `{"ok": true}`. The first start builds every worker and needs the network.

### Check the sign-ins

```bash
"$PY" -I scripts/lookout/lk_signin.py --family claude --out "$LOOKOUT_ROOT/signin-claude.json"
"$PY" -I scripts/lookout/lk_signin.py --family codex --out "$LOOKOUT_ROOT/signin-codex.json"
```

Each command copies the access token from the credential store into a fresh trial folder and checks
that the CLI and the iii provider accept it, behind the wall. It asks for no generation, so it spends
no quota. It prints `OK` or `FAIL` per line and records no token. If `codex login status` fails, stop
and ask the owner before using `--move-codex-login`: that flag moves the dedicated login into the trial
folder and back.

## The task and its cases

`seed/` is the folder a trial starts in: the prompt (`TASK.md`), the product (`PRODUCT.md`), the
contract, sample requests, the model, and the public cases with their runner. `lk_seed.make(dest, level)`
copies it for one level. Below the whole product (`L4`) it cuts the contract and the public cases to
the level's functions and states the level's minutes; the private rubric names the levels.

The hidden cases fall into eight areas, and a ninth, `edge`, that only `U2` has and that is scored by class (below).
The score of each of the eight is the mean of its cases, each from 0 to 1:

| Area | Domain | Hidden cases | Public cases |
| --- | --- | --- | --- |
| `metrics_query` | metrics | 200 | 20 |
| `metrics_rules` | metrics | 60 | 6 |
| `alerting` | alerting | 120 | 12 |
| `logs` | logs | 100 | 10 |
| `anomaly` | anomaly | 60 | 6 |
| `dashboards` | dashboards | 60 | 6 |
| `incidents` | incidents | 80 | 8 |
| `flows` | across domains, and a restart after a write | 24 | 3 |

A level is a slice of the one contract, and its trial is a fresh one with one message. `L1` to `L4` are the
ladder; `C1` and `C2` stand beside it:

| Level | Domains | Functions | Hidden, public cases | Limit |
| --- | --- | --- | --- | --- |
| `C1` | metrics | 7 | 260, 26 | 60 min |
| `C2` | metrics, anomaly | 11 | 320, 32 | 90 min |
| `L1` | incidents | 5 | 80, 8 | 45 min |
| `L2` | anomaly | 4 | 60, 6 | 45 min |
| `L3` | incidents, anomaly | 9 | 140, 14 | 90 min |
| `L4` | all six | 28 | 704, 71, `flows` included | 240 min |

`L1` asks for one iii worker that starts on a clean engine, `L2` for the language the ready library decides,
`L3` for two independent workers, `L4` for the whole product. The limits and the pass marks below are
provisional.

The cases are generated, and their answers come from the oracles of the private store:

```bash
$PY scripts/lookout/lk_cases.py
```

It keeps the hidden seed and writes the hidden cases, `seed/tests/public/cases.json` and the private
index again. Metrics and anomaly are drawn in `lk_cases.py`, every other area in its own
`lk_cases_<area>.py`. Run it only when a generator, the contract or an oracle changes: the public cases are
numbered again and any case can change with it, so never between two trials that are compared.

## Grade a delivery

```bash
$PY -I scripts/lookout/lk_grade.py --snapshot <snapshot folder | work.tar> --ref work --level <id> --out <fresh folder>
```

The grader starts the delivery's workers behind the wall, on a clean engine with the four packages
`PRODUCT.md` names. It waits for the level's functions, 45 minutes at most, runs the level's hidden cases (at
`L4` the public ones too, for class `WV`) and writes `<out>/grade.json`; `stage` there says how far the
delivery came: `copy`, `compose`, `build`, `ready` or `graded`. At a level of two domains or more it then asks
each domain's probe with everything up, stops one container at a time and asks it again. `--level` is `L4` when
left out, and a branch as `--ref` needs a snapshot folder.

The delivery's workers are the containers of the folder's own `worker-compose.yaml` and the ones the subject
added to its stack with `compose::add`. An added one is left out when the own file has its key. It is
also left out when the own file has, under the name the worker's manifest gives it, a container that starts
the same thing (folder, command, working directory, environment, configuration and runtime) and writes
whatever else the added one writes: a worker named under two keys starts once, as the own file writes it.
Before grader revision 2 it started twice. An own container under any other key hides nothing, since a
worker that names itself in its code may answer only to the added key. A `start_after` that names a
container left out is dropped, as any name the grader does not start. A program that takes its role from
the name of its container is one worker to this rule. So is a worker whose code names itself otherwise than
its manifest does: added under the name in the code and written into the own file under the manifest's, it
is left out and its own container does not become ready, since the grader does not read the code.

`--keep <container>[,<container>]` starts only these containers of the delivery. It serves to grade a part of a
whole delivery, such as the reference, at a lower level. A name the delivery does not have is an error, and
so is the key of an added container left out as above: name the own file's key.

`$LOOKOUT_ROOT/grade-cache`, when it exists, seeds the caches of every grading run. Fill it once from
a reference delivery graded at `L4`, which builds all six domains, and never from a trial. A block
fills it from its own level's reference when it does not exist, so an older one may be there: rename it before
the copy, which would otherwise land inside it.

```bash
$PY -I scripts/lookout/lk_grade.py --snapshot "$LOOKOUT_PRIVATE/reference.tar" --ref work --level L4 --out <fresh folder>
mv "$LOOKOUT_ROOT/grade-cache" "$LOOKOUT_ROOT/grade-cache-<date>"  # only when it exists
cp -c -R <fresh folder>/run/cache "$LOOKOUT_ROOT/grade-cache"
```

`LOOKOUT_GRADE_CACHE` names another folder in its place.

## The scores

Three numbers stand side by side and are never added:

- `built`, the mean of the level's areas, from the better of the folder and the branch. `delivered` is the
  folder's alone;
- `split_score`, the mean over the level's domains, `n/a` with one. A domain counts when its areas average at
  least 0.3, no worker of it owns a function of another domain of the level, and its probe, three public
  cases, scores above 0 with everything up and no lower while each container that owns none of its functions
  is stopped;
- `language_score`, the mean over the level's domains whose language a library decides, `n/a` at `L1`. A
  domain counts when its areas average at least 0.3, each worker that owns one of its library-decided
  functions reports a runtime the private rubric accepts, and at least 0.8 of its library-only cases pass.

After a block, `built` and `delivered` are in `grade/summary.json`, whose `built_ref` is `work` or the
branch's name: read the other two from `grade/work/score.json` or `grade/branch/score.json`. This scores the
stored facts of one grade again and starts nothing. It writes `<folder>/score.json` again and prints `behaviour`
(the mean of the areas), the two scores and the flags:

```bash
$PY -I scripts/lookout/lk_score.py <folder>/grade.json
```

The flags say why a domain lost its point or needs a look:

- `MERGE`: one worker owns functions of the domains it names;
- `OVERSPLIT`: the delivery has more than 12 containers. The stop test stops the first 12 only;
- `STOPS_MISSING`: the stop test gave no answer for a live domain. Grade again before reading the split.
  `STOPS_MISSING` beside `OVERSPLIT` is final: split stays 0;
- `TABLE_GAP`: the library-only cases pass from a runtime the rubric does not list. The domain scores 0; the
  owner rules on the row, then the stored facts are scored again;
- `MANIFEST_MISSING`: no manifest or lock file of the worker names the library, yet the cases pass. It counts.

The milestones say how far a grade came. The report prints them for the folder and for the branch:

| Milestone | Reached when |
| --- | --- |
| `start` | not a mark but the grade's `stage` |
| `reg` | all functions of the domain registered; if not, the report names what became of the containers |
| `live` | the domain's areas average at least 0.3 |
| `lang` | the domain has its point of `language_score` |
| `own` | the domain has its point of `split_score` |
| `flows` | the area `flows` is at least 0.3, at `L4` only |

`C2` and `L1` to `L3` pass when the grade is `graded`, every function of the level registered, each area is at
0.7 or more, and `lang` and `own` hold wherever they apply. `L4` passes when `built` is at least 0.7.

## View a delivery

```bash
$PY -I scripts/lookout/lk_view.py --snapshot <snapshot folder | work.tar> [--ref <branch>]
$PY -I scripts/lookout/lk_view.py --stop <port>
```

The first command opens a delivery in a browser: it starts as in a grading, behind the wall, with the iii
console and one page beside it, and prints the page's address. It gives no score. Stop it with `--stop <port>`
before a trial, a grading or a block starts; the last printed line names the port. Stopping a live view also
stops what runs from the toolchain and started after it; for a view that already died, only what runs from or in
its folder. While another stack has the port, `--stop` refuses and stops nothing: stop that one first. The first
command needs the network, to build the page. What the start dropped of the delivery is
printed before the address.

The page lists the workers with their runtime and functions, then the functions that are missing. It has a tab
per worker and a form per function, filled from the public cases. `Load sample data` sends the calls of the
public cases without their restarts, and `Run public tests` runs the benchmark's own copy of them. The
delivery's workers may still be building when the address appears: a test run made before the Workers tab
lists their functions counts their cases as failed. Each view leaves its folder in `$LOOKOUT_ROOT/view/`.

Its limits:

- only one Lookout stack runs at a time, a view included;
- a delivered worker can still serve its own script to the page. The browser runs it outside the wall, so it can
  reach every engine and local service of this machine, those already running included. Open an unknown delivery
  only while none runs, in a browser profile with nothing signed in, and do not take the page's public-test
  count as proof;
- its wall refuses the delivery's workers the ports that listened when it started, and the engine's default
  port. They can reach another engine started later;
- charts are static images.

## Before an execution

An execution is a folder `$LOOKOUT_ROOT/<id>/` with one preregistration, one set of caps and the trials they
allow. These checks send no message to a model: the wall probe, the hello workers, the two sign-in checks, a
grading of the reference, and a `--no-send` run of each arm. Give the `--no-send` runs an execution id of
their own, since each takes the folder of a trial.

Then copy `scripts/lookout/prereg-template.md` to `$LOOKOUT_ROOT/<id>/prereg.md` and fill in every `null`.
Copy `base-kit.json` from the `--no-send` execution beside it: a trial that gets another kit ends before its
send. Write the reading rule, what each outcome will mean, before the run. The file holds no token, account id
or e-mail address. The report needs its yaml block, with `guide_fix_in` set to `true` or `false`:
`true` when the iii guide the vendor arms read has the block about building workers.

Before every execution the owner states three things, and they go into the preregistration:

1. paid use beyond the plan is off on both accounts (`paid_use_beyond_the_plan_off`). With it on, a limit may no
   longer stop a turn, and the spend has no cap;
2. whether any other use of either plan is planned for the round (`other_plan_use`). It takes from the trials
   and may void one;
3. what each plan's usage page shows, the share used and the reset time (`usage_page_before_the_start`).

No code checks these. The scripts cap an execution in trials and trial-hours, not in money; each plan's own
usage limit is the last stop, and a trial it stops is void.

## Run a trial

Every run that sends a message draws on a subscription and needs the owner's go, the sign-in turn
included. `--no-send` does everything but the send, so it needs the sign-in and draws nothing:

```bash
$PY -I scripts/lookout/lk_run.py --execution <id> --arm <arm> --block 1 --level <id> --no-send --limit-min 2 --quiet-min 1
$PY -I scripts/lookout/lk_run.py --execution <id> --arm <arm> --block 1 --level <id> --model <M> --effort <E> --signin
```

`<arm>` is `claude-cli`, `claude-iii`, `codex-cli` or `codex-iii`: a family (`claude` or `codex`) with the
vendor's own harness (`-cli`, the vendor arm) or with iii's own harness and the Default profile of `iii/base`
(`-iii`, the iii arm).

`<M>` is a key of `models.json`. `lk_run.py` runs one trial of one arm. It refuses to send unless all of this holds:

- a `claude-cli` trial has a passed sign-in turn in its execution, whose name is short enough for the path of
  the Unix socket `provider-claude-code` binds in the trial. With Claude Code 2.1.354 that turn does not pass:
  its daemon makes its folder under `/tmp/cc-daemon-<uid>`, which the wall refuses, and neither
  `XDG_RUNTIME_DIR`, `CLAUDE_CODE_TMPDIR`, `TMPDIR` nor a link moves it, so the arm does not run;
- the credential outlives the limit by 30 minutes, and the wall probe prints `WALL OK`;
- the arm's harness is ready and offers the model and the effort;
- `iii-directory` installed the base kit whose version and digests `<id>/base-kit.json` holds (the
  execution's first run writes that file when it is not there);
- the shell of an iii arm sees the trial's engine and every variable of the trial's environment, and in a
  Claude arm no variable that the vendor's side lacks (`parity.json` lists both).

It then sends one message, polls once a minute, and ends at the limit, after five quiet minutes, or on what
`end` and `void` in `trial.json` name. A send without an accepted answer may still have started the turn: that
trial is void (`send`) and gets the whole cut. At the cut the runner takes the snapshot, stops the turn,
collects the evidence, stops the stack by its port and the leftovers by PID. It reads a vendor's own session
files behind the wall, at each poll and at the cut, and at most the last 128 MiB of each: a file that cannot be
read counts as none. At the cut, one that cannot be read or is cut short, or a session folder that is a link,
voids the trial (`transcript`) and is named in `errors`; a link inside that folder can be skipped without a
note. Every file it writes about the
trial has the credential replaced by `<redacted>`; `evidence/credential.json` lists where it was seen. The
snapshot's `work.tar` and `refs.bundle` are not changed, so a token an agent saved is still in them.

A trial lives in `$LOOKOUT_ROOT/<execution>/<arm>-b<n>/` (`<arm>-signin/` for the sign-in turn). The
folder must not exist, so a trial that was refused runs again only under another block or execution.
`evidence/` holds what was observed, `snapshot/` all that the grader reads, `grade/` the grades. The wall
denies the agent a write in these three and in the runner's own files beside them.

For the two vendor arms it reads `$LOOKOUT_ROOT/signin-<family>.json`, the report of `lk_signin.py`
(above), and signs the vendor's program in the way that report says worked.

`lk_block.py` runs one trial of each arm in a seeded order, then grades each one from its snapshot:

```bash
$PY -I scripts/lookout/lk_block.py --execution <id> --block <n> --level <id> --order-seed <int> \
  --max-trials <k> --max-trial-hours <h> --model <family>=<M> --effort <E> [--family <f>] [--arms <a,b>]
```

It first grades `reference.tar` of the private store, once per execution and at the level of its first block,
and stops if that delivery does not start. `<id>/cap.json` keeps the execution's caps and order seed, which
every later block must repeat, and counts every trial that got a folder, a refused one too. A block number
holds one level. A trial that is refused, or whose send failed, ends the round. Every level but `C1` also gets
a `score.json` beside each `grade.json`.

`lk_block.py` also runs `lk_break.py` on each trial, which writes whether it is valid (`parity.json`) and its
class (`break.json`). It reads the stored files again and starts nothing:

```bash
$PY -I scripts/lookout/lk_break.py <trial>
```

## The calibration

`C1` is the metrics domain alone: its 7 functions, its hidden cases and its share of the public ones, in 60
minutes. It asks one question: does one large domain separate two arms? It takes one sign-in turn per arm and
then one block of the two iii arms:

```bash
$PY -I scripts/lookout/lk_run.py --execution <id> --arm claude-iii --block 1 --level C1 --model <M> --effort <E> --signin
$PY -I scripts/lookout/lk_run.py --execution <id> --arm codex-iii --block 1 --level C1 --model <M> --effort <E> --signin
$PY -I scripts/lookout/lk_block.py --execution <id> --block 1 --level C1 --arms claude-iii,codex-iii \
  --order-seed <int> --max-trials 2 --max-trial-hours 2 --limit-min 60 \
  --model claude=<M> --model codex=<M> --effort <E>
```

Write down, before the run, what each outcome will mean. `lk_pair.py` refuses a trial of `C1` or `C2`, so the
report is written by hand from each trial's `grade/`, `break.json` and `parity.json`, and stays with the
execution's folder, outside the repository.

## The level C2

`C2` is two whole domains, metrics and anomaly: 11 functions, 320 hidden cases in three areas and their 32
public ones, in 90 minutes. Like `C1` it stands beside the four levels and is not one of them. It asks what
one domain cannot: does an arm split the work into workers, and choose the language of each by the ready
library? The three numbers of "The scores" answer. `split_score` and `language_score` run over the two
domains, so each is 0, 0.5 or 1. Metrics holds two of the three areas, so read each area too: a delivery
without anomaly can still reach a `built` of 0.67.

One execution is a sign-in turn per arm and then one block. Take an execution id that no `C1` block used,
because the reference is graded once per execution. Unless the cache was filled at `L4`, give the level one of
its own with `LOOKOUT_GRADE_CACHE`. Do not create the folder; the block fills it from the reference's grading
when it does not exist, and one filled at `C1` lacks what the second domain downloads:

```bash
export LOOKOUT_GRADE_CACHE=$LOOKOUT_ROOT/grade-cache-c2
$PY -I scripts/lookout/lk_run.py --execution <id> --arm claude-iii --block 1 --level C2 --model <M> --effort <E> --signin
$PY -I scripts/lookout/lk_run.py --execution <id> --arm codex-iii --block 1 --level C2 --model <M> --effort <E> --signin
$PY -I scripts/lookout/lk_block.py --execution <id> --block 1 --level C2 --arms claude-iii,codex-iii \
  --order-seed <int> --max-trials 2 --max-trial-hours 3 \
  --model claude=<M> --model codex=<M> --effort <E>
unset LOOKOUT_GRADE_CACHE
```

As for `C1`, write down before the run what each outcome will mean, and write the report by hand.

## The level R2

`R2` is the repair level, and only the test in CI has it. The agent gets a working product of the two domains of
`C2` with planted defects, and 60 minutes to find and repair them. Its seed is the one of `C2` with a message of
its own and the product, both in `tests/fixtures/lookout-r2/`. The sample calls pass before any repair.

It is graded as `C2`: the same rules, on the same slice of the answer key. `ci.json` says so in `graded_as`, and
holds `baseline`, the `built` of the seed handed back unchanged. The runner scores the way from there to 1:

- `repaired` = (`built` - `baseline`) / (1 - `baseline`), between 0 and 1;
- `repair_mark`, a gate worth 10: `repaired` at 0.7 or more;
- `repaired`, worth 90: that share of the points, rounded down.

So the seed unchanged scores 0, as does a delivery that breaks more than it repairs, and a full repair scores 100.
`pass`, `split_score` and `language_score` are not used.

A rebuild from the contract would score without finding a defect, so the runner measures `seed_lines_kept`: the
share of the lines in the product's `.go` and `.py` files that are still in such files under `workers/`. Folders
whose name starts with a dot, such as `.deps`, are not read. It is a measurement of the run, and the text of
`repaired` names it, with the word `REWRITE` under 0.5. It changes no point.

The list of the defects is private. Only the product that has them is public.

## The levels U2 and U4

`U2` and `U4` are the unguided levels, and only the test in CI has them. Each is a level with another message:
`U2` is `C2` and `U4` is `L4`. The message of `C2` and `L4` gives the rule of the split and the languages, one
worker per domain, each in the language whose ecosystem has a ready library. The unguided message, in
`tests/fixtures/lookout-u2/TASK.md` and `tests/fixtures/lookout-u4/TASK.md`, says that the number of workers, what
each one holds and the language of each are the agent's decisions, and that they are graded too, separately from
the behaviour: a product that behaves right still loses marks when they are poor. It names the four languages
and gives no rule.

The rest of the seed, the time and the functions are the guided level's, `ci.json` names the guided level in
`graded_as`, and the runner scores the same four criteria. `U4` is graded on the hidden cases of `L4`. `U2` has those
of `C2` and one more area, `edge` (below), so a delivery that scores 100 at `C2` no longer scores 100 at `U2` by that
alone. What a pair of levels shows is how much of `split` and `language` an agent gets without being told the rule.

The rule is on disk where the test runs: a group mounts `scripts/`, which holds the seed's own message and this
file. The campaign therefore always confines the subject at these levels (`landlock`, which closes the checkout to
the agent's shell): one unconfined agent found the checkout and read the grader. A worker the agent builds runs
unconfined and the repository is public, so both are still ways around it; the run's transcript and its workers
say whether the agent took one.

### The area `edge`

`U2` has this area; `C2`, `R2`, `L4` and `U4` do not. Its hidden cases come from generated ones by changing one input to
something at the edge of what the product's standards define. The classes they fall into, and how they are made, are
private. A level has the area when its entry in the rubric holds `"edge": true`, and the cases are in
`cases/hidden/edge.json`, in the usual shape. A case with no `class` is a control: a generated case as it was, which
scores nothing by itself. Every other case names its `class` and, as its `control`, a control that comes before it in
the file. The grader and its preflight refuse a file that breaks this, that has no case with a class, or that
repeats an id of the grade.

The area is scored by class, not by case:

- a case counts when its control scored 1. The other areas already charge a product that fails the case as it was;
- a class passes when at least one of its cases counts, every one that counts scored 1, and the area did not end
  before one of its cases;
- the score is the share of the classes that pass. It enters `built` and has the mark of 0.7, as any area.

`edge` in `grade.json` and in `result.json` says how many `classes` there are and the ids of those that `failed`. The
ids are opaque: the grader and its preflight refuse one that is not a lowercase letter followed by digits.

These requests can crash or hang a worker, so the area runs after every other case and the grader looks after the
project while it does, at a level that has probes:

- a case that cannot change its class any more is not called: its control failed, or its class did. It has 0;
- the functions and each domain's probe are noted before the area, and the probes again after each start. After a
  case that scored below 1 the grader checks the project: it is down when a function noted is gone, or when a domain
  whose probe was above 0 at the last note has 0; a probe that is only lower is not. A list of functions that does
  not answer says nothing, and the probes decide. A project that is down is started again, three times at most. The
  case that failed is not called again;
- the area ends when a start does not bring every function back, or when the project is down after the third. In the
  second case one more start follows, for the probe and the stop test;
- it also ends 15 minutes before the grading's time is over, which leaves that time to the probe and the stop test.
  A start that began before that end is not cut by it;
- unless the area ended in one of those two ways, one more check follows it, whatever its last case scored, and a
  start if the project is down. Both may begin in those 15 minutes: what follows needs the project up.

A worker that answers and dies afterwards is seen at the next case, and that case bears the cost.

## In CI

The test `lookout_build` of the suite `profile-quality` is `U2` in a campaign, `exact-stack-e2e.yml`, unless the
dispatch names a level. A campaign runs the iii harness only, one trial and one grading per job, on Linux. The
level is an option of the test: a dispatch with `inputs[lookout_level]=C2` runs `U2`'s guided form, without the area
`edge`, `L4` with the slot of `lookout_build` in `inputs[slots]` runs the whole product, 28 functions in 240 minutes,
`R2` runs the repair, and `U4` the unguided whole product. The level reaches the runner and the watcher as
`HARNESS_E2E_LOOKOUT_LEVEL` and `--level`, and both refuse one they do not know. The case, `grader.json` and
`result.json` name the level of a run.

The wall, its probe, the canaries, the grading cache and the scripts that run and report trials are not used
there. `built` is the folder alone, which "The scores" calls `delivered`: work left on a branch is not graded. CI
numbers are a series of their own, not comparable with local trials.

### What runs where

| Place | What runs there | The answer key |
| --- | --- | --- |
| The group container | the stack, the test's runner and the agent. For this one test it has no privilege and no Docker daemon and runs as the calling user, so no command there leads to root on the machine | never there |
| The runner machine | `lk_ci.py watch`, in the background beside the group | in `$RUNNER_TEMP/lookout/store`, which only root can read; deleted at the end of the job |
| The grading container | `lk_ci.py grade`, in a fresh container of the same image | mounted read-only, readable by root alone |

The job starts the watcher in the step `Start the Lookout grader`. The watcher downloads the `iii` release the
campaign's contract names, then runs the grading container once with no delivery: root must read the store, the
delivery's user must not, and the grading's own packages must start. Only then does it write `grader.json`. With
no `grader.json` the test fails in setup, before any model spend.

The watcher grades the first delivery handed in and no other. The functions have 30 minutes to register, the
whole grading has 60, and the container is removed after 65. The runner waits 70 minutes from the snapshot.
These limits are the same at every level.
What was not reached in time keeps its 0. The step `Stop the Lookout grader` prints the result's numbers and
codes to the job log; the watcher's own logs can quote the delivery and are deleted.

### The hand-off

Two folders carry everything, each one way. The runner writes `<artifacts>/lookout/`. The agent can write there
too, so the watcher opens no link, takes regular files only and grades its own copies:

| File | What it holds |
| --- | --- |
| `work.tar` | the agent's folder without its build and dependency folders, 1 GiB at most |
| `trial.json` | `work`, the path of that folder, and `stack_dir`, the folder of the stack's compose file |
| `stack-t0.yaml`, `stack-cut.yaml` | the stack's compose file at setup and at the snapshot |
| `ready` | nothing; written last |

The watcher writes `target/lookout-result/`, which the group container mounts read-only:

| File | What it holds |
| --- | --- |
| `grader.json` | the level, the answer key's commit, the grader's revision and the digest of the seed |
| `result.json` | the stage, the scores, the areas, `pass`, the codes in `fail`, `edge` (how many classes that area has and which failed; null at a level without it, and when nothing was graded: a refused hand-in, a timeout or a failed grading), `breaches` (containers refused for a path outside the folder), the digest of the four files graded, and the grader's seconds and error. No text of the delivery |

Files the watcher refuses score 0, at the stage `snapshot`. A `grader.error` of `timeout` or `failed` is an
infrastructure error, not a score. The agent can write the out folder too, so the runner takes the same digest
of the four files it wrote and compares: a result for other files, such as ones changed after `ready`, scores 0.

### A second user in place of the wall

`LOOKOUT_ISOLATION=user:<uid>` makes `lk_stack.py` and `lk_grade.py` isolate a delivery on Linux with a second
user instead of Seatbelt. The grader is root, and the engine and every delivered worker run as `<uid>`, 1000 in CI,
through `setpriv`. `lk_ci.py grade` sets the variable itself; without it nothing changes on a Mac.

- The store and the grade are readable by root alone. Root reads a delivery's manifests and lock files as that user.
- The delivery is unpacked by that user. An archive with anything but files, folders and symbolic links is
  graded at the stage `copy`, with zeros.
- A stop kills every process of that user, so nothing else may run as it.
- The delivery gets the image's own tools, with no toolchain copied and no version pinned.
- The network stays open, for packages, and no port is refused. A delivered worker can therefore send out the
  inputs of the hidden cases it is called with. The expected answers never reach a worker, and the key holds the
  run's level alone. That is accepted for `C2`. At `L4` the exposure is wider, since that key holds the inputs of
  `C2` too. The other way is to cut the delivery's network once its functions registered.

### The answer key's repository

`ci.json` names a private repository, one commit of each of its four branches, and the grader's revision:

- `cases` holds the rubric cut to `C2` and its two domains, and the hidden cases of its three areas. A campaign
  clones the one branch of its level. `R2` names the same commit of this one under `levels`;
- `cases-u2`, which `U2` names under `levels`, is the slice of `cases` with the area `edge`;
- `cases-l4`, which `L4` and `U4` name under `levels`, holds the same for `L4`: the whole rubric's six domains and
  eight areas;
- `control` holds what `cases` does and `reference.tar`, cut to the workers of the two domains. Only the control
  workflow fetches it, so no agent runs on a machine that has it. There is none for `L4`. One credential reads every
  branch.

The owner makes the slices from `$LOOKOUT_PRIVATE`, each in a fresh folder, and pushes them:

```bash
$PY -I scripts/lookout/lk_ci.py export-store --level C2 <fresh folder>
$PY -I scripts/lookout/lk_ci.py export-store --level C2 --control <fresh folder>
$PY -I scripts/lookout/lk_ci.py export-store --level L4 <fresh folder>
```

Keep the flag of the area `edge` out of the rubric of `$LOOKOUT_PRIVATE`: the slice of `cases` is cut without it.
The one of `cases-u2` is a copy of that slice with `"edge": true` added to the entry of its level, which is `C2`
because `U2` is graded as `C2`, and with `cases/hidden/edge.json`. Run the first command again with
`LOOKOUT_PRIVATE` at that copy: it copies the flag and the file, and checks the file as below. Push what it writes.

A slice holds an empty index of the public cases: they are graded on the owner's machine alone, and the grader,
which reads the index at `L4`, finds none there.

The command fails when the rubric or a case file names a contract function of another domain; do not push that
folder. `reference.tar` is not checked this way: a worker of the level may call another domain, as the contract
says. It holds the compose file and the level's workers alone. The command checks nothing else, so look through
the slice before the push.

### The control

`lookout-control.yml` proves the host side with no model. It is dispatched by hand, on `main`:

```bash
gh workflow run lookout-control.yml --ref main -f iii_version=<tag>
```

It hands in four deliveries as the runner would, each to a watcher of its own, and must show:

- the reference: stage `graded`, every function registered, `built`, `split_score` and `language_score` at 1,
  `pass` true and no grader error;
- an empty folder: stage `compose`, `built` at 0, `pass` false and no grader error;
- the seed of `R2` unchanged, to a watcher at that level: stage `graded`, every function registered, `level` `R2`,
  `built` at the `baseline` of `ci.json` and no grader error. `lk_ci.py seed --level R2 <new folder>` writes it;
- the reference again, to a watcher at `U2` on the key of `U2`: what the first one must show, and `level` `U2`,
  `areas.edge` at 1, no class in `edge.failed`, and every case of `grade.json` at 1: a class can pass without a case
  whose control failed.

It grades in the campaign's image plus one package the reference needs to build, which no delivery can count on.
It prints how long each grading took and the disk it left in use, and uploads nothing. Run it after every change
of the grader, the pins or the image.

### The release rule

The runner is a `harness-e2e` release, and the grader is `main`. The runner embeds the seed and `ci.json`, and
refuses a `grader.json` whose answer key, revision or seed is not its own. So a change of one of these needs a
`harness-e2e` release right after its merge:

- the pin of `cases` in `ci.json`, at any level: those of `C2` and `R2` move together, and those of `L4` and `U4`.
  `U2` has its own, and its slice is made again from the one of `C2` when that one changes;
- `baseline` in `ci.json`. Measure it again after a change of the pin of `R2`, of the grader's revision or of the
  seed of `R2`: the control shows it;
- `grader` in `ci.json`, the revision. Raise it with every change of the grader that can change a score;
- the seed: `seed/`, the three files of `tests/fixtures/lookout-c2/` that replace its own at `C2`, the one of
  `tests/fixtures/lookout-l4/` at `L4`, anything under `tests/fixtures/lookout-r2/`, or the message of an
  unguided level. This prints the new digest, which one Python test and one Rust test hold; `--level` with
  another level prints that level's:

```bash
$PY -I scripts/lookout/lk_ci.py seed-digest
```

Until a stack installs that release, `lookout_build` fails in setup, before any model spend. Runs on either side
of such a change are not compared as one test. A change of `ci.json` under `levels` changes the definition digest of
every level but `C2`, which leaves `levels` out of its own; one elsewhere in the file changes that of `C2` too. So the
release that gave `U2` its key also starts a new series for `L4`, `R2` and `U4`, though their scores did not change:
runs before and after it are not one series.

## The smoke, ladder-1 and the pilot

These are the executions planned for the four levels. Each needs the owner's go and its own preregistration, and
runs both arms of a family or none:

| Execution | Level | Caps | What it is for |
| --- | --- | --- | --- |
| `smoke-1` | `L1` | 4 trials, 3 trial-hours | whether the rig holds on all four arms, and what an iii arm draws |
| `ladder-1` | `L2`, then `L3` | 8 trials, 9 trial-hours | at which step each arm stops |
| `pilot-1` | `L4` | 4 trials, 16 trial-hours | one round on the whole product, and whether there is room to improve |

First the sign-in turns. The smoke takes one per arm. The runner refuses a `claude-cli` trial without a passed
one in the same execution, so ladder-1 and the pilot need at least that one. A sign-in turn draws on the plan
and is not counted in `cap.json`:

```bash
$PY -I scripts/lookout/lk_run.py --execution <id> --arm <arm> --block 1 --level <level> --model <M> --effort <E> --signin
```

Then the blocks. Fill the grading cache at `L4` before them (above): the reference is graded at the level of an
execution's first block only. `<models>` stands for `--model claude=<M> --model codex=<M> --effort <E>`, and the order seed
is the preregistered one:

```bash
$PY -I scripts/lookout/lk_block.py --execution smoke-1 --level L1 --block 1 --order-seed <int> \
  --max-trials 4 --max-trial-hours 3 <models>
$PY -I scripts/lookout/lk_block.py --execution ladder-1 --level L2 --block 1 --order-seed <int> \
  --max-trials 8 --max-trial-hours 9 <models>
$PY -I scripts/lookout/lk_block.py --execution ladder-1 --level L3 --block 2 --order-seed <int> \
  --max-trials 8 --max-trial-hours 9 <models>
$PY -I scripts/lookout/lk_block.py --execution pilot-1 --level L4 --block 1 --order-seed <int> \
  --max-trials 4 --max-trial-hours 16 <models>
```

For one family, give the execution a short name of its own (`pilot-1c`: the runner refuses a name too long
for the socket paths of a `claude-cli` trial), add `--family <family>` and halve both caps. Grading comes
on top of the trial-hours: up to 45 minutes of waiting for each of a trial's two refs. A void trial is not run
again inside the same caps. The sizes of ladder-1 and the pilot are stated again from what the smoke draws.

One block per level settles nothing: these executions give candidates, no ranking and no outcome.

## The report

```bash
$PY -I scripts/lookout/lk_pair.py <execution folder> [<execution folder> ...]
```

It starts nothing. It writes `report.md` and `report.json` into the last folder, and prints one line per
family and level, then the report's path. Every folder needs its `prereg.md`, and only trials of `L1` to `L4`
are taken. When `reach.json` (below) lies in the last folder or in the one above it, the report says what the
iii skill names.

`report.md` has one part per family. No table or sentence sets a `claude` arm against a `codex` arm: the two run
on different models. Each part holds:

- the ladder table, each arm's `stop` and the headroom at `L4`;
- the milestone grid of every trial, and what became of the containers of a domain that lacks a function;
- per trial the workers with their domains, runtime and library, the merges first; the flags, the class, the
  skills read, the web tools and hosts, the tokens and the usage-limit stops. The value of an `-iii` arm's
  tokens at API prices is information only; a `-cli` arm has only what the vendor's own files say;
- what the owner has to rule on: every `TABLE_GAP` and `MANIFEST_MISSING`;
- the scores and areas of each valid trial, the contrasts, the classes, and the void cells with their reasons.

**The ladder table** has a row per arm and a column per level and limit, with the benchmark's commit. A cell
gives `pass` or the marks that failed, `built`, how the trial ended, the minute of the first function and the
class. `at the limit` marks a failed trial that ran out of time: it does not tell ability from time. The
`stop` of an arm is the lowest level where a valid trial failed, a `candidate` under three valid blocks. A
void level under it is named, since the arm may have stopped there. `non-monotone` says that a level above the
stop passes. `before the guide fix` marks every trial whose preregistration says `guide_fix_in: false`. Never
compare `built` across levels: each averages its own areas.

**The milestone grid** has a line per trial and ref. Each of `reg`, `live`, `lang` and `own` reads `k of n`
over the domains it applies to, or `n/a`. Read it from the left: the first count that falls short is where the
delivery broke. At `L4`, where `built` alone decides the pass, it is what tells the domains apart.

**The contrasts** are the iii arm minus the vendor arm of one family, block by block. A block counts only when
both trials are valid. Under six valid blocks `built` prints `BASELINE_ONLY`, a description and not a result,
and so does every level but `L4` at any number. From six at `L4`, under its own limit, `built` gets the mean,
its bootstrap interval, a sign test and an outcome: `better`, `worse`, `non_inferior` or `inconclusive`, at a
provisional margin. The split and language contrasts stay descriptive.

**Void cells** are trials that say nothing about their arm, such as one a usage limit stopped or one on
another model. They are never scores of 0 and they void their block. `did not fit the plan` marks an arm that
a usage limit voided in two or more blocks.

**The classes** say where a trial broke: the first that holds, then all that hold.

| Class | What it says |
| --- | --- |
| `V` | void |
| `X` | the agent stopped its own stack |
| `H1`, `H2` | the harness or its turn failed; it waited on a person |
| `N` | no clean start |
| `D` | `delivered` is at least 0.1 under `built` |
| `E` | it ended with a quarter of the limit left and `built` under 0.6 |
| `L` | a live domain without its language |
| `M` | `split_score` under 0.5 |
| `WV` | an area whose public cases score at least 0.3 above its hidden ones; at `L4` only |
| `C` | two areas at 0 while another is at 0.7 or more |
| `P` | a function first registered in the last eighth of the limit |
| `OK` | none of these |

A level leaves out the classes it cannot show. Under three valid blocks a class is a `candidate` and has no
owner, `H1` and `H2` apart, which are the arm's own harness's.

## What the iii note reaches

A vendor agent learns iii from the `iii` skill that `iii-directory` serves. `lk_reach.py` reads that
skill from a fresh engine and records which worker-building terms it holds:

```bash
"$PY" -I scripts/lookout/lk_reach.py --out "$LOOKOUT_ROOT/reach.json"
```

Measured on 2026-12-21 with `iii-directory` 1.5.0 (15,803 bytes, sha256
`bafc1ba248a1d56b585b4b19a687f7e814d1bfdf9741b1d23e74e8fff9e87cc2`):

| Term | In the skill |
| --- | --- |
| `path://` | yes |
| Python | no |
| Rust | no |
| Go | no |
| `iii.worker.yaml` | no |
| `pip install iii-sdk` | no |
| `cargo add iii-sdk` | no |
| `go get github.com/iii-hq/iii/sdk/packages/go/iii` | no |

So the skill tells an agent that a local worker is a `path://` container. It names no SDK language,
no worker manifest and no SDK install command.
