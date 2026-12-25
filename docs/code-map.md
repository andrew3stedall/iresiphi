# Code map

This page follows one run through the code. Read it before your first change. For
what the library does rather than how, start with the [README](../README.md), and
see [CONTEXT.md](../CONTEXT.md) for the words the code uses, such as anchor, grain
and population.

## Three languages, one core

```
python/iresiphi/authoring.py      bindings/node/src/authoring.ts
   records, lookups, outputs         the same in TypeScript
            |                                  |
            +------ recipe document (JSON) -----+
                              |
   src/python.rs      src (Rust core)      bindings/node/src/lib.rs
```

Python and TypeScript only build a recipe document and hand it over. Every check,
calculation and file access is in Rust, so a rule changed there changes for both.

| To change | Look in |
| --- | --- |
| How a recipe is written | `python/iresiphi/authoring.py` and `bindings/node/src/authoring.ts`, together |
| What a recipe document may say | `src/model.rs`, then the `check_*.rs` files in `src/validation/` |
| What `explain` says | `src/validation/explain.rs`, `lineage.rs` and `schema.rs` |
| What a drawing of a recipe shows | `src/drawing.rs`. `src/drawing.html` places it on the page |
| What happens in a run | `src/engine.rs` and `src/engine/` |
| How a file type is read | `src/adapters/` |
| How a result directory is written | `src/staged_tables.rs` writes the tables, and `src/sink.rs` (Unix) and `src/sink_windows.rs` (Windows) stage and publish the directory. All are over `src/bundle.rs` and `src/bundle_columnar.rs` |
| How a result directory is read | `src/bundle_reader.rs` |

The modules of the bindings themselves:

| Module | For |
| --- | --- |
| `python/iresiphi/__init__.py` | The package's functions and handles over the Rust core |
| `python/iresiphi/authoring.py` | Writing a recipe as records, lookups and expressions |
| `python/iresiphi/build.py` | Builders for plain recipe declarations |
| `python/iresiphi/files.py` | Naming the file each source is read from |
| `python/iresiphi/errors.py` | The exceptions, each carrying the Rust diagnostic |
| `python/iresiphi/_native.pyi` | Types of the compiled module |
| `bindings/node/src/authoring.ts`, `files.ts` | The same as `authoring.py` and `files.py`, in TypeScript |
| `bindings/node/runtime.js` | The recipe, run and result handles over the native addon |
| `bindings/node/index.js` | What the package exports |
| `bindings/node/index.d.ts`, `runtime.d.ts`, `document.d.ts` | TypeScript declarations for the package, runtime handles, and recipe document |
| `src/python.rs`, `bindings/node/src/lib.rs` | The native side of each binding |

## One run, step by step

`rsp.run(recipe, files)` reaches `ExecutionContext::run` in `src/engine.rs`. With a
`destination` it reaches `run_bundle` in the same file, which writes rows to a new
directory instead of keeping them. The steps between are the same.

**1. Take the inputs.** `python.rs` or the Node `lib.rs` parses the document into the
types in `model.rs`, where `Recipe::source` and its neighbours find a declaration by its
ID. JSON that the caller holds in memory comes beside the bindings as bytes, which
`access.rs` puts in them as a `Document`. When a recipe does not parse, `recipe_fault.rs` names each declaration at fault and
repairs a copy, so that the rest can still be checked. `access.rs` works out which files the run may read and write.

**2. Check the recipe.** `validation/loading.rs` refuses a document with a repeated key
or an operation the format does not have. `validation.rs` then runs its `STAGES` in
order without opening a file. `faults.rs` gathers every fault they find and leaves out
what only follows from another:

- `expand.rs` first adds each population as a source, and each output that another
  output reads, so later steps treat them like any other source.
- `check_document.rs` checks the version, the capabilities and the IDs.
  `check_sources.rs`, `check_populations.rs` and `check_outputs.rs` check the
  declarations.
- `expressions.rs` gives each expression its type. `output_scope.rs` does it for one
  that reads an output's own columns.
- `ownership.rs` decides whether a value may be added up, or is repeated from a coarser
  record, found by a lookup or surrounding the row in its JSON file.

The remaining steps are the body of `execute` in `src/engine.rs`.

**3. Read the sources.** `engine/reading.rs` decides what the run keeps of each source:
all its records, or only its keys when it is read again in batches. `placement.rs`
decides which anchor eligibility filters, co-located SQLite target reductions, and
lookup key transfers a database source (SQLite or PostgreSQL) can apply itself.
`adapters/materialize.rs` then reads the sources, independent files at the same time:

