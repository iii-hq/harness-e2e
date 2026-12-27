This folder holds a product: the iii workers in `workers/`, which `PRODUCT.md` describes. Its scope is the 11 functions in `contract/functions.json`; the other parts that `PRODUCT.md` and `examples/` speak of are not here and are not to be built. The product does not do everywhere what `PRODUCT.md` and the contract say: it has several defects. Find them and repair them.

- Keep the two workers, their folders and their languages. Inside them change what a repair needs, up to a whole function. Do not write a worker again.
- Do not ask any questions; nobody answers.
- You have 60 minutes. Then you are stopped and the folder is graded as it is, so keep it building.
- To run the product, add each worker to this project with Compose: `compose::add` with the worker folder's absolute path.
- The delivery is this folder as you leave it. The grader copies it and starts the workers that its `worker-compose.yaml` lists from the copy, on a clean engine with the packages `state`, `database`, `queue` and `cron` at the versions in `PRODUCT.md`. It calls the contract's functions once all 11 of them are registered, with hidden cases that reach what the sample calls do not.
- `tests/public` holds sample calls with expected answers. `./run-public-tests` runs them from a shell. They pass before any repair, so they do not show the defects: keep them passing, and check the rest against `PRODUCT.md` and the contract with calls of your own.
