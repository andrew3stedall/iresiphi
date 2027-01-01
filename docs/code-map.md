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
| `python/iresiphi/files.py` | Naming the file each source is read from, and the type of the places on a page that evidence gives |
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
repairs a copy, so that the rest can still be checked. `access.rs` works out which files the run may read and write. `real_path.rs`
resolves links for it and spells Windows paths the ordinary way. `available_memory.rs`
helps `model.rs` set the default run limits.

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

**3. Read the sources.** `placement.rs` decides which anchor eligibility filters
(PostgreSQL and Snowflake) and lookup key transfers (PostgreSQL) a remote database source
can apply itself (`snowflake.rs` does not yet execute planned filters at runtime).
`engine/reading.rs` calls `adapters::read_for_run` (`adapters/materialize.rs`), records
access and parse timings, and checks data types and pushed eligibility.
`adapters/materialize.rs` reads every source into columns, with the values of each field
stored one after another. The result is a `HeldRows` for each, from
`src/held.rs`. It stays in memory for the whole run, and the columns of all sources together
have to fit in `limits.retained_bytes`.

Files (local and cloud object storage) are read by `adapters/by_column.rs`, all of them on every thread of the run:

- `by_column/json.rs` with `json/`, `csv.rs` with `cells.rs`, `sheet.rs`, `arrays.rs` (Parquet and Arrow)
  and `tables.rs` (SQLite) read the formats, `scan.rs` provides byte-block scanning helpers,
  `takes.rs` says which field goes into which column, and `checks.rs` checks the identities and limits.
- `large_files.rs` shares one large file out over several threads, and `joining.rs` makes the
  table of a source from the parts that they read.
- For a workbook, `workbook.rs` asks Calamine which parts of the package count and how styles
  show numbers, `shared_texts.rs` reads the texts that cells share, and `cell_finder.rs` finds
  the cells of each row, with `xml_text.rs` for texts.
- For a database, SQLite says where a table starts and which columns it has, and `pages.rs`
  finds the records in the pages of the file.
- For PDF files, `pdf.rs` reads each file once for all sources of the run that read it, and shares
  its pages out over the threads. `pdf/document.rs` opens a file and gives the words of a page, and
  whether the page has images or invisible text. `pdf/records.rs` makes the words, lines or blocks
  that one source reads of them. For that, `pdf/containers.rs` checks a file before the library
  opens it, `pdf/effort.rs` says how much of a damaged file is read for that, and
  `pdf/contents.rs` checks that the file has all its pages. `pdf/weigh.rs` unpacks the content of a
  page and checks how much the page takes before it is drawn. `pdf/reach.rs` adds up the fonts,
  colors and functions that it can use for that, and `pdf/images.rs` what it takes to find the ends
  of the images in its content. They unpack streams with `pdf/unpacked.rs`, which has a limit.
  `pdf/frame.rs` says where a page shows its content and turns places into the edges of a record,
  `pdf/glyphs.rs` takes the glyphs that a page shows, and whether it has images or invisible text,
  `pdf/fonts.rs` says how tall the text is, and `pdf/words.rs` puts the glyphs together into words,
  lines and blocks. For tables, `pdf/rules.rs` takes the lines that a page draws, `pdf/area.rs`
  says which words and lines are in the part of a page that is read, `pdf/grid.rs` makes the cells
  between the lines, `pdf/tables.rs` gives them their text and the columns their names, and
  `pdf/table_records.rs` makes the records of one source and says which tables it reads.
  Where lines are missing, `pdf/aligned.rs` makes the cells from the texts or from places in the
  binding: `pdf/headings.rs` finds the names of the columns, `pdf/gutters.rs` the space between
  the columns, and `pdf/text_rows.rs` where the rows and the table end.
  `pdf/going_on.rs` joins the parts of a table over several pages, and `pdf/in_order.rs` hands on
  the pages in order when several threads draw them.
  For documents, `pdf/labels.rs` finds the labels and boundary landmarks on a page, `pdf/values.rs` reads what is beside,
  below or above each, between text landmarks, or in a fixed area, and `pdf/documents.rs` makes one record of the pages of a document. The rows
  of a table can have these labels too. They wait in `pdf/going_on.rs` until their document ends.
  `pdf/look.rs` goes through a file for `inspect`, in place of `pdf.rs`, and
  `pdf/look_labels.rs` through its labels, some of which it proposes. They add bounding boxes
  (including table columns and cell metadata) to `contents_pages.rs` when requested.
  `python/iresiphi/pdf_layout.py` draws those boxes in an offline HTML viewer for grouping boxes,
  building relative rules, and remapping table columns. The Rust PDF reader modules are compiled with the `pdf` feature.
