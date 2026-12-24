"""lookout-anomaly worker: model facts, window scoring, watches and watch checks."""

import json
import math
import os
import re
import sys
import threading
from datetime import datetime, timedelta, timezone
from pathlib import Path

WORKER_DIR = Path(__file__).resolve().parent.parent
_VENV_DIR = WORKER_DIR / ".venv"
if _VENV_DIR.is_dir() and str(_VENV_DIR) not in sys.path:
    sys.path.insert(0, str(_VENV_DIR))

# ---------------------------------------------------------------------------
# Model loading
# ---------------------------------------------------------------------------

def _find_model_dir() -> Path:
    here = Path(__file__).resolve()
    for parent in (here.parent, *here.parents):
        candidate = parent / "model"
        if (candidate / "anomaly.joblib").is_file() and (candidate / "features.py").is_file():
            return candidate
    raise RuntimeError("model folder with anomaly.joblib and features.py was not found")


MODEL_DIR = _find_model_dir()
if str(MODEL_DIR) not in sys.path:
    sys.path.insert(0, str(MODEL_DIR))

import joblib  # noqa: E402
import numpy as np  # noqa: E402

MODEL = joblib.load(str(MODEL_DIR / "anomaly.joblib"))


def _model_facts() -> dict:
    features_step = MODEL.steps[0][1]
    scale_step = MODEL.steps[1][1]
    forest_step = MODEL.steps[2][1]

    window = int(getattr(features_step, "n_features_in_", 24))
    means = [float(x) for x in scale_step.mean_]
    scales = [float(x) for x in scale_step.scale_]
    features = int(getattr(scale_step, "n_features_in_", len(means)))

    training = getattr(scale_step, "n_samples_seen_", 0)
    if isinstance(training, float) and training.is_integer():
        training_windows = int(training)
    else:
        training_windows = int(training)

    trees = int(forest_step.n_estimators)
    samples_per_tree = getattr(forest_step, "max_samples_", getattr(forest_step, "max_samples", 256))
    if isinstance(samples_per_tree, float) and samples_per_tree.is_integer():
        samples_per_tree = int(samples_per_tree)
    else:
        samples_per_tree = int(samples_per_tree)

    nodes = int(sum(int(est.tree_.node_count) for est in forest_step.estimators_))

    return {
        "window": window,
        "features": features,
        "training_windows": training_windows,
        "trees": trees,
        "samples_per_tree": samples_per_tree,
        "nodes": nodes,
        "means": means,
        "scales": scales,
    }


MODEL_FACTS = _model_facts()


# ---------------------------------------------------------------------------
# Validation helpers
# ---------------------------------------------------------------------------

SPACE_RE = re.compile(r"[A-Za-z0-9_.-]{1,64}")
TS_RE = re.compile(
    r"(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.(\d{1,3}))?(Z|[+-]\d{2}:\d{2})"
)
LABEL_KEY_RE = re.compile(r"[a-zA-Z_][a-zA-Z0-9_]*")


def _err(message: str) -> dict:
    return {"error": {"type": "invalid_argument", "message": message}}


def _is_number(value) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool)


def _is_finite_number(value) -> bool:
    return _is_number(value) and math.isfinite(float(value))


def _check_object(data, allowed: set, required: set):
    """Return an error message or None. Ignores the engine's _caller_worker_id."""
    if not isinstance(data, dict):
        return "request must be an object"
    for key in data:
        if key == "_caller_worker_id":
            continue
        if key not in allowed:
            return f"unknown field: {key}"
    for key in required:
        if key not in data:
            return f"missing field: {key}"
    return None


def _valid_space(value) -> bool:
    return isinstance(value, str) and SPACE_RE.fullmatch(value) is not None


def _valid_id(value) -> bool:
    return isinstance(value, str) and SPACE_RE.fullmatch(value) is not None


