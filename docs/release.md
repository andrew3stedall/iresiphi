# Releasing

This is how a release goes from a commit to PyPI. Releases are made by hand from an
x86_64 Linux machine. There is no CI service. The scope of 0.1.0 is set by the
[superseding resolution of decision 14](spec/decision-14.md#superseding-resolution-010-distribution-2026-12-19):
the cp312 and cp313 manylinux_2_28 x86_64 wheels, and nothing else.

## 1. Freeze and qualify the candidate

Choose the commit on `main`. Every later step uses the wheels built from that commit.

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

## 3. Go or no-go, and the release commit

Wheels are built from the qualified commit, but readers follow the PyPI links to
`blob/v<version>/`. The tag therefore goes on a later commit that holds the final
records and the published install instructions, with no change to anything that goes
into a wheel. On a branch from `main`:

- Add the final qualification record and fill in `docs/release/<version>/go-no-go.md`.
  Each gate links its evidence and names the wheel hashes it covers.
- In `docs/release/<version>/notes.md`, set the status to published on the planned date.
- Change the install instructions in `README.md` and `docs/quickstart.md` from the
  local wheel to `pip install iresiphi==<version>`.

Check that only files outside the wheel changed since the qualified commit:

```sh
git diff --stat <sha> HEAD -- src python pyproject.toml Cargo.toml Cargo.lock rust-toolchain.toml LICENSE THIRD_PARTY_NOTICES.md  # must print nothing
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
cd ci-artifacts/local/<sha>/release-rehearsal
.tools/bin/twine upload --repository testpypi upload/*.whl
docker run --rm -v "$PWD/source/examples:/examples:ro" \
  quay.io/pypa/manylinux_2_28_x86_64@sha256:9555ba6c479fa69a2aa80ad1dc57154a60d562b19df159361d9379a02beb1e36 bash -c '
  /opt/python/cp312-cp312/bin/python -m venv /tmp/v &&
  /tmp/v/bin/pip install --no-cache-dir --index-url https://test.pypi.org/simple/ iresiphi==<version> &&
  cd /tmp && /tmp/v/bin/python /examples/quickstart/quickstart.py work | tail -n 1'
```

If that works, upload the same files to PyPI with `.tools/bin/twine upload upload/*.whl`.
A project-scoped token can't be created until the project exists. Make the first
upload with an account-wide API token, then straight away create a token scoped to
`iresiphi` for later releases and revoke the account-wide one. Never upload a rebuilt
file: PyPI refuses to reuse a file name, and a rebuilt wheel would not be the one that
was qualified.

After the upload, check that the hashes PyPI reports match the record:

```sh
curl -s https://pypi.org/pypi/iresiphi/<version>/json | python3 -c \
  'import json,sys; [print(f["digests"]["sha256"], f["filename"]) for f in json.load(sys.stdin)["urls"]]'
```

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