- `src/fingerprints.rs` hashes a large file on a thread of its own while the run goes on with
  the records.

Each format has one reader. The pieces of a file are read at the same time and put in order, by
`pieces.rs` for CSV and PDF files and by `json.rs` for documents, so what is wrong first in the source is
reported, whichever thread was faster. `joining.rs` and
`checks.rs` say what is wrong with the table.

- `csv.rs` reads many records at once, and one at a time where some are not written right or
  have to be left out.
- `json.rs` knows most keys from its notes on the objects before (`json/notes.rs`), and
  `json/wanted.rs` says what the sources take from a document. `json/unnoted.rs` reads any
  value that the notes have no case for, and `json/scalars.rs` the ones without others inside.
- `arrays.rs` takes whole columns of a Parquet or Arrow file with nothing wrong in it, and
  `arrays/by_record.rs` reads any other from its start.
- `tables.rs` takes the records of an ordinary rowid table from the pages of the file, and
  `tables/by_record.rs` asks SQLite to query any ordinary table that has something unusual
  (generated columns, non-UTF-8 encoding, negative rowids, floats/blobs, or errors). Views,
  virtual tables, and `WITHOUT ROWID` tables are rejected.
- `sheet.rs` takes the values of a column of a sheet at a time. When it meets anything invalid or
  unusual, `sheet/by_record.rs` reads the workbook through Calamine from its start.
- `one_by_one.rs` puts the records that are read one at a time into the columns, and keeps what
  is wrong with them.
- `failed_rows.rs` keeps the records of a document whose values are wrong until the document is
  known to be valid. When it is not, `json/wrong.rs` goes through it again to say why.
- Sources with the same documents read them together. When something is wrong, each source reads
  them again by itself, because the same document can be right for another.

What comes from a database server is read by `loading.rs` after the files, one record at a time.
`column_rows.rs` puts those records into the same columns, so nothing after this step depends on
where a source came from.

`materialize.rs` then counts what each source takes of the limits that all of them share, in
the order of the recipe and file by file, although they were read at the same time.

- `adapters.rs` defines the shared `SourceRead`, `FileRead`, and `inspect` entry points.
- `loading.rs` has what reading a source gives, and reads one from a database server. `files.rs`
  opens a file or takes the bytes of a `Document` as they are, and `budgets.rs` checks the byte
  limits shared across sources.
- `xlsx.rs` names columns, takes the cells of a sheet from Calamine within the limits, and words
  its errors. `sqlite.rs` refuses a database that is being
  written, and opens one and asks it for tables, for `by_column/tables.rs` and for `inspect`. `csv.rs` takes a CSV file apart one record at a time, for
  `by_column/csv.rs` and for `inspect`, and `json.rs` has what both know of JSON documents.
  `snapshots.rs` opens each database once, and every connection shares its bytes.
  `postgres.rs` reads a live table through an authorized Unix socket or TCP connection
  and executes pushed eligibility filters and lookup key transfers.
  `columnar.rs` opens Parquet and Arrow IPC files and checks their columns, for
  `by_column/arrays.rs` and for `inspect`.
  `columnar_ipc.rs` checks IPC message sizes before the Arrow reader allocates, and
  `parquet_int96.rs` refuses old Parquet timestamps that the reader would get wrong.
  The optional `snowflake.rs` adapter reads an ordered table projection through a named connection profile (it does not currently execute pushed filters at the source).
  `ndjson.rs` turns lines into a JSON array for `inspect` and for errors, and `encodings.rs` turns the text of a
  CSV file into UTF-8.
- `xlsx_place.rs` finds the cells of a workbook that a binding names by a sheet, a named
  range or a table.
