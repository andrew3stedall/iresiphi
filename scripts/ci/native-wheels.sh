#!/usr/bin/env bash
# Build and test release wheels on macOS or Windows (Git Bash), without a container.
# The Wheels workflow runs it. Linux wheels come from linux-wheels.sh.
#
# Usage: scripts/ci/native-wheels.sh build PYTHON...
#        scripts/ci/native-wheels.sh test PYTHON
set -euo pipefail
cd "$(dirname "$0")/../.."
command="$1"
shift
# The oldest macOS that Rust supports on Apple Silicon. It names the wheel's platform.
export MACOSX_DEPLOYMENT_TARGET=11.0

case "$command" in
  build)
    rustup toolchain install 1.94.0 --profile minimal --no-self-update
    "$1" -m venv target/build-venv
    bin=target/build-venv/bin
    [[ -d "$bin" ]] || bin=target/build-venv/Scripts
    "$bin/python" -m pip install --quiet 'maturin==1.16.0'
    for python in "$@"; do
      # The same features and tags as the Linux wheels.
      "$bin/maturin" build --locked --release --features python,pdf --interpreter "$python" --out ci-artifacts/dist
    done
    ;;
  test)
    abi="$("$1" -c 'import sys; print("cp%d%d" % sys.version_info[:2])')"
    "$1" -m venv "target/test-$abi"
    python="$PWD/target/test-$abi/bin/python"
    [[ -e "$python" ]] || python="$PWD/target/test-$abi/Scripts/python"
    "$python" -m pip install --no-index --no-deps ci-artifacts/dist/iresiphi-*-"$abi-$abi"-*.whl
    # From tests/, `iresiphi` can only be the installed wheel.
    cd tests
    # On macOS the temporary directory is reached through a link, which policies refuse.
    if [[ "$(uname -s)" == Darwin ]]; then
      TMPDIR="$(cd "${TMPDIR:-/tmp}" && pwd -P)"
      export TMPDIR
    fi
    "$python" - <<'PY'
from importlib.metadata import distribution
from pathlib import Path

import iresiphi

print("Installed module:", iresiphi.__file__)
dist = distribution("iresiphi")
[notices] = [p for p in dist.files if p.name == "THIRD_PARTY_NOTICES.md"]
assert dist.locate_file(notices).read_bytes() == Path("../THIRD_PARTY_NOTICES.md").read_bytes()
PY
    # python_qualify.py tests the record of the local Linux checks, not the wheel.
    modules=()
    for file in python_*.py; do
      [[ "$file" == python_qualify.py ]] || modules+=("${file%.py}")
    done
    "$python" -m unittest -v "${modules[@]}"
    ;;
  *) echo "unknown command: $command" >&2; exit 2 ;;
esac
