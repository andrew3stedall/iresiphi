#!/usr/bin/env bash
# Rehearse the PyPI release of one qualified commit without publishing anything.
#
# Usage: scripts/release/rehearse.sh ci-artifacts/local/<commit>
#
# 1. Takes the upload set from the commit's evidence: the cp312 to cp315
#    manylinux_2_28 x86_64 wheels, and nothing else. The quickstart that is run comes
#    from that commit too.
# 2. Checks it: SHA-256 against SHA256SUMS, which must list exactly the upload set;
#    `twine check` of the metadata and the description PyPI renders; that each wheel
#    holds exactly the package, its native module, metadata, licenses, notices and SBOM;
#    and a scan of every file for paths, keys and credentials that should not ship.
# 3. Stages it as a local PEP 503 index, and installs from that index, offline, into
#    fresh supported containers, where the quickstart runs.
# 4. Tries unsupported environments, which must find no matching distribution.
#
# Writes the record to <evidence>/release-rehearsal/. Needs Docker and python3.
set -euo pipefail

evidence="$(cd "$1" && pwd)"
out="$evidence/release-rehearsal"
repo="$(git rev-parse --show-toplevel)"
# The quickstart comes from the qualified commit, not from the current checkout.
commit="$(sed -n 's/^commit //p' "$evidence/summary.txt")"
[[ -n "$commit" ]] || { echo "no commit in $evidence/summary.txt" >&2; exit 1; }
image=quay.io/pypa/manylinux_2_28_x86_64@sha256:9555ba6c479fa69a2aa80ad1dc57154a60d562b19df159361d9379a02beb1e36
musl=python:3.12-alpine@sha256:3ed2b2d6f92e4b4fce1ae0ea0e6759f05799626387ec288962e947565ab7d3dc
rm -rf "$out"
mkdir -p "$out/index/simple/iresiphi" "$out/upload"

