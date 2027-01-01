# Release support matrix

This page states what the 0.1.1 release supports, and how each claim is
checked. A claim is **supported** only when the checks of the release's
exact commit and wheels pass it. **Experimental** paths are implemented and tested
from source, but the release does not ship or check them as installed, so they are
not release claims. The [preview guide](preview.md) describes every feature in detail, and
[docs/measurements](measurements/) holds evidence from earlier commits.

## Release candidate evidence

Each candidate is qualified from a frozen commit with `scripts/ci/local.sh`, which
writes its evidence to `ci-artifacts/local/<commit>/`. That record holds the commit, the
build image digest, the SHA-256 of each wheel, the auditwheel reports, each job's log
and outcome, and each test that was skipped and why. Only the wheels named there are
qualified. A wheel built from another commit, or rebuilt, is not. The records for 0.1.1
are listed in [docs/release/0.1.1](release/0.1.1/README.md).

Evidence recorded for an earlier commit, including the [x86 CI history](measurements/ci-x86.md)
and the [workload measurements](measurements/workload-100k.md), shows what that commit
did. It does not qualify a later candidate.

## Platforms and interfaces

| | Supported | Experimental | Not supported |
| --- | --- | --- | --- |
| Python | CPython 3.12 to 3.15 (the ordinary GIL builds), from the `cp312`, `cp313`, `cp314` and `cp315` wheels | Local abi3 wheels | free-threaded CPython, PyPy |
| Operating system | Linux x86_64 with glibc 2.28 or later | Linux ARM64 with glibc 2.28 or later, macOS 11 or later on Apple Silicon, and Windows x86_64 ([windows.md](windows.md)): wheels tested by the [Wheels workflow](ci.md#wheels-for-every-platform), without the Rust, Node and workload checks | macOS on Intel, Windows on ARM, musl |
| Node.js | | Node 22 and 24 built from source ([node.md](node.md)); Linux glibc x86_64 tested in local CI; Windows x86_64, Linux ARM64, and macOS Apple Silicon pending native qualification; not published | Browsers, Deno, Bun |
| Rust | | The `iresiphi` crate, built from source with Rust 1.94.0 ([rust.md](rust.md)); not published | |

The wheels have no Python dependencies. The release checks also build a source
distribution, but only as a build input: it is not a release artifact, and building it
needs Rust 1.94.0 and a C compiler. Without it, `uv` or `pip` on any other platform or
Python version finds no matching wheel and stops.

### Threads

Handles may be used from several threads. Closing a handle makes later calls raise
`HandleClosedError`; a call already copying keeps its values. An iterator shared
by threads gives each row to exactly one of them. Runs on separate `ExecutionContext`s
run at the same time; one context runs one run at a time (`RUN_BUSY`). Free-threaded
CPython is not supported; the module asks CPython to keep the GIL on.

### Local wheels and native checks

With a native Rust toolchain, a C compiler, CPython 3.12 and maturin 1.16.0,
build a local stable-ABI wheel with:

```sh
maturin build --locked --release --interpreter python3.12
```

On Windows, pass the path to the CPython 3.12 executable as the interpreter.
Because `pyproject.toml` sets `features = ["python-abi3", "snowflake", "pdf"]`, a local
wheel built this way targets `cp312-abi3` (CPython 3.12 to 3.15) and includes the
optional Snowflake and PDF adapters. Install the wheel from `target/wheels` in a fresh
virtual environment (`uv venv --python 3.12 && uv pip install target/wheels/iresiphi-*.whl`,
or with `pip`) for each of CPython 3.12, 3.13, 3.14 and 3.15. Run the
[monthly files guide](monthly-files.md) and
`python -m unittest discover -s tests -p "python_*.py"` against the installed
wheel. Run `cargo test --locked` and the [Node addon checks](node.md#build-and-package)
on the same host to qualify the other entry points. These wheels are local build
artifacts; `scripts/ci/build-wheels.sh` builds the release wheels with
`--features python,pdf` and interpreter-specific `cp312` to `cp315` tags.

Native validation of source builds remains open on Linux ARM64, macOS Apple
Silicon, and Windows x86_64.

## Sources

| Source | Status | Checked on the installed wheel |
| --- | --- | --- |
| JSON, with nested arrays and header fields | Supported | Yes |
| JSON held in memory: bytes or a parsed value, from Python and TypeScript | Supported | Yes, from Python |
| NDJSON | Supported | Yes |
| CSV, with an explicit dialect | Supported | Yes |
| XLSX, with a sheet, named range or table and its header row | Supported | Yes |
| One table of a SQLite file | Supported | Yes |
| Words, lines and blocks of a PDF file that has text ([pdf.md](pdf.md)) | Experimental. Included in PyPI wheels, and in Rust with the `pdf` feature | Yes |
| Parquet files and Arrow IPC files or streams | Experimental | No: the wheel suite needs PyArrow, which the offline check does not install. The Rust suite reads them. |
| PyArrow tables, pandas and Polars dataframes (`arrow_table`) | Experimental | No: needs PyArrow |
| PostgreSQL tables and views over TCP or a local Unix socket | Experimental, included in PyPI wheels | No, requires a live server |
| Azure Blob, ADLS Gen2, S3 and GCS file sources | Experimental, included in PyPI wheels | No, requires a cloud store or emulator |
| Snowflake tables through a named connection profile ([snowflake.md](snowflake.md)) | Experimental, source builds only | No connector in PyPI wheels |

Cloud file bindings use the existing file helpers. For example,
`rsp.csv("s3://sales-bucket/monthly/")` expands the prefix and reads its objects in key
order. Pass an explicit `allowed_read_uris` entry for the prefix, and configure credentials
in the runtime environment. A URI without a trailing slash names one object by default.

The supported sources are all local files, or JSON that the caller holds in memory. Contents of the other file types cannot be read from memory. SQL text, Azure SQL, MSSQL, OneLake, and other database servers are not supported.

### Parquet and Arrow limits

The adapter holds the whole encoded file in memory, and a Parquet file twice while it is decoded.
Before it decodes a Parquet file it adds up, for each row group, the uncompressed sizes
that the file's metadata declares for the projected columns, and refuses the file with
`RESOURCE_LIMIT` if a row group's total is over `limits.engine_bytes`. It cannot check
those sizes against the data. The decoder's own buffers, for decompression and
dictionaries, are not counted toward any limit, so a file can use more memory than its
declared sizes and the limits suggest. Before it decodes Arrow IPC input, the adapter
checks each message's body length, the buffer sizes each record batch declares across
all columns (the declared uncompressed length when a buffer is compressed), and the
running total of dictionary bytes against `limits.engine_bytes`, and refuses the input
with `RESOURCE_LIMIT` when one is over. Nested values and floating-point
columns cannot be projected.

Old Parquet files, and some that Spark writes, hold timestamps as `INT96`. They are read
exactly from `1677-09-21T00:12:43.145224192Z` to `2262-04-11T23:47:16.854775807Z`. One
outside that range is refused with `INVALID_TIMESTAMP`. When the file itself says that
the column is read in a larger unit, the range is what a 64-bit count of that unit can
hold. A run looks at the columns that it projects, and `inspect` at every column that is
not inside another. Write such a column with 64-bit timestamps in microseconds instead.

### PostgreSQL limits

TCP bindings require an explicit `allowed_database_targets` entry. Use a PostgreSQL URI
for the host and port and keep passwords in a runtime secret source, such as `password_env`,
`password_file`, `pgpass_file`, AWS RDS IAM, or Azure Entra ID. TCP supports TLS modes
`verify-full`, `verify-ca`, `require`, and `disable`. The adapter reads one source in a
read-only repeatable-read transaction, supports `inspect` for tables and views, and
supports anchor eligibility pushdown and lookup key transfers (`transfers: "keys"`). Default
timeouts are 15 seconds to connect and 60 seconds per statement (`connect_timeout_secs` and
`statement_timeout_secs` in `policy.limits`).

A binding cannot say where Azure tokens come from: `authority_host` and `imds_endpoint` are
not settings. Set `AZURE_AUTHORITY_HOST`, `AZURE_IMDS_ENDPOINT` or `IDENTITY_ENDPOINT` in the
environment instead. The authority is an `https` address without a path. An identity endpoint
at `localhost`, or at a loopback or link-local address, may use `http`. A token request that is
redirected fails.

The database target or socket has to be allowed before any credential is looked up. A binding
can name any environment variable in `password_env`, `token_env` or `client_secret_env`, and
the value of the first two goes to the server. Whoever writes a binding can therefore send any
variable of the process to a target that the policy allows, also without TLS. Allow only
targets that you trust with them, and take bindings only from people who may read the
environment.

A policy with `allowed_database_targets` has only the read roots that it lists, so list what
the connection reads too: the socket, the directory of the service file, of the `pgpass` file,
of certificates and of `AZURE_FEDERATED_TOKEN_FILE`. This also holds for files that the
environment or the home directory names. The token file may be a symlink, as in Kubernetes, and
then the file that it leads to has to be under a root. The others may not. A `~/.pgpass` that
no root allows is passed over, and the connection is tried without a password.

```python
policy = rsp.policy(
    read_roots="/home/reader/.pgpass", allowed_database_targets=["db.example.com:5432"],
)
```

Every bound validation connects to an allowed server to read the types of the columns, also
with `data_checks="none"`. `explain` connects to nothing.

## Recipes and runs

| Area | Supported |
| --- | --- |
| Authoring | Python and TypeScript authoring that compile to the same recipe hash; the `iresiphi.build` document builders |
| Saved recipes | `.iresiphi` documents, format `0.1`, saved pretty-printed for review and reopened by either language with the same hash |
| Outputs | One row per source, population or detail record; summaries; summaries of outputs; [stacks of outputs](authoring.md#sources-with-different-layouts); allocations; graduated pricing; window outputs; every declared output is written, including one that only feeds a summary |
| Results | Typed results in memory, and atomic bundle directories in CSV (default), Parquet, or Arrow IPC format; a run that fails publishes nothing |
| Evidence | Evidence for lines that did not resolve (plus agreeing duplicate candidates) by default (`"problems"`), and for every line with `"full"` or `"full_compact"` |

### Resource limits

Every run is admitted under the limits in its policy. The defaults are listed in
[the preview guide](preview.md#resource-profile). They are admission limits, not
measured capacity, and they do not cap process memory. Run Iresiphi in an OS-limited
process if you need a hard memory ceiling.

## Validation workflows

The [monthly files guide](monthly-files.md) is the release's clean-install check: its script
runs from an empty directory with only the wheel installed, and needs no network. The
[quickstart](quickstart.md) reads a live API, so the checks run it on invented responses. Release qualification also runs two recipe
workflows from public instructions, freight review and a non-freight operational report
([#205](https://github.com/andrew3stedall/iresiphi/issues/205)).

Snowflake filters run locally even when `explain` reports eligibility pushdown.

The npm preview targets Linux x64 with glibc 2.28 or newer on Node 22 and 24.
Snowflake execution requires the optional source feature.
