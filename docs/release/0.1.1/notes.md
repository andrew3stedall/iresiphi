# Iresiphi 0.1.1 release notes

Status: published on [PyPI](https://pypi.org/project/iresiphi/0.1.1/) on 2026-12-30, from wheels built from `e44a469`.

This is the first release on PyPI. 0.1.0 went to TestPyPI only and was withdrawn,
because it could read a SQLite database in the middle of a write.

Iresiphi 0.1.1 is an alpha developer preview of reusable recipes. A recipe connects datasets
in their native layouts and states what each record is, how records relate, which
transformations and summaries apply, and which outputs to produce. You save it as a
reviewable `.iresiphi` document and bind it to each new delivery of files. You don't
run each stage yourself or keep intermediate datasets.

## Install

`uv add iresiphi` (or `pip install iresiphi`), with CPython 3.12 to 3.15 on Linux x86_64
with glibc 2.28 or later. Linux ARM64, macOS on Apple Silicon and Windows x86_64 have
experimental wheels. No other platform or Python version has a published file. See the
[support matrix](../../support.md).

## In this release

- Python authoring of recipes. Recipes save to a readable, deterministic document and
  reopen with the same hash. Recipe format `0.1`.
- Sources include JSON files and in-memory JSON, NDJSON, CSV with an explicit
  dialect, XLSX by sheet, named range or table, and one table of a SQLite file,
  read locally without pushdown or key transfer.
- Outputs: one row per source record or population, summaries, summaries of outputs,
  stacks of outputs from differently shaped sources, and allocation of a quantity onto
  a population.
- Rebinding: a saved recipe runs on a fresh delivery that fits its declared sources,
  with the same hash. A delivery that doesn't fit is refused with a diagnostic that says
  what is wrong. Nothing is published from a failed run.
- Evidence: every run records evidence for records that didn't resolve, and for every
  record when asked, so you can trace a result back to its inputs.
- Review: `explain` and the saved document's diff show what a recipe change affects.
- Admission limits on every run, set by its policy.

## Fixed since 0.1.0

- A SQLite database with an unfinished write is refused with `INVALID_SQLITE`. 0.1.0 read the
  file without looking for a rollback journal, so a run could succeed with uncommitted values.
  To check this, a run reads the first byte of the file named like the database with `-journal`
  after it, also when `allowed_read_roots` names only the database. It follows no link there.
- A SQLite database that changes, or is replaced, while it is read is refused with
  `SOURCE_CHANGED`.
- A database in WAL mode is refused with a message that says so and how to make a copy that
  can be read ([SQLite sources](../../sqlite.md)).

## Changed since the first candidate (`187775a`, never published)

- Newly authored detail outputs record their parent relationship. Saved detail outputs
  without `detail_relationship` keep their hash when exactly one parent relationship
  reaches the anchor. If several reach it, add `detail_relationship` to resolve validation.
- Recipe hashes change for recipes that list populations, complete relationships or
  inherited fields out of order, or list a complete relationship more than once.
- `validate` in Python and TypeScript refuses a `data_checks` (`dataChecks`) word other
  than `none` or `full` with `UNSUPPORTED_OPERATION`. It used to return a report with a
  failed `data_mode` check, or `MISSING_BINDING` without bindings.
- In Rust, `validate_bound` and `validate_bound_with_cancel` take a `DataChecks`
  (`DataChecks::None` or `DataChecks::Full`) instead of a word.
- Records that clash on a `unique` key are recorded once per group, in the new
  `duplicate` evidence kind (`_duplicate_evidence` in a bundle). A primary record's
  `duplicates` entries give the `group` number and no longer have `keys` or
  `other_records`. No output can be named `_duplicate_evidence`.
- Added `timestamp` values, regular-expression functions, date and timestamp parts and
  truncation, `median` and `percentile` order statistics, `graduated` tier pricing,
  partitioned `window` outputs, daily/weekly/quarterly/custom population calendars,
  `evidence: "full_compact"`, Parquet and Arrow IPC bundle delivery, in-memory JSON
  bindings (`rsp.json` with bytes or parsed values), and XLSX selection by 1-based sheet
  position, named range, or Excel table.
- Moved all reading and calculation to unified columnar readers (including cloud object
  files) and in-memory columnar storage and lookup search ([slice 7](../../spec/slice-7.md#sources-held-by-column)).
  This replaced DataFusion, the row-by-row engine, source streaming and spilling, the
  disk-backed lookup join (`engine_join.rs` / `policy.spill_directory` / `SPILL_NO_SPACE`),
  `limits.target_bytes`, and the 32-shard `KeyIndex`. Policies setting `target_bytes` or
  `spill_directory` now fail with `INVALID_POLICY`, and manifest `sources` entries no
  longer emit `streamed`, `spilled`, or `periods`.
- Removed SQLite filter pushdown, co-located target reduction, and SQLite key transfers
  so SQLite always reads whole ordinary rowid tables into the local columnar executor
  ([sqlite.md](../../sqlite.md)); source placement and key transfers now apply to remote
  PostgreSQL bindings (and eligibility planning to Snowflake). Also removed unwired
  `AzureSql`, `Mssql`, and `Onelake` adapter stubs.
- Sized default byte and row limits from available memory (including Linux cgroup v2
  limits minus reclaimable cache), with a 16 MiB floor and 256 MiB / 1M-row fallback.
- Output `eligibility` now refuses detail totals and aggregates in every case
  (`UNSUPPORTED_OPERATION`), even when a column computes the same total.
- Simplified cloud storage and Snowflake binding settings: cloud credentials and
  endpoints come from environment variables only (leaving only optional `prefix: true`
  or `storage: {"prefix": true}` on object-reading file adapters), and Snowflake bindings
  accept only `profile`, `database`, `schema`, `table`, and `timezone` (auth settings
  live in the profile TOML).
- PostgreSQL bindings reject `authority_host` and `imds_endpoint`. Azure endpoints come from
  `AZURE_AUTHORITY_HOST`, `AZURE_IMDS_ENDPOINT` and `IDENTITY_ENDPOINT` in the environment,
  must use `https` unless they are on the machine itself, and are asked only after the
  policy allows the database target or socket ([support matrix](../../support.md#postgresql-limits)).
- For PostgreSQL, read roots also apply to the service file, the `pgpass` file and
  `AZURE_FEDERATED_TOKEN_FILE` when the environment or the home directory names them. A policy
  that lists its own roots has to list these too.

## Experimental

These are implemented on `main` but not released as supported: the TypeScript/Node
binding, the Rust crate, local `cp312-abi3` source wheels, Windows
x86_64 / Linux ARM64 / macOS Apple Silicon source builds, Parquet and Arrow IPC files,
PyArrow/pandas/Polars dataframes (`arrow_table`), cloud object storage (`az://`,
`abfss://`, `s3://`, `gs://`) and PostgreSQL. The wheels include experimental PostgreSQL
and cloud storage adapters. Release checks did not test them against live services.
The PyPI wheels have no Snowflake connector. It requires the `snowflake` source feature.

## Known limits

- An unfinished write to a SQLite database can go unnoticed when its `journal_mode` is `MEMORY`
  or `OFF`, or when the database is read through a hard link.
- All sources of a run are held by column in memory within `limits.retained_bytes`, and
  lookup search runs in memory within `limits.engine_bytes` (no disk spill).
- The Parquet decoder's own buffers aren't counted against the memory limits, and a
  stack of outputs holds its rows in memory.
- A CSV data cell that starts with two backslashes loses one, such as in a path to a
  shared folder, unless the whole cell is a null token.
  Bundle tables need this to tell the text `\N` from null.
- A nullable JSON field that only some records or files give another name reads as null
  there. A run refuses it only when there are records, none of them has it, and the
  binding does not name it in `allow_absent_fields`.
- Remote stores and PostgreSQL are experimental. Snowflake requires a source build.
- The limits are admission limits; they don't cap process memory.
- Workload timings in the qualification records are single runs on one machine, not
  benchmarks.

## Evidence

The [0.1.1 records](README.md) list the evidence.
