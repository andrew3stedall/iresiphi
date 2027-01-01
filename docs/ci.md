# Local checks

Checks run on an x86_64 Linux machine through `scripts/ci/local.sh`. No GitHub workflow
runs on pushes or pull requests. The [wheels for every platform](#wheels-for-every-platform)
are built on GitHub, when someone asks for them.

```sh
scripts/ci/local.sh                     # test HEAD
scripts/ci/local.sh --ref <sha|branch>  # test another commit
scripts/ci/local.sh rust node           # run only some jobs
```

The script checks out the commit into a clean, detached worktree and runs these
jobs:

- **rust.** `cargo fmt --all -- --check`, `cargo test --locked --all-targets`, the same
  tests with `IRESIPHI_COLUMNS=split`, which splits even small files over several threads,
  the PDF tests and the unit tests with `--features pdf`, `cargo test --locked --doc` for the
  examples in doc comments, the dependency-notice diffs of the Rust and Node packages, the
  100,000-line workload with cancellation, and the customer/month workload. The toolchain
  comes from `rust-toolchain.toml`, which also names `rustfmt`.
- **wheels.** cp312, cp313, cp314 and cp315 wheels built from the sdist and audited inside the
  pinned manylinux_2_28 image, then installed and tested offline on glibc 2.28.
- **node.** The napi-rs addon built and tested, with `cargo fmt --manifest-path Cargo.toml -- --check` and the strict TypeScript check,
  on Node 22.16.0 and 24.11.1. The script downloads each Node release once and
  verifies its checksum.

It needs rustup, python3, git, curl and Docker. The user running it must be in
the `docker` group. Build caches and Node releases live in
`${XDG_CACHE_HOME:-~/.cache}/iresiphi-ci`. Logs, workload evidence and wheels go to
`ci-artifacts/local/<sha>/`.

A passing run is not required to merge. Run the full set, or the jobs a change
touches, when you want evidence for a commit. Evidence for one commit does not
carry over to a later one.

## Wheels for every platform

`.github/workflows/wheels.yml` builds the release wheels on a native machine for each
platform. Start it under Actions, Wheels, Run workflow, or with:

```sh
gh workflow run wheels.yml              # main
gh workflow run wheels.yml --ref <branch>
```

| Platform | Wheel tag | Built and tested |
| --- | --- | --- |
| Linux x86_64 | `manylinux_2_28_x86_64` | In the pinned manylinux image, by the script the local wheels job uses |
| Linux ARM64 | `manylinux_2_28_aarch64` | The same, in the ARM64 image |
| macOS arm64 | `macosx_11_0_arm64` | On macOS 15, by `scripts/ci/native-wheels.sh` |
| Windows x86_64 | `win_amd64` | On Windows Server 2025, by `scripts/ci/native-wheels.sh` |

Each platform gets a cp312, cp313, cp314 and cp315 wheel, and the Python suite runs against each one
installed (on macOS and Windows without `python_qualify.py`, which tests the record of
the local checks). When all sixteen pass, the run keeps them with their `SHA256SUMS` for 90 days as
the artifact `release-wheels`. It publishes nothing. The workflow does not run the Rust
or Node suites. [Releasing](release.md#4-publish) says how `publish.yml` uploads them.

`scripts/release/check_index.py` lists the platforms. To add one, change that list, the
matrix of both workflows and the targets in `scripts/third_party_notices.py`. To add a
Python version, change its `ABIS`, both workflows, `scripts/ci/build-wheels.sh`,
`scripts/ci/linux-wheels.sh`, `scripts/ci/qualify.py`, `scripts/release/rehearse.sh` and
`pyproject.toml`.

## Qualifying a release candidate

A release candidate is one commit, frozen before it is qualified. Run every job on it,
then write its record:

```sh
scripts/ci/local.sh --ref <sha>
python3 scripts/ci/qualify.py ci-artifacts/local/<sha> > docs/release/<version>/<name>.md
```

`qualify.py` reads only that commit's evidence. It stops without writing a record
if a job did not pass, a wheel's SHA-256 does not match `SHA256SUMS`, auditwheel does
not report `manylinux_2_28_x86_64`, an installed-wheel suite failed, the [monthly
files script](monthly-files.md) failed, or a source the [support matrix](support.md) calls supported was skipped or
failed on any wheel. The record lists each artifact's checksum, each job's
outcome, each skipped or ignored test and why, the source checks on each wheel, and
the workload outcomes. The wheels and checksums handed on are the ones named in the
record. A wheel rebuilt from the same commit is a different artifact: qualify it again.

The [x86 evidence record](measurements/ci-x86.md) and earlier measurements
record runs from a GitHub Actions workflow that has since been removed, some of
them on ARM. Those records stay as history.


The Python PostgreSQL parity test runs when `IRESIPHI_TEST_POSTGRES_SOCKET`
names a local Unix socket. On a disposable PostgreSQL server, create the
fixture with an administrative role:

```sql
CREATE ROLE iresiphi_reader LOGIN;
CREATE DATABASE iresiphi_test;
\connect iresiphi_test
CREATE TABLE public.items (
    id bigint PRIMARY KEY, amount numeric(10,2), booked date NOT NULL, active boolean NOT NULL
);
INSERT INTO public.items VALUES (10, NULL, '2026-12-18', false), (2, 1.50, '2026-12-17', true);
GRANT SELECT ON public.items TO iresiphi_reader;
```

Use `psql` for the fixture commands and configure local authentication for
the fixture role. Install PyArrow to also exercise Parquet and Arrow parity, and
pandas or Polars beside it to exercise their frames. The test for a library that is
not installed is reported as skipped.

## Dependency audit

Install with `cargo install cargo-audit --version 0.22.0 --locked`. Run
`scripts/ci/local.sh audit` online. It checks every locked registry checksum and
yank status against crates.io, refreshes RustSec once for both lockfiles and saves
both reports in `advisories/`. Review the reasons and dates in
`scripts/ci/advisories.toml`. Expiry warns locally and blocks release qualification.
The other jobs can run separately without the audit.

Qualification requires all four jobs for the commit named by the evidence
directory, current advisory exceptions, both quickstart tests and installed
notices on each wheel. Only experimental source tests may be skipped with a reason.
