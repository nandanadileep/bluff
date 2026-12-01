# /// script
# requires-python = "==3.13.*"
# dependencies = ["numpy==2.5.5", "scipy==1.18.1"]
# ///
"""Writes the bootstrap intervals that evalstats must come close to.

Run from the repo root: uv run tools/gen_fixtures/bootstrap.py
"""

import json
from pathlib import Path

import numpy as np
from scipy import stats

OUT = Path(__file__).parents[2] / "crates/evalstats/tests/golden/bootstrap.json"

rng = np.random.default_rng(20261201)
skewed = rng.lognormal(mean=3.0, sigma=1.0, size=40).tolist()

# (name, values, confidence level)
inputs = [
    ("8 of 10 passed", [1] * 8 + [0] * 2, 0.95),
    ("durations in seconds", [17.4, 8.9, 18.3, 22.05, 19.6, 16.8, 31.2, 18.9], 0.95),
    ("costs in dollars", [0.053, 0.038, 0.041, 0.062, 0.047, 0.039, 0.088], 0.95),
    # A long tail makes the two ends sit at different distances from the mean.
    ("40 skewed values", skewed, 0.95),
    ("40 skewed values", skewed, 0.80),
    ("40 skewed values", skewed, 0.99),
    ("200 normal values", rng.normal(loc=-5.0, scale=2.0, size=200).tolist(), 0.95),
]

cases = []
for name, values, level in inputs:
    values = [float(v) for v in values]
    interval = stats.bootstrap(
        (values,),
        np.mean,
        n_resamples=100_000,
        batch=1000,
        confidence_level=level,
        method="percentile",
        rng=np.random.default_rng(1),
    ).confidence_interval
    cases.append(
        {
            "name": f"{name} at {level}",
            "values": values,
            "level": level,
            "low": float(interval.low),
            "high": float(interval.high),
            "standard_error": float(stats.sem(values)),
        }
    )

OUT.write_text(json.dumps(cases, indent=1) + "\n")
print(f"wrote {len(cases)} cases to {OUT}")
