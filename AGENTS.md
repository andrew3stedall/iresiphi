# Agent guidance

Repo-local skills are installed in `.agents/skills/` for Codex and `.claude/skills/` for Claude Code. Use a skill when its description matches the task or the user invokes it. The skills are copied into both directories so each agent can discover them natively.

The Matt Pocock engineering skills and their license are included in those directories. The pstack `unslop` skill is available as `unslop`; apply it when asked to clean up prose or documentation.

## Execution architecture

CI runs locally on this x86_64 machine through `scripts/ci/local.sh`. Builds,
tests and workloads may run locally. Do not wait on GitHub Actions for PR
checks: run `scripts/ci/local.sh --report --ref <PR head>` and merge only when
that run passes at the PR's head commit. ARM is no longer supported or tested.
Follow [CI and processor architecture](docs/ci.md) for the jobs and evidence
rules.
