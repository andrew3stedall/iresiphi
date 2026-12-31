# `RunResult`

[Home](../README.md) · [Classes](README.md) · **`RunResult`**

A Rust-owned handle representing a finished run: its run ID, terminal status, manifest, diagnostics, and (for in-memory runs) bounded access to result tables and evidence records.

Returned by [`iresiphi.run`](../functions/README.md#run), [`ExecutionContext.run`](execution-context.md#run), [`Pipeline.collect`](pipeline.md#collect), and [`Pipeline.run`](pipeline.md#run). Also attached as `error.report` on [`IresiphiError`](../exceptions/README.md#iresiphierror), [`RunCancelled`](../exceptions/README.md#runcancelled), and [`RunInterrupted`](../exceptions/README.md#runinterrupted) when a run fails or is cancelled.

Supports Python's context manager protocol (`with iresiphi.run(...) as result:`).

---

## Exact Python Values in Rows

When [`batch()`](#batch) or [`batches()`](#batches) copies rows from Rust into Python, each field is materialized as an exact Python value (never binary `float`):

| Iresiphi Type | Python Type |
| --- | --- |
| [`string_type`](../types/README.md#string_type) | `str` |
| [`int64_type`](../types/README.md#int64_type) | `int` |
| [`decimal_type`](../types/README.md#decimal_type) | `decimal.Decimal` (preserving exact scale) |
| [`date_type`](../types/README.md#date_type) | `datetime.date` |
| [`timestamp_type`](../types/README.md#timestamp_type) | `str` (canonical UTC RFC 3339 text) |
| [`boolean_type`](../types/README.md#boolean_type) | `bool` |
| Null | `None` |

Standard line outputs also include system status columns such as `_status` (e.g., `"matched"`, `"unmatched"`, `"ambiguous"`, `"duplicate"`) and `_reason`. Grouped outputs have both columns too, with `_status` `"matched"`, `"incomplete"` or `"unresolved"`.

---

## Properties

| Property | Type | Description |
| --- | --- | --- |
| [`run_id`](#run_id) | `str` | Unique identifier assigned to this run. |
| [`status`](#status) | `str` | Terminal run status: `"succeeded"`, `"succeeded_with_unresolved"`, `"failed"`, or `"cancelled"`. |
| [`manifest`](#manifest) | `dict` | Complete run manifest (recipe hash, sources, counts, totals, reconciliation, populations, allocations, schema). |
| [`diagnostics`](#diagnostics) | `list[dict]` | List of structured diagnostic records emitted during the run (warnings and errors). |
| [`outputs`](#outputs) | `list[str]` | Names of memory result tables held by this handle (empty for bundle `destination` runs). |
| [`batch_row_limit`](#batch_row_limit) | `int` | Effective maximum rows per batch (`min(policy.limits.batch_rows, MAX_BATCH_ROWS)`). |
| [`closed`](#closed) | `bool` | `True` after [`close()`](#close) has been called; `False` while open. |

### `run_id`

```python
result.run_id -> str
```

Returns the run's unique identifier string. Raises [`HandleClosedError`](../exceptions/README.md#handleclosederror) if closed.

### `status`

```python
result.status -> str
```

Returns one of:
- `"succeeded"`: all rows resolved cleanly with no unresolved lines.
- `"succeeded_with_unresolved"`: run completed and published results, with one or more unmatched, ambiguous, or duplicate lines recorded in outputs and evidence.
- `"failed"`: run aborted with one or more error diagnostics (accessed via `error.report`).
- `"cancelled"`: run stopped via a [`CancellationToken`](cancellation-token.md) or interrupt (accessed via `error.report`).

### `manifest`

```python
result.manifest -> dict
```

Returns a copied Python dictionary containing run metadata, including:
- `run_id`, `recipe_hash`, `status`
- `resolved_rows`, `unresolved_rows`
- `sources` (fingerprints, row counts, scanned rows, shared SQLite reads)
- `counts`, `totals` (`combined` and `by_output`, with `population`, `comparable`, `unresolved`, and `excluded` broadcast columns)
- `reconciliation` (`status`, column totals)
- `schema` (typed column schemas and ownership metadata)
- `populations` and `allocations` (when declared)

### `diagnostics`

```python
result.diagnostics -> list[dict]
```

Returns a list of structured diagnostic record dicts (same schema as [`IresiphiError.record`](../exceptions/README.md#iresiphierror)). Empty list `[]` when no warnings or errors occurred.

### `outputs`

```python
result.outputs -> list[str]
```

Returns the names of in-memory result tables available to [`batch()`](#batch) and [`batches()`](#batches). For a `destination` bundle run, rows were streamed to disk so `outputs` is empty; read them via [`iresiphi.read_bundle`](../functions/README.md#read_bundle).

### `batch_row_limit`

```python
result.batch_row_limit -> int
```

Returns the effective per-batch row cap for this run (`policy.limits.batch_rows` clamped to `1..=8192`). Safe to read even after close.

### `closed`

```python
result.closed -> bool
```

Returns `True` if [`close()`](#close) has been called, else `False`. Safe to read after close.

---

## Methods

| Method | Signature | Description |
| --- | --- | --- |
| [`schema`](#schema) | `result.schema(table)` | Return the typed column schema of an in-memory result table. |
| [`row_count`](#row_count) | `result.row_count(table)` | Return the total number of rows in an in-memory result table. |
| [`batch`](#batch) | `result.batch(table, offset=0, rows=None)` | Copy one bounded batch of rows from `table`. |
| [`rows`](#rows) | `result.rows(table)` | Return a [`RowIterator`](row-iterator.md) over every row of `table`. |
| [`batches`](#batches) | `result.batches(table, rows=None)` | Return a [`BatchIterator`](batch-iterator.md) over all rows of `table`. |
| [`evidence_count`](#evidence_count) | `result.evidence_count(kind="primary")` | Return the number of recorded evidence entries of `kind`. |
| [`evidence`](#evidence) | `result.evidence(kind="primary", offset=0, rows=None)` | Copy one bounded batch of evidence records of `kind`. |
| [`evidence_batches`](#evidence_batches) | `result.evidence_batches(kind="primary", rows=None)` | Return a [`BatchIterator`](batch-iterator.md) over evidence records of `kind`. |
| [`close`](#close) | `result.close()` | Release Rust-retained tables, evidence, and report data. |

---

### `schema`

Return the typed column schema list for an in-memory output table.

#### Syntax

```python
result.schema(table: str) -> list[dict]
```

#### Arguments

- **`table`** *(required)*: Name of an output table in [`result.outputs`](#outputs).

#### Returns

A list of column descriptor dicts, each containing `"name"`, `"type"` (`{"kind": ...}`), and `"ownership"` (e.g., `"owned"`, `"broadcast"` for a looked-up value, `"repeated"` for one from an outer JSON level).

#### Usage Notes

- Raises [`IresiphiError`](../exceptions/README.md#iresiphierror) (`UNKNOWN_OUTPUT`) if the run has no output `table`, or (`OUTPUT_WRITTEN`) if it wrote its rows to a `destination`.

#### Example

```python
for col in result.schema("totals"):
    print(col["name"], col["type"]["kind"], col["ownership"])
```

---

### `row_count`

Return the total number of rows in an in-memory output table.

#### Syntax

```python
result.row_count(table: str) -> int
```

#### Arguments

- **`table`** *(required)*: Name of an output table in [`result.outputs`](#outputs).

#### Returns

Row count as `int`. Raises [`IresiphiError`](../exceptions/README.md#iresiphierror) (`UNKNOWN_OUTPUT`) if the run has no output `table`, or (`OUTPUT_WRITTEN`) if it wrote its rows to a `destination`.

#### Example

```python
print("total rows:", result.row_count("totals"))
```

---

### `batch`

Copy a single bounded slice of rows from an in-memory output table into Python dicts.

#### Syntax

```python
result.batch(
    table: str,
    offset: int = 0,
    rows: int | None = None,
) -> list[dict]
```

#### Arguments

- **`table`** *(required)*: Name of an output table in [`result.outputs`](#outputs).
- **`offset`** *(optional, default `0`)*: Zero-based starting row index. If `offset >= row_count(table)`, returns `[]`.
- **`rows`** *(optional, default `None`)*: Maximum rows to copy. Defaults to [`result.batch_row_limit`](#batch_row_limit). Must be between `1` and `batch_row_limit`.

#### Returns

`list[dict]` mapping column names (in declared schema order) to exact Python values.

#### Usage Notes

- Requesting `rows == 0` raises [`IresiphiError`](../exceptions/README.md#iresiphierror) (`INVALID_ARGUMENT`).
- Requesting `rows > result.batch_row_limit` raises [`IresiphiError`](../exceptions/README.md#iresiphierror) (`RESOURCE_LIMIT`).
- Also enforces `policy.limits.batch_bytes`: a batch stops before exceeding the decoded byte budget (returning fewer than `rows`), and if a single row alone exceeds `batch_bytes`, raises `RESOURCE_LIMIT` rather than truncating.
- To read an entire table, use [`rows()`](#rows), or [`batches()`](#batches) for lists of rows.

#### Example

```python
first_ten = result.batch("totals", offset=0, rows=10)
next_ten = result.batch("totals", offset=10, rows=10)
```

---

### `rows`

Return a lazy [`RowIterator`](row-iterator.md) over every row of `table`, in order.

#### Syntax

```python
result.rows(table: str) -> RowIterator
```

#### Arguments

- **`table`** *(required)*: Name of an output table in [`result.outputs`](#outputs).

#### Returns

A [`RowIterator`](row-iterator.md) yielding one `dict` per row with exact Python values.

#### Usage Notes

- Copies one row at a time from Rust into Python. The run itself has already finished and holds every row until [`close()`](#close); write to a `destination` when the results are too large for that.
- Advancing the iterator after [`result.close()`](#close) raises [`HandleClosedError`](../exceptions/handle-closed-error.md).

#### Example

```python
for row in result.rows("totals"):
    print(row["customer"], row["total"])
```

---

### `batches`

Create a lazy [`BatchIterator`](batch-iterator.md) that yields copied batches of rows from `table` until exhausted.

#### Syntax

```python
result.batches(
    table: str,
    rows: int | None = None,
) -> BatchIterator
```

#### Arguments

- **`table`** *(required)*: Name of an output table in [`result.outputs`](#outputs).
- **`rows`** *(optional, default `None`)*: Maximum rows per yielded batch (`1..=result.batch_row_limit`).

#### Returns

A [`BatchIterator`](batch-iterator.md) yielding `list[dict]` per iteration step.

#### Usage Notes

- Validates `table` and `rows` eagerly when `batches()` is called.
- Each `next()` call copies one bounded batch while respecting both `rows` and `policy.limits.batch_bytes`.
- Advancing a [`BatchIterator`](batch-iterator.md) after [`result.close()`](#close) raises [`HandleClosedError`](../exceptions/README.md#handleclosederror).

#### Example

```python
total = 0
for batch in result.batches("totals", rows=100):
    total += len(batch)
print("total rows:", total)
```

---

### `evidence_count`

Return the number of evidence records of the specified kind that this run made.

#### Syntax

```python
result.evidence_count(kind: str = "primary") -> int
```

#### Arguments

- **`kind`** *(optional, default `"primary"`)*: Evidence stream to inspect:
  - `"primary"`: per-line primary resolution and status evidence.
  - `"candidate"`: lookup candidate records (ambiguities, duplicate agreeing candidates).
  - `"detail"`: one-to-many detail linkage evidence.
  - `"allocation"`: per-partition and per-recipient allocation conservation evidence.
  - `"duplicate"`: one record per group of records that clash on a `unique` key, with every record of the group. A primary record's `duplicates` entries name it by `group`.

#### Returns

Record count as `int`.

#### Usage Notes

- Passing an unknown `kind` raises [`IresiphiError`](../exceptions/README.md#iresiphierror) (`INVALID_ARGUMENT`).
- After a run with a `destination` it counts the records in that directory, which [`evidence`](#evidence) cannot read.
- By default (`policy.evidence == "problems"`), `"primary"`, `"candidate"`, and `"detail"` evidence records only unresolved lines (plus resolved lines matched through agreeing duplicate candidates). Pass `evidence="full"` (full candidate snapshots) or `evidence="full_compact"` (candidate references) to [`build.policy`](../builders/runtime-bindings-policy.md#policy) to record evidence for every selected line.

#### Example

```python
print("primary:", result.evidence_count("primary"))
print("candidates:", result.evidence_count("candidate"))
```

---

### `evidence`

Copy one bounded batch of evidence records as plain JSON-shaped Python dicts.

#### Syntax

```python
result.evidence(
    kind: str = "primary",
    offset: int = 0,
    rows: int | None = None,
) -> list[dict]
```

#### Arguments

- **`kind`** *(optional, default `"primary"`)*: `"primary"`, `"candidate"`, `"detail"`, `"allocation"`, or `"duplicate"`.
- **`offset`** *(optional, default `0`)*: Zero-based starting record index.
- **`rows`** *(optional, default `None`)*: Maximum records to copy (`1..=result.batch_row_limit`).

#### Returns

`list[dict]` of evidence records.

#### Usage Notes

- A record that comes from a [PDF](../builders/runtime-bindings-policy.md#pdf) has `field_locations`, which gives for each field a list of places: `page`, `bbox` (left, top, right and bottom, as text, from the top left of the visible page, in the `units` of the binding), `origin`, and `confidence` for text that was recognized. `rsp.FieldLocations` is its type.
- Unlike table rows from [`batch()`](#batch), scalar values inside evidence records stay in exact tagged JSON form (`{"kind": ..., "value": ...}`); decode them with [`iresiphi.from_tagged`](../functions/README.md#from_tagged) if needed.
- Subject to the same `batch_rows` and `batch_bytes` limits as [`batch()`](#batch).
- Raises [`IresiphiError`](../exceptions/README.md#iresiphierror) (`OUTPUT_WRITTEN`) after a run with a `destination`, also when there are no such records. The error names the table that has them, such as `_evidence`; read it with [`iresiphi.read_bundle`](../functions/README.md#read_bundle). For a recipe that allocates nothing, `"allocation"` gives none instead, and so does `"duplicate"` for a recipe without a `unique` check.

#### Example

```python
ambiguous = [
    rec for rec in result.evidence("candidate")
    if rec.get("status") == "ambiguous"
]
print("ambiguous candidates:", len(ambiguous))
```

---

### `evidence_batches`

Create a lazy [`BatchIterator`](batch-iterator.md) over evidence records of `kind`.

#### Syntax

```python
result.evidence_batches(
    kind: str = "primary",
    rows: int | None = None,
) -> BatchIterator
```

#### Arguments

- **`kind`** *(optional, default `"primary"`)*: `"primary"`, `"candidate"`, `"detail"`, `"allocation"`, or `"duplicate"`.
- **`rows`** *(optional, default `None`)*: Maximum records per batch (`1..=result.batch_row_limit`).

#### Returns

A [`BatchIterator`](batch-iterator.md) yielding `list[dict]`.

#### Usage Notes

- Like [`evidence`](#evidence), raises [`IresiphiError`](../exceptions/README.md#iresiphierror) (`OUTPUT_WRITTEN`) after a run with a `destination`, also when there are no such records. The error names the table that has them, such as `_evidence`; read it with [`iresiphi.read_bundle`](../functions/README.md#read_bundle). For a recipe that allocates nothing, `"allocation"` gives none instead, and so does `"duplicate"` for a recipe without a `unique` check.

#### Example

```python
records = [
    rec
    for batch in result.evidence_batches("primary", rows=500)
    for rec in batch
]
print(len(records))
```

---

### `close`

Release the Rust-owned run report, memory tables, and evidence buffers.

#### Syntax

```python
result.close() -> None
```

#### Usage Notes

- Idempotent: repeated calls are harmless.
- Automatically called at the end of a `with` block.
- Any rows, manifests, schemas, diagnostics, or evidence already copied into Python remain valid after `close()`.
- `repr(result)` returns `"<iresiphi.RunResult closed>"` after closing (and `"<iresiphi.RunResult <run_id> <status>>"` while open).

#### Example

```python
with iresiphi.run(recipe, bindings, policy) as result:
    rows = result.batch("totals")
    manifest = result.manifest
assert result.closed is True
assert len(rows) >= 0  # already copied into Python
```

---

## Edge Cases & Gotchas

- **Bundle runs (`destination=...`)**: `result.outputs` is `[]`, and calling `schema()`, `row_count()`, `batch()`, `rows()`, `batches()`, `evidence()`, or `evidence_batches()` raises [`IresiphiError`](../exceptions/iresiphi-error.md) (`OUTPUT_WRITTEN`) naming the bundle table to read with [`iresiphi.read_bundle()`](../functions/README.md#read_bundle). `evidence_count()` still works and reports the count written to disk.
- **Evidence values stay tagged**: Table rows from `batch()` / `rows()` / `batches()` decode scalars to native Python types (`Decimal`, `datetime.date`, etc.), whereas records from `evidence()` / `evidence_batches()` keep tagged JSON dicts (`{"kind": ..., "value": ...}`); decode them with [`iresiphi.from_tagged()`](../functions/README.md#from_tagged).
- **Single-row byte limit**: If one row or evidence record exceeds `policy.limits.batch_bytes`, `batch()`, `batches()`, `rows()`, `evidence()`, and `evidence_batches()` raise `RESOURCE_LIMIT` rather than truncating.
- **Properties safe after close**: Only `result.closed`, `result.batch_row_limit`, `result.close()`, and `repr(result)` are safe after closing; every other property and method raises [`HandleClosedError`](../exceptions/handle-closed-error.md).
- **Date range edge case**: A date outside Python's `datetime.date` range (`1..9999`) raises `VALUE_OUT_OF_RANGE` when materialized into Python; read it from a bundle or tagged evidence text instead.

---

## See Also

- [`RowIterator`](row-iterator.md). Iterator returned by `rows()`.
- [`BatchIterator`](batch-iterator.md). Iterator returned by `batches()` and `evidence_batches()`.
- [`build.policy`](../builders/runtime-bindings-policy.md#policy). Configuring `evidence`, `batch_rows`, and `batch_bytes`.
- [`iresiphi.read_bundle`](../functions/README.md#read_bundle). Reading tables from a bundle run.
- [`iresiphi.from_tagged`](../functions/README.md#from_tagged). Decoding tagged scalar values inside evidence records.
- [`HandleClosedError`](../exceptions/handle-closed-error.md). Raised on closed handle access.
