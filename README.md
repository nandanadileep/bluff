# bluff

**Did that change to your coding agent help, or did you get lucky?**

You switch models, rewrite a prompt or try another agent, and it seems better. bluff checks. It runs both setups on real bugs from a repo you choose, several times each, grades the work with tests the agent never sees, and tells you whether the difference is bigger than luck. When the runs cannot tell, it says so.

It is a command-line tool written in Rust, for macOS and Linux. It runs Claude Code out of the box, and any other command-line agent through a config file.

> **Status:** early. The statistics are checked against reference values and simulations. No full study has been run with it yet, so there are no published results here about which agent is better.

## How it works

1. **Mine.** `bluff mine` looks through a repo's history for commits that fixed an issue and changed its tests. Each one that checks out becomes a task: the issue text is the instruction, and the code before the fix is the starting point.
2. **Run.** The agent works in its own copy of the code, without the fix and without its tests.
3. **Grade.** Its changes are copied to a clean checkout. The fix's tests must now pass, and the tests nearby must still pass. Changes the agent made to test files are thrown away.
4. **Compare.** The two setups take turns on the same tasks. The result is a difference with an interval and a p-value, printed only when all runs are done.

## Install

You need:

- Rust 1.89 or newer, and git
- [Claude Code](https://claude.com/claude-code), logged in, or another agent (see [below](#using-another-agent))
- For mining: the [GitHub CLI](https://cli.github.com) (`gh`), logged in
- On Linux, Claude Code's sandbox also needs `bubblewrap` and `socat`

```sh
cargo install --git https://github.com/nandanadileep/bluff bluff
bluff help
```

## Quick start

Work in an empty folder. bluff writes its results to `results/` in the folder you run it from. The examples use [uv](https://docs.astral.sh/uv/) to install Python packages.

### 1. Find tasks in a repo

Mining works on Python repos on GitHub that use pytest and link their fixes to issues. First look at what is there. This is free and runs none of the repo's code:

```sh
bluff mine OWNER/REPO --scan 1000
```

Then verify the candidates and write them as task files:

```sh
bluff mine OWNER/REPO --scan 1000 --max-tasks 10 \
  --setup "uv venv -q .venv && uv pip install -q --python .venv -e . pytest" \
  --pytest ".venv/bin/python -m pytest -q -p no:cacheprovider" \
  --reuse-setup
```

> **This runs the repo's setup and tests on your machine, without a sandbox.** Only mine repos you trust.

`--setup` is whatever installs the repo in a fresh checkout, so change it to suit yours. `--reuse-setup` builds each task's environment once and copies it for every run. Use it only when setup installs everything inside the checkout, as a `.venv` does.

Verifying takes a while: 10 tasks from [click](https://github.com/pallets/click), a small library, took more than 10 minutes. Slower tests take longer.

A candidate is kept only if the fix's tests fail before the fix and pass after it, three times out of three, and the real fix passes when graded like an agent's work.

**If most candidates are dropped**, the setup command probably does not suit older commits. The reason printed with each one says what went wrong. A common cause is a newer test runner refusing old test files. On click, `'pytest<9'` in place of `pytest` in `--setup` rescued a commit that the newest version could not load.

**Read the task files in `tasks-mined/` before you pay for runs.** Delete a task whose tests check something the issue never asked for. The ones marked `READ IT` are the likeliest.

### 2. Describe the two setups

`plain.toml`:

```toml
id = "plain"
model = "claude-sonnet-5-5"
```

`run-tests.toml`:

```toml
id = "run-tests"
model = "claude-sonnet-5-5"
append_system_prompt = "Before you finish, run the project's tests and check that they pass."
```

Change one thing at a time. If the model and the prompt both differ, you cannot tell which one mattered.

### 3. Compare them

> **This step costs money.** The number of runs is tasks x trials x 2. One Claude Code run stops itself at about $1, so 10 tasks with 3 trials is 60 runs and at most about $60.

```sh
bluff compare tasks-mined plain.toml run-tests.toml --trials 3 --max-usd 20
```

`--max-usd` stops the command once it has spent about that much. Run the same command again to continue: finished runs are kept, and the limit starts again from zero.

To try one task first:

```sh
bluff run tasks-mined/SOME-TASK.toml --config plain.toml
```

### 4. Read the result

Look for the line that starts with `reading:`. It is missing when there is nothing to compare, for example when every task changed by the same amount, and bluff says why.

| It says | It means |
|---|---|
| the runs point to a real difference | The interval leaves out 0 and the p-value is 0.05 or less. |
| unclear | The interval leaves out 0 but the p-value is above 0.05. Do not call it a difference. |
| cannot tell a real difference from luck | Anything in the printed range fits the runs, including no difference. |

"Cannot tell" is the most common answer with few tasks, and it does not mean the setups are equal.

Even a perfect score says less than it seems to. These are 10 real runs of one easy task:

```text
counted runs: 10
passed: 10 of 10 = 100.0%
95% interval (Clopper-Pearson): 69.2% to 100.0%
```

### 5. See why runs failed

```sh
bluff why tasks-mined/SOME-TASK.toml results/SOME-BATCH
bluff trace results/SOME-BATCH/run-01
```

`why` gives each run one reason, such as "never found the right file" or "changed the right file, the bug is still there". `trace` shows what the agent did. Both read the logs of Claude Code and Command Code. For other agents, `why` uses only the grading and the saved patch.

## How many tasks do I need?

More than you would like. `bluff power` works it out from how much the difference between the setups varies from task to task. `bluff compare` prints that spread, so run a small pilot first.

```console
$ bluff power --sd 40 --effect 15
spread of per-task differences 40.0 percentage points, two-sided test at 0.05
to find a difference of 15.0 percentage points with probability 80%: 56 tasks
normal approximation: a little optimistic under about 30 tasks, and only as good as the pilot's spread
```

## Commands

| Command | What it does | Starts agents |
|---|---|---|
| `bluff mine <repo>` | Finds fix commits and turns them into tasks | no |
| `bluff run <task>` | Runs one task under one config | **yes** |
| `bluff compare <task or folder> <a> <b> --trials N` | Runs two configs and compares them | **yes** |
| `bluff study <study.toml>` | `compare`, with every setting in one file | **yes** |
| `bluff report <study.toml>` | Comparison, failure reasons and study size of a finished study | no |
| `bluff summary <batch>` | Pass rate of one task under one config | no |
| `bluff trace <run or batch>` | What the agent did | no |
| `bluff retrieval <task> <batch>` | Whether it found the files the real fix changed | no |
| `bluff why <task> <batch>` | Why each run failed | no |
| `bluff power` | How many tasks a study needs | no |

`bluff help` lists every option. A batch is the folder in `results/` that holds the runs of one task under one config.

For a result you want to publish, write a study file and commit it before the first run. That way nobody can pick the settings after seeing the results. See [`studies/example.toml`](studies/example.toml).

`bluff report` finds the saved runs by the version of each agent, so it needs the same versions installed that made them.

## Using another agent

```toml
id = "my-agent"
model = "some-model"

[custom_agent]
command = ["my-agent", "--model", "{model}", "--prompt", "{instruction}"]
version_command = ["my-agent", "--version"]
# Exit codes that mean it finished, so its work is tested. The default is [0].
finished_exit_codes = [0]
# Exit codes that are not its fault, such as a failed login or no credits.
# Without them, such a run counts as a failure of the agent.
infra_exit_codes = [3]

# Optional, and recommended: run it in Docker.
[custom_agent.container]
image = "my-agent-image:1"
env = ["MY_AGENT_API_KEY"]
```

Without `{instruction}` in the command, the instruction goes in on stdin. [`configs/command-code.toml`](configs/command-code.toml) is a working example.

bluff cannot see what a custom agent spends, and cannot stop it. Each of its runs counts as $1 towards `--max-usd`, whatever it really costs.

## What is and is not sandboxed

| What runs | Where |
|---|---|
| Claude Code's shell commands | Claude Code's own sandbox: no network, and they can write only to the task's folder. They can still read other files on your machine. The repo's own Claude Code settings are loaded, and hooks in them run outside the sandbox. |
| A custom agent with a `container` | Docker. It sees the task's folder and the variables you list. It has network access. |
| A custom agent without one | **Your machine, with your files, environment and network** |
| Setup and tests, in mining and in grading | **Your machine.** Grading runs code the agent wrote. |

If that is too much, run bluff itself in a virtual machine.

## Where things are kept

- Task files: `tasks-mined/`, or the folder you give to `--out`.
- Results: `results/`, in the folder you run bluff from.
- Built environments (with `--reuse-setup`): `~/.cache/bluff`, or `$XDG_CACHE_HOME/bluff`. They can get large. Delete the folder to free the space or to build again.

## The statistics

| Question | Method |
|---|---|
| One setup, one task | Clopper-Pearson interval |
| Two setups, one task | Newcombe interval and Fisher's exact test |
| One setup, many tasks | Two-stage bootstrap over tasks and runs |
| Two setups, many tasks | Paired bootstrap over tasks and a sign-flip permutation test |

- **Tasks are the sample, not runs.** Ten runs of one task say a lot about that task and little about the next one.
- **Calling a difference real takes both the interval and the p-value.** In simulations of two identical setups, the bootstrap interval alone left out 0 in 5% to 15% of comparisons. Asking for both brought that to 5% or less. The [full table](crates/evalstats/examples/coverage-results.txt) is in the repo, and you can rerun it: `cargo run --release -p evalstats --example coverage`.
- **A problem on our side never counts against the agent.** A failed login or a dropped connection is an infra error, reported separately and left out of the pass rate. Timeouts and crashes of the agent do count as failures.
- **Runs that measured different things are never mixed.** A new agent version, task or setting starts a new batch.

The methods are in [`crates/evalstats`](crates/evalstats), a separate library with no ties to the rest. Its tests compare it with reference values from Python, mostly SciPy and statsmodels.

## Limits

- Mining supports GitHub, pytest, and fixes that link to an issue. You can write tasks for other languages by hand: a task is a TOML file with a commit and two test commands.
- Public bug fixes may be in a model's training data. That can raise every pass rate.
- With fewer than 10 tasks the intervals are too narrow. bluff prints a warning.
- `why` can count files your setup command creates as changes by the agent, unless git ignores them.
- A finished study only speaks for tasks like the ones in it.

## Example tasks

[`tasks-mined/`](tasks-mined) has 40 tasks mined from [pandas](https://github.com/pandas-dev/pandas). Each one builds pandas from source, so the first run of a task is slow. Four of them turned out not to be bugs; [`studies/pandas-pilot.toml`](studies/pandas-pilot.toml) names them. The issue texts were written by pandas contributors, and each file links to its issue.

## Development

```sh
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

The tests use fake agents, so they cost nothing.

| Folder | What is in it |
|---|---|
| `crates/cli` | The `bluff` command: mining, running, grading, reports |
| `crates/core` | Task, config and result types |
| `crates/evalstats` | The statistics |
| `tools/gen_fixtures` | Python scripts that make the reference values for the tests |

## Licence

[MIT](LICENSE)