- `csv_settings.rs`, `xlsx_settings.rs` and `pdf_settings.rs` read the settings of a binding,
  `table_settings.rs` those that only tables of a PDF have, `label_settings.rs` those for labels,
  `page_area.rs` those that say what part of the pages is read, and
  `leave_out.rs` finds the rows that it says are not records.
- `values.rs` turns each field into a typed value. `formats.rs` reads a date or number
  that the binding says is written another way.
- `column_rows.rs` checks each record of a database server and adds it to the columns of its
  source.

**4. Check the data.** `adapters/identities.rs` has already refused a source in which
two records share an identity. `engine/checks.rs` checks declared unique keys and
validity dates. It numbers each group of records that share a unique key, and
`engine/outputs.rs` records the groups as evidence before the first output.

**5. Build the populations.** `engine/populations.rs` combines every recipient with
every period, which `periods.rs` takes from the records of a source.

**6. Match the records.** `engine/lookups.rs` goes through the relationships in an
order that has each one's keys ready. For each it decides whether every record found
one match, none or several.

- `column_pairs.rs` matches both sides from whole columns of keys. When both sides come in
  about the same order, each record goes on from where the one before it found its key
  (`src/columns/ordered.rs`). Otherwise `key_partitions.rs` writes the keys as numbers
  (`src/columns/packed.rs`), divides both sides by them and matches part by part.
  `key_links.rs` links the records that share a key.
- `pairs.rs` drives matching for each relationship within `limits.engine_bytes`, reusing
  the column search for range keys, timestamp validity, long histories (`temporal.rs`),
  and exact source-order errors.
- `matched.rs` holds what the lookups found, in a few bytes for each record.
- `calculated_keys.rs` calculates the keys that a recipe writes as expressions, before
  the records are compared.
- `qualify.rs` and `temporal.rs` apply dates and ranges.
- `agreement.rs` accepts several matches that agree on everything the recipe reads.

**7. Calculate and write the outputs.** `engine/outputs.rs` produces them in the order
the recipe gives. `engine/by_column/` calculates thousands of lines at a time on worker
threads, with one loop for each operation:

- `by_column/lines.rs` makes the lines of an output, for the records of a source or the
  members of a population. One pass can make them for two outputs, when a grouped output
  repeats the columns of the output before it. `chunks.rs` holds some of the lines while
  expressions read them, `reads.rs` gives the columns they read, also through lookups, and
  `details.rs` totals the detail records.
- `by_column/expressions.rs` calculates an expression for many lines, with the loops of
  `src/columns/calculate.rs`. It leaves an operation without a loop to `eval.rs`, which has
  `scalar.rs` for decimals, `text.rs` for text and `dates.rs` for dates.
- `by_column/tiers.rs` charges quantities under a looked-up schedule, and `allocations.rs`
  shares a quantity out over the members of a population. `engine/tiers.rs` and
  `src/allocation.rs` have the rules.
- `by_column/groups.rs` makes groups, `windows.rs` windows, and `rows.rs` what an output makes
  of the rows of another, which `finished.rs` keeps. `ranks.rs` and `arranged.rs` put lines in
  the order of their keys, `reductions.rs` reduces their values, and `notes.rs` holds what
  the few rows with a reason say.

One line can also be calculated by itself. That happens for a line with evidence, for one
whose lookups did not all resolve, and for the lines of a chunk in which something fails, to
find the first error and what it says. The values that are written come from the columns.

- `lines.rs` has what the lines of an output need, `line.rs` calculates one, and `records.rs`
  makes rows of the records it reads.
- `expressions.rs` prepares every expression of an output once (columns, measures,
  filters, allocation weights).
- `line_evidence.rs` records where the line's values came from.
- `groups.rs` works out one group by itself, for its error.
- `allocation_entries.rs` holds the members that an allocation shares a quantity out over.
- `finished_rows.rs` keeps the rows of an output that later outputs read, and `summaries.rs`
  groups or stacks them.
- `reasons.rs` says why a group did not resolve, and `status.rs` lists the statuses a
  row can have.
