#!/usr/bin/env python3
"""Start a program that cannot read what the evaluator keeps on disk.

    confine_subject.py --deny DIR... [--allow PATH...] [--report FILE] -- PROGRAM [ARG...]

A group's Compose starts the subject's shell, the ide worker, through this
script when HARNESS_E2E_SUBJECT_CONFINEMENT=landlock (the worker's
`scripts.run`, written by `exact_stack_campaign.py project`). The worker and
every command it runs for the subject then read, list and execute files
anywhere but below a --deny directory, and inside one only below an --allow
path. Landlock enforces that in the kernel, for this process and all it
starts, for good, and it takes no privilege. A process so confined cannot
inspect one that is not either: the environment, memory and open files of the
runner and the other workers are out of its reach as well.

Writing is left as it was, but for a file moved or hard-linked to another
directory: that works between two open places and is refused where it would
bring a denied file to one. Sockets are left as they were too: the engine's
port and a Docker socket answer a confined process as they answer any other.

With Landlock 6 (Linux 6.12) the program also signals only what is confined
with it: itself and what it starts. A `pkill` by name from the subject's shell
then reaches no other worker Compose started, nor Compose, the engine or the
runner. It still reaches the ide worker, which is this program. An older
kernel leaves signals as they were, and the report says which.

Without Landlock 2 (Linux 5.19), or when the check after it finds a denied
directory still readable, the program is not started.
"""
import argparse
import ctypes
import errno
import json
import os
import struct
import sys

# linux/landlock.h: the three ways to take a file's content, and REFER (ABI 2).
# Landlock refuses every move and hard link between directories unless a rule
# grants REFER on both, and then only where the file gains no right by it.
EXECUTE, READ_FILE, READ_DIR, REFER = 1 << 0, 1 << 2, 1 << 3, 1 << 13
HANDLED = EXECUTE | READ_FILE | READ_DIR | REFER
ABI = 2
# LANDLOCK_SCOPE_SIGNAL, and the Landlock version that has it.
SCOPE_SIGNAL, SCOPE_ABI = 1 << 1, 6
CREATE_RULESET, ADD_RULE, RESTRICT_SELF = 444, 445, 446
PR_SET_NO_NEW_PRIVS = 38

libc = ctypes.CDLL(None, use_errno=True)
libc.syscall.restype = ctypes.c_long


def syscall(number, *arguments):
    result = libc.syscall(ctypes.c_long(number), *arguments)
    if result < 0:
        raise OSError(ctypes.get_errno(), os.strerror(ctypes.get_errno()))
    return result


def abi():
    """The Landlock version this kernel enforces, 0 when it enforces none."""
    try:
        return syscall(CREATE_RULESET, None, ctypes.c_size_t(0), ctypes.c_uint32(1))
    except OSError as error:
        if error.errno in (errno.ENOSYS, errno.EOPNOTSUPP):
            return 0
        raise


def open_paths(deny, allow):
    """What the rules open: the whole file system but the denied directories, as
    the highest paths that hold none of them, then the allowed paths. A rule
    opens all that is ever below its path, so a directory above a denied one
    gets none: what is made in it later stays closed."""
    deny = [os.path.realpath(path) for path in deny]
    opened = []

    def visit(directory):
        with os.scandir(directory) as entries:
            for entry in sorted(entries, key=lambda entry: entry.name):
                # A link's target is opened, or not, under its own path.
                if entry.is_symlink() or entry.path in deny:
                    continue
                if any(path.startswith(entry.path + "/") for path in deny):
                    visit(entry.path)
                else:
                    opened.append(entry.path)

    if "/" not in deny:  # all of it denied: nothing but the allowed paths
        visit("/")
    return opened + [os.path.realpath(path) for path in allow]


def confine(paths, signals):
    # struct landlock_ruleset_attr { __u64 handled_access_fs; __u64 handled_access_net; __u64 scoped; }
    # A kernel before Landlock 6 refuses the longer struct, so it gets the first field alone.
    attr = struct.pack("=QQQ", HANDLED, 0, SCOPE_SIGNAL) if signals else struct.pack("=Q", HANDLED)
    ruleset = syscall(CREATE_RULESET, attr, ctypes.c_size_t(len(attr)), ctypes.c_uint32(0))
    for path in paths:
        # Listing and moving into are a directory's; the kernel refuses them on a file.
        access = HANDLED if os.path.isdir(path) else HANDLED & ~(READ_DIR | REFER)
        try:
            handle = os.open(path, os.O_PATH | os.O_CLOEXEC)
        except FileNotFoundError:
            # Gone since it was listed: nothing to open. An --allow path that
            # is missing fails the check after the rules.
            continue
        try:
            # struct landlock_path_beneath_attr { __u64 allowed_access; __s32 parent_fd; }, packed
            syscall(ADD_RULE, ctypes.c_int(ruleset), ctypes.c_int(1),
                    struct.pack("=Qi", access, handle), ctypes.c_uint32(0))
        except OSError as error:
            raise OSError(error.errno, f"no Landlock rule for {path}: {error.strerror}") from error
        finally:
            os.close(handle)
    if libc.prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0:
        raise OSError(ctypes.get_errno(), "could not set no_new_privs")
    syscall(RESTRICT_SELF, ctypes.c_int(ruleset), ctypes.c_uint32(0))
    os.close(ruleset)


def readable(path):
    try:
        if os.path.isdir(path):
            os.listdir(path)
        else:
            with open(path, "rb"):
                pass
    except OSError:
        return False
    return True


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--deny", action="append", required=True, help="a directory to close")
    parser.add_argument("--allow", action="append", default=[], help="a path to open again inside one")
    parser.add_argument("--report", help="where to write what was closed, once it is")
    parser.add_argument("program", nargs="+")
    args = parser.parse_args()
    version = abi()
    if version < ABI:
        sys.exit(f"confine_subject: this kernel enforces Landlock {version}, short of the {ABI} "
                 "(Linux 5.19) that lets files move between directories; the program is not started")
    scoped = version >= SCOPE_ABI
    confine(open_paths(args.deny, args.allow), scoped)
    wrong = ([f"{path} is still readable" for path in args.deny if readable(path)]
             + [f"{path} is not readable" for path in args.allow if not readable(path)])
    if wrong:
        sys.exit("confine_subject: " + "; ".join(wrong) + "; the program is not started")
    if args.report:
        with open(args.report, "w", encoding="utf-8") as report:
            json.dump({"mode": "landlock", "abi": version, "denied": args.deny, "allowed": args.allow,
                       "signals": "scoped" if scoped else "open"}, report)
            report.write("\n")
    os.execvp(args.program[0], args.program)


if __name__ == "__main__":
    main()
