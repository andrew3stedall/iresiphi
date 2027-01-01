# `ExecutionContext`

[Home](../README.md) · [Classes](README.md) · **`ExecutionContext`**

A Rust-owned execution runtime that runs recipes with the Python GIL released and enforces single-run serialization per context.

---

## Constructor

### `ExecutionContext()`

```python
iresiphi.ExecutionContext() -> ExecutionContext
```

#### Arguments

None.

#### Returns

A new [`ExecutionContext`](execution-context.md) instance.

#### Usage Notes

- One `ExecutionContext` permits **one active run at a time**. Starting a second concurrent run on the same context raises [`IresiphiError`](../exceptions/README.md#iresiphierror) (`RUN_BUSY`).
- Create separate `ExecutionContext` instances (or use [`iresiphi.run`](../functions/README.md#run), which constructs a fresh context per call) when you want concurrent runs across threads.

#### Example

```python
import iresiphi

ctx = iresiphi.ExecutionContext()
```

---

## Methods

| Method | Signature | Description |
| --- | --- | --- |
| [`run`](#run) | `context.run(recipe, bindings, policy=None, cancel=None, destination=None, *, bundle_format="csv")` | Execute a recipe to memory or to a committed directory bundle. |

---

### `run`

Execute a [`Recipe`](recipe.md) against concrete runtime `bindings` and `policy`.

#### Syntax

```python
context.run(
    recipe: Recipe,
    bindings: dict,
    policy: dict | None = None,
    cancel: CancellationToken | None = None,
    destination: str | os.PathLike | None = None,
    *,
    bundle_format: str = "csv",
) -> RunResult
```

#### Arguments

- **`recipe`** *(required)*: An open [`Recipe`](recipe.md) handle (snapshotted before work starts).
- **`bindings`** *(required)*: The file or source binding for every declared source, by source ID: what [`json`, `ndjson`, `csv`, `xlsx`, `sqlite`](../builders/runtime-bindings-policy.md#json-ndjson-csv-xlsx-and-sqlite), an experimental helper (`pdf`, `parquet`, `arrow`, `arrow_table`, `postgres`, `snowflake`), or [`build.binding`](../builders/runtime-bindings-policy.md#binding) returns (`json` also accepts in-memory bytes or parsed values).
- **`policy`** *(optional)*: What the run may read and write, and its limits, from [`policy`](../builders/runtime-bindings-policy.md#policy). Omit it, or give one without roots, to allow the files in `bindings` and the `destination` and nothing else.
- **`cancel`** *(optional)*: A [`CancellationToken`](cancellation-token.md) for cooperative cancellation.
- **`destination`** *(optional)*: Path for a **new** output bundle directory.
  - When `None` *(default)*: Retains result tables and evidence in memory on the returned [`RunResult`](run-result.md).
  - When provided: Streams rows into a staged bundle and commits it atomically to `destination` (which must lie under `policy["allowed_output_roots"]` when the policy has roots).
- **`bundle_format`** *(keyword-only, optional, default `"csv"`)*: Table format when `destination` is provided: `"csv"`, `"parquet"`, or `"arrow"`. Passing a non-`"csv"` format without `destination`, or an unknown format, raises [`IresiphiError`](../exceptions/iresiphi-error.md) (`INVALID_BUNDLE_FORMAT`).

#### Returns

A [`RunResult`](run-result.md) handle when the terminal run status is `"succeeded"` or `"succeeded_with_unresolved"`.

#### Usage Notes

- **GIL release & Ctrl-C handling**: Execution runs on a dedicated Rust worker thread with the Python GIL detached, polling Python signals periodically. A `KeyboardInterrupt` triggers cooperative cancellation on the worker and raises [`RunInterrupted`](../exceptions/README.md#runinterrupted) carrying `error.report` (a [`RunResult`](run-result.md)). If the run already committed before the interrupt arrived, committed results are never revoked.
- **Non-success outcomes**:
  - Status `"failed"` raises [`IresiphiError`](../exceptions/README.md#iresiphierror) with `error.report` holding the run's manifest and diagnostics.
  - Status `"cancelled"` raises [`RunCancelled`](../exceptions/README.md#runcancelled) with `error.report`.
- Always close the returned [`RunResult`](run-result.md) (and `error.report` in `except` handlers) to release Rust memory.

#### Example

```python
from pathlib import Path
from tempfile import TemporaryDirectory
import iresiphi
from iresiphi import build as b

with TemporaryDirectory() as tmp:
    root = Path(tmp)
    (root / "items.csv").write_text("id,amount\n1,12.50\n2,7.50\n", encoding="utf-8")

    doc = b.recipe(
        "items_sum",
        sources=[
            b.source(
                "items",
                {
                    "id": b.field("id", b.string_type()),
                    "amount": b.field("amount", b.decimal_type()),
                },
                ["id"],
            )
        ],
        outputs=[
            b.output(
                "items_out",
                "items",
                [
                    b.column("id", b.ref("items", "id")),
                    b.column("amount", b.ref("items", "amount")),
                ],
            )
        ],
    )

    ctx = iresiphi.ExecutionContext()
    bindings = {"items": b.binding(root / "items.csv", "csv")}
    policy = b.policy([root], [root])

    with iresiphi.Recipe(doc) as recipe:
        # In-memory run
        with ctx.run(recipe, bindings, policy) as res:
            print("memory status:", res.status, "rows:", res.row_count("items_out"))

        # Directory bundle run on the same context
        bundle = root / "bundle_out"
        with ctx.run(recipe, bindings, policy, destination=bundle) as res:
            print("bundle status:", res.status)
# memory status: succeeded rows: 2
# bundle status: succeeded
```

---

## Edge Cases & Gotchas

- **Concurrent runs on one context (`RUN_BUSY`)**: Calling `ctx.run(...)` from a second thread while a run is already active on `ctx` immediately raises [`IresiphiError`](../exceptions/iresiphi-error.md) (`RUN_BUSY`). Use separate `ExecutionContext` instances or [`iresiphi.run()`](../functions/README.md#run) for concurrent runs.
- **Always close `error.report`**: When `run()` raises [`IresiphiError`](../exceptions/iresiphi-error.md), [`RunCancelled`](../exceptions/run-cancelled.md), or [`RunInterrupted`](../exceptions/run-interrupted.md) due to a run failure/cancellation, `error.report` holds an open [`RunResult`](run-result.md) with the run's manifest and diagnostics. Close it (e.g., `with err.report:`) to release Rust memory.
- **Custom Python signal handlers**: If a custom signal handler raises an exception other than `KeyboardInterrupt` while a run is in progress, the run is cooperatively cancelled, the original exception type is re-raised, and the finished `RunResult` is attached as `exc.iresiphi_report`.
- **Non-existent `destination` required**: `destination` must not already exist; bundle delivery writes to a sibling staging directory and atomically renames it into place on commit.
- **Non-portable values in bindings/policy**: Passing floats, bare `Decimal`/`date` objects, or callables inside raw bindings/policy dicts, or a dict or list that contains itself or is nested more than 127 levels deep, raises `IresiphiError` (`NON_PORTABLE`).

---

## See Also

- [`iresiphi.run`](../functions/README.md#run). Convenience function using a fresh `ExecutionContext`.
- [`Pipeline`](pipeline.md). Deferred execution wrapper.
- [`CancellationToken`](cancellation-token.md). Cooperative cancellation.
- [`RunResult`](run-result.md). Reading results, manifests, and diagnostics.
- [`IresiphiError`](../exceptions/iresiphi-error.md), [`RunCancelled`](../exceptions/run-cancelled.md), [`RunInterrupted`](../exceptions/run-interrupted.md).