# 1. The upload set: wheels only. The sdist stays a build input.
shopt -s nullglob
wheels=("$evidence"/dist/iresiphi-*-cp31[2-5]-cp31[2-5]-manylinux_2_28_x86_64.whl)
((${#wheels[@]} == 4)) || { echo "expected 4 wheels in $evidence/dist, found ${#wheels[@]}" >&2; exit 1; }
version="$(basename "${wheels[0]}" | cut -d- -f2)"
for wheel in "${wheels[@]}"; do
  [[ "$(basename "$wheel" | cut -d- -f2)" == "$version" ]] || { echo "the wheels have different versions" >&2; exit 1; }
done
cp "${wheels[@]}" "$out/upload/"
mkdir -p "$out/source"
git -C "$repo" archive "$commit" examples | tar -x -C "$out/source"

# 2. Checks of the upload set.
(cd "$evidence" && grep -E 'manylinux_2_28_x86_64\.whl$' SHA256SUMS | sed 's#ci-artifacts/dist/#upload/#' \
  > "$out/SHA256SUMS")
# Every uploaded file must have its recorded sum; a file missing from SHA256SUMS would
# otherwise go unchecked.
listed="$(awk '{print $2}' "$out/SHA256SUMS" | sort)"
uploaded="$(cd "$out" && printf '%s\n' upload/*.whl | sort)"
[[ "$listed" == "$uploaded" ]] || { echo "SHA256SUMS lists ${listed//$'\n'/ }, but the upload set is ${uploaded//$'\n'/ }" >&2; exit 1; }
(cd "$out" && sha256sum -c --strict SHA256SUMS) | tee "$out/checksums.txt"

venv="$out/.tools"
python3 -m venv "$venv"
"$venv/bin/pip" install --quiet twine==6.2.0
"$venv/bin/twine" check --strict "$out"/upload/*.whl 2>&1 | tee "$out/twine-check.txt"

"$venv/bin/python" - "$out" "$version" <<'PY' | tee "$out/contents.txt"
import re, sys, zipfile
from email import message_from_bytes
from pathlib import Path, PurePosixPath
out, version = Path(sys.argv[1]), sys.argv[2]
# Anything that names this machine, a home directory, a key or a credential.
suspect = re.compile(rb"(/home/[a-z]|/Users/|BEGIN [A-Z ]*PRIVATE KEY|AKIA[0-9A-Z]{16}|password\s*=)")
home = re.compile(rb"/home/[a-z]|/Users/")
info = f"iresiphi-{version}.dist-info"
# Exactly these dist-info files: metadata, the licenses and notices, and the SBOM.
required_info = {f"{info}/{name}" for name in (
    "METADATA", "WHEEL", "RECORD", "licenses/LICENSE", "licenses/THIRD_PARTY_NOTICES.md",
    "sboms/iresiphi.cyclonedx.json")}
problems = 0
def problem(text):
    global problems
    print(f"  {text}"); problems += 1
for wheel in sorted((out / "upload").glob("*.whl")):
    with zipfile.ZipFile(wheel) as archive:
        names = [n for n in archive.namelist() if not n.endswith("/")]
        print(f"{wheel.name}: {len(names)} files")
        native = [n for n in names if re.fullmatch(r"iresiphi/_native\.cpython-31[2-5]-x86_64-linux-gnu\.so", n)]
        if len(native) != 1:
            problem(f"MISSING OR EXTRA NATIVE MODULE {native}")
        for name in sorted(required_info - set(names)):
            problem(f"MISSING {name}")
        for name in names:
            print("  " + name)
            path = PurePosixPath(name)
            package = path.parts[0] == "iresiphi" and len(path.parts) == 2 and path.suffix in {".py", ".pyi", ".typed"}
            if not (package or name in native or name in required_info):
                problem(f"UNEXPECTED FILE {name}")
            data = archive.read(name)
            # Compiled code holds build paths from the container (/io, /root); a home
            # directory there would mean it was built outside the pinned image.
            hit = home.search(data) if name in native else suspect.search(data)
            if hit:
                problem(f"SUSPECT {name}: {hit.group(0)!r}")
        metadata = message_from_bytes(archive.read(f"{info}/METADATA"))
        description = metadata.get_payload()
        if metadata["Version"] != version or not description.lstrip().startswith("# Iresiphi"):
            problem("METADATA has the wrong version or no description")
        relative = re.findall(r"\]\((?!https://)([^)]+)\)", description)
        if relative:
            problem(f"RELATIVE LINKS in the PyPI description: {relative}")
sys.exit(1 if problems else 0)
PY

# 3. A local staging index, and fresh offline installs from it.
for wheel in "$out"/upload/*.whl; do
  name="$(basename "$wheel")"
  cp "$wheel" "$out/index/simple/iresiphi/"
  digest="$(sha256sum "$wheel" | cut -d' ' -f1)"
  printf '<a href="%s#sha256=%s">%s</a><br>\n' "$name" "$digest" "$name" >> "$out/index/simple/iresiphi/index.html"
done
printf '<a href="iresiphi/">iresiphi</a>\n' > "$out/index/simple/index.html"

for abi in cp312-cp312 cp313-cp313 cp314-cp314 cp315-cp315; do
  docker run --rm --network none -v "$out/index:/index:ro" -v "$out/source/examples:/examples:ro" "$image" bash -c "
    set -euo pipefail
    /opt/python/$abi/bin/python -m venv /tmp/v
    /tmp/v/bin/pip install --no-cache-dir --disable-pip-version-check --index-url file:///index/simple iresiphi==$version
    /tmp/v/bin/python -c 'import iresiphi; print(iresiphi.__version__, iresiphi.__file__)'
    cd /tmp && /tmp/v/bin/python /examples/quickstart/quickstart.py work > quickstart.txt
    tail -n 3 quickstart.txt
  " 2>&1 | tee "$out/install-$abi.txt"
done

# 4. Unsupported environments must refuse, not build or install something else.
unsupported() {
  local label="$1" img="$2" python="$3"
  if docker run --rm --network none -v "$out/index:/index:ro" "$img" sh -c "
      $python -m venv /tmp/v && /tmp/v/bin/pip install --no-cache-dir --disable-pip-version-check --index-url file:///index/simple iresiphi==$version
    " > "$out/unsupported-$label.txt" 2>&1; then
    echo "$label: installed, but it is not supported" >&2; exit 1
  fi
  if ! grep -q "No matching distribution found for iresiphi==$version" "$out/unsupported-$label.txt"; then
    echo "$label: pip failed, but not because no distribution matched:" >&2
    cat "$out/unsupported-$label.txt" >&2
    exit 1
  fi
  echo "$label: no matching distribution, as intended" | tee -a "$out/unsupported.txt"
}
unsupported cpython-3.11 "$image" /opt/python/cp311-cp311/bin/python
unsupported free-threaded-3.14 "$image" /opt/python/cp314-cp314t/bin/python
unsupported free-threaded-3.15 "$image" /opt/python/cp315-cp315t/bin/python
unsupported pypy-3.12 "$image" /opt/python/pp312-pypy312_pp80/bin/python
unsupported musl-3.12 "$musl" python3

echo "rehearsal record: $out"
