# lookout-anomaly

Python iii worker for Lookout anomaly scoring and watches.

Functions (registered in the ambient engine namespace):

- `lookout::describe_model`
- `lookout::score_windows`
- `lookout::put_watch`
- `lookout::check_watches`

Install dependencies into `.venv` and start:

```bash
python3 -m pip install --target .venv -r requirements.txt
PYTHONPATH=.venv python3 src/main.py
```

Watches are stored per space in `data/<space>.json` under this worker folder.
The model is resolved from `model/` by walking up from the worker source file.