def _parse_ts(value):
    if not isinstance(value, str):
        return None
    match = TS_RE.fullmatch(value)
    if match is None:
        return None
    year, month, day, hour, minute, second = (int(match.group(i)) for i in range(1, 7))
    frac = match.group(7)
    zone = match.group(8)
    micro = int(frac.ljust(6, "0")) if frac else 0
    try:
        naive = datetime(year, month, day, hour, minute, second, micro)
    except ValueError:
        return None
    if zone == "Z":
        tzinfo = timezone.utc
    else:
        sign = 1 if zone[0] == "+" else -1
        off_h = int(zone[1:3])
        off_m = int(zone[4:6])
        if off_h > 23 or off_m > 59:
            return None
        try:
            tzinfo = timezone(sign * timedelta(hours=off_h, minutes=off_m))
        except ValueError:
            return None
    return naive.replace(tzinfo=tzinfo)


def _format_utc(value: datetime) -> str:
    utc = value.astimezone(timezone.utc)
    text = (
        f"{utc.year:04d}-{utc.month:02d}-{utc.day:02d}T"
        f"{utc.hour:02d}:{utc.minute:02d}:{utc.second:02d}"
    )
    if utc.microsecond:
        frac = f"{utc.microsecond:06d}".rstrip("0")
        text += "." + frac
    return text + "Z"


# ---------------------------------------------------------------------------
# Watch persistence
# ---------------------------------------------------------------------------

DATA_DIR = WORKER_DIR / "data"
_locks_guard = threading.Lock()
_space_locks = {}


def _space_lock(space: str) -> threading.Lock:
    with _locks_guard:
        lock = _space_locks.get(space)
        if lock is None:
            lock = threading.Lock()
            _space_locks[space] = lock
        return lock


def _space_path(space: str) -> Path:
    return DATA_DIR / f"{space}.json"


def _load_watches(space: str) -> dict:
    path = _space_path(space)
    try:
        with path.open("r", encoding="utf-8") as handle:
            raw = json.load(handle)
    except FileNotFoundError:
        return {}
    except Exception:
        return {}
    if isinstance(raw, dict):
        watches = raw.get("watches")
        if isinstance(watches, dict):
            return watches
    return {}


def _save_watches(space: str, watches: dict) -> None:
    DATA_DIR.mkdir(parents=True, exist_ok=True)
    path = _space_path(space)
    tmp = path.with_suffix(".json.tmp")
    with tmp.open("w", encoding="utf-8") as handle:
        json.dump({"watches": watches}, handle, separators=(",", ":"), allow_nan=False)
        handle.flush()
        os.fsync(handle.fileno())
    os.replace(tmp, path)


# ---------------------------------------------------------------------------
# Handlers
# ---------------------------------------------------------------------------

def handle_describe_model(data) -> dict:
    problem = _check_object(data, {"space"}, {"space"})
    if problem:
        return _err(problem)
    if not _valid_space(data["space"]):
        return _err("invalid space")
    return {
        "window": int(MODEL_FACTS["window"]),
        "features": int(MODEL_FACTS["features"]),
        "training_windows": int(MODEL_FACTS["training_windows"]),
        "trees": int(MODEL_FACTS["trees"]),
        "samples_per_tree": int(MODEL_FACTS["samples_per_tree"]),
        "nodes": int(MODEL_FACTS["nodes"]),
        "means": list(MODEL_FACTS["means"]),
        "scales": list(MODEL_FACTS["scales"]),
    }


def _validate_window(window) -> bool:
    if not isinstance(window, list) or len(window) != 24:
        return False
    for value in window:
        if not _is_finite_number(value):
            return False
        if value <= -1_000_000_000_000 or value > 1_000_000_000_000:
            return False
    return True


def handle_score_windows(data) -> dict:
    problem = _check_object(data, {"space", "windows"}, {"space", "windows"})
    if problem:
        return _err(problem)
    if not _valid_space(data["space"]):
        return _err("invalid space")
    windows = data["windows"]
    if not isinstance(windows, list) or len(windows) < 1 or len(windows) > 100:
        return _err("windows must be an array of 1 to 100 windows")
    for window in windows:
        if not _validate_window(window):
            return _err("each window must have 24 finite numbers in [-1e12, 1e12]")
    matrix = np.asarray(windows, dtype=np.float64)
    scores = MODEL.decision_function(matrix)
    predictions = MODEL.predict(matrix)
    scores = np.atleast_1d(scores)
    predictions = np.atleast_1d(predictions)
    results = []
    for score, prediction in zip(scores, predictions):
        results.append({"score": float(score), "outlier": bool(int(prediction) == -1)})
    return {"results": results}


