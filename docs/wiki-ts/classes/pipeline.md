# `Pipeline`

[Home](../README.md) · [Classes](README.md) · **`Pipeline`**

A deferred combination of a [`Recipe`](recipe.md), runtime [`Bindings`](../types/README.md#binding-and-bindings), and an optional [`Policy`](../types/README.md#policy-and-policyoptions).

Constructing a `Pipeline` (via `new rsp.Pipeline(...)` or [`rsp.plan(...)`](../functions/README.md#plan)) does not open any source files or execute work. Each call to [`collect()`](#collect) or [`run()`](#run) reads the current files on disk.

---

## Constructor

### `new Pipeline(recipe, bindings, policy?)`

```ts
new rsp.Pipeline(
  recipe: Recipe,
  bindings: Bindings,
  policy?: Policy,
): Pipeline
```

#### Arguments

- **`recipe`** *(required)*: An open [`Recipe`](recipe.md) handle.
- **`bindings`** *(required)*: Map of source IDs to [`Binding`](../types/README.md#binding-and-bindings) objects (e.g. `{lines: rsp.csv('lines.csv')}`).
- **`policy`** *(optional)*: [`Policy`](../types/README.md#policy-and-policyoptions) object. Omit (or omit roots) to allow the files in `bindings` and the `destination` and nothing else.

#### Usage Notes

- Snapshots `recipe` (`new Recipe(recipe.toJson())`) and deep-copies `bindings` and `policy` at construction time, so later mutations or calling `recipe.close()` do not affect the `Pipeline`.
- Prefer [`rsp.plan(recipe, bindings, policy)`](../functions/README.md#plan) as a concise factory helper.

#### Example

```ts
const pipeline = new rsp.Pipeline(
  recipe,
  {orders: rsp.csv('orders.csv')},
  {evidence: 'problems'},
);
```

---

## Methods

| Method | Signature | Description |
| --- | --- | --- |
| [`explain`](#explain) | `pipeline.explain()` | Return the bound execution plan synchronously without reading rows. |
| [`collect`](#collect) | `pipeline.collect({signal?}?)` | Execute asynchronously and retain output tables in memory inside a [`Run`](run.md). |
| [`run`](#run) | `pipeline.run(destination, {signal?, bundleFormat?}?)` | Execute asynchronously and write a committed directory bundle at `destination`. |

---

### `explain`

```ts
pipeline.explain(): RecordData
```

Synchronously returns the same bound explanation object as `recipe.explain(bindings, policy)` without scanning source rows.

---

### `collect`

```ts
pipeline.collect(settings?: {signal?: AbortSignal}): Promise<Run>
```

#### Arguments

- **`settings.signal`** *(optional)*: Standard Web/Node `AbortSignal` for cooperative cancellation.

Executes the pipeline on a napi-rs worker thread and resolves to an in-memory [`Run`](run.md). Rejects with [`IresiphiError`](iresiphi-error.md) on failure or abort (with `error.report` holding the [`Run`](run.md)).

#### Example

```ts
const controller = new AbortController();
const result = await pipeline.collect({signal: controller.signal});
try {
  for (const row of result.rows('totals')) console.log(row);
} finally {
  result.close();
}
```

---

### `run`

```ts
pipeline.run(
  destination: string,
  settings?: {signal?: AbortSignal; bundleFormat?: 'csv' | 'parquet' | 'arrow'},
): Promise<Run>
```

#### Arguments

- **`destination`** *(required)*: Path to a **new** directory (must not exist yet; must lie under `allowed_output_roots` when the policy lists roots).
- **`settings.signal`** *(optional)*: `AbortSignal` for cooperative cancellation.
- **`settings.bundleFormat`** *(optional, default `'csv'`)*: Table format (`'csv'`, `'parquet'`, or `'arrow'`).

Executes the pipeline and atomically writes a committed directory bundle to `destination`. Resolves to a [`Run`](run.md) holding the manifest, status, and diagnostics (read the bundle's tables with [`await rsp.readBundle(destination)`](../functions/README.md#readbundle)).

CSV tables are exact data for programs: text that starts with `=`, `+`, `-` or `@` is written unchanged, and a spreadsheet program can run it as a formula.

#### Example

```ts
const bundleRun = await pipeline.run('/tmp/order-bundle', {bundleFormat: 'parquet'});
try {
  console.log(bundleRun.status, bundleRun.runId);
} finally {
  bundleRun.close();
}
const tables = await rsp.readBundle('/tmp/order-bundle');
console.log(tables.totals);
```

---

## Example

```ts
import * as rsp from '@iresiphi/node';

const pipeline = rsp.plan(recipe, {
  orders: rsp.csv('orders.csv'),
  prices: rsp.csv('prices.csv'),
});

const planInfo = pipeline.explain();
console.log('nodes:', (planInfo.nodes as unknown[]).length);

const result = await pipeline.collect();
try {
  for (const row of result.rows('totals')) {
    console.log(row);
  }
} finally {
  result.close();
}
```

---

## Edge Cases & Gotchas

- **Closed `recipe` passed to constructor**: Passing an already-closed [`Recipe`](recipe.md) throws [`IresiphiError`](iresiphi-error.md) (`HANDLE_CLOSED`) immediately. Closing `recipe` *after* constructing the `Pipeline` is safe.
- **Re-running observes live files**: Calling `collect()` or `run()` multiple times re-reads the files on disk each time; source data is not cached across executions.
- **Fresh `destination` required**: Each call to `pipeline.run(destination)` must pass a directory path that does not yet exist.
- **Aborted runs**: Passing an already-aborted `AbortSignal` requests cancellation immediately and rejects with [`IresiphiError`](iresiphi-error.md) (`CANCELLED`), carrying `error.report`.

---

## See Also

- [`rsp.plan()`](../functions/README.md#plan). Factory function returning a `Pipeline`.
- [`rsp.run()`](../functions/README.md#run). Run a recipe directly without creating a `Pipeline`.
- [`Run`](run.md). Inspecting results, manifests, and evidence.
- [`rsp.readBundle()`](../functions/README.md#readbundle). Reading tables written by `pipeline.run(destination)`.
