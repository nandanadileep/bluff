# /// script
# requires-python = "==3.13.*"
# dependencies = ["numpy==2.5.5", "scipy==1.18.1"]
# ///
"""Writes the intervals that evalstats must match.

Run from the repo root: uv run tools/gen_fixtures/clopper_pearson.py
"""

import json
from pathlib import Path

from scipy import stats

OUT = Path(__file__).parents[2] / "crates/evalstats/tests/golden/clopper_pearson.json"

# (passes, trials, confidence level)
inputs = []
# Every possible result for the small batches bluff will mostly see.
for trials in (1, 2, 3, 5, 10, 20, 30, 50):
    inputs += [(passes, trials, 0.95) for passes in range(trials + 1)]
for level in (0.5, 0.8, 0.9, 0.99, 0.999):
    inputs += [(passes, 10, level) for passes in range(11)]
for trials in (100, 1000, 10_000):
    for passes in (0, 1, trials // 10, trials // 2, trials - 1, trials):
        inputs.append((passes, trials, 0.95))

cases = []
for passes, trials, level in inputs:
    interval = stats.binomtest(passes, trials).proportion_ci(level, method="exact")
    cases.append(
        {
            "passes": passes,
            "trials": trials,
            "level": level,
            "low": float(interval.low),
            "high": float(interval.high),
        }
    )

OUT.write_text(json.dumps(cases, indent=1) + "\n")
print(f"wrote {len(cases)} cases to {OUT}")