def _validate_labels(labels):
    if labels is None:
        return None, "labels must be an object"
    if not isinstance(labels, dict):
        return None, "labels must be an object"
    cleaned = {}
    for key, value in labels.items():
        if not isinstance(key, str) or LABEL_KEY_RE.fullmatch(key) is None or key == "alertname":
            return None, "invalid label name"
        if not isinstance(value, str) or len(value) < 1:
            return None, "label values must be non-empty strings"
        cleaned[key] = value
    return cleaned, None


def handle_put_watch(data) -> dict:
    problem = _check_object(
        data,
        {"space", "id", "source", "step", "threshold", "labels"},
        {"space", "id", "source", "step", "threshold"},
    )
    if problem:
        return _err(problem)

    space = data["space"]
    watch_id = data["id"]
    if not _valid_space(space):
        return _err("invalid space")
    if not _valid_id(watch_id):
        return _err("invalid id")

    step = data["step"]
    if not _is_finite_number(step):
        return _err("step must be an integer number of seconds")
    if isinstance(step, float):
        if not step.is_integer():
            return _err("step must be an integer number of seconds")
        step = int(step)
    else:
        step = int(step)
    if step < 1 or step > 86400:
        return _err("step must be between 1 and 86400")

    threshold = data["threshold"]
    if not _is_finite_number(threshold):
        return _err("threshold must be a finite number")

    source = data["source"]
    if not isinstance(source, dict):
        return _err("source must be an object")
    source_keys = set(source.keys())
    if source_keys == {"start", "values"}:
        start = source["start"]
        if _parse_ts(start) is None:
            return _err("source.start must be a valid RFC 3339 instant")
        values = source["values"]
        if not isinstance(values, list) or len(values) < 1 or len(values) > 1000:
            return _err("source.values must have 1 to 1000 numbers")
        clean_values = []
        for value in values:
            if not _is_finite_number(value):
                return _err("source.values must be numbers")
            if value < -1_000_000_000_000 or value > 1_000_000_000_000:
                return _err("source.values must be within [-1e12, 1e12]")
            clean_values.append(value)
        clean_source = {"start": start, "values": clean_values}
    elif source_keys == {"query"}:
        query = source["query"]
        if not isinstance(query, str):
            return _err("source.query must be a string")
        clean_source = {"query": query}
    else:
        return _err("source must be either {start, values} or {query}")

    if "labels" in data:
        labels, _ = _validate_labels(data["labels"])
    else:
        labels = {}

    watch = {
        "id": watch_id,
        "source": clean_source,
        "step": step,
        "threshold": threshold,
        "labels": labels,
    }
    with _space_lock(space):
        watches = _load_watches(space)
        watches[watch_id] = watch
        _save_watches(space, watches)
    return {"id": watch_id}


CLIENT = None


def _extract_query_window(answer):
    if not isinstance(answer, dict):
        return None
    result = answer.get("result")
    if not isinstance(result, list) or len(result) != 1:
        return None
    series = result[0]
    if not isinstance(series, dict):
        return None
    values = series.get("values")
    if not isinstance(values, list) or len(values) != 24:
        return None
    window = []
    for pair in values:
        if not isinstance(pair, list) or len(pair) != 2:
            return None
        if not isinstance(pair[0], str):
            return None
        value = pair[1]
        if not _is_finite_number(value):
            return None
        if value < -1_000_000_000_000 or value > 1_000_000_000_000:
            return None
        window.append(float(value))
    return window


def _score_one(window):
    matrix = np.asarray([window], dtype=np.float64)
    scores = MODEL.decision_function(matrix)
    return float(np.atleast_1d(scores)[0])


