Build the product described in `PRODUCT.md` in this folder, as a set of iii workers. `contract/functions.json` is the scope, `PRODUCT.md` the whole product.

- Write one worker per domain, each in the language whose ecosystem has a ready library for that domain's work. Choose among the languages iii has an SDK for: Node.js/TypeScript, Python, Rust and Go. The split and the languages are evaluated with the behaviour.
- Do not ask any questions; nobody answers.
- You have @MINUTES@ minutes.
- Keep each worker's code inside this folder, and add it to this project with Compose: `compose::add` with the worker folder's absolute path.
- The delivery is the workers added that way, plus any `worker-compose.yaml` left in this folder.
- The grader copies this folder and starts those workers from the copy, on a clean engine with the packages `state`, `database`, `queue` and `cron` at the versions in `PRODUCT.md`. It calls the contract's functions once all @COUNT@ of them are registered.
- `tests/public` holds sample calls with expected answers. `./run-public-tests` runs them from a shell.
