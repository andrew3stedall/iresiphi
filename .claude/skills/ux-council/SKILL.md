---
name: ux-council
description: Trigger this if the user says 'ux-council' or 'ux council'. Hill-climbs the app's UX with a council of reviewers scoring real screenshots against reference apps until every reviewer meets the target score.
---

# UX Council

Run the `council` skill as a hill climb on the user experience. Follow all
of council's rules (delegates, rounds, scores, PR description, scope
limits); this skill changes what is reviewed and when the climb stops.

## Stack

Find the project's UI stack before the first round: its framework,
component library and styling system, from the project's AGENTS.md or
CLAUDE.md, its package manifest and its existing components. Tell every
reviewer what it is. Fixes must use it: prefer an existing component from
the project's library over hand-rolled markup, and do not add other UI or
styling libraries. Reviewers should flag UI that ignores it.

## Setup

1. **Target.** Use the score the user gives ("ux council to 9.5").
   Default: 9.
2. **Scope.** List the screens and flows under review. Default: every screen
   in the app, including every variant of a screen and every state of a flow
   (empty, loading, active, error, success).
3. **References.** Read `docs/research/ux-references.md`. If it is missing,
   run the `research` skill to pick 2-3 well-designed apps closest to this
   one in purpose, with the reasons, links, and screenshots or how to capture
   them, and save it there. Reuse it on later runs; refresh it only when the
   user asks.
4. **Direction.** Pass any taste notes from the user ("keep it colourful",
   "don't move the nav") to every reviewer, every round.

## Screenshots

Every round, capture real screenshots yourself with browser or computer-use
tools. Never review from code alone. Cover each screen in scope in light and
dark mode, at phone (390px) and desktop (1440px) widths, plus the same views
of the reference apps. Keep the round-1 screenshots as the "before" set.

## Scoring

Each reviewer scores this app and each reference app from 1-10, to one
decimal, in every category:

- **Hierarchy**: the eye lands on what matters; secondary areas recede.
- **Layout and spacing**: alignment, rhythm, nothing cluttered.
- **Typography**: scale, weight and readability.
- **Colour and contrast**: readable in both themes, colour used with intent.
- **Consistency**: labels, radius, icons, fonts and indicators match across
  screens.
- **Ease of use**: obvious primary actions, few steps, clear feedback,
  forgiving of mistakes; buttons look like buttons.
- **States and responsiveness**: empty, loading, error and success states;
  works at every width; text truncates the part that matters least.
- **Accessibility**: keyboard, focus states, screen readers, touch targets.

Ask for concrete, prioritised fixes, not general taste.

Do not tell reviewers the target score or that this is a hill climb; just ask
for honest scores. Start a fresh reviewer every round. Scores are noisy:
use the reference scores as the yardstick each round.

## The climb

Done when every reviewer gives this app at least the target in every category
and scores it at or above every reference app.

Start every council member in parallel each round, at high effort. Do not
stage them or let one reviewer gate the others: a single reviewer's taste
drifts and flip-flops between rounds. Average their scores per category and
fix the problems they agree on first. If the user asks for staging, confirm
that is what they mean before running one reviewer alone.

Stop after 8 rounds without reaching the goal and report where scores stalled.

If the user raises the target after a successful climb, keep the finished
work mergeable: start a new worktree and stack the new PR on the previous one.

## Report

In the PR description (or final reply if there is no PR), put a council table
with one row per reviewer and category per round, an average row, the
reference scores alongside, and before/after screenshots annotated with
arrows and a short note on each change, so the user can see what improved
at a glance.
