# /// script
# requires-python = "==3.13.*"
# dependencies = ["numpy==2.5.5", "scipy==1.18.1"]
# ///
"""Writes the answers that evalstats must match.

Run from the repo root: uv run tools/gen_fixtures/mean_se.py
"""

import json
from pathlib import Path

import numpy as np
from scipy import stats

OUT = Path(__file__).parents[2] / "crates/evalstats/tests/golden/mean_se.json"

rng = np.random.default_rng(20261201)

inputs = {
    "8 of 10 passed": [1] * 8 + [0] * 2,
    "all passed": [1] * 10,
    "none passed": [0] * 10,
    "two runs": [0, 1],
    "durations in seconds": [17.4, 8.9, 18.3, 22.05, 19.6],
    "negative and positive": [-3.5, -1.0, 0.0, 2.25, 10.0],
    # Small differences between large numbers lose precision in careless formulas.
    "large offset": [1e9 + x for x in (0.1, 0.4, 0.5, 0.9, 1.3)],
    "1000 random values": rng.lognormal(mean=3.0, sigma=1.0, size=1000).tolist(),
}

cases = [
    {
        "name": name,
        "values": [float(v) for v in values],
        "mean": float(np.mean(values)),
        "standard_error": float(stats.sem(values)),
    }
    for name, values in inputs.items()
]

OUT.write_text(json.dumps(cases, indent=1) + "\n")
print(f"wrote {len(cases)} cases to {OUT}")
