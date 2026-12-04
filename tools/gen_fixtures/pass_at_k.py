# /// script
# requires-python = "==3.13.*"
# dependencies = []
# ///
"""Writes the pass@k and pass^k values that evalstats must match.

Both are worked out exactly with integer arithmetic (math.comb and fractions),
so no library is trusted.

Run from the repo root: uv run tools/gen_fixtures/pass_at_k.py
"""

import json
from fractions import Fraction
from math import comb
from pathlib import Path

OUT = Path(__file__).parents[2] / "crates/evalstats/tests/golden/pass_at_k.json"

# (runs n, passes c, k)
inputs = []
# Every possible case for small batches.
for n in range(1, 13):
    for c in range(n + 1):
        for k in range(1, n + 1):
            inputs.append((n, c, k))
# Larger batches, where a careless formula loses precision.
for n in (20, 50, 100, 1000, 10_000):
    for c in (0, 1, 2, n // 10, n // 2, n - 2, n - 1, n):
        for k in (1, 2, 5, 10, n // 2, n - 1, n):
            if 1 <= k <= n:
                inputs.append((n, c, k))

cases = []
for n, c, k in inputs:
    # At least one of k draws without replacement from the n runs passes.
    at_least_one = 1 - Fraction(comb(n - c, k), comb(n, k))
    # All k draws pass.
    all_pass = Fraction(comb(c, k), comb(n, k))
    cases.append(
        {
            "trials": n,
            "passes": c,
            "k": k,
            "pass_at_k": float(at_least_one),
            "pass_hat_k": float(all_pass),
        }
    )

# One case per line keeps the file small.
OUT.write_text("[\n" + ",\n".join(json.dumps(case) for case in cases) + "\n]\n")
print(f"wrote {len(cases)} cases to {OUT}")