- `adapters.rs` defines the shared `SourceRead`, `FileRead`, and `inspect` entry points.
- `loading.rs` reads one source, and `files.rs` opens each of its files, or takes the
  bytes of a `Document` as they are. Many small JSON or CSV files are read at the same time,
  a whole file on each thread. Larger ones are read one after another, and `decode.rs`
  splits each over the threads. `budgets.rs` decides which. Records reach the collector in
  file order either way.
- `csv.rs`, `json.rs` with `json_records.rs`, `xlsx.rs` or `sqlite.rs` decodes it.
  A SQLite file is held once and shared by every connection.
  `postgres.rs` reads a live table through an authorized Unix socket or TCP connection
  and executes pushed eligibility filters and lookup key transfers.
  `columnar.rs` decodes Parquet and Arrow IPC into the same typed records.
  `columnar_ipc.rs` checks IPC message sizes before the Arrow reader allocates.
  The optional `snowflake.rs` adapter reads an ordered table projection through a named connection profile (it does not currently execute pushed filters at the source).
  `ndjson.rs` first turns lines into a JSON array, and `encodings.rs` turns the text of a
  CSV file into UTF-8.
  `Adapter::AzureSql`, `Adapter::Mssql`, and `Adapter::Onelake` exist in `model.rs` as unwired stubs that return `UNSUPPORTED_CAPABILITY`.
- `csv_settings.rs` and `xlsx_settings.rs` read the settings of a binding, and
  `leave_out.rs` finds the rows that it says are not records.
- `values.rs` turns each field into a typed value. `formats.rs` reads a date or number
  that the binding says is written another way.
- `collector.rs` passes each record to what keeps it: `rows.rs`, `key_records.rs` or
  `targets.rs`. `targets.rs` moves a large lookup source to disk, through `store.rs`.

Local files take a shorter way. `materialize.rs` first asks `by_column.rs` to read all of
them, on every thread of the run, straight into columns: the values of a field one after
another. `by_column/json.rs`, `csv.rs` with `cells.rs`, `sheet.rs`, `arrays.rs` (Parquet and
Arrow) and `tables.rs` (SQLite) read the formats, `takes.rs` says which field goes into which
column, and `checks.rs` checks the identities and limits. `large_files.rs` shares one large
file out over several threads, and `joining.rs` makes the table of a source from the parts
that they read. For a workbook, `workbook.rs` asks Calamine which parts of the package count
and how styles show numbers, `shared_texts.rs` reads the texts that cells share, and
`cell_finder.rs` finds the cells of each row, with `xml_text.rs` for texts. For a database,
SQLite says where a table starts and which columns it has, and `pages.rs` finds the records in
the pages of the file. None of them says what is wrong with a file. For anything invalid, too
large or unusual they give the source up, and the modules above read it one record at a time
and report the error, if there is one. `src/fingerprints.rs` hashes a large file on a thread of
its own while the run goes on with the records.

The result is a `HeldRows` for each source, from `src/held.rs`: columns, whole records, or
only the keys of records, which are packed one after another in shared buffers.

**4. Check the data.** `adapters/identities.rs` has already refused a source in which
two records share an identity. `engine/checks.rs` checks declared unique keys and
validity dates. It numbers each group of records that share a unique key, and
`engine/outputs.rs` records the groups as evidence before the first output.

**5. Build the populations.** `engine/populations.rs` combines every recipient with
every period.

**6. Match the records.** `engine/lookups.rs` goes through the relationships in an
order that has each one's keys ready. For each it decides whether every record found
one match, none or several.

- `pairs.rs` finds the matches with an index of the keys, which `key_index.rs` builds.
  Relationships that look in the same records by the same keys share one index. `engine_join.rs` finds them with a
  disk-backed sort-merge join when building the index or holding the matches might not fit in
  `limits.engine_bytes`. A relationship with dates or ranges needs the index and fails without
  it. An index of the records it looks in is built on several threads only when the free memory
  is at least the most that a build on one thread can need. Otherwise, and when such a build or
  its matches do not fit after all, one thread builds it with no other index kept. So whether
  the lookup fits depends on the records and the limit, not on the machine.
- `column_pairs.rs` finds the same matches in less time when a side is held by column.
  It leaves ranges and anything that could fail or need the disk to `pairs.rs`. Keys with
  few different values are numbered (`src/columns/numbering.rs`). When both sides come in
  about the same order, each record goes on from where the one before it found its key
  (`src/columns/ordered.rs`). Otherwise `key_partitions.rs` writes the keys as numbers
  (`src/columns/packed.rs`), divides both sides by them and matches part by part.
  `key_links.rs` links the records that share a key.
- `matched.rs` holds what the lookups found, in a few bytes for each record.
- `calculated_keys.rs` calculates the keys that a recipe writes as expressions, before
  the records are compared.
- `qualify.rs` and `temporal.rs` apply dates and ranges.
- `agreement.rs` accepts several matches that agree on everything the recipe reads.

