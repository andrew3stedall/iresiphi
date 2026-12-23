# Classes Reference

[Home](../README.md) · [All Symbols (A–Z)](../all-symbols.md) · [Writing a Recipe](../writing/README.md) · **Classes** · [Functions](../functions/README.md) · [Builders](../builders/README.md) · [Expressions](../expressions/README.md) · [Types](../types/README.md) · [Exceptions](../exceptions/README.md)

Every public class in `iresiphi` has its own dedicated reference page with constructor/creation details, properties, methods, runnable examples, and edge cases. Classes are organized **top-down** in the order you encounter them when authoring and running a recipe.

---

## 1. Authoring Classes (`iresiphi.authoring`)

Used to declare schemas, build typed expressions, relate datasets, and define output tables before compiling a [`Recipe`](recipe.md).

| Class | Context Manager | Purpose |
| --- | --- | --- |
| [`Record`](record.md) | No | Base class for row schemas (`identity`, `grain`) and handle type for `source()`, `population()`, `.lookup()`, and `.details()`. |
| [`Field`](field.md) | No | Typed column/JSON-pointer descriptor declared on a `Record` via `text()`, `decimal()`, `integer()`, `boolean()`, `date()`, `timestamp()`, `month()`, or `period()`. |
| [`Expr`](expr.md) | No | Declarative typed expression with exact arithmetic, comparisons, logic, conversions, and aggregations. |
| [`Output`](output.md) | No | Declared output table returned by `rsp.output()`, `rsp.stack()`, or `rsp.window()`; exposes columns for downstream grouped summaries. |

---

## 2. Recipe, Catalog & Execution Classes

Used to hold validated recipes, bundle shared declarations, prepare deferred pipelines, and execute runs with cooperative cancellation.

| Class | Context Manager | Purpose |
| --- | --- | --- |
| [`Recipe`](recipe.md) | Yes (`with`) | Validated, Rust-owned `.iresiphi` recipe with canonical serialization, hashing, validation, explain, `save()`, and catalog bundling. |
| [`Catalog`](catalog.md) | Yes (`with`) | In-memory library of reusable source, relationship, and feature declarations for bundling into recipes. |
| [`Pipeline`](pipeline.md) | No | Deferred recipe + bindings + policy handle created directly or via [`plan()`](../functions/README.md#plan). |
| [`ExecutionContext`](execution-context.md) | No | Serialized execution runtime enforcing one active run per context (`RUN_BUSY` on overlap). |
| [`CancellationToken`](cancellation-token.md) | No | Thread-safe cooperative cancellation handle shared across threads or armed to fire at a specific run phase. |

---

## 3. Result & Iteration Classes

Used to inspect run status, manifests, diagnostics, schemas, bounded table rows, and audit evidence.

| Class | Context Manager | Purpose |
| --- | --- | --- |
| [`RunResult`](run-result.md) | Yes (`with`) | Rust-owned finished run report holding status, manifest, diagnostics, bounded table batches, and evidence records. |
| [`RowIterator`](row-iterator.md) | No | Lazy iterator returned by [`RunResult.rows()`](run-result.md#rows) yielding one exact Python row `dict` at a time. |
| [`BatchIterator`](batch-iterator.md) | No | Lazy iterator returned by [`RunResult.batches()`](run-result.md#batches) and [`RunResult.evidence_batches()`](run-result.md#evidence_batches) yielding bounded `list[dict]` batches. |

---

## 4. Exception Classes (`iresiphi.errors`)

Structured error hierarchy carrying Rust diagnostic records and (for run failures) the owning [`RunResult`](run-result.md). See [Exceptions & Common Error Codes](../exceptions/README.md) for the full error code catalog.

| Class | Base Class | Purpose |
| --- | --- | --- |
| [`IresiphiError`](../exceptions/iresiphi-error.md) | `Exception` | Base structured error carrying `code`, `phase`, `context`, `record`, and optional `report`. |
| [`HandleClosedError`](../exceptions/handle-closed-error.md) | [`IresiphiError`](../exceptions/iresiphi-error.md) | Raised (`HANDLE_CLOSED`) when using a closed `Recipe`, `Catalog`, or `RunResult`. |
| [`RunCancelled`](../exceptions/run-cancelled.md) | [`IresiphiError`](../exceptions/iresiphi-error.md) | Raised when a run stops cooperatively via a [`CancellationToken`](cancellation-token.md). |
| [`RunInterrupted`](../exceptions/run-interrupted.md) | [`RunCancelled`](../exceptions/run-cancelled.md), `KeyboardInterrupt` | Raised when Ctrl-C (`KeyboardInterrupt`) cancels or follows a run or full validation. |

---

## Handle Ownership and Lifecycle

[`Recipe`](recipe.md), [`Catalog`](catalog.md), and [`RunResult`](run-result.md) wrap Rust-owned memory behind opaque handles:

- **Explicit release**: Call `.close()` or use a `with` statement to release Rust memory deterministically.
- **Idempotent close**: Calling `.close()` multiple times is harmless.
- **Use-after-close protection**: Calling any method or reading any property (except `.closed`, and `batch_row_limit`/`repr` on `RunResult`) on a closed handle raises [`HandleClosedError`](../exceptions/handle-closed-error.md) (`code == "HANDLE_CLOSED"`).
- **Independent Python copies**: Any Python dicts, lists, scalars, manifests, or diagnostics already returned before `.close()` remain valid and independent.
- **Snapshot isolation**: Executing a [`Recipe`](recipe.md) snapshots its Rust value at start, so closing a handle while another thread is running does not corrupt the in-flight run.
- **Thread safety**: Handles may be used from several threads. Closing one makes later calls raise [`HandleClosedError`](../exceptions/handle-closed-error.md); a call already copying keeps its values. See [Threads](../../support.md#threads).

---

## See Also

- [Writing a Recipe](../writing/README.md). Step-by-step authoring reference.
- [Top-Level Functions & Constants](../functions/README.md). `run`, `plan`, `validate`, `explain`, `load`, `save`, `read_bundle`, `cleanup_staging`, `from_tagged`.
- [Exceptions & Diagnostic Records](../exceptions/README.md). Exception hierarchy and stable error codes.
- [Document Builders (`iresiphi.build`)](../builders/README.md). Low-level portable dictionary builders.
