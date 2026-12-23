# Classes & Handle Types Reference

[Home](../README.md) · [All Symbols (A–Z)](../all-symbols.md) · [Writing a Recipe](../writing/README.md) · **Classes** · [Functions & Files](../functions/README.md) · [Types & Document Schema](../types/README.md)

Every class and primary handle type in `@iresiphi/node` has its own dedicated reference page with properties, methods, parameters, runnable examples, and edge cases. Pages are ordered **top-down** along the recipe lifecycle.

---

## 1. Authoring Classes & Handle Types

Used to declare schemas, relate datasets, build exact typed expressions, and assemble outputs before compiling a [`Recipe`](recipe.md).

| Class / Type | Created By | Purpose |
| --- | --- | --- |
| [`RecordType<F>`](record-type.md) | `rsp.record(fields, options)` | Row schema declaring typed fields, `identity`, and `grain`; supports `.with()` to extend schemas (e.g. for populations). |
| [`Field<K>`](field.md) | `text()`, `decimal()`, `integer()`, `boolean()`, `date()`, `timestamp()`, `month()`, `period()` | Typed column or JSON-pointer descriptor inside a `RecordType`. |
| [`Row<F>`](row.md) | `source()`, `population()`, `.lookup()`, `.details()` | Row handle exposing each field as a typed [`Expr`](expr.md) plus `.lookup()` and `.details()` relationship methods. |
| [`Expr<K>`](expr.md) | Field access, `constant()`, expression methods & helpers | Declarative typed expression class with exact arithmetic, comparisons, Kleene logic, casts, and aggregations. |
| [`Output<C>`](output.md) | `rsp.output()`, `rsp.stack()`, `rsp.window()` | Declared result table exposing typed columns for downstream grouped summaries. |

---

## 2. Runtime & Execution Classes

Used to hold validated recipes, prepare deferred pipelines, execute runs asynchronously, and inspect results.

| Class | Created By | Purpose |
| --- | --- | --- |
| [`Recipe`](recipe.md) | `rsp.recipe()`, `rsp.load()`, `new rsp.Recipe()` | Rust-validated `.iresiphi` recipe handle with `hash`, `toJson()`, `canonicalJson()`, `save()`, `validate()`, `explain()`, `draw()`, and `close()`. |
| [`Pipeline`](pipeline.md) | `rsp.plan()`, `new rsp.Pipeline()` | Deferred combination of a `Recipe`, `Bindings`, and optional `Policy` prior to `explain()`, `collect()`, or `run()`. |
| [`Run`](run.md) | `await rsp.run()`, `await pipeline.collect()`, `await pipeline.run()` | Finished run report holding `runId`, `status`, `manifest`, `diagnostics`, `outputs`, bounded row/batch generators, and `evidence()`. |

---

## 3. Error Class

| Class | Base Class | Purpose |
| --- | --- | --- |
| [`IresiphiError`](iresiphi-error.md) | `Error` | Structured error carrying stable `code`, `phase`, full `record` (`Diagnostic`), and optional `report` (`Run`) and `report_id`. |

---

## Handle Ownership & Lifecycle

[`Recipe`](recipe.md) and [`Run`](run.md) own their loaded data behind explicit handles:

- **Explicit cleanup**: Call `.close()` in a `finally` block when finished.
- **Idempotent close**: Calling `.close()` multiple times is harmless.
- **Use-after-close protection**: Calling any method or reading any property on a closed handle throws [`IresiphiError`](iresiphi-error.md) with `code === 'HANDLE_CLOSED'`.
- **Snapshot isolation**: `rsp.run()` and `new Pipeline()` snapshot `recipe.toJson()` up front, so closing the original `Recipe` does not affect an in-flight run or a constructed `Pipeline`.
- **Independent copies**: Arrays and objects returned by `manifest`, `diagnostics`, `schema()`, `batch()`, `batches()`, `rows()`, and `evidence()` are independent copies that remain valid after `run.close()`.
