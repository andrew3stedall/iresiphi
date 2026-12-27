# Releasing

This is how a release goes from a commit to PyPI. Releases are made by hand from an
x86_64 Linux machine. There is no CI service. The scope of 0.1.0 is set by the
[superseding resolution of decision 14](spec/decision-14.md#superseding-resolution-010-distribution-2026-12-19):
the cp312 and cp313 manylinux_2_28 x86_64 wheels, and nothing else.

## 1. Freeze and qualify the candidate

After the release blockers are merged, freeze the full commit ID on `main` and hold it until the records merge. Every later step uses the wheels built from that commit.

```sh
scripts/ci/local.sh --ref <sha>
python3 scripts/ci/qualify.py ci-artifacts/local/<sha> > docs/release/<version>/final-qualification.md
```

[Qualifying a release candidate](ci.md#qualifying-a-release-candidate) explains what
the record checks. Changing anything that ships or that the support matrix claims
means a new candidate: qualify it again, and rerun the [#205](https://github.com/andrew3stedall/iresiphi/issues/205)
checks the change affects.

## 2. Rehearse

```sh
scripts/release/rehearse.sh ci-artifacts/local/<sha>
```

The rehearsal publishes nothing. It writes its record to
`ci-artifacts/local/<sha>/release-rehearsal/` and fails if any step fails:

1. The upload set is exactly the two wheels. The sdist stays a build input.
2. Their SHA-256 matches `SHA256SUMS`, `twine check --strict` passes on the metadata and
   the description PyPI renders, and the contents scan finds no unexpected files, no
   home-directory paths, keys or credentials, and no relative links in the description.
3. It builds a local package index from the upload set and installs from it offline into
   fresh CPython 3.12 and 3.13 manylinux_2_28 containers, where the [monthly files script](monthly-files.md) runs.
4. CPython 3.11 and 3.14, free-threaded 3.14, PyPy 3.12 and musl must each find no
   matching distribution.

### Replay both workflows

Use the reviewed private folder as `DATA`. Run from the repository root with
`SHA` set to the frozen commit. Keep the folder and all detailed results private.

```bash
set -eu
for version in 3.12 3.13; do
  envdir=$(mktemp -d)
  "python$version" -m venv "$envdir"
  "$envdir/bin/python" -m pip install --no-index --no-deps --find-links="ci-artifacts/local/$SHA/dist" --only-binary=:all: iresiphi==0.1.0
  "$envdir/bin/python" -I scripts/release/replay.py "$DATA"
done
```

Record only the verdicts per case and wheel. No human pilot is required for
the alpha. This replay does not measure ease of learning.

## 3. Go or no-go, and the release commit

Wheels are built from the qualified commit, but readers follow the PyPI links to
`blob/v<version>/`. The tag therefore goes on a later commit that holds the final
records and the published install instructions, with no change to anything that goes
into a wheel. On a branch from `main`:

- Replace the qualification, rehearsal and decision records, add the replay verdicts, update the release index, label older studies as history and fill in `docs/release/<version>/go-no-go.md`.
  Each gate links its evidence and names the wheel hashes it covers.
- In `docs/release/<version>/notes.md`, state the candidate status until publication is verified.
- Change the install instructions in `README.md` and `docs/quickstart.md` from the
  local wheel to `pip install iresiphi==<version>`.

Each record must name the frozen commit and both wheel hashes. Stop on any
missing, failed or inconsistent evidence or open blocker. Review the diff.
Allow only release records and install lines in the root README and quickstart.
Any change to wheel inputs, including the Python README, restarts qualification.

```sh
git diff <sha> HEAD
```

Merge this release commit to `main`. Every gate must pass before you upload. If one
fails, nothing is published.

## 4. Publish

Check the name again, then tag the release commit. The tag message names the
qualified commit the wheels were built from:

```sh
curl -s -o /dev/null -w '%{http_code}\n' https://pypi.org/pypi/iresiphi/json  # 404 before the first release
git tag -a v<version> <release-commit> -m "iresiphi <version>, wheels built from <sha>"
git push origin v<version>
```

Upload the rehearsed files, which are the exact bytes that were qualified, to TestPyPI
first. Then install from TestPyPI into a fresh supported container and run that
version's monthly files script:

```sh
set -eu
release="ci-artifacts/local/$SHA/release-rehearsal"
verify_index() {
  python3 scripts/release/check_index.py "$1" "ci-artifacts/local/$SHA/SHA256SUMS"
  for abi in cp312-cp312 cp313-cp313; do
    docker run --rm -v "$PWD/examples:/examples:ro" \
      quay.io/pypa/manylinux_2_28_x86_64@sha256:9555ba6c479fa69a2aa80ad1dc57154a60d562b19df159361d9379a02beb1e36 \
      bash -ec '
      "/opt/python/$1/bin/python" -m venv /tmp/v
      /tmp/v/bin/pip install --no-cache-dir --index-url "https://$2/simple/" iresiphi==0.1.0
      cd /tmp
      /tmp/v/bin/python /examples/quickstart/quickstart.py work' bash "$abi" "$1"
  done
}
"$release/.tools/bin/twine" upload --repository testpypi "$release"/upload/*.whl
verify_index test.pypi.org
"$release/.tools/bin/twine" upload "$release"/upload/*.whl
verify_index pypi.org
```

Resume a partial upload with only the missing verified file. Never move the tag.
A project-scoped token can't be created until the project exists. Make the first
upload with an account-wide API token, then straight away create a token scoped to
`iresiphi` for later releases and revoke the account-wide one. Never upload a rebuilt
file: PyPI refuses to reuse a file name, and a rebuilt wheel would not be the one that
was qualified.

## Yanking a bad release

A file can't be replaced once it is on PyPI. If a release is wrong:

1. Yank it on PyPI under Manage, Releases, Options, Yank, giving the
   reason. pip then skips it unless a requirement pins that exact version. Yanking is
   reversible and does not delete anything.
2. Open an issue that states what is wrong, which versions it affects, and what to use
   instead. Link it from the release notes.
3. Fix it in a new version (0.1.1), and qualify, rehearse and publish that version
   through the same steps.

Delete a release only if it exposes something that must not be public, such as a
secret or private data. Deleting doesn't free the version number. Rotate any exposed
credential first.

For the npm preview, run `scripts/ci/local.sh node npm`. The npm job stages the
release addon and the declared files only. Keep the private flag until the
separate npm freeze. Never publish the development addon.

## Linux x64 npm preview

Wait for the Python release and the developer's confirmation of the npm
organisation, name, two-factor authentication and publish rights. If the name
is unavailable, stop. The npm version has its own freeze. Remove `private`
from the Node manifest only in that release commit. Keep it for dry runs.

Run from the frozen checkout with `SHA` set to its full commit. Use a private
directory outside the checkout for `WORK`, and the reviewed data folder for
`DATA`. Install the published wheel on a supported host, then capture the
comparison once. Record its digest and the Python version and wheel hash
alongside the npm commit, tool versions, build image digest, binary size,
imports, archive hash and integrity from the job log and `npm/pack.json`.

```bash
set -eu
umask 077
scripts/ci/local.sh --ref "$SHA" audit node npm
python3.12 -m venv "$WORK/py"
"$WORK/py/bin/pip" install --only-binary=:all: --no-deps iresiphi==0.1.0
"$WORK/py/bin/python" scripts/release/node-baseline.py "$DATA" "$WORK/baseline.json"
```

Set `ARCHIVE` to the single tarball in `ci-artifacts/local/$SHA/npm`.
Take `SHA256` and `BASELINE_SHA256` from the saved record. Keep the baseline
private. During rehearsal use the offline candidate wheels instead and add
`--dry-run` to the comparison command.

```bash
python3 scripts/release/qualify-node.py "$ARCHIVE" "$SHA256" "$DATA" "$WORK/baseline.json" "$BASELINE_SHA256"
```

The two offline glibc 2.28 containers have only the consumer files, cached
dependencies, archive, Node distribution and read-only comparison inputs.
They run the external suite, strict TypeScript checks, compiled examples,
monthly recovery and saved workflow comparisons. Stop on any discrepancy.
Changing any input requires a fresh check. No CI provenance is claimed.

### Publish the npm preview

Only the developer publishes. Check the exact filename and SHA-256 against
the saved npm record and keep the original `pack.json`. Run these commands
with a supported Node version, after approval and the two consumer checks.

```bash
set -eu
printf '%s  %s\n' "$SHA256" "$ARCHIVE" | sha256sum -c -
npm publish "$ARCHIVE" --access public --tag next
node scripts/release/check-npm.cjs "$(dirname "$ARCHIVE")/pack.json"
```

Save the registry integrity, tag output and fresh-install verdict. Leave
`latest` alone. If npm assigns it automatically, record what happened.
Stop on a discrepancy and investigate before announcing the preview.
