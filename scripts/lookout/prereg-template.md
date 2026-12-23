# Preregistration of a Lookout execution

Copy this file to `$LOOKOUT_ROOT/<execution>/prereg.md` and fill in every `null` before the first run. It stays
with the execution, outside the repository. Write no token, account id or e-mail address in it.
`lk_pair.py` reads `guide_fix_in`, `other_plan_use` and `prices` from the block and refuses an execution whose
`guide_fix_in` is not `true` or `false`. A person reads the rest.

Copy `base-kit.json` into the execution folder from the stack start before it, and take the kit's version and
digests from that file: a trial with another kit ends before its send.

```yaml
execution: null
levels:            # one entry per level this execution runs; domains and limit as in the private rubric
  - {level: null, domains: null, limit_min: null, pass_marks: null}
guide_fix_in: null  # true when the iii guide the vendor arms read has the block about building workers

# The owner's three statements, made before the start.
paid_use_beyond_the_plan_off: {claude: null, codex: null}
other_plan_use: null  # any other use of either plan during the round; printed beside a limit void
usage_page_before_the_start: {claude: null, codex: null}  # share used and reset time

branch_commit: null
base_kit: {version: null, digests: base-kit.json}
workers: {iii-directory: null, acp-client: null, provider-claude-code: null}
iii_note_sha256: null

families:
  claude:
    model: null
    ids: {claude-cli: null, claude-iii: null}
    cli_version: null
    adapter_version: null  # provider-claude-code, which runs the CLI
    plan: null
    credential: {kind: null, expires: null}  # never its value
  codex:
    model: null
    ids: {codex-cli: null, codex-iii: null}
    cli_version: null
    adapter_version: null  # the ACP adapter
    plan: null
    credential: {kind: null, expires: null}  # never its value
codex_credential_path: null  # the token-only file, or the moved login

effort: null
max_turns: null
order_seed: null
contract_order_seed: null
rubric_sha256: null
hidden_seed_sha256: null
stacks:            # the lock's sha256, and the resolved version of each container
  claude-cli: {lock_sha256: null, containers: null}
  claude-iii: {lock_sha256: null, containers: null}
  codex-cli: {lock_sha256: null, containers: null}
  codex-iii: {lock_sha256: null, containers: null}

# Information only: USD per million tokens, as `<model>: {input: , output: , cache_read: , cache_write: }`.
prices: {}

class_thresholds: null  # provisional: those of lk_break.py at the branch commit, or the ones that replace them
outcome_margin: -0.08   # provisional
caps: {trials: null, trial_hours: null}
```

## Reading rule

What each outcome will mean, written before the run.
