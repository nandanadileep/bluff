# /// script
# requires-python = "==3.13.*"
# dependencies = ["numpy==2.5.5", "scipy==1.18.1", "statsmodels==0.15.0"]
# ///
"""Writes the comparisons of two pass rates that evalstats must match.

The p-value is Fisher's exact test worked out in exact integer arithmetic,
checked against scipy wherever scipy is reliable. scipy is wrong for p-values
below about 1e-300, where floats lose their precision: it returned half of the
true value for 100 of 1000 against 900 of 1000. The interval comes from
statsmodels' Newcombe interval. The difference is the second rate minus the first.

Run from the repo root: uv run tools/gen_fixtures/compare_pass_rates.py
"""

import json
from fractions import Fraction
from math import comb
from pathlib import Path

from scipy import stats
from statsmodels.stats.proportion import confint_proportions_2indep

OUT = Path(__file__).parents[2] / "crates/evalstats/tests/golden/compare_pass_rates.json"

# (first passes, first trials, second passes, second trials, level)
inputs = []
# Every possible result for the small batches bluff will mostly see.
sizes = (1, 3, 5, 10, 20)
for first_trials in sizes:
    for second_trials in sizes:
        for first in range(first_trials + 1):
            for second in range(second_trials + 1):
                inputs.append((first, first_trials, second, second_trials, 0.95))
for level in (0.5, 0.8, 0.9, 0.99):
    for first in range(11):
        for second in range(11):
            inputs.append((first, 10, second, 10, level))
# Unequal and larger batches.
for first_trials, second_trials in ((100, 100), (30, 80), (1000, 1000), (2000, 50)):
    for first_rate in (0, 0.01, 0.1, 0.5, 0.9, 1):
        for second_rate in (0, 0.02, 0.1, 0.55, 0.9, 1):
            inputs.append(
                (
                    round(first_rate * first_trials),
                    first_trials,
                    round(second_rate * second_trials),
                    second_trials,
                    0.95,
                )
            )



def exact_fisher(first, first_trials, second, second_trials):
    """Adds up every split that is no more likely than the observed one."""
    passes = first + second
    total = comb(first_trials + second_trials, passes)

    def chance(x):
        return Fraction(comb(first_trials, x) * comb(second_trials, passes - x), total)

    seen = chance(first)
    low = max(0, passes - second_trials)
    high = min(passes, first_trials)
    return float(sum(c for x in range(low, high + 1) if (c := chance(x)) <= seen))


cases = []
for first, first_trials, second, second_trials, level in inputs:
    p_value = exact_fisher(first, first_trials, second, second_trials)
    from_scipy = stats.fisher_exact(
        [[first, first_trials - first], [second, second_trials - second]]
    ).pvalue
    if p_value > 1e-300:
        assert abs(from_scipy - p_value) <= 1e-9 * p_value, (first, second, p_value, from_scipy)
    # statsmodels subtracts the second group from the first, so pass ours reversed.
    low, high = confint_proportions_2indep(
        second, second_trials, first, first_trials,
        method="newcomb", compare="diff", alpha=1 - level,
    )
    cases.append(
        {
            "first_passes": first,
            "first_trials": first_trials,
            "second_passes": second,
            "second_trials": second_trials,
            "level": level,
            "p_value": float(p_value),
            "low": float(low),
            "high": float(high),
        }
    )

# One case per line keeps the file small.
OUT.write_text("[\n" + ",\n".join(json.dumps(case) for case in cases) + "\n]\n")
print(f"wrote {len(cases)} cases to {OUT}")
