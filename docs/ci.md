# CI and processor architecture

CI runs locally on an x86_64 Linux machine. ARM is no longer a supported or
tested architecture.

```sh
scripts/ci/local.sh --report                    # test HEAD, post the result
scripts/ci/local.sh --report --ref <sha|branch> # test another commit
scripts/ci/local.sh rust node                   # run only some jobs
```

The script checks out the commit into a clean, detached worktree and runs the
jobs the hosted x86 workflow ran:

- **terraform:** `terraform fmt -check`, `init -backend=false` and `validate` in
  the `hashicorp/terraform:1.17.2` container.
- **rust:** `cargo fmt --check`, `cargo test --locked --all-targets`, the
  dependency-notice diff, the 100,000-line workload with cancellation, and the
  customer/month workload. The toolchain comes from `rust-toolchain.toml`.
- **wheels:** cp312 and cp313 wheels built from the sdist and audited inside the
  pinned manylinux_2_28 image, then installed and tested offline on glibc 2.28.
- **node:** the napi-rs addon built and tested, with the strict TypeScript check,
  on Node 22.16.0 and 24.11.1. The script downloads each Node release once and
  verifies its checksum.

It needs rustup, python3, git, curl and Docker. The user running it must be in
the `docker` group. Build caches and Node releases live in
`~/.cache/iresiphi-ci`. Logs, workload evidence and wheels go to
`ci-artifacts/local/<sha>/`.

## Required pass

A change is accepted, and a release gate is met, only when the full local run
passes at the PR's head commit. `--report` posts the result to GitHub as the
`local x86 CI` commit status, so the PR shows which commit passed. Evidence for
an earlier commit does not carry forward. Rerun after every push.

The hosted workflow in [`.github/workflows/ci.yml`](../.github/workflows/ci.yml)
now runs only on manual dispatch. It runs the same x86 jobs on a GitHub-hosted
`ubuntu-24.04` runner. Use it when a clean-machine check is needed. The
[x86 evidence record](measurements/ci-x86.md) and earlier measurements record
hosted runs, some of them on both architectures. Those records stay as history.

## Terraform-managed settings

[`infra/github`](../infra/github) manages settings on the existing repository:

- `CI_X86_RUNNER`, defaulting to `ubuntu-24.04`. The workflow uses that same
  default before Terraform is applied. Terraform restricts the value to explicit
  x86 runner labels; the runtime architecture check catches manual misconfiguration.
- Read-only default workflow token permissions, with workflow approval of pull
  requests disabled. The CI workflow itself only requests `contents: read`.

GitHub provisions and disposes of the machines. Terraform does not create a
cloud VM or self-hosted runner. No cloud credentials are needed. Provider details:
[Actions variables](https://registry.terraform.io/providers/integrations/github/latest/docs/resources/actions_variable)
and [workflow permissions](https://registry.terraform.io/providers/integrations/github/latest/docs/resources/workflow_repository_permissions).

## Apply repository settings

Use Terraform 1.17.2 (the version pinned in CI). The provider supports ARM, so
these commands can run on an ARM development machine. Supply `GITHUB_TOKEN`
through your shell or credential manager with repository Administration and
Variables write permissions. The workflow's read-only `GITHUB_TOKEN` is not
sufficient to manage these settings. Terraform uses the provider's environment
authentication; credentials do not belong in `.tf` files.

If `gh` is already authenticated with repository admin access, reuse its login
instead of creating another token:

```sh
export GITHUB_TOKEN="$(gh auth token)"
```

```sh
terraform -chdir=infra/github init
terraform -chdir=infra/github plan -out=settings.tfplan
terraform -chdir=infra/github apply settings.tfplan
```

The defaults target `andrew3stedall/iresiphi`. Override `github_owner`,
`github_repository`, or `x86_runner` with `TF_VAR_...` environment variables or an
ignored `.tfvars` file when needed.

If these settings already exist, import them into state before planning:

```sh
terraform -chdir=infra/github import github_workflow_repository_permissions.ci iresiphi
# Only if CI_X86_RUNNER already exists:
terraform -chdir=infra/github import github_actions_variable.x86_runner iresiphi:CI_X86_RUNNER
```

Keep the generated state between applies. This bootstrap uses local state, which
is ignored by Git along with plans and local inputs. Use one designated operator
until a shared, locking backend is configured. CI does not apply settings or store
state on disposable runners. Repository administrators apply the reviewed plan;
PR jobs, including fork PRs, require no management credentials.

## Validate locally

```sh
terraform fmt -check -recursive
terraform -chdir=infra/github init -backend=false -lockfile=readonly
terraform -chdir=infra/github validate
```

These checks need network access to download the locked provider but do not need
GitHub authentication. The committed provider lock file includes Linux ARM64,
Linux AMD64, and macOS ARM64 checksums. See HashiCorp's
[validation documentation](https://developer.hashicorp.com/terraform/cli/commands/validate)
for the distinction between offline validation and a plan against live settings.
