# /// script
# requires-python = "==3.13.*"
# dependencies = ["numpy==2.5.5", "scipy==1.18.1"]
# ///
"""Writes the exact distributions that evalstats' task bootstraps must follow.

A bootstrap with endless resamples draws from a distribution that can be worked
out exactly, so there is no random reference to compare with. For T tasks of n
runs each, the total number of passes in a redraw has this distribution:

  naive      Binomial(T * n, overall pass rate): runs redrawn one by one,
             ignoring which task they belong to.
  cluster    the sum of T draws of one task's pass count, tasks redrawn whole.
  two_stage  the sum of T draws where a task is redrawn and then its runs are
             redrawn too, so one draw is a mixture of Binomial(n, task rate).

Each case stores that distribution as a cumulative sum. The test checks that
each end of our interval sits where the exact cumulative probability is the
target, give or take what 100,000 random resamples can settle.

Run from the repo root: uv run tools/gen_fixtures/task_bootstrap.py
"""

import json
from pathlib import Path

import numpy as np
from scipy import stats

OUT = Path(__file__).parents[2] / "crates/evalstats/tests/golden/task_bootstrap.json"


def distribution(method, tasks):
    """The probability of each total number of passes, from 0 to T * n."""
    t = len(tasks)
    n = tasks[0][1]
    passes = [p for p, _ in tasks]
    if method == "naive":
        return stats.binom.pmf(np.arange(t * n + 1), t * n, sum(passes) / (t * n))
    if method == "cluster":
        one = np.zeros(n + 1)
        for p in passes:
            one[p] += 1 / t
    else:
        one = sum(stats.binom.pmf(np.arange(n + 1), n, p / n) for p in passes) / t
    total = np.array([1.0])
    for _ in range(t):
        total = np.convolve(total, one)
    return total


rng = np.random.default_rng(20261204)


def tasks_of(passes, n):
    return [(int(p), n) for p in passes]


# (name, tasks)
inputs = [
    ("10 tasks of 10 runs, mixed", tasks_of([10, 10, 9, 9, 8, 7, 5, 3, 1, 0], 10)),
    ("10 tasks of 10 runs, mostly easy", tasks_of([10, 10, 10, 10, 10, 9, 9, 8, 6, 2], 10)),
    ("10 tasks of 5 runs", tasks_of([5, 5, 4, 4, 3, 3, 2, 1, 0, 5], 5)),
    ("20 tasks of 10 runs, easy or hard", tasks_of([10] * 9 + [0] * 7 + [5, 7, 3, 9], 10)),
    ("5 tasks of 10 runs", tasks_of([9, 6, 6, 2, 0], 10)),
    ("30 tasks of 3 runs", tasks_of(rng.integers(0, 4, 30), 3)),
    ("12 tasks of 20 runs", tasks_of(rng.integers(0, 21, 12), 20)),
    ("10 tasks of 10 runs, same rate", tasks_of([5] * 10, 10)),
    ("10 tasks, all pass but one", tasks_of([10] * 9 + [9], 10)),
]

# Random batches too, because an exact answer is only usable where it is not
# too close to call, and most hand-picked ones are.
for index in range(8):
    t = int(rng.integers(5, 31))
    n = int(rng.integers(3, 21))
    # Task difficulty varies a lot between tasks, as it does in real suites.
    rates = rng.beta(0.6, 0.6, t)
    inputs.append((f"random batch {index}: {t} tasks of {n} runs", tasks_of(rng.binomial(n, rates), n)))

cases = []
for name, tasks in inputs:
    t, n = len(tasks), tasks[0][1]
    total = sum(p for p, _ in tasks)
    for method in ("naive", "cluster", "two_stage"):
        # Every redraw is the same when every task agrees (cluster) or every run does.
        if method == "cluster" and len({p for p, _ in tasks}) == 1:
            continue
        if method != "cluster" and total in (0, t * n):
            continue
        for level in (0.95, 0.8, 0.99):
            if level != 0.95 and name != "10 tasks of 10 runs, mixed":
                continue
            cases.append(
                {
                    "name": f"{name}, {method}, level {level}",
                    "tasks": tasks,
                    "method": method,
                    "level": level,
                    "cdf": [float(x) for x in np.cumsum(distribution(method, tasks))],
                }
            )

OUT.write_text("[\n" + ",\n".join(json.dumps(case) for case in cases) + "\n]\n")
print(f"wrote {len(cases)} cases to {OUT}")
