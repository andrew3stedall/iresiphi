# `Recipe`

[Home](../README.md) · [Classes](README.md) · **`Recipe`**

A validated `.iresiphi` recipe handle backed by the Rust core.

Obtain a `Recipe` from [`rsp.recipe()`](../writing/README.md#recipe), from [`rsp.load()`](../functions/README.md#load), or by calling `new rsp.Recipe(document)` with a `.iresiphi` JSON string or [`RecipeDocument`](../types/README.md#low-level-iresiphi-01-document-types-documentdts). Once constructed, mutating the original JavaScript object has no effect on the handle.

---

## Constructor

### `new Recipe(document)`

```ts
new rsp.Recipe(document: string | RecipeDocument): Recipe
```

#### Arguments

- **`document`** *(required)*: Either a UTF-8 `.iresiphi` JSON `string` or a portable [`RecipeDocument`](../types/README.md#low-level-iresiphi-01-document-types-documentdts) object.

#### Returns

A validated [`Recipe`](recipe.md) handle.

#### Usage Notes

- Rust performs full static validation on construction (IDs, types, relationship paths, grains, capabilities, no duplicate JSON keys, no unknown fields, and no machine-local paths in annotations).
- Invalid recipes throw [`IresiphiError`](iresiphi-error.md) immediately.
- Non-portable JS values inside an object document (fractional numbers, functions, class instances, circular references) throw [`IresiphiError`](iresiphi-error.md) with `code === 'NON_PORTABLE'`. Its `subject` says where the value is, such as `/annotations/note`.

#### Example

```ts
import * as fs from 'node:fs';
import * as rsp from '@iresiphi/node';

const text = fs.readFileSync('orders.iresiphi', 'utf8');
const loaded = new rsp.Recipe(text);
try {
  console.log(loaded.hash);
} finally {
  loaded.close();
}
```

---

## Properties

| Property | Type | Description |
| --- | --- | --- |
| [`hash`](#hash) | `readonly string` | 64-character lowercase hex SHA-256 of [`canonicalJson()`](#canonicaljson), giving the recipe's semantic identity. |

### `hash`

```ts
recipe.hash: string
```

Deterministic SHA-256 digest of [`canonicalJson()`](#canonicaljson). Identical across TypeScript, Python, and Rust for semantically equivalent recipes. Throws [`IresiphiError`](iresiphi-error.md) (`HANDLE_CLOSED`) if closed.

---

## Methods

| Method | Signature | Description |
| --- | --- | --- |
| [`toJson`](#tojson) | `recipe.toJson()` | Serialize the recipe as exact UTF-8 `.iresiphi` JSON. |
| [`canonicalJson`](#canonicaljson) | `recipe.canonicalJson()` | Serialize the recipe in deterministic canonical JSON form. |
| [`save`](#save) | `recipe.save(path)` | Write the recipe to a **new** `.iresiphi` file on disk (never overwrites). |
| [`validate`](#validate) | `recipe.validate(bindings?, policy?, dataChecks?)` | Run static or bound validation checks synchronously. |
| [`explain`](#explain) | `recipe.explain(bindings?, policy?)` | Return logical plan, lineage, and optional bound execution plan synchronously. |
| [`draw`](#draw) | `recipe.draw(bindings?, run?)` | Draw the recipe as one HTML page, from its files to its outputs. |
| [`close`](#close) | `recipe.close()` | Release the loaded recipe handle (idempotent). |

---

### `toJson`

```ts
recipe.toJson(): string
```

Returns the UTF-8 `.iresiphi` JSON text produced by Rust. Never contains runtime file paths or source data.

#### Example

```ts
const jsonText = recipe.toJson();
const copy = new rsp.Recipe(jsonText);
copy.close();
```

---

### `canonicalJson`

```ts
recipe.canonicalJson(): string
```

Returns the compact, key-sorted canonical JSON string whose SHA-256 digest is [`recipe.hash`](#hash).

Sorted: sources, relationships, features, outputs and populations by ID; required capabilities and an output's `complete` relationships as sets; a child array's `inherit` fields. Every other list keeps its order, because its order is part of the result.

#### Example

```ts
const canonical = recipe.canonicalJson();
console.log(canonical.length, recipe.hash);
```

---

### `save`

```ts
recipe.save(path: string): void
```

Writes the recipe to a **new** file at `path` using exclusive creation (`flag: 'wx'`). The file holds the same document as `this.toJson()`, indented two spaces with one field or item to a line and a final newline, so a rule edit shows in Git as a change to its own lines. Saving the same recipe again gives identical bytes. Existing files are never overwritten (Node throws `EEXIST`). Reopening with [`rsp.load(path)`](../functions/README.md#load) produces the exact same `recipe.hash`.

---

### `validate`

Run static checks on the recipe, or bound checks (access, schemas, and optionally full data checks) against `bindings` and optional `policy`.

#### Syntax

```ts
recipe.validate(
  bindings?: Bindings,
  policy?: Policy,
  dataChecks: 'none' | 'full' = 'none',
): RecordData & {valid: boolean}
```

#### Arguments

- **`bindings`** *(optional)*: Map of source IDs to [`Binding`](../types/README.md#binding-and-bindings) objects (from `rsp.csv()`, `rsp.json()`, etc.).
- **`policy`** *(optional)*: [`Policy`](../types/README.md#policy-and-policyoptions) object. Omit (or omit roots) to allow the files named in `bindings` and nothing else. Cannot be passed without `bindings`.
- **`dataChecks`** *(optional, default `'none'`)*:
  - `'none'`: checks access policy, adapter settings, and schemas without reading rows.
  - `'full'`: also scans source data to verify types, identities, uniqueness, and intervals.

#### Returns

Structured validation report object with `valid: boolean` and `checks`, and `warnings` when something is allowed and probably not meant, such as comparing a status with a word that the rows never have.

#### Example

```ts
const staticReport = recipe.validate();
const boundReport = recipe.validate(
  {orders: rsp.csv('orders.csv')},
  undefined,
  'full',
);
console.log(staticReport.valid, boundReport.valid);
```

---

### `explain`

Inspect the recipe's logical plan, column lineage, and (when `bindings` is supplied) its bound execution plan, placement, key transfers, and feasibility without reading source rows.

#### Syntax

```ts
recipe.explain(
  bindings?: Bindings,
  policy?: Policy,
): RecordData
```

#### Arguments

- **`bindings`** *(optional)*: Map of source IDs to [`Binding`](../types/README.md#binding-and-bindings) objects.
- **`policy`** *(optional)*: Optional [`Policy`](../types/README.md#policy-and-policyoptions) object (cannot be passed without `bindings`).

#### Returns

Explanation object (`RecordData`, with integer metadata as `bigint`). Each output node has `depends_on`: the declarations it depends on, sorted and written as `source:<id>`, `relationship:<id>`, `population:<id>`, `feature:<id>` or `output:<id>`. A problem in one of them lists the output in `affected_outputs`.

#### Example

```ts
const plan = recipe.explain({orders: rsp.csv('orders.csv')});
console.log(plan.bound);
```

---

### `draw`

Draw the recipe as one HTML page for a person to check. The page has two parts:

- **From files to outputs**: each file or source, the matches between them, each aggregation, and the outputs they lead to.
- **Field to field**: a line between every two fields that a match compares. For a nested JSON file, each field is under the level it is read from, and each match says the level it needs.

#### Syntax

```ts
recipe.draw(
  bindings?: Bindings,
  run?: Run,
): string
```

#### Arguments

- **`bindings`** *(optional)*: Map of source IDs to [`Binding`](../types/README.md#binding-and-bindings) objects. Sources that share a file are drawn as that file. Only the names of the files are shown, not their folders.
- **`run`** *(optional)*: A finished [`Run`](run.md) of this recipe. Each step then shows how many rows it had, and each match how many it did not find.

#### Returns

The page, as a `string`. It loads nothing from the network, and it shows the recipe's hash. Python gives the same page for the same recipe. It holds names, formulas and fixed values from the recipe, and row counts, but no values from the files.

A `run` of another recipe throws [`IresiphiError`](iresiphi-error.md) (`INVALID_ARGUMENT`). The call is synchronous and opens no file.

#### Example

```ts
fs.writeFileSync('recipe.html', recipe.draw(files, result));
```

---

### `close`

```ts
recipe.close(): void
```

Releases the handle's state. Calling `close()` multiple times is harmless.

---

## Example

```ts
import * as rsp from '@iresiphi/node';

const Order = rsp.record({id: rsp.text()}, {identity: 'id'});
const orders = rsp.source('orders', Order);
const recipe = rsp.recipe('Orders', rsp.output('out', {
  oneRowPer: orders,
  columns: {id: orders.id},
}));

try {
  console.log('hash:', recipe.hash);
  const report = recipe.validate();
  console.log('valid:', report.valid);
  recipe.save('orders.iresiphi');
} finally {
  recipe.close();
}
```

---

## Edge Cases & Gotchas

- **Synchronous `validate()` and `explain()`**: Unlike `rsp.run()`, both `validate()` and `explain()` are synchronous calls (including `dataChecks: 'full'`).
- **Passing `policy` without `bindings`**: Throws [`IresiphiError`](iresiphi-error.md) (`INVALID_ARGUMENT`). Passing `bindings` without `policy` is valid.
- **Passing `dataChecks: 'full'` without `bindings`**: Throws [`IresiphiError`](iresiphi-error.md) (`MISSING_BINDING`).
- **Passing any other word as `dataChecks`**: Throws [`IresiphiError`](iresiphi-error.md) (`UNSUPPORTED_OPERATION`), with or without `bindings`. There is no sampled mode.
- **Use after `close()`**: Accessing `hash` or calling any method other than `close()` throws [`IresiphiError`](iresiphi-error.md) with `code === 'HANDLE_CLOSED'`.
- **Snapshot isolation**: Starting `rsp.run(recipe, ...)` or `new Pipeline(recipe, ...)` snapshots `recipe.toJson()` immediately, so closing `recipe` afterward never affects an in-flight run or pipeline.
- **Metadata integers are `bigint`**: Counts returned inside `validate()` and `explain()` reports are parsed losslessly as `bigint`.

---

## See Also

- [`rsp.recipe()`](../writing/README.md#recipe). Compile outputs into a `Recipe`.
- [`rsp.load()`](../functions/README.md#load). Open a saved `.iresiphi` file.
- [`Pipeline`](pipeline.md). Deferred binding of a `Recipe`, `Bindings`, and `Policy`.
- [`rsp.run()`](../functions/README.md#run). Execute a `Recipe`.
