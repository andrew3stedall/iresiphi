#!/usr/bin/env bash
# Local x86 checks. Runs the jobs against a clean detached checkout of one
# commit and keeps the evidence under ci-artifacts/local/<sha>/. See docs/ci.md.
#
# Usage: scripts/ci/local.sh [--ref REF] [JOB...]
#   JOB      rust | wheels | node | audit (default) or npm (separate archive build)
#   --ref    commit or branch to test (default: HEAD)
#
# Needs: x86_64 Linux, rustup (the repo pins the toolchain), python3, curl,
# git, and Docker for the wheels job.
set -euo pipefail

ref=HEAD
jobs=()
while (($#)); do
  case "$1" in
    --ref) ref="$2"; shift ;;
    rust | wheels | node | audit | npm) jobs+=("$1") ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
  shift
done
((${#jobs[@]})) || jobs=(rust wheels node audit)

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

node_versions=(22.16.0 24.11.1)
# Resolved from Quay on 2026-11-12; both build and clean test images are immutable.
manylinux_image=quay.io/pypa/manylinux_2_28_x86_64@sha256:9555ba6c479fa69a2aa80ad1dc57154a60d562b19df159361d9379a02beb1e36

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
job_npm() {
  prepare_node
  local out="$worktree/ci-artifacts/npm"
  mkdir -p "$out"
  export PATH="$cache/node/node-v${node_versions[0]}-linux-x64/bin:$PATH"
  echo "$sha $manylinux_image"
  node -v
  npm -v
  python3 scripts/third_party_notices.py --node --check
  (cd bindings/node && npm ci --ignore-scripts && node_modules/.bin/tsc -p tsconfig.build.json)
  docker run --rm -v "$worktree:/io:ro" -v "$out:/out" "$manylinux_image" bash /io/scripts/ci/build-addon.sh
  python3 scripts/ci/pack-node.py "$out"
}

cd "$worktree"

job_audit() {
  python3 scripts/ci/test_advisories.py
  python3 scripts/ci/test_release.py
  python3 scripts/ci/advisories.py
}

job_rust() {
  cargo fmt --all -- --check
  cargo test --locked --all-targets
  # The same tests with even small files and few lines split over several threads.
  IRESIPHI_COLUMNS=split cargo test --locked --all-targets
  # --all-targets leaves out the examples in doc comments.
  cargo test --locked --doc
  python3 scripts/third_party_notices.py --check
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
      -v "$worktree/THIRD_PARTY_NOTICES.md:/expected-notices:ro" \
      -v "$worktree/tests:/tests:ro" -v "$worktree/scripts:/scripts:ro" \
      -v "$worktree/examples:/examples:ro" -v "$worktree/docs:/docs:ro" \
      -v "$worktree/README.md:/README.md:ro" -v "$worktree/python/README.md:/python/README.md:ro" \
      "$manylinux_image" bash /scripts/ci/test-wheel.sh "$abi" \
      2>&1 | tee "ci-artifacts/$abi-clean-install.txt"
  done
}

prepare_node() {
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
  done
}

job_node() {
  prepare_node
  local version dist
  for version in "${node_versions[@]}"; do
    dist="$cache/node/node-v$version-linux-x64"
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
  echo "local x86 checks failed at $sha: ${failed[*]} (evidence: $evidence)" >&2
  exit 1
fi
echo "local x86 checks passed at $sha (evidence: $evidence)"
