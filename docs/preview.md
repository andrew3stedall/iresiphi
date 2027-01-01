# Iresiphi 0.1.1 alpha developer preview

This preview runs reusable recipes over bound datasets. The freight invoice example reads two suppliers' invoice JSON, an XLSX enrichment workbook, and CSV mapping, rate and component tables. Then it compares billed charges with contracted rates and keeps every invoice line, including lines it cannot resolve. It ships as a Rust crate and a Python package that share one Rust core, both at version 0.1.1. The recipe format is versioned separately, at `0.1`.

The 0.1.1 Python package is published on [PyPI](https://pypi.org/project/iresiphi/); the
Rust crate (crates.io) and Node.js package (npm) have not been published. The
[support matrix](support.md) states what the release supports, and how its exact commit and
wheels are qualified. Evidence from earlier commits, such as the [x86 CI history](measurements/ci-x86.md),
shows what those commits did and does not qualify a later one. The
[quickstart](quickstart.md) starts from a clean install.

Linux checks run on x86_64 through the local script; local CI does not test ARM and ARM is not a supported release platform. See [Local checks](ci.md) and the [support matrix](support.md).
Windows source-build instructions and the current verification boundary are in
[windows.md](windows.md).

## Lookup keys through bridges

A rate-card relationship can use `city_map.product.class` in its `from_keys`. Starting from the invoice line, follow the named to-one relationship `city_map`, then follow `product` from the selected city record, and read `class` from the selected product. An ambiguous or missing hop leaves the rate unresolved. Independent fields such as the original billed amount remain available.

An exact projected field name on the starting source takes precedence, including a name that contains dots. Choose distinct projected names when the recipe needs both a literal field and a relationship path.

## Walkthrough: save, reopen, rebind, validate, explain and run

`examples/run.rs` and `examples/run.py` run the same steps through the public API:

1. Reopen a saved recipe, save it again, reopen the copy and check that its semantic hash has not changed.
2. Validate it without bindings (static checks), then with bindings and a policy (access and source schemas, no data checks).
3. Explain it with the bindings.
4. Run it into a new directory bundle.
5. Rebind one source to a different file and run the unchanged recipe again into a second bundle.

Generate the small fixture, write an updated rate table beside it, and run the Rust example:

```sh
python3 scripts/generate_fixture.py /tmp/iresiphi-demo
printf 'id,supplier,item,rate,start,end\nr1,A,shared,52,2026-01-01,2030-01-01\nr2,B,shared,45,2026-01-01,2030-01-01\n' \
  > /tmp/iresiphi-demo/rates-2027.csv
cargo run --example run -- /tmp/iresiphi-demo/recipe.iresiphi /tmp/iresiphi-demo/bindings.json \
  /tmp/iresiphi-demo/policy.json /tmp/iresiphi-demo/walkthrough-rs rates=/tmp/iresiphi-demo/rates-2027.csv
```

The Python example takes the same arguments (using `uv run` to fetch `iresiphi` from PyPI,
or `python` in an environment where it is already installed):

```sh
uv run examples/run.py /tmp/iresiphi-demo/recipe.iresiphi /tmp/iresiphi-demo/bindings.json \
  /tmp/iresiphi-demo/policy.json /tmp/iresiphi-demo/walkthrough-py rates=/tmp/iresiphi-demo/rates-2027.csv
```

The Rust example printed this on the development machine (run IDs replaced with `<run id>`):

```text
saved and reopened /tmp/iresiphi-demo/walkthrough-rs/saved.iresiphi (d39a5a9b6edd68883918d86e3cb8adc1be8abfd165b32535724f677abe996789)
validate (static): valid=true checks=9 failed=0
validate (bound): valid=true checks=11 failed=0
explain: 32 nodes, feasible=true
run <run id>: succeeded_with_unresolved into /tmp/iresiphi-demo/walkthrough-rs/bundle-1; 2 resolved and 1 unresolved lines; reconciliation "partial"
  billed: full "180", comparable "160", unresolved "20"
  enriched: full "22.00", comparable "15.00", unresolved "7.00"
  expected: full null, comparable "145.00", unresolved null
  variance: full null, comparable "15.00", unresolved null
  warning LOOKUP_UNMATCHED relationship:a_mapping: 1 records
run <run id>: succeeded_with_unresolved into /tmp/iresiphi-demo/walkthrough-rs/bundle-2; 2 resolved and 1 unresolved lines; reconciliation "partial"
  billed: full "180", comparable "160", unresolved "20"
  enriched: full "22.00", comparable "15.00", unresolved "7.00"
  expected: full null, comparable "149.00", unresolved null
  variance: full null, comparable "11.00", unresolved null
  warning LOOKUP_UNMATCHED relationship:a_mapping: 1 records
rebound run: recipe hash unchanged=true
```

The first run reproduces the agreed acceptance values: billed 180 in full, 160 comparable against 145 expected, variance 15, and 20 unresolved on the unmapped line. The second run reads `rates-2027.csv`, where supplier A's rate is 52, so A's expected charge becomes 104 and the comparable totals move to 149 and 11. The invoice inputs and the recipe hash do not change. The Python example prints the same lines, plus the first two rows of the first output as exact `Decimal` values.

The saved recipe holds no paths, data or secrets. Each run takes its bindings (source ID to file, adapter and settings) and its policy (allowed roots and limits) as separate inputs. Rebinding `rates` changes the rate source and nothing else.

Node.js 22/24 source bindings: [build and use the Node package](node.md). Rust crate usage: [use the Rust crate](rust.md).

## Support and deferral matrix

This table lists what the preview implements. The [support matrix](support.md) says
which of it the release supports: PDF, Parquet, Arrow, dataframes and
PostgreSQL are experimental there.

| Area | In this preview | Deferred |
| --- | --- | --- |
| Interfaces | Rust crate `iresiphi`; Python package `iresiphi` on ordinary (GIL) CPython 3.12 to 3.15 release wheels, plus local `cp312-abi3` source wheels (`pyproject.toml`); source-built Node 22/24 addon with TypeScript declarations | Browsers, Deno, Bun; free-threaded CPython, PyPy |
| Platforms | Supported: Linux x86_64 (glibc 2.28 or later, `manylinux_2_28` wheels), subject to the commit's CI evidence. Experimental, with wheels: Windows x86_64 ([windows.md](windows.md)), Linux ARM64, and macOS Apple Silicon | musl, macOS on Intel, Windows on ARM |
| Inputs | Supported local files: UTF-8 JSON with [nested arrays and inherited fields](modeling.md#nested-json-arrays), NDJSON, CSV with an explicit dialect, XLSX with a sheet, named range or table and its header row, one table of a SQLite database file ([sqlite.md](sqlite.md)). Experimental: the words, lines, blocks, tables and labels of a PDF file that has text ([pdf.md](pdf.md)), Parquet and Arrow IPC, Python tables and dataframes via `arrow_table`, PostgreSQL tables and views over TCP or a local Unix socket, Snowflake tables ([snowflake.md](snowflake.md)), files in Azure, S3 and GCS object storage | SQL text, Azure SQL / MSSQL / OneLake, other database servers, general Snowflake pushdown and execution, Spark, XML, arbitrary text, other remote stores. The PyPI wheels have no Snowflake connector. |
| Execution | One local executor; an index of the keys finds lookup candidate pairs within `engine_bytes`; an output's anchor eligibility can run inside PostgreSQL under an explicit placement policy, and lookup keys can be sent to a PostgreSQL target when the policy permits a transfer | Other pushdown, remote staging, other transfers |
| Scalars | Boolean, Int64, UTF-8 string, exact Decimal (per-value scale, up to 38 significant digits and scale 0 to 38; declared as `{"kind": "decimal"}` with no precision or scale), calendar date, timestamp (held in UTC, with an explicit time zone for a source that states none) | Floating point |
| Expressions | Literals, field and path references, casts, add, subtract, multiply (exact: add/subtract/sum keep the max input scale; multiply keeps the full product scale), `divide(left, right, scale, rounding, on_zero)` (the exact quotient rounded once), value comparisons, AND/OR/NOT, is-null, coalesce and case (combining any decimal branches without widening; strict across kinds), `quantize(expr, scale, rounding)` (`half_even`, `toward_zero`, `ceiling`, `away_from_zero`, `half_away_from_zero`), rate validity, text operations (`trim`, `upper`, `lower`, `slice`, `part`, `replace`, `pad`, `join_text`), date and timestamp parts, truncation and arithmetic; regular-expression match, extract and replace | Working days, user-defined functions, Python callbacks |
| Relationships | Typed equality on composite keys, also calculated ones such as a trimmed code or two joined fields; range keys (`half_open`, `inclusive`, `upper_inclusive`, `exclusive`, open bounds) over numbers, dates, or timestamps; one-to-one, many-to-one, one-to-many; date or timestamp validity (`valid_from <= value < valid_to`, null `valid_to` open) | Many-to-many, fuzzy matching, automatic as-of selection, general temporal joins |
| Grain | `count_records`, `count_non_null`, `count_distinct`, `sum`, `min`, `max` at declared group keys; an average as a sum divided by a count; broadcast along a validated to-one path; context `min`/`max`; median and percentiles; partitioned windows; populations crossed with daily, weekly, monthly, quarterly or custom periods; independent allocations per quantity source ([allocation.md](allocation.md)) | Semi-additive measures |
| Business rules | Optional source `unique` business-key checks flag clashing lines with `_status` `duplicate` and record each clashing group once as evidence, without failing the run. Decimals carry no semantic role and currency is an ordinary field in the raw data; the recipe decides which fields to group by or combine. Graduated pricing charges each part of a quantity at its matched band's rate. | Built-in tax, credit and discount policies |
| Outputs | Typed memory results; local directory bundles (CSV, Parquet or Arrow IPC tables with `schema.json` and `manifest.json`) | Cloud/remote sinks |
| XLSX formulas | Stored cached values only | Formula evaluation |

Unsupported bindings and operations fail with a diagnostic (`UNSUPPORTED_OPERATION`, `UNSUPPORTED_CAPABILITY`, `INVALID_BINDING`). The library never switches to another executor and never collects data some other way.

Bound explanations and run source-read records report each adapter's capabilities.
File adapters give typed reads (local files, or cloud object URIs when allowed by policy) with bounded materialization and no pushdown. JSON projections of the same exact file path share one immutable
snapshot when any of them declares `each`. The run charges its encoded bytes
once, on the deepest projection, and lists the other projections in `shared_read`. A PDF that several sources read is
read once, and its bytes count for the first of them ([PDF sources](pdf.md#several-files)). The SQLite adapter adds a snapshot of the bytes
read into the local executor. PostgreSQL supports anchor eligibility pushdown and lookup key transfer over a read-only repeatable-read transaction. Run fingerprints identify the bytes actually read. Schema-only
JSON validation scans borrowed document spans to locate headers and the declared
array without decoding its records; it still reads the encoded document.

Every source is held by column: the values of each field next to each other. Lookups, lines,
groups, windows and allocations are calculated on those columns, many records at a time. All
sources of a run stay in memory until it ends, and together they have to fit in
`limits.retained_bytes`. A run whose sources take more stops with `RESOURCE_LIMIT` and names
that limit. Raise it for larger sources.

Cells of a workbook can share one text or one formula. Those texts and formulas may not pass
`limits.retained_bytes` either, counted again for every cell that has one, in a run and in
`inspect`. A sheet that is read one record at a time also counts the cells that no field reads.

JSON, NDJSON, CSV, XLSX, Parquet, Arrow and SQLite files (including cloud object storage
files), and JSON documents in memory, are read straight into columns on several threads.
These are read one record at a time instead, into the same columns. That takes longer and
gives the same results:

- a table in PostgreSQL or Snowflake;
- an XLSX sheet with an error in a cell, or with names of XML elements that have a prefix,
  such as `<x:row>`;
- a Parquet or Arrow column of 256-bit decimals, or of decimals with a negative scale;
- a SQLite table that SQLite itself has to read, as [sqlite.md](sqlite.md#how-a-table-is-read)
  says;
- a file with something wrong in it, so that the error says what and where.

A population's members are not stored. They are built from their recipient and period when
something reads them. An allocation keeps one entry for each member until it has shared out
every partition, and `limits.retained_bytes` counts these entries. See
[slice 7](spec/slice-7.md#sources-held-by-column).

## Resource profile

The policy sets allowed read and output roots and admission limits. When limits are omitted, the byte budget is one quarter of available memory, with a 16 MiB minimum and a 256 MiB fallback when memory cannot be measured. Iresiphi samples available memory on the first policy in each process. On Linux it also checks cgroup v2 memory limits. The row budget starts at 1 million and grows by 1 million for each full 128 MiB above 256 MiB. Explicit values override the corresponding defaults. The run manifest records the values each run used.

| Limit (`policy.limits`) | Default | What it bounds |
| --- | --- | --- |
| `engine_bytes` | Byte budget | Memory for lookup joins, including columnar key partitioning and match buffers. If lookup search or match buffers exceed the budget, the run stops with `RESOURCE_LIMIT`. |
| `file_bytes` | Byte budget | One input file, counted while reading |
| `input_bytes` | Byte budget | All encoded input of a run |
| `xlsx_bytes` | 256 MiB | Actual decompressed bytes of all XLSX parts |
| `worksheet_cells` | 10,000,000 | Decoded cells per worksheet |
| `field_bytes` | 1 MiB | One field or token |
| `json_depth` | 64 | JSON nesting |
| `anchor_rows` | Row budget | Rows per anchor source, and members per population |
| `component_rows` | 10 × the row budget | Rows of a one-to-many detail source |
| `lookup_rows` | Row budget | Rows of each other source |
| `candidate_pairs` | 10 × the row budget | Qualified lookup candidates, and candidate plus detail evidence records |
| `output_bytes` | Twice the byte budget | Serialized results and evidence, and bundle bytes |
| `retained_bytes` | Byte budget | The memory of all sources together, and memory results (a bundle run retains no results), with evidence counted at about the memory its objects take, often ten times its serialized size, the entries of allocations, and the rows of an output that a later output still has to read |
| `batch_rows` | 8,192 | Rows per batch |
| `batch_bytes` | 16 MiB | Decoded bytes per batch of results in Python, and per batch read from PostgreSQL or Snowflake |
| `transfer_keys` | 10,000 | Key values one transfer may send to a PostgreSQL lookup target (see [PostgreSQL sources](#postgresql-sources) and [slice 5](spec/slice-5.md)); never more than 32,766 |
| `connect_timeout_secs` | 15 s (optional) | Connection timeout for remote database and cloud adapters (minimum 1 s) |
| `statement_timeout_secs` | 60 s (optional) | Statement or request timeout for remote database and cloud adapters (minimum 1 s) |
| `pdf_pages` | 100,000 (optional) | Pages of one PDF file |
| `pdf_stream_bytes` | 256 MiB (optional) | What the tables of one PDF file unpack to, and by itself what each page takes to draw. See [PDF sources](pdf.md#limits) |
| `pdf_tokens` | 250,000 (optional) | Bytes of text that one page of a PDF shows |

A run that exceeds a limit fails with `RESOURCE_LIMIT` and publishes nothing. Each execution context runs one run at a time, and another attempt gets `RUN_BUSY`. Sources are read into columns, lookup keys matched across dynamically partitioned buckets (`key_partitions.rs`), output lines built, and groups reduced on worker threads, up to six for each of those jobs (fewer on smaller machines); the bundle, limits and diagnostics are the same as on one thread.

These limits do not cap process memory. Engine reservations cover lookup workspace and selected state, `retained_bytes` covers the columns of the sources, a file's encoded bytes are in memory while it is read, and Python owns any values it copies out. The manifest reports the tracked engine reservation peak (`engine_peak_reservation`) separately from the process's peak resident set (`peak_rss`, read from `/proc/self/status` on Linux and `GetProcessMemoryInfo` on Windows). That peak covers the whole process lifetime, not one run. If you need a hard memory ceiling, run Iresiphi in an OS-isolated process with its own limits. [The 100,000-line measurement](measurements/workload-100k.md) shows what one complete run used on one machine. That measurement recorded evidence for every line (now `evidence: full`), which at that size produces 757 MB and needs `output_bytes` raised to 1 GiB, and `retained_bytes` to about ten times that for a run without a bundle. Under the default evidence level the same workload runs within the default limits.

## Explicit populations and allocation

An output can anchor at an explicit population: the records of a recipient source crossed with a declared set of daily, weekly, monthly, quarterly, or custom periods. Finer records join members by declared keys and the period derived from a date. A declared allocation splits a coarse quantity, such as a regional target, across members by weight. Shares are exact, and each partition is checked for conservation. [allocation.md](allocation.md) describes the declarations, the runnable `customer_month` example and the exact semantics. Recipes that declare neither keep their canonical JSON and hash.

## Decimals: exact values, trailing zeros and limits

Decimal fields are declared as `{"kind": "decimal"}` with no precision or scale; legacy `precision` and `scale` keys on decimal declarations are rejected with `INVALID_RECIPE`. Decimal literals use `{"kind": "decimal", "value": "..."}`, and `quantize(expr, scale, rounding)` takes an explicit target scale (`0..=38`) and rounding mode.

- **Reading and trailing zeros.** CSV text, JSON and NDJSON numbers and strings, SQLite `TEXT`/`INTEGER`, XLSX text cells, Parquet/Arrow exact decimals, PostgreSQL `NUMERIC`, and Snowflake fixed-point columns parse exact digits as written without binary floating point. Each value preserves its written fractional digits, including trailing zeros (`10.50` stays `"10.50"`, `10` stays `"10"`), while canonicalizing leading `+`, leading integer zeros, and negative zero (`-0.00` becomes `"0.00"`). A number written with an exponent, such as `1.5E2`, fails with `INVALID_DECIMAL`: write `150`. Comparisons, joins, identity checks, unique checks, and `group_by` keys compare decimals by numeric value, so `10.5` and `10.50` match.
- **Arithmetic and aggregation.** `add`, `subtract`, and `sum` keep the larger scale of their inputs; `multiply` keeps the full product scale (`s1 + s2`); `case` and `coalesce` combine any decimal branches without rescaling. Use `quantize(expr, scale, rounding)` whenever an explicit output scale is required. Integer sums are exact: only the final total must fit a 64-bit integer; cast to decimal for larger totals. A zero divisor in a line that a measure's filter leaves out does not fail the run.
- **Internal representation and limits.** Each decimal value is stored as an exact `(coefficient: i128, scale: u8)` pair holding up to 38 significant digits and scale `0..=38`. Per-value scale lets the executor read, join, and write bundles without a two-pass full-column scale scan. Any input or literal exceeding 38 significant digits or scale 38 fails with `PRECISION_OVERFLOW`; any arithmetic, sum, total, cast, quantize, or allocation exceeding that limit fails with `ARITHMETIC_OVERFLOW`, naming the field or expression.

## XLSX: quantization, cached values and limits

An XLSX binding must name its sheet or range, and its 1-based header row:

```json
{"path": "enrichment.xlsx", "adapter": "xlsx",
 "settings": {"sheet": "Review", "header_row": 1,
              "decimal_quantization": {"amount": {"scale": 2, "rounding": "half_even"}},
              "excel_dates": ["valid_from"]}}
```

- `sheet` is the sheet's exact name, or its position among the worksheets, hidden ones included: `1` is the first. A position reads another sheet once someone moves the tabs, and suits files whose sheet is named after the month. The evidence has the name of the sheet that was read.
- `range` is the exact name of a named range or an Excel table, and can stand in the place of `sheet`. Only its cells are read, so titles, notes and other tables around it do not matter. It has to include the row with the column names. The totals row of a table is not read, and neither are blank rows at the end of a range. A name for whole columns works too. One that is a formula, such as `OFFSET`, or several blocks of cells is refused with `INVALID_BINDING`. When two sheets each have a range with the name, give `sheet` too.
- `header_row` counts from the top of the sheet, or from the top of the `range`. Rows above it are not read, so a sheet with a title and details above its columns needs only that.
- Text cells that hold decimals parse exactly as written (preserving written fractional digits, up to 38 significant digits and scale 38), with no rounding. An exponent is refused, as it is in CSV, JSON and SQLite. Use text cells for money where you can.
- A numeric cell for a decimal field is stored as an IEEE-754 binary double in the workbook, so it needs an explicit entry in `decimal_quantization` naming both `scale` (`0..=38`) and `rounding` (`half_even`, `toward_zero`, `ceiling`, `away_from_zero` or `half_away_from_zero`), for example `{"amount": {"scale": 2, "rounding": "half_even"}}`. Without one the run fails with `XLSX_QUANTIZATION_REQUIRED`. Iresiphi converts the stored binary number to its shortest round-trip decimal text, then quantizes that text to the configured scale with checked arithmetic. Excel may store such a cell with an exponent, which is read like any other number. This cannot recover the decimal someone originally typed. Each cell's evidence records its reference, cell type, observed representation, formula, quantization, conversion and date system.
- An integer field accepts a numeric cell only when the value is whole and smaller than 2^53 in magnitude.
- A date field reads ISO `YYYY-MM-DD` text, or text written as the binding's `date_format` says. It reads date and numeric cells only when `excel_dates` lists the field. A timestamp field reads RFC 3339 or `timestamp_format` text (with `timezone` when offset-free), or Excel serial date/time cells when both `excel_dates` and `timezone` are declared. A workbook stores the time of day as a fraction of a day in a binary double, which holds most times only nearly, so a timestamp from such a cell is rounded to the millisecond. A time that rounds up to midnight is the start of the next day. The adapter handles both the 1900 and 1904 date systems, and rejects the fictitious 1900-02-29 (serial 60), serial 0 in the 1900 system, and fractional serials on date fields.
- Iresiphi never evaluates formulas. A formula cell must have a stored cached value, or the run fails with `FORMULA_CACHE_MISSING`. If the workbook asks for recalculation on load, the run fails with `FORMULA_CACHE_UNCERTAIN`, because the cached values may be stale. A cache that is present is still not certified as fresh.
- An error cell fails the run with `XLSX_CELL_ERROR`.
- Excel keeps the value of merged cells in the top-left cell only, and the others read as blank. A run fails with `XLSX_MERGED_CELL` when a field would read one of the others in a record. Merged cells in titles, headings, rows that `leave_out` removes and columns that no field reads do not matter. `inspect` lists merged ranges below the headings in a `MERGED_CELLS` note.
- Before any source is read, the run fails if a file is larger than `file_bytes`, or if a worksheet declares a range larger than `worksheet_cells`.
- Before reading the sheet, a preflight decompresses every part of the package, counting actual bytes against `xlsx_bytes` and worksheet cells against `worksheet_cells`. It covers every part and sheet, not only the declared one, so a large unrelated sheet can fail a run.
- The adapter checks for cancellation between preflight chunks and between rows. Calamine's workbook parsing cannot be interrupted, so a cancel request waits for that call to return.

## Window and tier semantics

Windows use an explicit partition and order on an earlier output's finished
rows. Nulls sort last in either direction. Tied rows use the earlier output's
row order for row numbers, offsets, and running measures. Rank and dense rank
share the same rank for equal order keys. Output rows stay in input order, and
window columns are context for downstream aggregation.

Percentiles use the exact rank `(n - 1) × fraction` over non-null values. Median
uses fraction `0.5`. Lower and higher interpolation choose the floor or ceiling
rank. Linear interpolation combines adjoining values exactly before rounding to
the declared scale.

Graduated charges take a quantity and a matched one-to-many schedule. Decimal
quantities measure continuous widths. Open and closed endpoints have zero
width, so they produce the same marginal charge at a shared cut. Integer
quantities count whole units from 1 through the quantity, so inclusivity
changes which band owns an endpoint unit. Missing coverage or overlapping
applicable bands produce a null charge and an unresolved row. Full evidence
shows each charged band's bounds, rate, exact quantity, and unrounded amount.

A custom population calendar reads text period keys and half-open date bounds
from a source table. Reversed intervals, duplicate period keys, and overlaps
fail data validation. Dates in gaps match no member.

## Bundle table formats

CSV is the default. Use `ExecutionContext::run_bundle_with_format` in Rust,
`bundle_format="parquet"` or `bundle_format="arrow"` in Python, or
`bundleFormat: "parquet"` or `bundleFormat: "arrow"` in TypeScript. The format
applies to all tables, including evidence and reconciliation. Each format
publishes the directory atomically with the same manifest and logical schema.
The companion schema lists the physical files under `columnar.files` for both
columnar formats.

Columnar tables store integers, Boolean values, and dates as Int64, Boolean,
and Date32. Decimal columns use exact UTF-8 text to preserve each value's scale.
Timestamps use UTC nanosecond timestamps. Instants outside the signed 64-bit
nanosecond range fail delivery. Nulls use the format's native null representation.

## CSV input dialect and bundle escaping

CSV counts a blank line outside quotes as one empty field, also at the end of the file. Unless `leave_out` skips it, it adds a record in a file with one column and fails the width check in a wider one. The line ending of the last record adds nothing. CSV booleans are lowercase `true` or `false`. NDJSON ignores blank lines at the end and refuses them before or between records.


CSV inputs have one header record and RFC 4180 quoting. They are UTF-8, and the header is on line 1, unless the binding sets `encoding` or `header_row`. A binding may set `delimiter` and `quote` (one ASCII byte each, which must differ and must not be a line ending or a backslash). It may also set `null_tokens`, a list of cell texts that mean null in any field, which defaults to `["\N"]`. An empty cell of a date, decimal, integer or boolean field is null. An empty cell of a text field is empty text, unless `null_tokens` contains `""`. A field that starts with two backslashes loses one, so `\\N` reads as the text `\N`.

JSON, NDJSON, CSV, XLSX, Parquet, and Arrow bindings may set `date_format`, `timestamp_format`, `timezone`, and `number_format` when text fields do not use ISO dates (`2026-12-31`), UTC RFC 3339 timestamps, or plain numbers (`-1234.50`). SQLite and PostgreSQL bindings also accept `timezone` for offset-free timestamps. [Dates and numbers](wiki/builders/runtime-bindings-policy.md#dates-and-numbers) lists what each accepts. CSV and XLSX bindings may set `leave_out` to skip [rows that are not records](wiki/builders/runtime-bindings-policy.md#rows-that-are-not-records), such as totals.

Bundle CSV tables use UTF-8, commas, RFC 4180 quoting, LF line endings and one header row. Escaping works like this:

| Value | Field text |
| --- | --- |
| null | `\N` |
| empty string | (empty) |
| text `\N` | `\\N` |
| text `\x` | `\\x` |
| any other text | unchanged |

Every non-null value whose text starts with a backslash gets one more backslash before CSV quoting. To read a field back: exact `\N` is null; otherwise remove one backslash only from a doubled-backslash prefix, then parse the text by the column type in `schema.json`. `schema.json` documents this rule. Spreadsheet programs and generic CSV readers do not apply it, so open bundle tables with `iresiphi::sink::read_bundle` (Rust), `iresiphi.read_bundle` (Python) or `readBundle` (TypeScript), or apply the rule yourself. All three load the whole bundle into memory; Rust callers that read rows in order can use `iresiphi::sink::visit_bundle_rows`, which applies the same checks and holds one row at a time.

Bundle CSV tables are exact data for programs. Text that starts with `=`, `+`, `-` or `@` is written unchanged, and a spreadsheet program can run it as a formula. Take care before opening a table in one when its text comes from someone else, such as a supplier.

A bundle run writes its tables while it runs: each output and evidence row goes to the staging directory as it is produced, and the run report carries no tables or evidence; read the bundle for results. The destination is checked before any source is read. A bundle holds one table file per output (CSV by default, or Parquet / Arrow IPC when requested), three evidence tables (`_evidence`, `_candidate_evidence`, `_detail_evidence`, each one JSON record per row), `_allocation_evidence` when the recipe allocates, `_duplicate_evidence` when records clash on a declared `unique` key, and `_reconciliation`, a table of full-population, comparable and unresolved totals per scope and numeric output column. `schema.json` gives each table's typed columns, and `manifest.json` carries the complete run record.

### Evidence level

By default (`"evidence": "problems"`), a run records evidence for lines that did not resolve (those whose `_status` is not `matched`) and for resolved lines whose lookup had multiple agreeing duplicate candidates. Each such line gets its primary record in `_evidence`, every lookup candidate in `_candidate_evidence` and every component in `_detail_evidence`. Cleanly resolved lines are counted in the manifest, and their output rows carry `_status`, but no evidence is written for them. When every line resolves with a single candidate per lookup, the three tables are empty. Allocation and duplicate evidence do not depend on the level.

Set `"evidence": "full"` in the policy to record full evidence (including candidate snapshots) for every selected line, or `"evidence": "full_compact"` to record every line while referencing primary lookup candidates without repeating full snapshots. Output rows, counts, totals and diagnostics are the same under all levels; the manifest's `evidence.level` records which one ran. Full evidence is large: at 100,000 lines it is about 757 MB, which needs `output_bytes` and `retained_bytes` raised explicitly. [Slice 6](spec/slice-6.md) is the contract.

## Parquet and Arrow sources

Use the same flat column projection as for CSV. Bind the source with
`rsp.parquet(path)` or `rsp.arrow(path)` in Python, or `parquet(path)` or
`arrow(path)` in TypeScript. Arrow accepts IPC files and streams. Column names
are matched by name, and files and rows are read in their supplied order.

For a PyArrow table or a pandas or Polars dataframe in Python, install PyArrow
and keep the binding context open while reading the source.

```python
with rsp.arrow_table(frame) as source:
    with rsp.run(recipe, {"items": source}) as result:
        rows = list(result.rows("out"))
```

The context creates and removes a temporary Arrow IPC snapshot. Pass
`directory=...` inside an allowed read root when using an explicit read policy.
The recipe can read text, integers, exact decimals, booleans, dates stored as
Arrow Date32, timestamps, and nulls in nullable fields. A timestamp column without a
time zone needs `timezone` in the binding. Supply monetary amounts as exact
decimals or text. Nested values and floating-point columns cannot be projected.

These sources are experimental: the release checks do not run them on the installed
wheel. The adapter holds the whole file in memory, and a Parquet file twice while it is
decoded. Before decoding Parquet it refuses a row group whose projected columns the
file's metadata declares as more than `limits.engine_bytes` uncompressed, but it cannot
check that declaration, and the decoder's own buffers count toward no limit. See the
[support matrix](support.md#parquet-and-arrow-limits).

## PostgreSQL sources

Bind one PostgreSQL table or view by a `postgresql://` URI, or on Linux by its Unix
socket. Use a role with SELECT access to the projected columns. This example uses a
socket and local authentication without a password.

```python
files = {"items": rsp.postgres(
    "/var/run/postgresql/.s.PGSQL.5432",
    database="iresiphi_test", user="iresiphi_reader", schema="public", table="items",
)}
with rsp.run(recipe, files) as result:
    rows = list(result.rows("out"))
```

TypeScript takes the same socket path and an options object with `database`,
`user`, `schema` and `table`. Both languages default to the `public` schema.
When supplying an explicit policy, include the socket or its directory in
the read roots. Use bound recipe validation to check the projection.

The adapter reads the projected rows in identity order in a read-only
repeatable-read transaction and holds that result for the run. Each
PostgreSQL source gets its own transaction. Under `placement` (`prefer_source`
or `require_source`), PostgreSQL supports anchor eligibility filter pushdown
and, with `transfers: "keys"`, lookup key transfer. The projection can read
text (`TEXT`, `VARCHAR`, `BPCHAR`, `NAME`), signed integers, exact numeric
values, dates, timestamps (`TIMESTAMPTZ`, or `TIMESTAMP` with `timezone` in the
binding), and booleans. Recipes still declare their own nullable fields and
identities. By default the adapter allows 15 seconds to connect and 60 seconds
per database statement, configurable via `policy.limits.connect_timeout_secs`
and `policy.limits.statement_timeout_secs`.

PostgreSQL sources are experimental: no release check starts a server, so the parity
test is skipped. A TCP connection needs an `allowed_database_targets` entry in the policy
and verifies the server certificate unless `sslmode` says otherwise. A URI must not hold a
password; name its environment variable in `password_env`. See the
[support matrix](support.md#postgresql-limits).

## Snapshot limitations

Each source is read once per run. The manifest records the SHA-256 of the bytes that run actually read. If a file's size, modification time or change time differs between the start and end of its read, the run fails with `SOURCE_CHANGED`. There is no snapshot across files: two sources read moments apart may reflect different states of the world, and nothing detects a change to one file while another is being read. To reproduce a run, keep the exact input files; the fingerprints in its manifest identify them. Rate validity uses the invoice date only. It is not bitemporal and does not reconstruct historical pricing.

Full bound validation reports `unread_columns` by source. The run manifest records
the same information under each source it read from a file or in-memory document.
The `count` covers distinct unused headers across the source's files, or distinct
unused keys directly in JSON or NDJSON records. Set `diagnostic_values` to include
`names`. A binding's row exclusion rules count as reads of the columns they use.
When `truncated` is true, the count is a lower bound. Reporting retains up to
1,024 distinct names of at most 256 UTF-8 bytes each.

## Unresolved comparisons

Every invoice line stays in the primary output. Each to-one lookup (mapping, rate, enrichment) is decided only after all qualified candidates have been counted:

- One candidate: `matched`, and its values are used.
- No candidate: `unmatched`. This includes a line whose key has a null component, and a line with key matches none of which is valid on the invoice date.
- More than one candidate: there is no first-match or latest-wins rule. If every candidate agrees on all the fields the recipe reads from that lookup (including keys read by downstream hops), the lookup resolves as `matched`: all candidates are recorded in `_candidate_evidence` (`agreed: true`) and in primary evidence (`agreed_references`), `_reason` notes the agreeing candidates, and a `LOOKUP_DUPLICATE_CANDIDATES` warning counts the affected lines. If candidates disagree on any field the recipe reads (or two anchors share one `one_to_one` target), the lookup stays `ambiguous` and no value is chosen. A `strict` lookup still fails with `CARDINALITY_VIOLATION` whenever more than one candidate qualifies. The same rule covers range keys: a value that falls in two overlapping bands resolves if both bands give the same values the recipe reads, and is `ambiguous` if they differ.

A line's `_status` is `duplicate` if it shares a non-null key with another record under a declared source `unique` check, `ambiguous` if any lookup it depends on is ambiguous, `unmatched` if any is unmatched, and `matched` otherwise. `_reason` names each check or lookup that failed (and any lookup that resolved through agreeing duplicate candidates) and why. Clashing lines keep their matched lookup values, are quarantined out of comparable totals, and have `duplicates` in their primary evidence, with one `{"check", "group", "group_size"}` for each check they clash on (`DUPLICATE_BUSINESS_KEY`). `group` is the number of a record of the `duplicate` evidence kind (`_duplicate_evidence` in a bundle). Each clashing group is recorded there once, under every evidence level: its `check`, `source`, `keys`, the `key` values of its first record, and in `records` the identity and reference of every record in the group. `evidence.duplicate_rows` in the manifest counts the groups. Values that depend on an unresolved lookup, such as expected charge and variance, are null. They are never zero or estimated. Such a run ends `succeeded_with_unresolved`, and the diagnostics count the affected lines (`DUPLICATE_BUSINESS_KEY`, `LOOKUP_UNMATCHED`, `LOOKUP_AMBIGUOUS`, and `LOOKUP_DUPLICATE_CANDIDATES` for agreeing duplicates). A group's `_status` is `unresolved` if any of its lines did not resolve, otherwise `incomplete` if a measure skipped a null, and its `_reason` counts each cause in its lines.

When two parents claim a child through the same one-to-many relationship, detail inspection reports ambiguous ownership. If an aggregate selects that child after its input filter, the run fails the `aggregate.detail_parent` check and samples the disputed child.

Line outputs have per-output totals. The combined summary is empty when two primary outputs share an anchor, since the same line can appear in both. In that case the manifest sets `totals.combined_withheld_reason` to `shared_output_anchor`. Different logical anchors may still refer to overlapping physical data.

Totals are reported three ways for every numeric output column: the full population, the comparable (resolved) subset, and the unresolved remainder. For the agreed two-supplier fixture that is billed 180 in total, 160 comparable against 145 expected (variance 15), and 20 unresolved. A total over a column with any null value is itself null, so a sum that skipped unresolved lines is never presented as complete. The manifest's `reconciliation.status` is `complete`, `partial` or `empty`, and a partial run says how many lines it covers.

The library does not attach semantic roles or currency rules to decimals: any decimal column can be combined, compared or aggregated with any other decimal column, and currency is an ordinary string field in the raw data if a recipe chooses to project or group by it.

## Cleanup behaviour

A bundle run stages its files in a sibling directory of the destination, named `.iresiphi-` plus 32 random hex digits, with owner-only permissions (0700 directory and 0600 files on Unix, or a current-user ACL on Windows). The run holds an exclusive lock on that directory. On Linux, publication is one `renameat2(RENAME_NOREPLACE)` to a destination that must not exist yet (and an equivalent same-volume atomic move on macOS and Windows). Iresiphi never overwrites or merges, so retrying at the same destination returns `DESTINATION_EXISTS`. If the filesystem lacks atomic no-replace rename, the run fails with `PUBLICATION_UNSUPPORTED`, and a cross-device rename fails with `CROSS_DEVICE` (unit tests in `src/sink.rs` check the errno mapping, though the integration suite does not mount an unsupported or cross-device filesystem). The rename makes the bundle visible all at once. It is not an fsync-backed guarantee against power loss.

- After success, failure or cancellation, the run removes its staging directory. If removal fails, the run report lists each leftover path and its error under `cleanup`.
- Cancellation before the rename publishes nothing. After the rename the run is committed, and a later cancel request has no effect.
- If the process dies, staging can remain. `iresiphi::sink::cleanup_staging(directory, &policy)` (Rust) or `iresiphi.cleanup_staging(directory, policy)` (Python) removes only directories that are named like run staging, owned by the current user with owner-only permissions, not locked by an active run, and holding only regular files (Node does not export `cleanup_staging`). Everything else is reported as skipped, and nothing is deleted recursively. The report lists `removed`, `skipped` and `leftovers` paths.

## Packaging

- `cargo build --locked` builds the crate from the committed `Cargo.lock`. The toolchain is Rust 1.94.0, pinned in `rust-toolchain.toml`.
- The Python sdist (`maturin sdist`) contains the Rust sources, `Cargo.toml` and `Cargo.lock`, so building from it needs Rust 1.94.0, a C compiler, and maturin 1.16.0 as the PEP 517 backend.
- Release wheels are built separately for CPython 3.12 to 3.15 (`cp312` to `cp315`) by `scripts/ci/build-wheels.sh` (which runs `maturin build --locked --release --features python,pdf` internally), linking PyO3 0.30.1. Local source builds via `pyproject.toml` (`uv pip install .`, `pip install .`, or `maturin build`) default to `features = ["python-abi3", "snowflake", "pdf"]`, producing a `cp312-abi3` wheel for CPython 3.12 to 3.15 with Snowflake and PDF support enabled.

The Linux wheels are built in a pinned manylinux_2_28 image and audited with auditwheel.
Local checks build and test the x86_64 ones, and a workflow started by hand builds and
tests [every platform](ci.md#wheels-for-every-platform). The [x86 evidence](measurements/ci-x86.md) records what
was tested. The [ARM packaging record](measurements/packaging.md) is history
from an earlier ARM build.

Third-party crate licenses and NOTICE texts are listed in [`THIRD_PARTY_NOTICES.md`](../THIRD_PARTY_NOTICES.md), which `scripts/third_party_notices.py` generates from `Cargo.lock`.

## Known gaps

[docs/measurements/unmet.md](measurements/unmet.md) lists each contract clause this preview does not yet meet, and why.
