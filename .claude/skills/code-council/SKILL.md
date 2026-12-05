---
name: code-council
description: Trigger this if the user says 'code-council' or 'code council'. Runs rounds where each council model writes its own fix for a bug or coding issue, every model tests and scores all the candidate fixes blind, and the fastest correct fix is implemented before the next round.
---

# Code Council

Run the `council` skill as a contest between fixes. Follow all of
council's rules (members, models, effort, PR description, scope limits).
This skill changes what the delegates do. They write code instead of only
reviewing it, and every round has two phases.

**Correctness is a gate.** A fix that does not do what the code is meant to
do is out, however fast it is. Among correct fixes, **performance wins**.
Code quality only breaks ties.

## Setup

1. **Issue.** State the bug or task in one paragraph, with the files and
   behaviour involved. If it is a bug, reproduce it first.
2. **Rounds.** Use the count the user gives ("code council, 3 rounds").
   Default: 2.
3. **Toolchain.** Find the project's build, test, lint and benchmark
   commands in AGENTS.md, CLAUDE.md and the manifests. Tell every delegate
   what they are.
4. **Correctness bar.** Write a test that fails on the current code and
   passes only when the issue is fixed. Together with the existing suite,
   this is the bar every candidate must pass. If the issue is pure
   performance, the bar is the existing suite plus tests that pin the
   current behaviour on the affected path.
5. **Benchmark.** Write or pick a benchmark for the affected path that uses
   realistic input sizes, plus one input large enough to show differences in
   complexity. Run it on the current code to get the baseline.

Commit the tests and benchmark before round 1 so every candidate starts
from the same base.

## A round

### 1. Solve (3 delegates)

Start one solver per council model in parallel. Each works in its own
worktree (`delegate_task` with `isolation: "worktree"`) based on the current
commit. Give each solver a letter at random (A, B, C) and the branch
`code-council/r<round>-<letter>`. Keep the letter-to-model map to yourself.

Give each solver:

- the issue, the toolchain and the correctness bar
- the instruction to aim for the fastest correct fix, in this order:
  algorithm and complexity, then allocations and copies, then constant
  factors
- in later rounds, what was adopted and what was rejected in earlier
  rounds, and why

Each solver commits its fix to its branch, runs the tests, and returns:

- a summary of the approach
- why it is correct
- why it should be fast, and what it costs, such as memory use or
  complexity

### 2. Measure (you, serially)

Once the solvers are done, check out each branch in turn and run:

1. the correctness bar. A candidate that fails is out.
2. the benchmark, on the baseline and every surviving candidate. Run the
   candidates in rotation (base, A, B, C, base, A, ...), at least 5 runs
   each. Record the median and the spread.

Do the timing yourself, one run at a time. Benchmarks run in parallel slow
each other down and give noisy numbers.

### 3. Evaluate (3 delegates)

Start one evaluator per council model in parallel, read-only, each in its
own worktree. Each evaluator tests and scores **every** candidate, its own
model's fix included. They see candidates only by letter.

Give each evaluator the issue, the correctness bar, all candidate branches
and your benchmark numbers. Ask each evaluator, for each candidate, for:

- **Correctness**: pass or fail. A fail must come with a concrete input or
  test that shows the fault. Ask them to probe edge cases, error paths,
  concurrency and inputs the bar does not cover.
- **Performance** (1-10): whether the measured gain will hold on other
  inputs; complexity; hot paths the benchmark misses. Ask for any extra
  benchmark case that could change the ranking.
- **Quality** (1-10): readability, fit with the codebase's patterns, size of
  the change.

Evaluators run tests. They do not run benchmarks. They send benchmark cases
to you, and you run them serially.

### 4. Consolidate and implement

1. **Verify faults.** Reproduce every fault an evaluator reported. A fault
   that reproduces disqualifies the candidate; one that does not is
   dropped.
2. **Run extra benchmark cases** that evaluators proposed, on every
   surviving candidate, serially as before.
3. **Pick the winner**: the correct candidate with the best measured
   performance. If candidates are within the noise of each other, prefer
   the one evaluators scored higher on performance, then on quality.
4. **Combine** ideas from other candidates only when evaluators agree they
   are compatible. A combined fix is a new candidate: put it through the
   correctness bar and benchmark again before it can win.
5. **Implement** the winner on the working branch. Run the full checks and
   commit with the round number in the message.

If no candidate is correct and faster than the current code by more than
the noise, adopt nothing. Report that the code has converged and stop early.

The next round starts fresh delegates on the new commit. Delete the round's
candidate branches and worktrees once it is committed.

## Scope

Solvers fix the issue and speed up the path it touches. Reject changes
outside that path, even good ones; list them under follow-ups in the report.
Reject changes that weaken or delete a test to make a fix pass.

## Report

In the PR description (or final reply if there is no PR), replace council's
score table with one table per round:

```markdown
### Round 1

Baseline: 41.2 ms median (±0.8)

| Candidate | Model | Correct | Median | vs base | Perf (O/S/N) | Quality (O/S/N) | Result |
| --- | --- | --- | --- | --- | --- | --- | --- |
| A | GPT Sol | pass | 12.1 ms | -71% | 9/8/9 | 7/8/7 | adopted |
| B | Claude Opus | pass | 18.4 ms | -55% | 7/7/8 | 9/9/8 | |
| C | Gemini Neon | fail: empty input panics | | | | | out |
```

O/S/N are the scores from the Opus, Sol and Neon evaluators. Name the
benchmark and input sizes. Write one line on why the winner won, and list
any rejected out-of-scope ideas as follow-ups.