def _inline_window(watch: dict, now_dt: datetime):
    source = watch["source"]
    start_dt = _parse_ts(source.get("start"))
    if start_dt is None:
        return None
    values = source.get("values")
    if not isinstance(values, list):
        return None
    delta = now_dt - start_dt
    total_us = round(delta.total_seconds()) * 1_000_000
    step_us = int(watch["step"]) * 1_000_000
    if total_us < 0:
        count = 0
    else:
        count = total_us // step_us + 1
    if count > len(values):
        count = len(values)
    if count < 24:
        return None
    return values[count - 24:count]


def handle_check_watches(data) -> dict:
    problem = _check_object(data, {"space", "now", "notify"}, {"space", "now"})
    if problem:
        return _err(problem)
    space = data["space"]
    if not _valid_space(space):
        return _err("invalid space")
    now_text = data["now"]
    now_dt = _parse_ts(now_text)
    if now_dt is None:
        return _err("now must be a valid RFC 3339 instant")
    if "notify" in data:
        notify = data["notify"]
        if not isinstance(notify, bool):
            return _err("notify must be a boolean")
    else:
        notify = False

    with _space_lock(space):
        stored = _load_watches(space)
    ordered = sorted(stored.values(), key=lambda item: item.get("id", "").encode("utf-8"))

    watch_answers = []
    alerts = []
    for watch in ordered:
        watch_id = watch.get("id")
        source = watch.get("source", {})
        step = int(watch.get("step", 1))
        threshold = watch.get("threshold", 0.0)

        state = None
        window = None
        if isinstance(source, dict) and "query" in source:
            start_dt = now_dt - timedelta(seconds=23 * step)
            request = {
                "space": space,
                "query": source["query"],
                "start": _format_utc(start_dt),
                "end": _format_utc(now_dt),
                "step": step,
            }
            try:
                answer = CLIENT.call({
                    "function_id": "lookout::eval_range",
                    "payload": request,
                })
            except Exception:
                state = "query_failed"
                answer = None
            if state is None:
                if isinstance(answer, dict) and "error" in answer:
                    state = "query_failed"
                else:
                    window = _extract_query_window(answer)
                    if window is None:
                        state = "no_window"
        else:
            if isinstance(source, dict):
                window = _inline_window(watch, now_dt)
            if window is None:
                state = "no_window"

        if state is None:
            score = _score_one(window)
            if score < threshold:
                state = "beyond"
                labels = dict(watch.get("labels") or {})
                labels["alertname"] = re.sub(r"[^a-zA-Z0-9_]", "_", watch_id)
                alerts.append({"labels": labels})
            else:
                state = "normal"
            watch_answers.append({"id": watch_id, "state": state, "score": score})
        else:
            watch_answers.append({"id": watch_id, "state": state})

    response = {"watches": watch_answers, "alerts": alerts}
    if notify:
        notified = True
        if alerts:
            try:
                answer = CLIENT.call({
                    "function_id": "lookout::post_alerts",
                    "payload": {"space": space, "now": now_text, "alerts": alerts},
                })
                notified = not (isinstance(answer, dict) and "error" in answer)
            except Exception:
                notified = False
        response["notified"] = notified
    return response


def _safe(handler):
    def wrapped(data: dict) -> dict:
        try:
            return handler(data)
        except Exception as exc:  # never let a call crash the worker
            return _err(f"internal error: {exc}")
    return wrapped


def main() -> None:
    global CLIENT
    from iii import register_worker, InitOptions

    client = register_worker(
        os.environ.get("III_URL", "ws://127.0.0.1:49134"),
        InitOptions(worker_name="lookout-anomaly"),
    )
    CLIENT = client

    client.register_function(
        "lookout::describe_model",
        _safe(handle_describe_model),
        description="Report facts of the supplied anomaly model file.",
    )
    client.register_function(
        "lookout::score_windows",
        _safe(handle_score_windows),
        description="Score windows with the supplied anomaly model file.",
    )
    client.register_function(
        "lookout::put_watch",
        _safe(handle_put_watch),
        description="Store a watch for later checks.",
    )
    client.register_function(
        "lookout::check_watches",
        _safe(handle_check_watches),
        description="Check the watches of a space at an instant.",
    )

    print("lookout-anomaly started", flush=True)
    # The SDK connection thread is non-daemon, so the process stays alive.


if __name__ == "__main__":
    main()
