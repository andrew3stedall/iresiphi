# `Pipeline`

[Home](../README.md) · [Classes](README.md) · **`Pipeline`**

A deferred combination of a [`Recipe`](recipe.md), runtime source [`binding`](../builders/runtime-bindings-policy.md#binding)s, and a [`policy`](../builders/runtime-bindings-policy.md#policy).

Constructing a `Pipeline` (directly or via [`iresiphi.plan`](../functions/README.md#plan)) does not open any source files or execute any computation. Each call to [`collect()`](#collect) or [`run()`](#run) observes the current files on disk.

---

## Constructor

### `Pipeline(recipe, bindings, policy=None)`

```python
iresiphi.Pipeline(recipe: Recipe, bindings: dict, policy: dict | None = None) -> Pipeline
```

#### Arguments

- **`recipe`** *(required)*: An open [`Recipe`](recipe.md) handle.
- **`bindings`** *(required)*: The file or source binding for each source, by source ID: what [`json`, `ndjson`, `csv`, `xlsx`, `sqlite`](../builders/runtime-bindings-policy.md#json-ndjson-csv-xlsx-and-sqlite), an experimental helper (`pdf`, `parquet`, `arrow`, `arrow_table`, `postgres`, `snowflake`), or [`build.binding`](../builders/runtime-bindings-policy.md#binding) returns (`json` also accepts in-memory bytes or parsed values).
- **`policy`** *(optional)*: What the run may read and write, and its limits, from [`policy`](../builders/runtime-bindings-policy.md#policy). Omit it, or give one without roots, to allow the files in `bindings` and the `destination` and nothing else.

#### Returns

A [`Pipeline`](pipeline.md) instance.

#### Usage Notes

- Snapshots `recipe` (via `Recipe.from_json(recipe.to_json())`) and deep-copies `bindings` and `policy` at construction time, so later mutations to those dicts or closing the original `recipe` do not alter the pipeline.
- Does not open files, inspect schemas, or read data until [`explain()`](#explain), [`collect()`](#collect), or [`run()`](#run) is called.
- Prefer the module-level constructor [`iresiphi.plan`](../functions/README.md#plan) for concise readability.

#### Example

```python
import iresiphi
from iresiphi import build as b

pipeline = iresiphi.plan(recipe, bindings, policy)
# Equivalent to: iresiphi.Pipeline(recipe, bindings, policy)
```

---

## Methods

| Method | Signature | Description |
| --- | --- | --- |
| [`explain`](#explain) | `pipeline.explain()` | Return the bound execution explanation without reading rows. |
| [`collect`](#collect) | `pipeline.collect(cancel=None)` | Execute and retain result tables in memory inside a [`RunResult`](run-result.md). |
| [`run`](#run) | `pipeline.run(destination, cancel=None, *, bundle_format="csv")` | Execute and stream results into a new directory bundle at `destination`. |

---

### `explain`

Explain the bound pipeline (logical nodes, lineage, placement, transfers, and feasibility) without reading data rows.

#### Syntax

```python
pipeline.explain() -> dict
```

#### Returns

An explanation `dict` identical to [`recipe.explain(bindings, policy)`](recipe.md#explain).

#### Example

```python
info = pipeline.explain()
print("feasible:", info["bound"]["feasible"])
```

---

### `collect`

Execute the pipeline on a fresh [`ExecutionContext`](execution-context.md) and return an in-memory [`RunResult`](run-result.md).

#### Syntax

```python
pipeline.collect(cancel: CancellationToken | None = None) -> RunResult
```

#### Arguments

- **`cancel`** *(optional)*: A [`CancellationToken`](cancellation-token.md) for cooperative cancellation.

#### Returns

A [`RunResult`](run-result.md) holding in-memory output tables, manifest, diagnostics, and evidence. Remember to close it (or use `with`).

#### Usage Notes

- Calls [`iresiphi.run`](../functions/README.md#run) with `destination=None`.
- Raises [`IresiphiError`](../exceptions/README.md#iresiphierror), [`RunCancelled`](../exceptions/README.md#runcancelled), or [`RunInterrupted`](../exceptions/README.md#runinterrupted) on failure or cancellation.

#### Example

```python
with pipeline.collect() as result:
    for row in result.batch("totals"):
        print(row)
```

---

### `run`

Execute the pipeline and write a committed directory bundle at a **new** `destination` path.

#### Syntax

```python
pipeline.run(
    destination: str | os.PathLike,
    cancel: CancellationToken | None = None,
    *,
    bundle_format: str = "csv",
) -> RunResult
```

#### Arguments

- **`destination`** *(required)*: Path to a **non-existent** directory (inside `policy["allowed_output_roots"]` when `policy` lists roots).
- **`cancel`** *(optional)*: A [`CancellationToken`](cancellation-token.md) for cooperative cancellation.
- **`bundle_format`** *(keyword-only, optional, default `"csv"`)*: Table format for the committed bundle: `"csv"`, `"parquet"`, or `"arrow"`. Any other value raises [`IresiphiError`](../exceptions/iresiphi-error.md) (`INVALID_BUNDLE_FORMAT`).

#### Returns

A [`RunResult`](run-result.md) carrying the manifest, status, and diagnostics for the delivered bundle. (Output rows are written to disk rather than retained in memory; read them with [`iresiphi.read_bundle`](../functions/README.md#read_bundle).)

#### Usage Notes

- `destination` must not already exist and must lie within `policy["allowed_output_roots"]` when the policy lists any; otherwise raises [`IresiphiError`](../exceptions/README.md#iresiphierror) (`POLICY_DENIED` or sink error).
- Writes atomically through a run-owned staging directory; failed or cancelled runs publish nothing.
- CSV tables are exact data for programs: text that starts with `=`, `+`, `-` or `@` is written unchanged, and a spreadsheet program can run it as a formula.

#### Example

```python
from pathlib import Path
import iresiphi

bundle_dir = Path(root) / "output_bundle"
with pipeline.run(bundle_dir) as result:
    print(result.status, result.manifest["resolved_rows"])

tables = iresiphi.read_bundle(bundle_dir)
print(tables["totals"])
```

---

## Edge Cases & Gotchas

- **Closed recipe passed to constructor**: `Pipeline(recipe, bindings, policy)` snapshots `recipe` via `Recipe.from_json(recipe.to_json())` immediately; passing a closed `Recipe` raises [`HandleClosedError`](../exceptions/handle-closed-error.md) right away. Closing the original `recipe` *after* constructing the `Pipeline` is safe.
- **Live files on re-run**: Calling `pipeline.collect()` or `pipeline.run(dest)` multiple times re-reads the current files on disk each time; it does not cache source data between runs.
- **Fresh `destination` per `run()`**: Because `destination` must not already exist, repeated calls to `pipeline.run(destination)` must use a new path each time.
- **Memory model**: Both `collect()` and `run(destination)` hold all source columns in memory for the run within `limits["retained_bytes"]`. `collect()` also retains output tables and evidence in memory inside the returned [`RunResult`](run-result.md); `run(destination)` streams output rows to the bundle on disk and retains none.

---

## See Also

- [`iresiphi.plan`](../functions/README.md#plan). Factory function returning a `Pipeline`.
- [`ExecutionContext`](execution-context.md). Serialized execution engine.
- [`RunResult`](run-result.md). Inspecting collected or delivered results.
- [`iresiphi.read_bundle`](../functions/README.md#read_bundle). Reading a delivered directory bundle.
