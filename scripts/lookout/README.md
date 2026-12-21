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
| `git` | any | the system's `/usr/bin/git`, already on a trial's `PATH` |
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
check and exits with 1. It deletes nothing, so use a new folder name each time.
