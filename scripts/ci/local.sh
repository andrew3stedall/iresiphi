#!/usr/bin/env bash
# Local x86 CI. Runs the same jobs the hosted x86 workflow ran, against a clean
# detached checkout of one commit, and keeps the evidence under
# ci-artifacts/local/<sha>/. See docs/ci.md.
#
# Usage: scripts/ci/local.sh [--report] [--ref REF] [JOB...]
#   JOB      terraform | rust | wheels | node (default: all four, in that order)
#   --ref    commit, branch or PR head to test (default: HEAD)
#   --report post the result to GitHub as the "local x86 CI" commit status
#
# Needs: x86_64 Linux, rustup (the repo pins the toolchain), python3, curl,
# git, and Docker for the terraform and wheels jobs.
set -euo pipefail

report=false
ref=HEAD
jobs=()
while (($#)); do
  case "$1" in
    --report) report=true ;;
    --ref) ref="$2"; shift ;;
    terraform | rust | wheels | node) jobs+=("$1") ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
  shift
done
((${#jobs[@]})) || jobs=(terraform rust wheels node)

if [[ "$(uname -m)" != x86_64 ]]; then
  echo "local CI requires x86_64; this machine is $(uname -m)" >&2
  exit 1
fi

repo="$(git rev-parse --show-toplevel)"
sha="$(git -C "$repo" rev-parse --verify "$ref^{commit}")"
cache="${XDG_CACHE_HOME:-$HOME/.cache}/iresiphi-ci"
evidence="$repo/ci-artifacts/local/$sha"
worktree="$cache/worktrees/$sha"
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_TARGET_DIR="$cache/target"
export IRESIPHI_EXPECTED_ARCH=x86_64

terraform_version=1.17.2
node_versions=(22.16.0 24.11.1)
# Resolved from Quay on 2026-11-12; both build and clean test images are immutable.
manylinux_image=quay.io/pypa/manylinux_2_28_x86_64@sha256:9555ba6c479fa69a2aa80ad1dc57154a60d562b19df159361d9379a02beb1e36

status() {
  $report || return 0
  local slug
  slug="$(gh repo view --json nameWithOwner --jq .nameWithOwner)"
  gh api --silent "repos/$slug/statuses/$sha" \
    -f state="$1" -f context="local x86 CI" -f description="$2"
}

cleanup() {
  # The wheels job writes as root inside its container; hand the files back.
  if [[ -d "$worktree/ci-artifacts" ]] && find "$worktree/ci-artifacts" ! -user "$(id -u)" -print -quit | grep -q .; then
    docker run --rm -v "$worktree:/io" "$manylinux_image" chown -R "$(id -u):$(id -g)" /io/ci-artifacts || true
  fi
  if [[ -d "$worktree" ]]; then
    mkdir -p "$evidence"
    cp -a "$worktree/ci-artifacts/." "$evidence/" 2>/dev/null || true
    git -C "$repo" worktree remove --force "$worktree" || true
  fi
}

mkdir -p "$cache/worktrees" "$cache/node" "$evidence"
git -C "$repo" worktree remove --force "$worktree" 2>/dev/null || true
git -C "$repo" worktree add --quiet --detach "$worktree" "$sha"
trap cleanup EXIT
cd "$worktree"

job_terraform() {
  local tf=(docker run --rm --user "$(id -u):$(id -g)" -e HOME=/tmp
    -e TF_IN_AUTOMATION=true -e TF_INPUT=false
    -v "$worktree:/work" -w /work "hashicorp/terraform:$terraform_version")
  "${tf[@]}" fmt -check -recursive
  "${tf[@]}" -chdir=infra/github init -backend=false -lockfile=readonly
  "${tf[@]}" -chdir=infra/github validate
}

job_rust() {
  cargo fmt --all -- --check
  cargo test --locked --all-targets
  python3 scripts/third_party_notices.py --output "$cache/THIRD_PARTY_NOTICES.md"
  diff -u THIRD_PARTY_NOTICES.md "$cache/THIRD_PARTY_NOTICES.md"
  bash scripts/ci/workload.sh
  bash scripts/ci/customer-month-workload.sh
}

job_wheels() {
  mkdir -p ci-artifacts
  docker pull --quiet "$manylinux_image"
  docker image inspect "$manylinux_image" > ci-artifacts/build-image.json
  docker run --rm -e CARGO_BUILD_JOBS="$(nproc)" -v "$worktree:/io" "$manylinux_image" bash /io/scripts/ci/build-wheels.sh
  for abi in cp312-cp312 cp313-cp313; do
    docker run --rm --network none \
      -v "$worktree/ci-artifacts/dist:/dist:ro" \
      -v "$worktree/tests:/tests:ro" -v "$worktree/scripts:/scripts:ro" \
      "$manylinux_image" bash /scripts/ci/test-wheel.sh "$abi" \
      2>&1 | tee "ci-artifacts/$abi-clean-install.txt"
  done
}

job_node() {
  local version dist
  for version in "${node_versions[@]}"; do
    dist="$cache/node/node-v$version-linux-x64"
    if [[ ! -x "$dist/bin/node" ]]; then
      (
        cd "$cache/node"
        curl --fail --silent --show-error -O "https://nodejs.org/dist/v$version/node-v$version-linux-x64.tar.xz"
        curl --fail --silent --show-error -o "SHASUMS256-$version.txt" "https://nodejs.org/dist/v$version/SHASUMS256.txt"
        grep " node-v$version-linux-x64.tar.xz\$" "SHASUMS256-$version.txt" | sha256sum --check
        tar -xf "node-v$version-linux-x64.tar.xz"
        rm "node-v$version-linux-x64.tar.xz"
      )
    fi
    echo "== Node $version"
    (
      export PATH="$dist/bin:$PATH"
      export CARGO_TARGET_DIR="$cache/node-target"
      cd bindings/node
      rm -rf node_modules
      cargo fmt --manifest-path Cargo.toml -- --check
      npm ci
      npm run build
      npm test
      npm run typecheck
    )
  done
}

{
  echo "commit $sha"
  echo "jobs ${jobs[*]}"
  uname -a
} > "$evidence/summary.txt"
status pending "running: ${jobs[*]}"

failed=()
for job in "${jobs[@]}"; do
  echo "==== $job"
  start=$SECONDS
  # Not an `if` condition: bash ignores set -e inside one, so a failing step
  # would not stop its job.
  set +e
  ( set -euo pipefail; "job_$job" ) 2>&1 | tee "$evidence/$job.log"
  code=${PIPESTATUS[0]}
  set -e
  if ((code == 0)); then
    result=pass
  else
    result=fail
    failed+=("$job")
  fi
  echo "$job $result $((SECONDS - start))s" | tee -a "$evidence/summary.txt"
done

if ((${#failed[@]})); then
  status failure "failed: ${failed[*]}"
  echo "local x86 CI failed at $sha: ${failed[*]} (evidence: $evidence)" >&2
  exit 1
fi
status success "passed: ${jobs[*]}"
echo "local x86 CI passed at $sha (evidence: $evidence)"
