#!/usr/bin/env bash
# A fresh, offline container has the wheel and test fixtures, not the build tree.
set -euo pipefail
abi="$1"
export PATH="/opt/python/$abi/bin:$PATH"
python - <<'PY'
import platform
assert platform.libc_ver() == ('glibc', '2.28'), platform.libc_ver()
print(platform.platform(), platform.python_version(), platform.libc_ver())
PY
python -m venv /tmp/clean-venv
/tmp/clean-venv/bin/python -m pip install --no-index --no-deps /dist/*"$abi"*.whl
cd /tests
/tmp/clean-venv/bin/python -m unittest discover -s . -p "python_*.py" -v
/tmp/clean-venv/bin/python - <<'PY'
import iresiphi
print('Installed module:', iresiphi.__file__)
assert iresiphi.__version__ == '0.1.1'
PY
/tmp/clean-venv/bin/python - <<'PY'
from importlib.metadata import distribution
from pathlib import Path

dist = distribution("iresiphi")
notices = [p for p in dist.files if p.name == "THIRD_PARTY_NOTICES.md"]
assert len(notices) == 1
assert dist.locate_file(notices[0]).read_bytes() == Path("/expected-notices").read_bytes()
print("Installed notices match the release inventory")
PY
