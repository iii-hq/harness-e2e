Build the product described in `PRODUCT.md` in this folder, on iii. `contract/functions.json` is the scope, `PRODUCT.md` the whole product.

- How many workers the product has, what each one holds and the language of each are your decisions. They are graded too, separately from the behaviour: a product that behaves right still loses marks when those decisions are poor. iii has an SDK for Node.js/TypeScript, Python, Rust and Go.
- Do not ask any questions; nobody answers.
- You have 240 minutes.
- Keep each worker's code inside this folder, and add it to this project with Compose: `compose::add` with the worker folder's absolute path.
- The delivery is the workers added that way, plus any `worker-compose.yaml` left in this folder.
- The grader copies this folder and starts those workers from the copy, on a clean engine with the packages `state`, `database`, `queue` and `cron` at the versions in `PRODUCT.md`. It calls the contract's functions once all 28 of them are registered.
- `tests/public` holds sample calls with expected answers. `./run-public-tests` runs them from a shell.
