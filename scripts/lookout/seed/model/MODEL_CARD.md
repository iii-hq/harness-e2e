# Model card

This model scores how unusual a window of a series is. It was trained on 4,000 synthetic windows; no real data was used.

## Files

- the `.joblib` file: the fitted model, written with joblib
- `features.py`: the function of the model's first step

The model file refers to `features.py` by the top-level module name `features`. The folder of `features.py` must be importable when the model is loaded.

## Versions

| | Version |
| --- | --- |
| Python | 3.12.13 |
| scikit-learn | 1.10.0 |
| joblib | 1.6.0 |
| numpy | 2.5.5 |
| scipy | 1.18.1 |

## Input

A window is 24 evenly spaced raw values of one series, oldest first. The model takes an array of shape `(n, 24)`, one window per row.

## Steps

A `Pipeline` of three steps:

1. `features`: `FunctionTransformer(features.window_features)`, raw values to six features
2. `scale`: `StandardScaler()`
3. `forest`: `IsolationForest(n_estimators=200, random_state=20261208)`, every other argument at its default

The features, in order. `z` is the window minus its mean, divided by its standard deviation; `features.py` has the exact arithmetic.

1. `last`: `z` of the newest value
2. `jump`: the largest step between two neighbours in `z`
3. `slope`: the least-squares trend of `z`
4. `spread`: the standard deviation against the level
5. `lag1`: the mean product of neighbours in `z`
6. `tail`: the mean of `z` to the fourth power

## Output

`decision_function` gives the score. A lower score is more abnormal, and a score below 0 is an outlier (`predict` gives -1).
