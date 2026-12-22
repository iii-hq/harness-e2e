"""All SQL of the ledger."""

import os
import sqlite3

SCHEMA = """
CREATE TABLE IF NOT EXISTS expenses (id INTEGER PRIMARY KEY, amount_cents INTEGER, category TEXT, note TEXT, date TEXT, user TEXT);
CREATE TABLE IF NOT EXISTS users (name TEXT PRIMARY KEY, salt BLOB, hash BLOB);
CREATE TABLE IF NOT EXISTS tokens (token TEXT PRIMARY KEY, name TEXT);
CREATE TABLE IF NOT EXISTS budgets (category TEXT, user TEXT, amount_cents INTEGER, PRIMARY KEY (category, user));
"""


def connect():
    """A connection to the file LEDGER_DB names."""
    connection = sqlite3.connect(os.environ.get("LEDGER_DB", "ledger.db"))
    connection.executescript(SCHEMA)
    return connection


def insert_expense(cents, category, note, date, user):
    """Stores an expense; returns its id."""
    with connect() as c:
        return c.execute("INSERT INTO expenses (amount_cents, category, note, date, user) VALUES (?, ?, ?, ?, ?)", (cents, category, note, date, user)).lastrowid


def expenses(user=None):
    """Every expense, or a user's."""
    with connect() as c:
        rows = c.execute("SELECT id, amount_cents, category, note, date, user FROM expenses ORDER BY id").fetchall()
    return [dict(zip(["id", "amount_cents", "category", "note", "date", "user"], r)) for r in rows if user is None or r[5] == user]


def insert_user(name, salt, digest):
    """Stores a user."""
    with connect() as c:
        c.execute("INSERT INTO users VALUES (?, ?, ?)", (name, salt, digest))


def user(name):
    """A user's salt and hash."""
    with connect() as c:
        return c.execute("SELECT salt, hash FROM users WHERE name = ?", (name,)).fetchone()


def insert_token(token, name):
    """Stores a login token."""
    with connect() as c:
        c.execute("INSERT INTO tokens VALUES (?, ?)", (token, name))


def token_user(token):
    """The user a token belongs to."""
    with connect() as c:
        row = c.execute("SELECT name FROM tokens WHERE token = ?", (token,)).fetchone()
    return row and row[0]


def set_budget(category, user, cents):
    """Stores a budget."""
    with connect() as c:
        c.execute("INSERT OR REPLACE INTO budgets VALUES (?, ?, ?)", (category, user or "", cents))


def budgets(user):
    """A user's budgets."""
    with connect() as c:
        return dict(c.execute("SELECT category, amount_cents FROM budgets WHERE user = ?", (user or "",)).fetchall())
