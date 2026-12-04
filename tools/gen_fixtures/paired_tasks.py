# /// script
# requires-python = "==3.13.*"
# dependencies = ["numpy==2.5.5", "scipy==1.18.1"]
# ///
"""Writes the paired comparisons of two configs over the same tasks.

Each task has a pass count under each config. The difference per task is the
second pass rate minus the first. The interval comes from scipy's bootstrap of
the mean difference, and the p-value from a sign-flip permutation test worked
out exactly, by trying every one of the 2^T ways to flip the signs.

Run from the repo root: uv run tools/gen_fixtures/paired_tasks.py
"""

import json
from pathlib import Path

import numpy as np
from scipy import stats

OUT = Path(__file__).parents[2] / "crates/evalstats/tests/golden/paired_tasks.json"
SLACK = 1e-9  # sums that differ by less than this are the same size


def exact_p_value(diffs):
    """The share of sign flips whose mean is at least as far from 0 as ours."""
    t = len(diffs)
    observed = abs(diffs.sum())
    bits = np.arange(t)
    count = 0
    chunk = 1 << 16
    for start in range(0, 1 << t, chunk):
        masks = np.arange(start, min(start + chunk, 1 << t))
        signs = 1 - 2 * ((masks[:, None] >> bits) & 1)
        count += int((np.abs(signs @ diffs) >= observed - SLACK).sum())
    return count / (1 << t)


rng = np.random.default_rng(20261204)
# (name, tasks, runs per task under the first config, under the second)
inputs = []
for t, first_runs, second_runs, shift in [
    (8, 7, 11, 0.0),
    (10, 7, 11, 0.15),
    (10, 9, 13, -0.2),
    (12, 12, 20, 0.1),
    (14, 7, 11, 0.3),
    (20, 9, 13, 0.0),
    (22, 7, 11, 0.1),
]:
    base = rng.beta(0.8, 0.8, t)  # tasks differ a lot in difficulty
    first = rng.binomial(first_runs, base)
    second = rng.binomial(second_runs, np.clip(base + shift, 0, 1))
    inputs.append((f"{t} tasks, shift {shift}", t, first_runs, second_runs, first, second))

cases = []
for name, t, first_runs, second_runs, first, second in inputs:
    diffs = second / second_runs - first / first_runs
    for level in (0.95, 0.8):
        if level != 0.95 and t != 10:
            continue
        interval = stats.bootstrap(
            (diffs,),
            np.mean,
            n_resamples=100_000,
            batch=1000,
            confidence_level=level,
            method="percentile",
            rng=np.random.default_rng(1),
        )
        cases.append(
            {
                "name": f"{name}, level {level}",
                "first": [[int(p), first_runs] for p in first],
                "second": [[int(p), second_runs] for p in second],
                "level": level,
                "mean": float(diffs.mean()),
                "low": float(interval.confidence_interval.low),
                "high": float(interval.confidence_interval.high),
                "bootstrap_standard_error": float(interval.standard_error),
                "p_value": exact_p_value(diffs),
            }
        )

OUT.write_text("[\n" + ",\n".join(json.dumps(case) for case in cases) + "\n]\n")
print(f"wrote {len(cases)} cases to {OUT}")