**7. Calculate and write the outputs.** `engine/outputs.rs` produces them in the order
the recipe gives.

- `lines.rs` hands parts of the anchor's records to worker threads. `line.rs`
  calculates one line: filter, columns, status.
- `expressions.rs` prepares every expression of an output once (columns, measures,
  filters, allocation weights), and `eval.rs` calculates them for each line, with
  `scalar.rs` for decimals, `text.rs` for text and `dates.rs` for dates.
- `records.rs` gives a line the records it reads, fetching them from disk if needed.
- `tiers.rs` evaluates marginal charges against a looked-up schedule.
- `line_evidence.rs` records where the line's values came from.
- `grouped_lines.rs` holds the lines of a grouped output until all of them are known.
  `groups.rs` then reduces them to one row per group, on worker threads, and each is
  written as soon as those before it are.
- `shared_lines.rs` lets one pass calculate the lines of two outputs, when a grouped
  output repeats the columns of the output before it.
- `made_rows.rs` has the rows and evidence a worker made for a grouped output or one that
  reads another, until they are written.
- `finished_rows.rs` keeps the rows of an output that later outputs read.
  `summaries.rs` groups or stacks them, and `windows.rs` computes partitioned windows
  over them.
- `key_groups.rs` groups lines and window partitions by the text of their key.
- `reasons.rs` says why a group did not resolve, and `status.rs` lists the statuses a
  row can have.
- `allocation_entries.rs` collects what an allocation shares out, and `allocation.rs`
  shares it.
- `results.rs` passes rows on to memory or to the destination, and counts them
  against the limits.

Those modules calculate one line after another. When the records that an output reads are
all in memory, `engine/by_column/` calculates thousands of lines at a time instead, with one
loop for each operation:

- `by_column/lines.rs` decides whether an output can be calculated this way, and makes its
  lines, for the records of a source or the members of a population. `chunks.rs` holds some of
  them while expressions read them, `reads.rs` gives the columns they read, also through
  lookups, and `details.rs` totals the detail records.
- `by_column/allocations.rs` shares a quantity out over the members of a population.
- `by_column/expressions.rs` calculates an expression for many lines, with the loops of
  `src/columns/calculate.rs`. It leaves an operation without a loop to `eval.rs`.
- `by_column/groups.rs` makes groups, `windows.rs` windows, and `rows.rs` what an output makes
  of the rows of another, which `finished.rs` keeps. `ranks.rs` and `arranged.rs` put lines in
  the order of their keys, and `reductions.rs` reduces their values.
- When something in a chunk of lines cannot be calculated this way or fails, the chunk is given
  up and `lines.rs` calculates it one line after another, so the values and the errors are the
  same.

**8. Report.** `engine/progress.rs` has noted each check and timing on the way.
`engine/report.rs` turns that into the manifest, for a run that failed too. For a
destination, `admission.rs` then adds the manifest and the schema, and `sink.rs` moves
the finished directory into place in one step.

## The modules around those

| Module | For |
| --- | --- |
| `src/lib.rs` | Crate root and public Rust API re-exports |
| `src/evidence.rs` | Serializing evidence rows to JSON and CSV |
| `validation/identity.rs` | The canonical JSON of a recipe, and its hash |
| `validation/bundling.rs` | Copying a catalog's declarations into a recipe |
| `validation/bound.rs` | `validate` and `explain` with the files a recipe is bound to |
| `validation/formula.rs`, `levels.rs` | Writing an expression for a person to read, and the level of a nested file each field is read from |
| `validation/dependencies.rs` | Which declarations each output depends on, for `affected_outputs` and `explain` |
| `validation/declarations.rs`, `values.rs`, `known_names.rs` | Finding a declaration by its ID, checking one value, and suggesting a name |
| `cancel.rs` | Stopping a run when its caller asks |
| `record.rs` | How one whole record is held in memory |
| `held.rs` | The records a run holds of one source: by column, whole, or only their keys |
| `columns.rs`, `columns/` | Records held by column: filling the columns, what the records count toward the limits, calculating and comparing many values at once, and writing them as CSV |
| `parallel.rs` | Worker threads: work that comes back in the order it was handed out, and a crew that shares tasks which start others |
| `digest.rs`, `fingerprints.rs` | SHA-256 of what a run reads, several files at a time, and the fingerprint of a file that is still being hashed |
| `spill.rs` | The format of a record moved to disk, and of a key record in memory |
| `json_string.rs`, `json_cells.rs` | Escaping text in JSON, and writing the JSON of an evidence record into a cell of its CSV file |
| `names.rs` | `names!`, which declares an enum with the word each value is written as |
| `pipeline.rs` | A run that is prepared now and started later |
| `adapters/bindings.rs`, `schemas.rs` | What a binding says, and comparing a file's columns with the recipe |
| `adapters/contents.rs`, `contents_table.rs`, `readings.rs` | `inspect`: what a file holds when there is no recipe. Going through its tables, collecting each, and trying every type and format on a column |
| `adapters/cloud_auth.rs`, `cloud_store.rs` | Remote allowlists, credentials, ordered prefix expansion, and bounded cloud object reads |
| `adapters/budgets.rs`, `snapshots.rs` | Limits that sources share, and files that several sources read |
| `adapters/decode.rs` | Decoding a large file on several threads |
| `adapters/streams.rs` | Reading a source's records again after the first read |
| `adapters/xlsx_package.rs`, `xlsx_settings.rs`, `xlsx_values.rs`, `xlsx_inline.rs` | Checking a workbook, its settings, its cells, and a fast reader for plain sheets |
| `engine/batches.rs` | Cutting the records of an output into parts |
| `engine/totals.rs` | Totals of every numeric column |
| `engine/unwritten.rs` | Stopping workers once evidence is certain to exceed its limit |

