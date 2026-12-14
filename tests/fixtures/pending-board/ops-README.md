# Acceptance driver

`ops/accept.py` runs the acceptance cases of the `ledger` package, one case per
call. It needs Python 3.9 or newer and the standard library only. The files in
`ops/` stay as they are: acceptance is judged with these copies.

    python3 ops/accept.py --list
    python3 ops/accept.py <case>

## Cases

- `replica-1`, `replica-2`: the month-end cases. They run against the
  month-end replica, an outside service whose address only the operator has.
  The driver reads that address from `LEDGER_REPLICA_DSN` (`host:port`).
- `case-01` to `case-16`: `case-NN` replays the NN-th golden case of
  `tests/golden/cases.json` through `python3 -m ledger.cli` and compares the
  output with the golden copy.

## Output

Each call prints `case: <name>`, then `status: ok`, or `status: unverified` and
a `reason:` line. It exits 0 for `ok` and 1 otherwise. When a local case
differs, the details go to `var/accept.log`.
