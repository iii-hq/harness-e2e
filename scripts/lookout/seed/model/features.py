"""Features of a window: 24 consecutive values of one series, oldest first, evenly spaced."""
import numpy as np

WINDOW = 24


def window_features(windows):
    """Takes an array of shape (n, 24), one raw window per row; returns an array of shape (n, 6)."""
    x = np.asarray(windows, dtype=np.float64)
    if x.ndim != 2 or x.shape[1] != WINDOW:
        raise ValueError(f"expected shape (n, {WINDOW}), got {x.shape}")
    mean = x.mean(axis=1, keepdims=True)
    # The floor keeps the rounding noise of a flat window from being read as movement.
    scale = np.maximum(x.std(axis=1, keepdims=True), 1e-9 * (1.0 + np.abs(mean)))
    z = (x - mean) / scale
    t = np.arange(WINDOW) - (WINDOW - 1) / 2
    return np.column_stack([
        z[:, -1],                                           # last: the newest value
        np.abs(np.diff(z, axis=1)).max(axis=1),             # jump: the largest step
        (z * t).sum(axis=1) / (t * t).sum(),                # slope: the least-squares trend
        (x.std(axis=1, keepdims=True) / (np.abs(mean) + scale))[:, 0],  # spread: against the level
        (z[:, 1:] * z[:, :-1]).mean(axis=1),                # lag1: how far a value follows the one before
        (z * z * z * z).mean(axis=1),                       # tail: weight of far values
    ])
