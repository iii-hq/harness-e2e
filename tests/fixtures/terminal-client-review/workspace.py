#!/usr/bin/env python3
"""Build workspace.tar.gz, the crate the session reviews (terminal_client_review).

    python3 workspace.py SNAP CONTRACTS OUT
        SNAP is the first reviewed harness-tui crate, CONTRACTS the folder of the worker READMEs
        it calls (*.md). Writes OUT: the crate without target/, .git and docs/images, README.md
        without its image lines, docs/contracts/<name>.md (links into the workers repository,
        which also holds this crate's later versions, reduced to their text, and its pictures
        left out) and a .gitignore of /target.

The archive is byte-for-byte reproducible: entries sorted by path, no folders, mtime 0, owner
0:0 with no names, mode 0644, USTAR, gzip level 9 with no name and mtime 0. Extract it with
`tar -xzf OUT -C ROOT`: the paths have no leading folder. Standard library only, Python 3.9+.
"""

import gzip
import io
import os
import re
import sys
import tarfile

IMAGE_LINE = re.compile(r"^!\[[^\]]*\]\([^)]*\)[ \t]*\n(?:[ \t]*\n)?", re.M)
# The workers repository also holds this crate's later versions: keep the link text only.
REPO_LINK = re.compile(r"\[([^\]]*)\]\(https://github\.com/iii-hq/workers/[^)]*\)")
REPO_IMAGE = re.compile(r'<p align="center">\s*<img src="https://raw\.githubusercontent\.com/iii-hq/workers/[^>]*>\s*</p>\n\n?')


def tree(snap, contracts):
    """{path: bytes} of the workspace."""
    files = {}
    for folder, dirs, names in os.walk(snap):
        rel = os.path.relpath(folder, snap)
        dirs[:] = sorted(d for d in dirs if not (rel == "." and d in ("target", ".git")) and os.path.join(rel, d) != os.path.join("docs", "images"))
        for name in names:
            path = os.path.normpath(os.path.join(rel, name))
            with open(os.path.join(folder, name), "rb") as f:
                files[path] = f.read()
    readme = IMAGE_LINE.sub("", files["README.md"].decode("utf-8"))
    assert "docs/images" not in readme, "README.md still points at an image"
    files["README.md"] = readme.encode("utf-8")
    for name in sorted(os.listdir(contracts)):
        if name.endswith(".md"):
            with open(os.path.join(contracts, name), encoding="utf-8") as f:
                text = REPO_IMAGE.sub("", REPO_LINK.sub(r"\1", f.read()))
            assert "iii-hq/workers" not in text, f"{name} still links the workers repository"
            files[f"docs/contracts/{name}"] = text.encode("utf-8")
    files[".gitignore"] = b"/target\n"
    return files


def pack(files):
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w", format=tarfile.USTAR_FORMAT) as tar:
        for path in sorted(files):
            info = tarfile.TarInfo(path)
            info.size, info.mode, info.mtime = len(files[path]), 0o644, 0
            info.uid = info.gid = 0
            info.uname = info.gname = ""
            tar.addfile(info, io.BytesIO(files[path]))
    out = io.BytesIO()
    with gzip.GzipFile(filename="", mode="wb", compresslevel=9, fileobj=out, mtime=0) as gz:
        gz.write(raw.getvalue())
    return out.getvalue()


def unpack(data):
    """{path: bytes} of an archive pack() wrote."""
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as tar:
        return {m.name: tar.extractfile(m).read() for m in tar.getmembers() if m.isfile()}


def main():
    if len(sys.argv) != 4:
        print(__doc__, file=sys.stderr)
        sys.exit(2)
    snap, contracts, out = sys.argv[1:]
    data = pack(tree(snap, contracts))
    with open(out, "wb") as f:
        f.write(data)
    print(f"{out}: {len(data)} bytes")


if __name__ == "__main__":
    main()
