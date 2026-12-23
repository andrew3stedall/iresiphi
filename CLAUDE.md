# Claude Code guidance

Repo-local skills are available under `.claude/skills/`. Use a skill when its description matches the task or the user invokes it. These are mirrored in `.agents/skills/` for Codex.

Use `unslop` when asked to revise prose or documentation to remove AI writing patterns.

Follow the code navigation and execution architecture rules in [AGENTS.md](AGENTS.md). Read [docs/code-map.md](docs/code-map.md) before changing code, start every module with a purpose comment, and update the code map when moving or adding modules. There is no GitHub CI; checks run locally on x86_64 through `scripts/ci/local.sh` and are not required to merge. Local CI does not test ARM, and ARM is not a supported release platform.