- `results.rs` passes rows on to memory or to the destination, and counts them
  against the limits.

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
| `validation/statuses.rs` | Warning about a comparison of `_status` with a word that the rows never have |
| `validation/declarations.rs`, `values.rs`, `known_names.rs` | Finding a declaration by its ID, checking one value, and suggesting a name |
| `cancel.rs` | Stopping a run when its caller asks |
| `record.rs` | How one whole record is held in memory |
| `held.rs` | The records a run holds of one source, by column |
| `columns.rs`, `columns/` | Records held by column: filling the columns, what the records count toward the limits, calculating and comparing many values at once, and writing them as CSV |
| `parallel.rs` | Worker threads: work that comes back in the order it was handed out, and a crew that shares tasks which start others |
| `digest.rs`, `fingerprints.rs` | SHA-256 of what a run reads, several files at a time, and the fingerprint of a file that is still being hashed |
| `json_string.rs`, `json_cells.rs` | Escaping text in JSON, and writing the JSON of an evidence record into a cell of its CSV file |
| `names.rs` | `names!`, which declares an enum with the word each value is written as |
| `pipeline.rs` | A run that is prepared now and started later |
| `adapters/bindings.rs`, `schemas.rs` | What a binding says, and comparing a file's columns with the recipe |
| `adapters/contents.rs`, `contents_table.rs`, `contents_pages.rs`, `readings.rs` | `inspect`: what a file holds when there is no recipe. Going through its tables, collecting each table, collecting what the pages of a PDF are and which labels they can have, and trying every type and format on a column |
| `adapters/cloud_auth.rs`, `cloud_store.rs` | Remote allowlists, credentials, ordered prefix expansion, and bounded cloud object reads |
| `adapters/budgets.rs`, `snapshots.rs` | Limits that sources share, and files that several sources read |
| `adapters/xlsx_package.rs`, `xlsx_settings.rs`, `xlsx_place.rs`, `xlsx_values.rs` | Checking a workbook, its settings, which cells it reads, and their values |
| `engine/reading.rs` | Calling `adapters::read_for_run`, recording access and parse timings, and checking data types and pushed eligibility |
| `engine/totals.rs` | Totals of every numeric column |
| `engine/unwritten.rs` | Stopping workers once evidence is certain to exceed a limit, serialized or in memory |

## Rules that hold everywhere

- **Decimals are exact.** No value passes through a float, in any language. There are
  two exceptions. An XLSX number cell, which the workbook itself stores as a binary double,
  is read to its shortest decimal text and rounded to the scale its binding declares
  ([preview](preview.md)). The place of text on a page of a PDF is
  calculated from the drawing, and kept to a ten-thousandth of
  a point, and rounded once to what a record has ([PDF sources](pdf.md)).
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

The [Snowflake customer/month example](../examples/snowflake_customer_month.py) reads synthetic transactions through a named Snowflake CLI profile and compares the local run with the existing CSV fixture. Run it with `python examples/snowflake_customer_month.py --connection PROFILE --native-config PATH`.

## Tests

`tests/*.rs` go through the public API with real files, one file per subject.
`tests/by_column.rs` runs random recipes and compares each with a digest of what it gave
before, kept in `tests/fixtures/expected_results.txt`. It makes recipes, files and limits with
`tests/support/random_recipes.rs` and `random_populations.rs`, and `rare_recipes.rs` adds cases
that chance rarely makes. The comment at its top says how to see a difference and how to keep a
new result. In a build with debug assertions, `IRESIPHI_COLUMNS=split` splits even small files
over several threads.
`adapters/reader_cases.rs` makes random files of every format but PDF, plain, unusual and damaged, for the
tests of the readers inside the crate. It has a file for each format.
`adapters/reader_cases/expected.rs` reads them and compares each with a digest of what it gave
before, kept in `tests/fixtures/expected_reads.txt`: every record with its place, or every word of
the error, on one thread and on several, and the least that each limit allows. It keeps what
inspecting some of them finds too. The smallest file
for each error is kept in `tests/fixtures/broken_files.json`, because another version of a library
may write other bytes. The comment at its top says how to see a difference and how to keep a new
result.
`tests/pdf.rs`, `tests/pdf_files.rs`, for several files and several sources of one file,
`tests/pdf_hostile.rs`, for files that are damaged, encrypted or made to take too much,
`tests/pdf_inspect.rs`, for what `inspect` says of a file, `tests/pdf_modes.rs`, for lines and
blocks, `tests/pdf_pages.rs`, for the places on turned and cropped pages,
`tests/pdf_tables.rs`, for tables with drawn lines, `tests/pdf_text_tables.rs`, for those without,
`tests/pdf_long_tables.rs`, for those over several pages, `tests/pdf_documents.rs`, for labels, and
`tests/pdf_reconcile.rs`, for one recipe that reads CSV, JSON and a PDF with labels on its rows, need the `pdf` feature. They make their files
with `tests/support/pdf.rs`, `tests/support/pdf_tables.rs` and `tests/support/pdf_bytes.rs`, and `tests/pdf_feature.rs` checks what a build without the feature
says. `tests/pdf_parity.rs` makes `tests/fixtures/pdf_words.pdf`, `pdf_inspect.pdf`, `pdf_tables.pdf`,
`pdf_text_tables.pdf`, `pdf_long_tables.pdf` and `pdf_documents.pdf`, which
`tests/python_pdf.py` and `bindings/node/test/pdf.test.js` read too, as they do `pdf_invoices.pdf`
from `tests/pdf_reconcile.rs`.
`tests/python_*.py` and `bindings/node/test` run against the built packages.
`tests/python_reference.py` runs the examples of the [Python reference](wiki/README.md) and
compares its signatures with the package.
`tests/python_fpl.py` and `bindings/node/test/fpl.test.js` run the README and quickstart example
on the invented responses in `tests/fixtures/fpl.json`, without the network.
`tests/fixtures/*.parity.json` hold results that Rust, Python and Node must all give.
[Local checks](ci.md) says how to run them.

