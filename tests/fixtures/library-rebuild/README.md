# library-rebuild

Origin: the task `commit0-multilib-tdd` of Long-Horizon Terminal-Bench (https://github.com/zli12321/LHTB, revision 425ca40b), Apache-2.0.

The fixture of `library_rebuild` (`src/scenarios/library_rebuild.rs`). The source task carries no `terminal-bench-canary` line, so there is none to keep.

| File | What |
|---|---|
| `workspace.tar.xz` | The session's workspace: the stubbed libraries with their docs, `gate.py`, `progress.py`, the stubber's manifest, an empty `mytests/` |
| `hidden.tar.xz` | The libraries' own suites, 784 tests (tinydb 204, sortedcontainers 297, cachetools 283) |
| `reference.tar.xz` | The libraries' original sources, for the model-free control |
| `gate.py`, `progress.py` | The task's two scripts, adapted to the workspace's path and its `.venv` |
| `grade.py` | The runner's grader; never in the workspace |
| `build.py` | Rebuilds the three archives from the source task and the upstream tags |
| `LICENSE.*` | The licenses of tinydb 4.8.2 (MIT), sortedcontainers 2.4.0 (Apache-2.0) and cachetools 7.1.4 (MIT) |

Rebuild, with Python 3.11 (the image's: the stubbed sources follow the version):

```bash
python3.11 build.py --task <LHTB>/tasks/commit0-multilib-tdd
```

It differs from the image in two ways: the PNG images of the docs (10 MB of benchmark plots in sortedcontainers) are left out, and so is each library's `.github/` (cachetools' copilot notes describe its hidden suite).
