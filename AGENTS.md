# Agent guidance

Repo-local skills are installed in `.agents/skills/` for Codex and `.claude/skills/` for Claude Code. Use a skill when its description matches the task or the user invokes it. The skills are copied into both directories so each agent can discover them natively.

The Matt Pocock engineering skills and their license are included in those directories. The pstack `unslop` skill is available as `unslop`; apply it when asked to clean up prose or documentation.

## Finding your way in the code

Read the [code map](docs/code-map.md) before changing code. It follows one run
through the modules and lists the rules that hold everywhere.

Start every module with a comment that says what it is for. In a comment, give the
reason itself. Do not explain code by a phase, issue or decision number; a link to a
file in `docs/spec` may stand beside the reason. When you move or add a module,
update the code map.

## Execution architecture

No GitHub workflow runs on pushes or pull requests. Builds, tests and workloads run
on this x86_64 machine, and `scripts/ci/local.sh` runs the full set of checks against
one commit. A passing run is not required to merge; run it, or the jobs a change
touches, when you want the evidence. See [Local checks](docs/ci.md) for the jobs.

Two workflows run only when the developer asks: `wheels.yml` builds and tests the
Python wheels for Linux x86_64 and ARM64, macOS arm64 and Windows x86_64, and
`publish.yml` uploads the files of one such run. Never start `publish.yml` unasked.
See [Wheels for every platform](docs/ci.md#wheels-for-every-platform).