`scripts/bench/readers.py` compares two commits: whole workloads, and 100,000 records in each format
with its plain, rare and failing files. It fails when one got slower, takes more memory or gives
something else. `examples/workload.rs` and `examples/inspect.rs` are the programs that it times.

`scripts/bench/tools` holds the same two workloads for Iresiphi, DuckDB and dbt.
`data.py` writes the raw files, `job.py` runs one tool, `compare.py` checks that the outputs
match and times them, and `faults.py` shows what each does with a bad delivery. The results
are in [the comparison](measurements/tools.md).

## Contracts

`docs/spec` keeps the contract each feature was built to (with amendments noted where later features extended a rule). Read these before changing a rule:

| Subject | Contract |
| --- | --- |
| Populations and allocation | [slice-2](spec/slice-2.md) |
| SQLite sources (and historical SQLite placement) | [slice-3](spec/slice-3.md), [slice-4](spec/slice-4.md) |
| Sending keys to a database | [slice-5](spec/slice-5.md) |
| What evidence a run records | [slice-6](spec/slice-6.md) |
| Batches, columns and memory | [slice-7](spec/slice-7.md) |
| Recipe format and hashes | [decision-08](spec/decision-08.md) |
| Errors and checks | [decision-09](spec/decision-09.md) |
| Limits, cancelling and delivery | [decision-13](spec/decision-13.md) |

`scripts/ci/advisories.py` checks locked packages against crates.io and RustSec.
Its failure cases are in `scripts/ci/test_advisories.py`.

`scripts/third_party_notices.py` collects the texts from the release dependency
graph and the Rust toolchain. `third_party/sources.json` pins the native and
supplemental sources. Run the generator again after a dependency update.

`scripts/ci/qualify.py` checks local evidence. `scripts/release/check_index.py`
names the wheels of a release and compares files, or what an index lists, with their
recorded hashes. `scripts/ci/test_release.py` tests both.

`.github/workflows/wheels.yml` builds the wheels of every platform on request, through
`scripts/ci/linux-wheels.sh` (which `local.sh` also runs) and `scripts/ci/native-wheels.sh`.
`.github/workflows/publish.yml` uploads the files of one such run.

`scripts/release/replay.py` verifies an installed wheel against the separate
two-workflow validation folder.

`scripts/bench/node.cjs` times native result delivery and timer delays on Node.

`scripts/ci/build-addon.sh` builds the Linux release addon in the wheel image.
`scripts/ci/pack-node.py` checks its imports, stages the package and verifies the archive.

`scripts/release/node-baseline.py` captures private comparison results from
installed Python. `qualify-node.py` stages an isolated npm consumer and
`consumer.cjs` checks monthly files and both saved workflows.
`scripts/release/check-npm.cjs` verifies registry metadata and a fresh install.
