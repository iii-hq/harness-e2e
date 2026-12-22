# Conventions

These hold for every change to this project.

1. Python 3 standard library only: no third-party package.
2. The code is the package `ledger/`; `python3 -m ledger` is its command line.
3. Money is integer cents everywhere (`amount_cents`). Never use `float` for money.
4. Every SQL statement and the only `import sqlite3` live in `ledger/db.py`.
5. Every public function (a name without a leading `_`) has a docstring.
6. Tests live in `tests/` and use `unittest`: `python3 -m unittest discover -s tests` passes.
7. Record each decision you make about the design in `DECISIONS.md`, one line each.