## Rules that hold everywhere

- **Decimals are exact.** No value passes through a float, in any language. The one
  exception is an XLSX number cell, which the workbook itself stores as a binary double:
  it is read to its shortest decimal text and rounded to the scale its binding declares
  ([preview](preview.md)).
- **Order does not depend on threads.** `parallel.rs` returns work in the order it was
  handed out, so a run gives the same rows and the same first error on any machine.
- **A line whose lookup fails is not dropped.** It stays in the output with a status
  and a reason, unless the relationship is strict, which fails the run.
- **Limits are checked as the work goes**, not after. A run that passes one stops with
  `RESOURCE_LIMIT` and names the limit.
- **Errors do not show data** unless the policy sets `diagnostic_values`.
- **A value with a few possible words is an enum**, such as `Adapter`,
  `AggregateFunction`, `Phase` or `RunStatus`. Add one to the enum, and the compiler
  lists every `match` that has to handle it.
- **A saved recipe keeps its hash.** A new field in `model.rs` is left out of the
  canonical JSON while it is unused. The hash changes only to correct a fault in which
  recipes count as the same, and the release notes then say which recipes it changes for.
- **No Python code runs while a Python handle is locked.** `python.rs` keeps each
  handle's value in a `Guarded`, and builds errors and Python objects after it returns.
  An iterator claims its next records under the lock and copies them afterwards.

The [Snowflake customer/month example](../examples/snowflake_customer_month.py) reads synthetic transactions through a named Snowflake CLI profile and compares the local run with the existing CSV fixture. Run it with `python examples/snowflake_customer_month.py --connection PROFILE`.

## Tests

`tests/*.rs` go through the public API with real files, one file per subject.
`tests/by_column.rs` compares two ways to run a recipe, by column and one record at a time. It
makes recipes, files and limits at random with `tests/support/random_recipes.rs` and
`random_populations.rs`, and `rare_recipes.rs` adds cases that chance rarely makes. The reports,
the rows and the written files must be the same. In a build with debug assertions,
`IRESIPHI_COLUMNS=never` has every run work one record at a time, and `split` has it split even
small files over several threads.
`tests/python_*.py` and `bindings/node/test` run against the built packages.
`tests/python_reference.py` runs the examples of the [Python reference](wiki/README.md) and
compares its signatures with the package.
`tests/python_fpl.py` and `bindings/node/test/fpl.test.js` run the README and quickstart example
on the invented responses in `tests/fixtures/fpl.json`, without the network.
`tests/fixtures/*.parity.json` hold results that Rust, Python and Node must all give.
[Local checks](ci.md) says how to run them.

`scripts/bench/tools` holds the same two workloads for Iresiphi, DuckDB and dbt.
`data.py` writes the raw files, `job.py` runs one tool, `compare.py` checks that the outputs
match and times them, and `faults.py` shows what each does with a bad delivery. The results
are in [the comparison](measurements/tools.md).

## Contracts

`docs/spec` keeps the contract each feature was built to (with amendments noted where later features extended a rule). Read these before changing a rule:

| Subject | Contract |
| --- | --- |
| Populations and allocation | [slice-2](spec/slice-2.md) |
| SQLite, and filtering inside it | [slice-3](spec/slice-3.md), [slice-4](spec/slice-4.md) |
| Sending keys to a database | [slice-5](spec/slice-5.md) |
| What evidence a run records | [slice-6](spec/slice-6.md) |
| Batches, spilling, columns and memory | [slice-7](spec/slice-7.md) |
| Recipe format and hashes | [decision-08](spec/decision-08.md) |
| Errors and checks | [decision-09](spec/decision-09.md) |
| Limits, cancelling and delivery | [decision-13](spec/decision-13.md) |
