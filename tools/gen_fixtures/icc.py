# /// script
# requires-python = "==3.13.*"
# dependencies = ["numpy==2.5.5", "scipy==1.18.1"]
# ///
"""Writes the intraclass correlations that evalstats must match.

The one-way ICC, ICC(1), follows from the F statistic of a one-way ANOVA of the
runs grouped by task: ICC = (F - 1) / (F + k - 1) for k runs per task. scipy
works F out from the raw 0/1 results of every run, not from counts.

Run from the repo root: uv run tools/gen_fixtures/icc.py
"""

import json
from pathlib import Path

import numpy as np
from scipy import stats

OUT = Path(__file__).parents[2] / "crates/evalstats/tests/golden/icc.json"
rng = np.random.default_rng(20261204)

cases = []
for tasks in (3, 5, 10, 20, 50):
    for runs in (2, 3, 5, 10, 20):
        for kind in ("same rate", "spread", "bimodal"):
            if kind == "same rate":
                rates = np.full(tasks, 0.4)
            elif kind == "spread":
                rates = rng.beta(2, 2, tasks)
            else:
                rates = rng.choice([0.05, 0.95], tasks)
            passes = rng.binomial(runs, rates)
            # One 0/1 result per run, grouped by task.
            groups = [np.array([1.0] * p + [0.0] * (runs - p)) for p in passes]
            if all(len(set(g)) == 1 for g in groups) and len({g[0] for g in groups}) == 1:
                continue  # every run agrees, so the ICC is undefined
            f = stats.f_oneway(*groups).statistic
            icc = 1.0 if np.isinf(f) else (f - 1) / (f + runs - 1)
            cases.append(
                {
                    "tasks": [[int(p), runs] for p in passes],
                    "icc": float(icc),
                }
            )

OUT.write_text("[\n" + ",\n".join(json.dumps(case) for case in cases) + "\n]\n")
print(f"wrote {len(cases)} cases to {OUT}")
