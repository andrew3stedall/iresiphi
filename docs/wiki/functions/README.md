# Top-Level Functions & Constants

[Home](../README.md) · [All Symbols (A–Z)](../all-symbols.md) · [Writing a Recipe](../writing/README.md) · [Classes](../classes/README.md) · **Functions** · [Builders](../builders/README.md) · [Expressions](../expressions/README.md) · [Types](../types/README.md) · [Exceptions](../exceptions/README.md)

Module-level entry points exported directly from `import iresiphi`.

---

## Function Summary

| Function | Signature | Purpose |
| --- | --- | --- |
| [`inspect`](#inspect) | `inspect(file, *, key=(), policy=None, layout=False)` | Say what a file holds: its tables, columns, likely types, and whether a key is unique. |
| [`plan`](#plan) | `plan(recipe, bindings, policy=None)` | Create a deferred [`Pipeline`](../classes/pipeline.md) without opening sources. |
| [`validate`](#validate) | `validate(recipe, bindings=None, policy=None, data_checks="none")` | Run static or bound validation checks on a recipe. |
| [`explain`](#explain) | `explain(recipe, bindings=None, policy=None)` | Inspect a recipe's logical plan, lineage, and bound execution plan. |
| [`run`](#run) | `run(recipe, bindings, policy=None, cancel=None, destination=None, *, bundle_format="csv")` | Execute a recipe on a fresh [`ExecutionContext`](../classes/execution-context.md). |
| [`load`](#load) | `load(path)` | Load and validate a saved `.iresiphi` file from disk. |
| [`save`](#save) | `save(recipe, path)` | Write a [`Recipe`](../classes/recipe.md) to a new `.iresiphi` file on disk. |
| [`read_bundle`](#read_bundle) | `read_bundle(path)` | Read a committed output bundle directory into exact Python rows. |
| [`cleanup_staging`](#cleanup_staging) | `cleanup_staging(directory, policy)` | Remove abandoned run-owned staging directories under an allowed output root. |
| [`from_tagged`](#from_tagged) | `from_tagged(value)` | Decode one tagged exact JSON value into its Python scalar equivalent. |

---

## Constants

| Constant | Value (`0.1.1`) | Description |
| --- | --- | --- |
| `iresiphi.__version__` | `"0.1.1"` | Installed Iresiphi package version (from Rust crate version). |
| `iresiphi.FORMAT_VERSION` | `"0.1"` | Supported `.iresiphi` recipe format version. Also exposed as [`build.FORMAT_VERSION`](../builders/README.md#format_version). |
| `iresiphi.MAX_BATCH_ROWS` | `8192` | Hard ceiling on rows copied in a single [`RunResult.batch`](../classes/run-result.md#batch) or [`BatchIterator`](../classes/batch-iterator.md) step, regardless of `policy.limits.batch_rows`. |

---

## `inspect`

Say what a file holds before there is a recipe for it. The file is read with the rules a run uses, so each reading it reports is one that a run accepts.

### Syntax

```python
iresiphi.inspect(file: dict, *, key: str | list[str] = (), policy: dict | None = None, layout: bool = False) -> dict
```

### Arguments

- **`file`** *(required)*: What [`json`, `ndjson`, `csv`, `xlsx`, `sqlite`](../builders/runtime-bindings-policy.md#json-ndjson-csv-xlsx-and-sqlite), an experimental helper (`pdf`, `parquet`, `arrow`, `arrow_table`, `postgres`, `snowflake`), or [`build.binding`](../builders/runtime-bindings-policy.md#binding) returns (`json` also accepts bytes or parsed values held in memory). Its options apply, such as `header_row` and `leave_out`. Without a `sheet`/`range` or `table`, every sheet or table is read. A list of files is reported as one source.
- **`key`** *(optional)*: A column, or a list of them, to check for telling the rows apart.
- **`policy`** *(optional)*: From [`policy`](../builders/runtime-bindings-policy.md#policy). Without roots, only `file` may be read. `diagnostic_values=True` adds `samples` to each column.

### Returns

A `dict` with `adapter`, the number of `files`, and `tables`. For PDF files it also has `pages`, which says [what the pages are](../../pdf.md#see-what-a-file-has): how large, and whether each has text or only images. For PDF files that are read as documents, `labels` has the texts that can be labels. Each table is something a source can be read from:

| Key | Meaning |
| --- | --- |
| `sheet`, `table`, `arrays` | Which sheet, database table or JSON level it is. `arrays` is the path to the records, as `array` and `nested` of [`source`](../writing/records-and-sources.md) take it: `["/lines"]` is `array="/lines"`, `["/invoices", "/lines"]` is a `nested` source, and `[]` is the document itself. |
| `ranges` | The named ranges and Excel tables on a sheet, each of which `xlsx` takes as its `range`. Not given for a sheet without any. |
| `drawn` | Where the tables of PDF files are that have these columns: the `file`, `page` and `table`, how many `rows` and `columns` each has, and its `bbox`. At most the first 1,000. |
| `rows`, `left_out` | How many records there are, and how many rows `leave_out` removed. |
| `columns` | See below. |
| `key` | Whether the `key` is `unique`, how many rows are `repeated` or have a `blank` part, and the `places` of the first repeated ones. Only on a table that has every column of the key. |
| `notes` | What a run would refuse or might misread, each with a `code`, a `message`, a `remediation` and `places`. |

Each column has:

| Key | Meaning |
| --- | --- |
| `name` | The column's name, or its JSON pointer from the record. |
| `reads_as` | Every type that reads all values, the likeliest first. Beside `type` are the options the file then needs: `date_format`, `number_format`, `excel_dates` or `decimal_quantization`. Types are named as in a recipe document: `string` is [`text`](../writing/records-and-sources.md) and `int64` is `integer`. |
| `nearly` | A type that reads at least four in five values, when only text reads all: how many `others` there are, and their first `places`. |
| `stored` | How many values the file stores as text, numbers, dates and so on. Not given for CSV and PDF. |
| `blank`, `distinct` | Rows with nothing in the column, and how many different values it has. |
| `samples` | The first three different values, where the policy allows them. |

For a PDF, `layout=True` includes the detected bounding boxes (including table columns and cells)
on each selected page. Use the [layout viewer](../../pdf.md#view-bounding-boxes) to group boxes,
build relative rules against surrounding text landmarks, or remap and join table columns.

The codes in `notes` are `POSSIBLE_TOTAL`, `HEADER_ROW`, `DUPLICATE_HEADER`, `ONE_COLUMN`, `BLANK_LINE`, `UNEVEN_ROW`, `AMBIGUOUS_NUMBER`, `COLUMN_NOT_IN_EVERY_FILE`, `MISSING_ARRAY`, `FORMULA_CACHE_UNCERTAIN`, `MERGED_CELLS`, `PAGES_NOT_READ`, `PAGES_NOT_LISTED`, `NO_TABLE`, `TABLES_NOT_LISTED`, `HEADER_ROWS`, `ROW_ACROSS_TABLE`, `WORDS_NOT_IN_CELLS`, `TEXT_ACROSS_LINE`, `TEXTS_TOUCH`, `TEXT_BESIDE_TABLE`, `ONE_TEXT_IN_ROW`, `HEADINGS_PROPOSED`, `TEXT_BELOW_TABLE`, `LABELS_PROPOSED`, `ONLY_LABELS_WITH_COLON`, `LABELS_NOT_LISTED` and `DOCUMENT_REFUSED` (for PDF files), and `SCHEMA_ONLY` (emitted for Snowflake tables, where inspection reports schema without scanning rows).

### Usage Notes

- Nothing is chosen for you. Dates such as `01/02/2026` fit two formats, and `1,234` is one thousand or one and a bit. Both readings are listed. When every value with a comma can be read both ways and none has another separator, the thousands reading comes first and an `AMBIGUOUS_NUMBER` note says that the two differ by a factor of 1000. Ask whoever sent the file which is right. A `number_format` in the binding settles it when it reads the values and is for the whole file or for a field with the name of the column.
- A code such as `007` is only read as text, because a number would lose its zeros.
- `unique` is true of this file. It does not say that the next file will have no repeats.
- In nested JSON, name a key column of a surrounding record from the top of the document, with `*` for each element: `key=["/invoices/*/id", "/invoices/*/lines/*/id"]`.
- Column, sheet and table names are reported whatever the policy says.
- The whole file is read, under `file_bytes` and the other limits of the policy. A file that cannot be decoded raises the error that a run would.

### Example

```python
import iresiphi as rsp

book = rsp.inspect(rsp.xlsx("enrichment.xlsx"))
for table in book["tables"]:
    print(table["sheet"], table["rows"], [column["name"] for column in table["columns"]])
```

### See Also

- [Dates and numbers](../builders/runtime-bindings-policy.md#dates-and-numbers) · [Rows that are not records](../builders/runtime-bindings-policy.md#rows-that-are-not-records) · [`validate`](#validate)

---

## `plan`

Bind a [`Recipe`](../classes/recipe.md), source bindings, and runtime policy into a deferred [`Pipeline`](../classes/pipeline.md) without opening files or executing work.

### Syntax

```python
iresiphi.plan(recipe: Recipe, bindings: dict, policy: dict | None = None) -> Pipeline
```

### Arguments

- **`recipe`** *(required)*: An open [`Recipe`](../classes/recipe.md).
- **`bindings`** *(required)*: The file or source binding for each source, by source ID: what [`json`, `ndjson`, `csv`, `xlsx`, `sqlite`](../builders/runtime-bindings-policy.md#json-ndjson-csv-xlsx-and-sqlite), an experimental helper (`pdf`, `parquet`, `arrow`, `arrow_table`, `postgres`, `snowflake`), or [`build.binding`](../builders/runtime-bindings-policy.md#binding) returns (`json` also accepts bytes or parsed values held in memory).
- **`policy`** *(optional)*: What the run may read and write, and its limits, from [`policy`](../builders/runtime-bindings-policy.md#policy). Omit it, or give one without roots, to allow the files in `bindings` and the `destination` and nothing else.

### Returns

A [`Pipeline`](../classes/pipeline.md) instance.

### Usage Notes

- Snapshots `recipe` and deep-copies `bindings` and `policy` immediately.
- Equivalent to `iresiphi.Pipeline(recipe, bindings, policy)`.

### Example

```python
import iresiphi

pipeline = iresiphi.plan(recipe, bindings, policy)
print("feasible:", pipeline.explain()["bound"]["feasible"])
with pipeline.collect() as result:
    print(result.status, result.outputs)
```

### See Also

- [`Pipeline`](../classes/pipeline.md) · [`run`](#run) · [`explain`](#explain)

---

## `validate`

Run static validation on a [`Recipe`](../classes/recipe.md), or bound validation (access, schemas, and optionally full data checks) when `bindings` is supplied.

### Syntax

```python
iresiphi.validate(
    recipe: Recipe,
    bindings: dict | None = None,
    policy: dict | None = None,
    data_checks: str = "none",
) -> dict
```

### Arguments

- **`recipe`** *(required)*: An open [`Recipe`](../classes/recipe.md).
- **`bindings`** *(optional)*: Source bindings dict (from `csv`, `json`, etc., or `build.binding`).
- **`policy`** *(optional)*: Runtime policy dict. Omit it (or pass one without roots) to allow the files named in `bindings` and nothing else. Cannot be passed without `bindings`.
- **`data_checks`** *(optional, default `"none"`)*: `"none"` (access and schema checks only) or `"full"` (also reads and checks source data; interruptible via Ctrl-C). Any other word raises [`IresiphiError`](../exceptions/iresiphi-error.md) (`UNSUPPORTED_OPERATION`).

### Returns

A validation report `dict` containing `valid` (`bool`) and `checks` (`list[dict]`).

### Usage Notes

- Thin wrapper around [`Recipe.validate`](../classes/recipe.md#validate).
- Supplying `policy` without `bindings` raises [`IresiphiError`](../exceptions/iresiphi-error.md) (`INVALID_ARGUMENT`).
- Supplying `data_checks="full"` without `bindings` raises [`IresiphiError`](../exceptions/iresiphi-error.md) (`MISSING_BINDING`).

### Example

```python
import iresiphi

report = iresiphi.validate(recipe, bindings, policy, data_checks="full")
assert report["valid"] is True
```

### See Also

- [`Recipe.validate`](../classes/recipe.md#validate) · [`explain`](#explain)

---

## `explain`

Inspect a recipe's logical plan, column lineage, and (when bound) execution placement, key transfers, and feasibility.

### Syntax

```python
iresiphi.explain(
    recipe: Recipe,
    bindings: dict | None = None,
    policy: dict | None = None,
) -> dict
```

### Arguments

- **`recipe`** *(required)*: An open [`Recipe`](../classes/recipe.md).
- **`bindings`** *(optional)*: Source bindings dict.
- **`policy`** *(optional)*: Runtime policy dict. Optional when `bindings` is given; passing `policy` without `bindings` raises [`IresiphiError`](../exceptions/iresiphi-error.md) (`INVALID_ARGUMENT`).

### Returns

An explanation `dict` with `nodes` and (when bound) `bound` (`feasible`, `placement`, `transfers`, source capabilities).

### Usage Notes

- Thin wrapper around [`Recipe.explain`](../classes/recipe.md#explain).
- Never reads source data rows.

### Example

```python
import iresiphi

info = iresiphi.explain(recipe, bindings, policy)
print("nodes:", len(info["nodes"]), "feasible:", info["bound"]["feasible"])
```

### See Also

- [`Recipe.explain`](../classes/recipe.md#explain) · [`Pipeline.explain`](../classes/pipeline.md#explain)

---

## `run`

Execute a [`Recipe`](../classes/recipe.md) on a fresh [`ExecutionContext`](../classes/execution-context.md) and return a [`RunResult`](../classes/run-result.md).

### Syntax

```python
iresiphi.run(
    recipe: Recipe,
    bindings: dict,
    policy: dict | None = None,
    cancel: CancellationToken | None = None,
    destination: str | os.PathLike | None = None,
    *,
    bundle_format: str = "csv",
) -> RunResult
```

### Arguments

- **`recipe`** *(required)*: An open [`Recipe`](../classes/recipe.md).
- **`bindings`** *(required)*: The file or source binding for each source, by source ID: what [`json`, `ndjson`, `csv`, `xlsx`, `sqlite`](../builders/runtime-bindings-policy.md#json-ndjson-csv-xlsx-and-sqlite), an experimental helper (`pdf`, `parquet`, `arrow`, `arrow_table`, `postgres`, `snowflake`), or [`build.binding`](../builders/runtime-bindings-policy.md#binding) returns (`json` also accepts bytes or parsed values held in memory).
- **`policy`** *(optional)*: What the run may read and write, and its limits, from [`policy`](../builders/runtime-bindings-policy.md#policy). Omit it, or give one without roots, to allow the files in `bindings` and the `destination` and nothing else.
- **`cancel`** *(optional)*: [`CancellationToken`](../classes/cancellation-token.md) for cooperative cancellation.
- **`destination`** *(optional)*: New directory path for writing a committed bundle. Omit (`None`) to collect results in memory.
- **`bundle_format`** *(keyword-only, optional, default `"csv"`)*: Table format when `destination` is given: `"csv"`, `"parquet"`, or `"arrow"`. Any other value, or a non-`"csv"` format without `destination`, raises [`IresiphiError`](../exceptions/iresiphi-error.md) (`INVALID_BUNDLE_FORMAT`).

### Returns

A [`RunResult`](../classes/run-result.md) handle (for status `"succeeded"` or `"succeeded_with_unresolved"`).

### Usage Notes

- Equivalent to `ExecutionContext().run(recipe, bindings, policy, cancel=cancel, destination=destination, bundle_format=bundle_format)`.
- Raises [`IresiphiError`](../exceptions/README.md#iresiphierror), [`RunCancelled`](../exceptions/README.md#runcancelled), or [`RunInterrupted`](../exceptions/README.md#runinterrupted) on failure, cancellation, or Ctrl-C, with `error.report` holding the run report.
- Always close the returned [`RunResult`](../classes/run-result.md) (use a `with` block).

### Example

```python
import iresiphi

with iresiphi.run(recipe, {"orders": iresiphi.csv("orders.csv")}) as result:
    print(result.run_id, result.status)
    for row in result.rows("totals"):
        print(row)
```

### See Also

- [`ExecutionContext.run`](../classes/execution-context.md#run) · [`RunResult`](../classes/run-result.md) · [`CancellationToken`](../classes/cancellation-token.md)

---

## `load`

Open a saved `.iresiphi` UTF-8 JSON file from disk and validate it fully in Rust.

### Syntax

```python
iresiphi.load(path: str | os.PathLike) -> Recipe
```

### Arguments

- **`path`** *(required)*: Path to an existing `.iresiphi` file.

### Returns

A validated [`Recipe`](../classes/recipe.md) handle.

### Usage Notes

- Reads the file as UTF-8 and delegates to [`Recipe.from_json`](../classes/recipe.md#from_json).
- Raises `OSError` / `FileNotFoundError` for filesystem errors, or [`IresiphiError`](../exceptions/README.md#iresiphierror) if the recipe JSON is invalid.

### Example

```python
import iresiphi

with iresiphi.load("examples/customer_month.iresiphi") as recipe:
    print(recipe.name, recipe.hash)
```

### See Also

- [`save`](#save) · [`Recipe.from_json`](../classes/recipe.md#from_json)

---

## `save`

Write a [`Recipe`](../classes/recipe.md) to a **new** `.iresiphi` file, indented one field or item to a line so that Git shows a rule edit on its own lines. `recipe.save(path)` does the same.

### Syntax

```python
iresiphi.save(recipe: Recipe, path: str | os.PathLike) -> None
```

### Arguments

- **`recipe`** *(required)*: An open [`Recipe`](../classes/recipe.md) handle.
- **`path`** *(required)*: Destination file path. **Must not already exist.**

### Returns

`None`.

### Usage Notes

- Creates `path` exclusively (delegating to `recipe.save(path)`), so existing files are never silently overwritten (`FileExistsError` is raised if `path` exists).
- Reopening the saved file with [`load`](#load) produces the exact same [`Recipe.hash`](../classes/recipe.md#hash).

### Example

```python
from pathlib import Path
import iresiphi

out_file = Path(work_dir) / "order_totals.iresiphi"
iresiphi.save(recipe, out_file)

with iresiphi.load(out_file) as reopened:
    assert reopened.hash == recipe.hash
```

### See Also

- [`load`](#load) · [`Recipe.to_json`](../classes/recipe.md#to_json)

---

## `read_bundle`

Read a committed output directory bundle (created by `run(..., destination=...)` or `Pipeline.run(...)`) back into exact Python row dictionaries.

### Syntax

```python
iresiphi.read_bundle(path: str | os.PathLike) -> dict[str, list[dict]]
```

### Arguments

- **`path`** *(required)*: Path to a committed Iresiphi output bundle directory.

### Returns

A `dict` mapping each table name (including system tables prefixed with `_`, such as `_reconciliation`) to a `list[dict]` of rows containing exact Python values (`str`, `int`, `Decimal`, `datetime.date`, `bool`, `None`).

### Usage Notes

- Runs with the Python GIL released during Rust bundle decoding.
- Raises [`IresiphiError`](../exceptions/README.md#iresiphierror) if the bundle is missing, corrupt, or uncommitted.

### Example

```python
import iresiphi

tables = iresiphi.read_bundle(bundle_dir)
for name, rows in tables.items():
    if not name.startswith("_"):
        print(name, len(rows), rows[:1])
```

### See Also

- [`Pipeline.run`](../classes/pipeline.md#run) · [`ExecutionContext.run`](../classes/execution-context.md#run) · [`cleanup_staging`](#cleanup_staging)

---

## `cleanup_staging`

Explicitly remove abandoned run-owned staging directories (left behind, for example, after an abrupt process crash) inside an approved output root.

### Syntax

```python
iresiphi.cleanup_staging(
    directory: str | os.PathLike,
    policy: dict,
) -> dict
```

### Arguments

- **`directory`** *(required)*: Directory to scan (non-recursively) for abandoned staging entries. Must lie inside `policy["allowed_output_roots"]`.
- **`policy`** *(required)*: Runtime [`build.policy`](../builders/runtime-bindings-policy.md#policy) dict authorizing `directory` as an output root.

### Returns

A cleanup report `dict` with keys:
- `removed` (`list[str]`): Paths of abandoned staging directories removed.
- `skipped` (`list[dict]`): Entries matching `.iresiphi-<32 hex>` that were left alone, each with `{"path": ..., "reason": ...}` (e.g., locked by an active run, unexpected user files, wrong permissions).
- `leftovers` (`list[dict]`): Any remaining entries that could not be removed.

### Usage Notes

- Only removes real directories named `.iresiphi-<32 hex chars>` that are owned by the current OS user with `0700` permissions, not locked by a live run, and containing only staging files.
- Never follows symlinks or deletes caller-created files.
- Calling `cleanup_staging` on a path outside `policy["allowed_output_roots"]` raises [`IresiphiError`](../exceptions/README.md#iresiphierror) (`POLICY_DENIED`).

### Example

```python
import iresiphi
from iresiphi import build as b

policy = b.policy(read_roots=[output_dir], output_roots=[output_dir])
report = iresiphi.cleanup_staging(output_dir, policy)
print("removed:", report["removed"])
print("skipped:", report["skipped"])
```

### See Also

- [`build.policy`](../builders/runtime-bindings-policy.md#policy) · [`ExecutionContext.run`](../classes/execution-context.md#run)

---

## `from_tagged`

Convert a single tagged exact JSON value (`{"kind": ..., "value": ...}` or `{"kind": "null"}`) into its exact Python scalar equivalent.

### Syntax

```python
iresiphi.from_tagged(value: dict) -> str | int | Decimal | datetime.date | bool | None
```

### Arguments

- **`value`** *(required)*: A tagged scalar dictionary produced by [`build.tagged`](../types/README.md#tagged), [`Recipe.to_dict`](../classes/recipe.md#to_dict), or [`RunResult.evidence`](../classes/run-result.md#evidence).

### Returns

The exact Python scalar (`str`, `int`, `decimal.Decimal`, `datetime.date`, `bool`, or `None`). Tagged `"timestamp"` values (`{"kind": "timestamp", "value": "..."}`) decode to canonical UTC RFC 3339 `str`.

### Usage Notes

- Validates and canonicalizes the value through Rust before conversion.
- Invalid tags or malformed decimals/dates raise [`IresiphiError`](../exceptions/iresiphi-error.md) (`INVALID_VALUE` or `INVALID_DATE`); a valid calendar date whose year is outside Python's `datetime.date` range (`1..9999`) raises `VALUE_OUT_OF_RANGE`.
- Inverse of [`build.tagged`](../types/README.md#tagged).

### Example

```python
import datetime
from decimal import Decimal
import iresiphi

assert iresiphi.from_tagged({"kind": "int64", "value": "-9223372036854775808"}) == -(2**63)
assert iresiphi.from_tagged({"kind": "decimal", "value": "+007.50"}) == Decimal("7.50")
assert iresiphi.from_tagged({"kind": "date", "value": "2026-11-12"}) == datetime.date(2026, 11, 12)
assert iresiphi.from_tagged({"kind": "null"}) is None
```

### See Also

- [`build.tagged`](../types/README.md#tagged) · [Data Types & Exact Values](../types/README.md) · [`RunResult.evidence`](../classes/run-result.md#evidence)
