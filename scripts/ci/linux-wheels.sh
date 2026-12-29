#!/usr/bin/env bash
# Build, audit and test this machine's Linux wheels in a manylinux_2_28 image.
# scripts/ci/local.sh and the Wheels workflow both run it, from a clean checkout.
#
# Usage: scripts/ci/linux-wheels.sh IMAGE
set -euo pipefail
image="$1"
root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$root"
mkdir -p ci-artifacts
docker pull --quiet "$image"
docker image inspect "$image" > ci-artifacts/build-image.json
docker run --rm -e CARGO_BUILD_JOBS="$(nproc)" -v "$root:/io" "$image" bash /io/scripts/ci/build-wheels.sh
for abi in cp312-cp312 cp313-cp313 cp314-cp314 cp315-cp315; do
  docker run --rm --network none \
    -v "$root/ci-artifacts/dist:/dist:ro" \
    -v "$root/THIRD_PARTY_NOTICES.md:/expected-notices:ro" \
    -v "$root/tests:/tests:ro" -v "$root/scripts:/scripts:ro" \
    -v "$root/examples:/examples:ro" -v "$root/docs:/docs:ro" \
    -v "$root/README.md:/README.md:ro" -v "$root/python/README.md:/python/README.md:ro" \
    "$image" bash /scripts/ci/test-wheel.sh "$abi" \
    2>&1 | tee "ci-artifacts/$abi-clean-install.txt"
done
