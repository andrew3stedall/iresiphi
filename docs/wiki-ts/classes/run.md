# `Run`

[Home](../README.md) · [Classes](README.md) · **`Run`**

Handle representing a finished recipe run: its run ID, terminal status, manifest, diagnostics, output table rows (for in-memory runs), and audit evidence.

Returned by [`await rsp.run()`](../functions/README.md#run), [`await pipeline.collect()`](pipeline.md#collect), and [`await pipeline.run()`](pipeline.md#run). Also attached as `error.report` on [`IresiphiError`](iresiphi-error.md) when a run fails or is cancelled.

`Run` has a private constructor and cannot be instantiated directly. Always call `result.close()` in a `finally` block when done.

---

## Exact JavaScript Value Mapping

Rows returned by [`rows()`](#rows), [`batch()`](#batch), and [`batches()`](#batches) materialize every column as an exact [`Scalar`](../types/README.md#scalar) (never binary `number` floats):

| Iresiphi Field Type | JavaScript Type | Notes |
| --- | --- | --- |
| `rsp.text()` | `string` | UTF-8 string |
| `rsp.decimal()` | `string` | Exact decimal text preserving scale and trailing zeros (e.g. `'21.00'`) |
| `rsp.integer()` | `bigint` | Exact signed 64-bit integer |
| `rsp.date()` | `string` | ISO calendar date (`'YYYY-MM-DD'`) |
| `rsp.timestamp()` | `string` | Canonical UTC RFC 3339 timestamp |
| `rsp.boolean()` | `boolean` | `true` or `false` |
| Missing | `null` | SQL/data null |

Every output table also includes system columns `_status` (`'matched'`, `'unmatched'`, `'ambiguous'`, `'duplicate'`, `'incomplete'` for window or summary rows, or `'unresolved'` for grouped outputs) and `_reason` (and `_parent` on detail outputs).

---

## Properties

| Property | Type | Description |
| --- | --- | --- |
| [`runId`](#runid) | `readonly string` | Unique identifier assigned to this run. |
| [`status`](#status) | `readonly string` | Terminal status: `'succeeded'`, `'succeeded_with_unresolved'`, `'failed'`, or `'cancelled'`. |
| [`manifest`](#manifest) | `readonly RecordData` | Deep copy of the run manifest (recipe hash, sources, counts, totals, reconciliation, populations, allocations, schema). Integer values are `bigint`. |
| [`diagnostics`](#diagnostics) | `readonly Diagnostic[]` | Deep copy of structured diagnostic records emitted during the run (warnings and errors). |
| [`outputs`](#outputs) | `readonly string[]` | Names of in-memory output tables (empty `[]` for `destination` bundle runs). |

### `runId`

```ts
result.runId: string
```

### `status`

```ts
result.status: string
```

- `'succeeded'`: all rows resolved cleanly.
- `'succeeded_with_unresolved'`: run completed with one or more unmatched, ambiguous, or duplicate rows recorded in outputs and evidence.
- `'failed'`: run aborted with error diagnostics (accessed via `error.report`).
- `'cancelled'`: run stopped via `AbortSignal` (accessed via `error.report`).

### `manifest`

```ts
result.manifest: RecordData
```

Returns an independent copy of the run manifest. Integer fields in the manifest are `bigint`.

### `diagnostics`

```ts
result.diagnostics: Diagnostic[]
```

Returns an independent copy of all diagnostics emitted during the run (`[]` when none).

### `outputs`

```ts
result.outputs: string[]
```

Returns the names of in-memory result tables. Empty (`[]`) when the run wrote to a `destination` bundle directory.

---

## Methods

| Method | Signature | Description |
| --- | --- | --- |
| [`schema`](#schema) | `result.schema(table)` | Return column schema descriptors for an in-memory output table. |
| [`rowCount`](#rowcount) | `result.rowCount(table)` | Return the exact row count of an in-memory output table as `bigint`. |
| [`rows`](#rows) | `result.rows(table)` | Generator yielding every row `{[column: string]: Scalar}` of `table` in order. |
| [`batch`](#batch) | `result.batch(table, offset = 0, rows = 8192)` | Return one bounded slice of rows from `table`. |
| [`batches`](#batches) | `result.batches(table, rows = 8192)` | Generator yielding bounded row arrays (`rows` per step, max `8192`). |
| [`evidence`](#evidence) | `result.evidence(kind = 'primary')` | Return copied evidence records of `kind` (`'primary'`, `'candidate'`, `'detail'`, `'allocation'`, or `'duplicate'`). |
| [`close`](#close) | `result.close()` | Release the retained report, tables, and evidence (idempotent). |

---

### `schema`

```ts
result.schema(table: string): RecordData[]
```

Returns a copied array of column descriptors (`name`, `type: {kind}`, `role`, `ownership`, `grain`, `origins`, and `additive` on population outputs). Throws [`IresiphiError`](iresiphi-error.md) (`UNKNOWN_OUTPUT` or `OUTPUT_WRITTEN`).

```ts
for (const col of result.schema('totals')) {
  console.log(col.name, col.type, col.ownership);
}
```

---

### `rowCount`

```ts
result.rowCount(table: string): bigint
```

Returns the total number of rows in `table` as a `bigint`. Throws `UNKNOWN_OUTPUT` or `OUTPUT_WRITTEN`.

```ts
const n: bigint = result.rowCount('totals');
console.log('rows:', n);
```

---

### `rows`

```ts
result.rows(table: string): Generator<{[column: string]: Scalar}>
```

Generator yielding one row object at a time (internally iterating [`batches(table)`](#batches)).

```ts
for (const row of result.rows('totals')) {
  console.log(row.order_id, row.total, row._status);
}
```

---

### `batch`

```ts
result.batch(
  table: string,
  offset: number = 0,
  rows: number = 8192,
): {[column: string]: Scalar}[]
```

#### Arguments

- **`table`** *(required)*: Name of an in-memory output table.
- **`offset`** *(optional, default `0`)*: Non-negative safe integer starting index. Returns `[]` when `offset >= rowCount(table)`.
- **`rows`** *(optional, default `8192`)*: Safe integer in `1..8192`.

Throws [`IresiphiError`](iresiphi-error.md) (`INVALID_ARGUMENT`) if `offset < 0`, `rows < 1`, `rows > 8192`, or either is not a safe integer.

```ts
const page = result.batch('totals', 0, 100);
console.log('first page:', page.length);
```

---

### `batches`

```ts
result.batches(
  table: string,
  rows: number = 8192,
): Generator<{[column: string]: Scalar}[]>
```

Generator yielding non-empty arrays of up to `rows` (default/max `8192`) copied row objects until the table is exhausted.

```ts
for (const chunk of result.batches('totals', 1000)) {
  console.log('chunk size:', chunk.length);
}
```

---

### `evidence`

```ts
result.evidence(
  kind: 'primary' | 'candidate' | 'detail' | 'allocation' | 'duplicate' = 'primary',
): EvidenceRecord[]
```

#### Arguments

- **`kind`** *(optional, default `'primary'`)*:
  - `'primary'`: per-line resolution and status evidence.
  - `'candidate'`: lookup candidate records (ambiguities, agreeing duplicates).
  - `'detail'`: one-to-many detail linkage evidence.
  - `'allocation'`: per-partition and per-recipient allocation conservation evidence.
  - `'duplicate'`: one record per group of records that clash on a `unique` key, with every record of the group. A primary record's `duplicates` entries name it by `group`.

#### Usage Notes

- Unlike `rows()` / `batch()`, scalar values inside evidence records remain in tagged JSON form (`{kind, value}`).
- By default (`policy.evidence: 'problems'`), only unresolved lines (`_status !== 'matched'`) and resolved lines matched through agreeing duplicate candidates produce primary/candidate/detail evidence. Set `policy.evidence: 'full'` (full candidate snapshots) or `'full_compact'` (candidate references) to record evidence for every selected line. Allocation and duplicate evidence do not depend on it.
- A record that comes from a [PDF](../functions/README.md#pdf) has `field_locations`, which gives for each field a list of [places](../types/README.md): `page`, `bbox` (left, top, right and bottom, as text, from the top left of the visible page, in the `units` of the binding), `origin`, and `confidence` for text that was recognized.
- For a bundle run (`destination` provided), throws [`IresiphiError`](iresiphi-error.md) (`OUTPUT_WRITTEN`) naming the bundle table (e.g. `_evidence`) to read via [`rsp.readBundle()`](../functions/README.md#readbundle).

```ts
const unresolved = result.evidence('primary');
const candidates = result.evidence('candidate');
const duplicates = result.evidence('duplicate');
```

---

### `close`

```ts
result.close(): void
```

Releases the retained report and tables. Safe to call repeatedly. Any rows, manifests, or diagnostics already returned remain valid JS objects.

```ts
const result = await rsp.run(recipe, files);
try {
  console.log(result.status);
} finally {
  result.close();
}
```

---

## Edge Cases & Gotchas

- **Bundle runs (`destination`)**: `result.outputs` is `[]`, and `schema()`, `rowCount()`, `batch()`, `batches()`, `rows()`, and `evidence()` throw `OUTPUT_WRITTEN`; read the bundle with [`await rsp.readBundle(destination)`](../functions/README.md#readbundle).
- **Use after `close()`**: Reading any property or calling any method (other than `close()`) throws [`IresiphiError`](iresiphi-error.md) (`HANDLE_CLOSED`). Calling `next()` on an active `rows()`/`batches()` generator after `result.close()` also throws `HANDLE_CLOSED` on the next batch fetch.
- **Batch size ceiling**: `rows` in `batch()` and `batches()` is strictly capped at `8192`; requesting `0` or `8193` throws `INVALID_ARGUMENT`.
- **Memory materialization**: In-memory runs materialize the full report at completion; use `destination` bundle delivery for large outputs.

---

## See Also

- [`rsp.run()`](../functions/README.md#run). Execute a recipe.
- [`rsp.readBundle()`](../functions/README.md#readbundle). Read tables from a committed bundle directory.
- [`IresiphiError`](iresiphi-error.md). Error class carrying `error.report`.
