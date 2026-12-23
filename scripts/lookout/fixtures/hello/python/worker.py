import os

from iii import register_worker


def hello(data):
    return {"ok": True}


# The SDK's connection thread is not a daemon thread, so it keeps the process alive.
iii = register_worker(os.environ["III_URL"])
iii.register_function("hello::python", hello)
