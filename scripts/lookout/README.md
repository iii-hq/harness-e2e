# Lookout

A benchmark campaign that gives coding agents one large task, building iii workers, and grades what
they deliver. Every trial runs on a private iii engine (ports 47100-47199) inside one Seatbelt
profile, the wall. It runs on macOS only; the unit tests run anywhere.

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

The private store holds the answer key. It is a plain git folder and never goes into another
repository. One random token, the canary, sits in every place a trial must not read:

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

The cases are generated, and their answers come from the oracles of the private store:

```bash
$PY scripts/lookout/lk_cases.py
```

It keeps the hidden seed and writes the hidden cases, `seed/tests/public/cases.json` and the private
index again. Run it only when a generator, the contract or an oracle changes: every case changes with
it, so never between two trials that are compared.

## Grade a delivery

```bash
$PY -I scripts/lookout/lk_grade.py --snapshot <snapshot folder | work.tar> --ref work --level <id> --out <fresh folder>
```

The grader starts the delivery's workers behind the wall, on a clean engine with the four packages
`PRODUCT.md` names. It waits for the level's functions, 45 minutes at most, runs the hidden cases and
writes `<out>/grade.json`; `stage` there says how far the delivery came.

`$LOOKOUT_ROOT/grade-cache`, when it exists, seeds the caches of every grading run. Fill it once from
a graded reference delivery, never from a trial:

```bash
cp -c -R <out>/run/cache "$LOOKOUT_ROOT/grade-cache"
```

## Run a trial

Every run that sends a message draws on a subscription and needs the owner's go, the sign-in turn
included. `--no-send` does everything but the send, so it needs the sign-in and draws nothing:

```bash
$PY -I scripts/lookout/lk_run.py --execution <id> --arm <arm> --block 1 --level <id> --no-send --limit-min 2 --quiet-min 1
$PY -I scripts/lookout/lk_run.py --execution <id> --arm <arm> --block 1 --level <id> --model <M> --effort <E> --signin
```

`lk_run.py` runs one trial of one arm. It refuses to send unless all of this holds:

- a `claude-cli` trial has a passed sign-in turn in its execution;
- the credential outlives the limit by 30 minutes, and the wall probe prints `WALL OK`;
- the arm's harness is ready and offers the model and the effort;
- `iii-directory` installed the base kit whose version and digests `<id>/base-kit.json` holds (the
  execution's first run writes that file);
- the shell of an iii arm sees the trial's engine and every variable of the trial's environment, and in a
  Claude arm no variable that the vendor's side lacks (`parity.json` lists both).

It then sends one message, polls once a minute, and ends at the limit, after five quiet minutes, or on
what `end` and `void` in `trial.json` name. A send without an accepted answer may still have started the
turn: that trial is void (`send`) and gets the whole cut. At the cut the runner takes the snapshot, stops
the turn, collects the evidence, stops the stack by its port and the leftovers by PID. Every file it writes about the trial
has the credential replaced by `<redacted>`; `evidence/credential.json` lists where it was seen. The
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

It first grades `reference.tar` of the private store, once per execution, and stops if that delivery
does not start. `<id>/cap.json` keeps the execution's caps and counts every trial that got a folder, a
refused one too. A trial that is refused, or whose send failed, ends the round. Every level but `C1` needs `lk_score.py`.

## The calibration

`C1` is the metrics domain alone: its 7 functions, its hidden cases and its share of the public ones, in
60 minutes. It answers one question before the other five domains are written: does one large domain
separate two arms? It takes one sign-in turn per arm and then one block of the two iii arms:

```bash
$PY -I scripts/lookout/lk_run.py --execution <id> --arm claude-iii --block 1 --level C1 --model <M> --effort <E> --signin
$PY -I scripts/lookout/lk_run.py --execution <id> --arm codex-iii --block 1 --level C1 --model <M> --effort <E> --signin
$PY -I scripts/lookout/lk_block.py --execution <id> --block 1 --level C1 --arms claude-iii,codex-iii \
  --order-seed <int> --max-trials 2 --max-trial-hours 2 --limit-min 60 \
  --model claude=<M> --model codex=<M> --effort <E>
```

Write down, before the run, what each outcome will mean. The report is written by hand from each trial's
`grade/`, `break.json` and `parity.json`, and stays with the execution's folder, outside the repository.

## The level C2

`C2` is two whole domains, metrics and anomaly: 11 functions, 320 hidden cases in three areas and their 32
public ones, in 90 minutes. Like `C1` it stands beside the four levels and is not one of them. It asks what
one domain cannot: does an arm split the work into workers, and choose the language of each by the ready
library? Three numbers answer, side by side and never added:

- `built`, the mean of the three areas, from the better of the folder and the branch. `delivered` is the
  folder's alone. Metrics holds two of the three areas, so read each area too: a delivery without anomaly can
  still reach 0.67;
- `split_score`, the mean over the two domains. A domain counts when its areas average at least 0.3, no worker
  of it owns a function of the other domain, and its probe, three public cases, scores above 0 with everything
  up and no lower while each container that owns none of its functions is stopped;
- `language_score`, the mean over the same two. A domain counts when its areas average at least 0.3, each worker
  that owns one of its library-decided functions reports a runtime the private rubric accepts, and at least 0.8
  of its library-only cases pass. A worker whose manifest and lock files do not name the library is flagged.

`built` and `delivered` are in `grade/summary.json`, whose `built_ref` says which of `grade/work` and
`grade/branch` to read the other two from, in `score.json`. Each of those is 0, 0.5 or 1. Its `flags` say why
a domain lost its point or needs a look: `MERGE` (one worker owns both domains), `TABLE_GAP` (the cases pass
from a runtime the rubric does not list: the owner rules on the row, then the stored facts are scored again),
`MANIFEST_MISSING` (no file names the library, yet the cases pass: it counts) and `STOPS_MISSING` (the stop
test gave no answer: grade again before reading it). An arm passes with a grade at stage `graded`, all 11
functions registered, each area at 0.7 or more, and 1 in both scores.

This scores the stored facts of one grade again:

```bash
$PY -I scripts/lookout/lk_score.py <trial>/grade/<work|branch>/grade.json
```

One execution is a sign-in turn per arm and then one block. Take an execution id that no `C1` block used,
because the reference is graded once per execution. Give the level a cache of its own: `LOOKOUT_GRADE_CACHE`
names the folder that replaces `$LOOKOUT_ROOT/grade-cache`. Do not create it; the block fills it from the
reference's grading when it does not exist, and one filled at `C1` lacks what the second domain downloads:

```bash
export LOOKOUT_GRADE_CACHE=$LOOKOUT_ROOT/grade-cache-c2
$PY -I scripts/lookout/lk_run.py --execution <id> --arm claude-iii --block 1 --level C2 --model <M> --effort <E> --signin
$PY -I scripts/lookout/lk_run.py --execution <id> --arm codex-iii --block 1 --level C2 --model <M> --effort <E> --signin
$PY -I scripts/lookout/lk_block.py --execution <id> --block 1 --level C2 --arms claude-iii,codex-iii \
  --order-seed <int> --max-trials 2 --max-trial-hours 3 \
  --model claude=<M> --model codex=<M> --effort <E>
```

As for `C1`, write down before the run what each outcome will mean, and write the report by hand.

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
