---
name: tiered-council
description: Run a council of current entry-tier models that can request targeted help from progressively stronger models, with blind alternate-model reviews and a final master-tier selection. Use when the user asks for a tiered, adaptive, or low-cost council; use `council` for its fixed review panel.
---

# Tiered Council

Use three provider-diverse entry-tier models to produce independent candidate solutions. Let a solver request targeted advice from higher tiers only when it encounters a real hurdle. Review candidate outputs blindly with alternate models after each round, then have the master tier select the final candidate.

## Resolve members

In T3 Code, call `orchestrator_capabilities` before delegation and use `delegate_task` for each run. Elsewhere, use the available agent/delegation mechanism. Resolve the current model catalog at invocation time; do not hard-code model IDs or rely on names staying current.

For each of Claude, GPT, and Gemini, select the newest generally available entry/basic model as a solver. Build that provider's escalation ladder from the available models, in order:

1. Entry/basic solver (for example, Haiku, Luna, or the current Gemini equivalent).
2. Senior/middle model (for example, Sonnet, Terra, or the current equivalent).
3. Master model (for example, Opus, Sol, Neon, or the current equivalent).
4. Deity/top model, if available (for example, Fable, Astra, or the current equivalent).

Use the catalog's capability/tier information where available. Do not assume that examples are exact product names or that every provider has every tier. If a model or provider is unavailable, rate-limited, or otherwise cannot be called, skip it and record the gap; do not silently substitute a different tier or provider. Continue with available council members.

## Configure the run

- Use the number of rounds the user specifies. Default to one round.
- If the user gives a success target, stop once the agreed target is met. Otherwise, complete the requested rounds; if no count was given, complete one.
- For software changes, first address known defects and outstanding review comments that affect the task. Give all solvers the same current implementation and relevant context. Keep independent candidate changes isolated in separate worktrees/branches.
- For non-code tasks, give each solver the same brief and ask for a complete candidate output.
- Do not expand the task's scope. Set concrete acceptance criteria before the first round when they can be derived from the request; use the user's stated goal as the target.

## Round workflow

### 1. Independent candidate work

Start one entry-tier solver per available provider in parallel. Give each the same task, context, acceptance criteria, and output format. Ask them to work independently and return a candidate plus a short rationale and unresolved questions. Do not expose other candidates or their authors.

Each solver decides whether it can proceed at its current tier. A solver may request help only for a specific blocked subproblem, uncertainty, or unusually challenging decision. It must first state what it tried, what remains unclear, and the narrow question for the senior. Escalate one rung at a time along that provider's ladder. The senior's role is consultation: ask for an explanation, options, critique, or a focused answer to the question. It must not take over or complete the whole task. The original solver applies any advice and remains responsible for its candidate.

Escalation is optional at every rung. Do not escalate merely because a higher tier exists. Continue to the next rung only if the solver remains materially blocked after considering the prior advice. Stop escalation when the hurdle is cleared, the solver can make a reasoned choice, or no higher model is available. Track which tiers were reached and what advice was used.

### 2. Blind alternate-model review

After candidates are ready, assign each one a fresh reviewer from a different provider/model than its author. Rotate reviewers so no model reviews its own candidate. If there are fewer than two available providers, perform the available independent reviews and document the limitation.

Give reviewers candidates under randomized neutral labels. Remove author, provider, branch, and consultation history from the review brief. Reviewers may know the task and acceptance criteria, but must not be told which model produced which candidate. Ask each reviewer to assess every candidate assigned to it against the same criteria, identify concrete failures and strengths, and rank the candidates. For code, reviewers are read-only and should run the relevant checks when available. Do not accept a reviewer's unverified claim as a reproduced defect.

Collect findings and verify reported faults yourself. Compare candidates with the current incumbent as well as each other; do not advance a weaker result. Select the best candidate that meets the acceptance criteria, considering correctness, completeness, and review evidence. Preserve the incumbent and each round's best result as final-review candidates. If none meets the bar, keep the best-supported partial result as the starting point for the next round and state what remains unmet. If the result meets the user's target, stop early.

### 3. Advance rounds

For the next round, use the current best result as the common starting point and ask the entry-tier solvers for independent improvements. Include prior-round findings and unresolved criteria, but keep candidate and author identities hidden from reviewers. Do not restart from the original baseline unless the current best is invalid or the user asks.

## Final master review

After the requested rounds finish or the user's target is met, send the preserved incumbent and best result from each completed round, task, acceptance criteria, and anonymized round evidence to the available master-tier models, normally one per provider. Do not disclose candidate authors or provider mapping. Ask each master to review independently, identify correctness or quality concerns, and choose/rank the best implementation. Masters are reviewers at this stage; they do not rewrite or take over the task.

Resolve disagreements by checking claims against the artifacts and acceptance criteria. Adopt the strongest candidate that meets the bar. If no candidate meets it, report that clearly and provide the best current result plus remaining gaps. For code, integrate the selected changes into the working branch and run the checks relevant to the change. Do not let repeated rounds introduce unrelated scope.

## Limits and continuation record

If rate limits, usage limits, tool failures, or unavailable tiers prevent a call, skip that agent and continue with those available. Never wait indefinitely for a blocked delegate. Preserve a concise continuation record in the final response (and in the PR description when there is one): completed rounds, candidates/review status, highest tier reached per provider, skipped agents and reason, current best artifact/branch, unmet criteria, and the next useful action. This record should let the user resume later without reconstructing the run.

## Report

Report the selected output and why it won, relevant verified defects or disagreements, and the tier path used. Include a compact round table with randomized candidate labels, acceptance status, reviewer outcome, and whether each candidate advanced. Never attribute a candidate to its author in the blind review materials; author attribution may be included in the final report if useful. Include the continuation record whenever any work was skipped or a target remains unmet.
