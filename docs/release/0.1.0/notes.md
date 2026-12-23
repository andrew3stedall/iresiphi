# Iresiphi 0.1.0 release notes

Status: release candidate (`187775a`), with post-RC changes on `main` listed below. Not yet published; requalify a new candidate commit before uploading if those changes ship in 0.1.0.

Iresiphi 0.1.0 is a developer preview of reusable recipes. A recipe connects datasets
in their native layouts and states what each record is, how records relate, which
transformations and summaries apply, and which outputs to produce. You save it as a
reviewable `.iresiphi` document and bind it to each new delivery of files. You don't
run each stage yourself or keep intermediate datasets.

## Install

`pip install iresiphi`, on Linux x86_64 with glibc 2.28 or later and CPython 3.12 or
3.13. No other platform or Python version has a published file. See the
[support matrix](../../support.md).

## In this release

- Python authoring of recipes. Recipes save to a readable, deterministic document and
  reopen with the same hash. Recipe format `0.1`.
- Sources: JSON (with nested arrays and header fields), NDJSON, CSV with an explicit
  dialect, XLSX with a named sheet, and one table of a SQLite file, with source
  placement and key transfer.
- Outputs: one row per source record or population, summaries, summaries of outputs,
  stacks of outputs from differently shaped sources, and allocation of a quantity onto
  a population.
- Rebinding: a saved recipe runs on a fresh delivery that fits its declared sources,
  with the same hash. A delivery that doesn't fit is refused with a diagnostic that names
  the field and the change that would repair it. Nothing is published from a failed run.
- Evidence: every run records evidence for records that didn't resolve, and for every
  record when asked, so you can trace a result back to its inputs.
- Review: `explain` and the saved document's diff show what a recipe change affects.
- Admission limits on every run, set by its policy.

## Changed since the release candidate (`187775a`)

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
  `evidence: "full_compact"`, Parquet and Arrow IPC bundle delivery, and a native
  disk-backed sort-merge join replacing DataFusion.

## Experimental

These are implemented on `main` but not released as supported: the TypeScript/Node
binding, the Rust crate, CPython 3.14 and local `cp312-abi3` source wheels, Windows
x86_64 / Linux ARM64 / macOS Apple Silicon source builds, Parquet and Arrow IPC files,
PyArrow/pandas/Polars dataframes (`arrow_table`), cloud object storage (`az://`,
`abfss://`, `s3://`, `gs://`), PostgreSQL over TCP or a Unix socket (with eligibility
pushdown and key transfer), and Snowflake table projections. The release wheel checks
skip tests requiring PyArrow, a live database, or a cloud store.

## Known limits

- The Parquet decoder's own buffers aren't counted against the memory limits, and a
  stack of outputs holds its rows in memory.
- Only local files and local SQLite are release-supported; remote stores, cloud URIs,
  PostgreSQL, and Snowflake are experimental.
- The limits are admission limits; they don't cap process memory.
- Workload timings in the qualification records are single runs on one machine, not
  benchmarks.

## Evidence

- [Pilot qualification](pilot-qualification.md) and [Final qualification](final-qualification.md)
- [Two-workflow validation](two-workflow-validation.md)
- [Go/no-go record](go-no-go.md)
