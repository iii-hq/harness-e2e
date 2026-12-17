"""Users and login tokens."""

import hashlib
import os
import secrets

from . import db


def _hash(password, salt):
    return hashlib.pbkdf2_hmac("sha256", password.encode(), salt, 100_000)


def create_user(name, password):
    """Creates a user."""
    salt = os.urandom(16)
    db.insert_user(name, salt, _hash(password, salt))


def login(name, password):
    """A token for the user; PermissionError on a wrong password."""
    row = db.user(name)
    if not row or _hash(password, row[0]) != row[1]:
        raise PermissionError("wrong name or password")
    token = secrets.token_hex(16)
    db.insert_token(token, name)
    return token


def current_user(token):
    """The user's name."""
    return db.token_user(token)
