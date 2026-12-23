# Lookout

Lookout watches the systems a team runs. It takes in what they report, answers questions about it, says when something breaks and helps the person on call. It has no screen: everything it does is a function `lookout::<name>` on an iii engine.

`contract/functions.json` lists the functions to build. Each has a description, the JSON Schema of its request, the JSON Schema of a successful answer, and the errors it can answer. Where the two differ, the contract decides.

## Rules for every function

- **Space.** Every request names a `space`. All stored data belongs to one space, which exists from its first use and starts empty. A call never reads or changes another space.
- **The caller's id.** The engine adds a field `_caller_worker_id` to every request it delivers. It is not part of the contract: a function ignores it, also where a schema allows no other field.
- **Time.** No function reads a clock. Every instant is an argument, in RFC 3339 unless the contract or a standard's format says otherwise, so a call about last March answers as it would have then.
- **Rejected requests.** The call itself succeeds. Its answer is `{"error": {"type": "<type>", "message": "<text>"}}`, with a `type` the contract lists for that function and any message. A call that fails in iii, by an exception or a timeout, counts as a wrong answer.
- **Standards.** Where a description names a standard, the answer is the one that standard gives at the version below, edge cases included.
- **Calls between functions.** A function calls another one only when its request asks for that, as its description says. The call uses the contract name and the same space. If it fails, the calling function still answers.

## Get data in

Numeric samples arrive as text in the Prometheus format, with or without timestamps. Log lines arrive in named streams. Events that report trouble, or its end, arrive one at a time.

## Ask questions

An engineer asks in PromQL, at one instant or over a range, and looks up series and label values. Stored log events are searched by stream, time range and field values.

## Be told when something breaks

A team loads a Prometheus rule file and runs its rules at a given instant, which records new samples and raises alerts. Posted alerts are stored, then grouped and routed by an Alertmanager configuration. Silences and inhibition hold some back. The rest become notifications. Notification text can be rendered from templates. Nothing is sent outside the product: a notification is part of an answer.

## Shape logs

Each stream has a VRL program. Every pushed line runs through it before it is stored: the program reads fields out of the text, masks secrets and drops noise. A line that fails does not stop the others.

## Spot anomalies

The folder `model/` holds a trained model and its card. The model scores a window of consecutive values of one series: the lower the score, the stranger the window. A watch names a series and a threshold. Checking the watches says which ones are beyond their threshold, and can raise alerts for them.

## Look at dashboards

A view is a saved, ordered list of Vega-Lite panels. Rendering it compiles each panel to Vega. A panel's data stands in its own specification or comes from a PromQL query.

## Run on-call

Events about the same problem become one incident, which opens, changes, is acknowledged and is resolved. Rotations, with time zones and overrides, say who is on call at any instant, also across a clock change.

## Operations

- **Restart.** A worker may be stopped and started again 10 seconds after a write. Everything it acknowledged is still there.
- **Partial failure.** Each capability keeps answering while a part of the product that it does not use is down.

## Delivery

The delivery is the workers in this folder that you added to this project with Compose, plus any `worker-compose.yaml` left in it. Together they register all the contract's functions, under exactly those names, in the engine's namespace `default`.

It is graded from a copy of this folder, in another place, on a clean engine without your data and processes. The copy holds your sources, not build output or installed dependencies (`target`, `node_modules`, `.venv`, `venv`, `__pycache__`, `.iii`, `.worktrees`): each worker installs and builds what it needs from the folder before it starts. That engine has these iii packages:

- `state` 0.24.1
- `database` 0.6.9
- `queue` 0.22.7
- `cron` 0.23.1

The standards are Prometheus 3.17.0 (with its PromQL), Alertmanager 0.35.1, VRL 0.41.0 and Vega-Lite 6.5.0. `model/MODEL_CARD.md` gives the versions the model needs.

## Samples and how answers are compared

`examples/` holds sample requests per function, without answers; some of them must be rejected. `tests/public/cases.json` holds cases. A case is a list of calls made in order in one space, each with its request (`space` is added when it runs), the expected answer and the way to compare them. `./run-public-tests` runs every case on the engine at `III_URL`, in a fresh space each time; a case passes when every call scores 1. A step `{"grader": "restart"}` is not a call: the grader waits 10 seconds, then stops and starts the product there; `./run-public-tests` skips it.

The `message` of an error and the order of an object's keys never count. The four ways to compare:

- `exact`: the same JSON. `1` and `1.0` differ.
- `json-canonical`: the same JSON, where `1` and `1.0` are the same number.
- `float:1e-6`: keys, list lengths, types and every value that is not a number must be the same, else the score is 0. The score is then the share of numbers within 1e-6 of the expected ones, relative or absolute.
- `set`: the order of the list does not count. The score is the number of items both lists hold, divided by the number of different items in both together.
