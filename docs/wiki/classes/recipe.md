# `Recipe`

[Home](../README.md) · [Classes](README.md) · **`Recipe`**

A validated, Rust-owned `.iresiphi` recipe handle.

Obtain a `Recipe` from [`rsp.recipe()`](../writing/outputs.md#recipe), from [`rsp.load()`](../functions/README.md#load), or by constructing `Recipe(document)` directly from a [`iresiphi.build`](../builders/README.md) dictionary or `.iresiphi` JSON string. Once constructed, the Rust core owns an independent copy of the recipe; mutating the original Python dictionary does not affect the handle.

Supports Python's context manager protocol (`with Recipe(...) as recipe:`).

---

## Constructor

### `Recipe(document)`

```python
iresiphi.Recipe(document: dict | str) -> Recipe
```

#### Arguments

- **`document`** *(required)*: Either a portable recipe `dict` (typically built with [`build.recipe`](../builders/outputs-features-recipes.md#recipe)) or a UTF-8 `.iresiphi` JSON `str`.

#### Returns

A validated [`Recipe`](recipe.md) handle.

#### Usage Notes

- Rust performs complete static validation on construction (identifiers, types, relationship paths, grains, capabilities, no duplicate JSON keys, no unknown fields, and no machine-local paths in annotations).
- Validation failures raise [`IresiphiError`](../exceptions/README.md#iresiphierror) immediately.
- Non-portable values inside a `dict` document (floats, bare `Decimal`/`date` objects, callables, or a dict or list that contains itself or is nested more than 127 levels deep) raise [`IresiphiError`](../exceptions/README.md#iresiphierror) (`NON_PORTABLE`).
- Mutating `document` after calling `Recipe(document)` does not change the `Recipe` or its [`hash`](#hash).
- For reading a `.iresiphi` file directly from disk, see [`iresiphi.load`](../functions/README.md#load).

#### Example

```python
import iresiphi
from iresiphi import build as b

doc = b.recipe(
    "simple_orders",
    sources=[
        b.source("orders", {"id": b.field("id", b.string_type())}, ["id"]),
    ],
    outputs=[
        b.output("out", "orders", [b.column("id", b.ref("orders", "id"))]),
    ],
)

with iresiphi.Recipe(doc) as recipe:
    print(recipe.name, recipe.format_version, len(recipe.hash))
# simple_orders 0.1 64
```

---

## Properties

| Property | Type | Description |
| --- | --- | --- |
| [`name`](#name) | `str` | Human-readable recipe name. |
| [`format_version`](#format_version) | `str` | Recipe format version (currently `"0.1"`). |
| [`hash`](#hash) | `str` | Hex-encoded SHA-256 of [`canonical_json()`](#canonical_json), giving the recipe's semantic identity. |
| [`closed`](#closed) | `bool` | `True` after [`close()`](#close) has been called; `False` while open. |

### `name`

```python
recipe.name -> str
```

Returns the recipe's declared name. Raises [`HandleClosedError`](../exceptions/README.md#handleclosederror) if closed.

### `format_version`

```python
recipe.format_version -> str
```

Returns the recipe's format version string (matches [`iresiphi.FORMAT_VERSION`](../functions/README.md#constants)). Raises [`HandleClosedError`](../exceptions/README.md#handleclosederror) if closed.

### `hash`

```python
recipe.hash -> str
```

Returns the 64-character lowercase hex SHA-256 digest of [`canonical_json()`](#canonical_json). Two recipes built in Python and Rust (or saved and reopened) with the same semantic declaration produce the exact same `hash`. Raises [`HandleClosedError`](../exceptions/README.md#handleclosederror) if closed.

### `closed`

```python
recipe.closed -> bool
```

Returns `True` if [`close()`](#close) has already been called, otherwise `False`. Safe to read on a closed handle.

---

## Methods

| Method | Signature | Description |
| --- | --- | --- |
| [`from_json`](#from_json) | `Recipe.from_json(text)` | *(Static)* Parse and validate a `.iresiphi` JSON string. |
| [`to_json`](#to_json) | `recipe.to_json()` | Serialize the recipe as UTF-8 `.iresiphi` JSON. |
| [`canonical_json`](#canonical_json) | `recipe.canonical_json()` | Serialize the recipe in deterministic canonical JSON form. |
| [`to_dict`](#to_dict) | `recipe.to_dict()` | Export the recipe as plain Python dictionaries and lists. |
| [`validate`](#validate) | `recipe.validate(bindings=None, policy=None, data_checks="none")` | Run static or bound validation and return a structured report. |
| [`explain`](#explain) | `recipe.explain(bindings=None, policy=None)` | Return the logical plan, lineage, and optional bound execution plan. |
| [`draw`](#draw) | `recipe.draw(bindings=None, result=None)` | Draw the recipe as one HTML page, from its files to its outputs. |
| [`bundle_from`](#bundle_from) | `recipe.bundle_from(catalog, id, alias=None)` | Copy and record a declaration from a [`Catalog`](catalog.md) into this recipe. |
| [`bundle_definition`](#bundle_definition) | `recipe.bundle_definition(id, provenance=None)` | Record an existing declaration in `bundled_definitions` with its content hash. |
| [`save`](#save) | `recipe.save(path)` | Write the recipe to a **new** `.iresiphi` file on disk (never overwrites). |
| [`copy`](#copy) | `recipe.copy()` | Create an independent [`Recipe`](recipe.md) handle over a clone of this recipe. |
| [`close`](#close) | `recipe.close()` | Release the underlying Rust recipe handle. |

---

### `from_json`

*(Static method)* Parse and statically validate a `.iresiphi` UTF-8 JSON document string.

#### Syntax

```python
Recipe.from_json(text: str) -> Recipe
```

#### Arguments

- **`text`** *(required)*: UTF-8 JSON string in `.iresiphi` format `0.1`.

#### Returns

A validated [`Recipe`](recipe.md) handle.

#### Usage Notes

- Rejects duplicate JSON object keys (`DUPLICATE_JSON_KEY`) and unknown fields (`INVALID_RECIPE`).
- Equivalent to `Recipe(text)`, but explicitly requires a `str`.

#### Example

```python
import iresiphi

raw = recipe.to_json()
reopened = iresiphi.Recipe.from_json(raw)
assert reopened.hash == recipe.hash
reopened.close()
```

---

### `to_json`

Serialize the recipe as exact UTF-8 `.iresiphi` JSON generated by Rust.

#### Syntax

```python
recipe.to_json() -> str
```

#### Returns

A UTF-8 JSON `str` suitable for saving to a `.iresiphi` file or passing to [`Recipe.from_json`](#from_json).

#### Usage Notes

- Never contains runtime file paths, source data, or credentials.
- [`save`](#save) writes the same document indented, one field or item to a line, so that Git shows a rule edit on its own lines. Both forms load with the same hash.

#### Example

```python
text = recipe.to_json()
assert '"format_version"' in text
```

---

### `canonical_json`

Return the deterministic canonical JSON string whose SHA-256 digest is [`recipe.hash`](#hash).

#### Syntax

```python
recipe.canonical_json() -> str
```

#### Returns

Compact, key-sorted canonical JSON `str`.

#### Usage Notes

- Key order and formatting are normalized so semantically identical recipes produce byte-identical canonical JSON across Python and Rust.
- Sorted: sources, relationships, features, outputs and populations by ID; required capabilities and an output's `complete` relationships as sets; a child array's `inherit` fields. Every other list keeps its order, because its order is part of the result.

#### Example

```python
import hashlib

canon = recipe.canonical_json()
assert hashlib.sha256(canon.encode("utf-8")).hexdigest() == recipe.hash
```

---

### `to_dict`

Return the validated recipe as plain portable Python dictionaries and lists.

#### Syntax

```python
recipe.to_dict() -> dict
```

#### Returns

A `dict` containing `format_version`, `name`, `sources`, `relationships`, `features`, `outputs`, `required_capabilities`, `bundled_definitions`, `annotations`, and (when declared) `populations`.

#### Usage Notes

- Tagged exact literals remain in their tagged dictionary form (`{"kind": ..., "value": ...}`); use [`from_tagged`](../functions/README.md#from_tagged) to decode individual values to native Python types.
- Mutating the returned dictionary does not mutate the `Recipe` handle.

#### Example

```python
data = recipe.to_dict()
print([s["id"] for s in data["sources"]])
print([o["id"] for o in data["outputs"]])
```

---

### `validate`

Run static checks on the recipe, or bound checks (access, schemas, and optionally full data checks) against bindings and a policy.

#### Syntax

```python
recipe.validate(
    bindings: dict | None = None,
    policy: dict | None = None,
    data_checks: str = "none",
) -> dict
```

#### Arguments

- **`bindings`** *(optional)*: Mapping of source IDs to file bindings (from [`csv`](../builders/runtime-bindings-policy.md#json-ndjson-csv-xlsx-and-sqlite), [`json`](../builders/runtime-bindings-policy.md#json-ndjson-csv-xlsx-and-sqlite), etc., or [`build.binding`](../builders/runtime-bindings-policy.md#binding)).
- **`policy`** *(optional)*: Runtime policy dict built with [`policy()`](../builders/runtime-bindings-policy.md#policy). Omit it (or pass one without roots) to allow the files named in `bindings` and nothing else. Cannot be passed without `bindings`.
- **`data_checks`** *(optional, default `"none"`)*: Controls source-data inspection during bound validation:
  - `"none"`: Checks access policy, adapter settings, and source schemas without scanning data rows.
  - `"full"`: Also reads sources (on a dedicated Rust worker thread with the Python GIL released, interruptible via Ctrl-C) to validate data types, identities, uniqueness, and intervals.
  - Any other word raises [`IresiphiError`](../exceptions/iresiphi-error.md) (`UNSUPPORTED_OPERATION`), with or without `bindings`. There is no sampled mode.

#### Returns

A structured validation report `dict` with keys including `valid` (`bool`), `checks` (`list[dict]`), and any diagnostic details. `warnings` lists what is allowed and probably not meant, such as comparing a status with a word that the rows never have, and is left out when there are none. Each check that failed has a `diagnostic`: its first fault, with the rest of that check's faults in `others`. A static check that had to leave something out has the status `not-run` and a `coverage` that says so.

#### Usage Notes

- Supplying `policy` without `bindings` raises [`IresiphiError`](../exceptions/iresiphi-error.md) (`INVALID_ARGUMENT`).
- Supplying `data_checks="full"` without `bindings` raises [`IresiphiError`](../exceptions/iresiphi-error.md) (`MISSING_BINDING`).
- With `data_checks="full"`, Ctrl-C raises [`RunInterrupted`](../exceptions/run-interrupted.md).
- Also callable via the top-level shortcut [`iresiphi.validate`](../functions/README.md#validate).

#### Example

```python
static_report = recipe.validate()
assert static_report["valid"] is True

bound_report = recipe.validate(bindings, policy, data_checks="full")
failed = [c for c in bound_report["checks"] if c["status"] == "failed"]
print("valid:", bound_report["valid"], "failed:", len(failed))
```

---

### `explain`

Inspect the recipe's logical nodes, column lineage, and (when bindings are supplied) its bound execution plan, placement, transfers, and budgets.

#### Syntax

```python
recipe.explain(
    bindings: dict | None = None,
    policy: dict | None = None,
) -> dict
```

#### Arguments

- **`bindings`** *(optional)*: The file for each source, by source ID.
- **`policy`** *(optional)*: What a run may read and write, and its limits. It applies to `bindings`, so it cannot be given without them.

#### Returns

An explanation `dict` containing logical `nodes`, lineage metadata, and (when bound) a `bound` section with `feasible`, `placement`, `transfers`, and source capabilities. Each output node has `depends_on`: the declarations it depends on, sorted and written as `source:<id>`, `relationship:<id>`, `population:<id>`, `feature:<id>` or `output:<id>`. A problem in one of them lists the output in `affected_outputs`.

#### Usage Notes

- Does not read source rows or execute outputs.
- Supplying `policy` without `bindings` raises [`IresiphiError`](../exceptions/iresiphi-error.md) (`INVALID_ARGUMENT`). Passing `bindings` with `policy=None` is valid and uses default access rules for those files.
- Also callable via [`iresiphi.explain`](../functions/README.md#explain) or [`Pipeline.explain`](pipeline.md#explain).

#### Example

```python
plan_info = recipe.explain(bindings, policy)
print("nodes:", len(plan_info["nodes"]))
print("feasible:", plan_info["bound"]["feasible"])
```

---

### `draw`

Draw the recipe as one HTML page for a person to check. The page has two parts:

- **From files to outputs**: each file or source, the matches between them, each aggregation, and the outputs they lead to.
- **Field to field**: a line between every two fields that a match compares. For a nested JSON file, each field is under the level it is read from, and each match says the level it needs.

#### Syntax

```python
recipe.draw(
    bindings: dict | None = None,
    result: RunResult | None = None,
) -> str
```

#### Arguments

- **`bindings`** *(optional)*: The file for each source, by source ID. Sources that read the same JSON file are drawn as that file. Only the names of the files are shown, not their folders.
- **`result`** *(optional)*: A finished run of this recipe. Each step then shows how many rows it had, and each match how many it did not find.

#### Returns

The page, as a `str`. It loads nothing from the network, and it shows the recipe's hash.

#### Usage Notes

- Does not open any file.
- A `result` from another recipe raises [`IresiphiError`](../exceptions/iresiphi-error.md) (`INVALID_ARGUMENT`).
- The page holds names, formulas and fixed values from the recipe, and row counts. It holds no values from the files.

#### Example

```python
Path("recipe.html").write_text(recipe.draw(bindings), encoding="utf-8")
```

---

### `bundle_from`

Copy a source, relationship, or feature declaration from an in-memory [`Catalog`](catalog.md) into this recipe and record its content hash and provenance in `bundled_definitions`.

#### Syntax

```python
recipe.bundle_from(
    catalog: Catalog,
    id: str,
    alias: str | None = None,
) -> None
```

#### Arguments

- **`catalog`** *(required)*: An open [`Catalog`](catalog.md) handle.
- **`id`** *(required)*: Identifier of a source, relationship, or feature in `catalog`.
- **`alias`** *(optional)*: New identifier under which to copy the declaration into this recipe. Defaults to `id`.

#### Returns

`None` (mutates this `Recipe` in place, updating its [`hash`](#hash) if a new declaration is added).

#### Usage Notes

- Bundling makes the saved `.iresiphi` document self-contained: it never references the catalog at runtime.
- If `alias` (or `id`) already exists in the recipe with **identical** content, the call is idempotent.
- If `alias` (or `id`) already exists with **different** content, raises [`IresiphiError`](../exceptions/README.md#iresiphierror) (`NAME_CONFLICT`).
- If `id` is not found in `catalog`, raises [`IresiphiError`](../exceptions/README.md#iresiphierror) (`MISSING_REFERENCE`).
- If `alias` is an empty string, raises [`IresiphiError`](../exceptions/README.md#iresiphierror) (`DUPLICATE_ID`).
- Recorded provenance strings cannot contain machine-local paths.

#### Example

```python
import iresiphi
from iresiphi import build as b

shared_rates = b.source(
    "rates",
    {"sku": b.field("sku", b.string_type()), "rate": b.field("rate", b.decimal_type())},
    ["sku"],
)
base_doc = b.recipe(
    "orders_only",
    sources=[b.source("orders", {"id": b.field("id", b.string_type())}, ["id"])],
    outputs=[b.output("out", "orders", [b.column("id", b.ref("orders", "id"))])],
)

with iresiphi.Catalog({"name": "pricing", "revision": "3", "sources": [shared_rates]}) as cat:
    with iresiphi.Recipe(base_doc) as recipe:
        recipe.bundle_from(cat, "rates", alias="contract_rates")
        bundled = recipe.to_dict()["bundled_definitions"]["contract_rates"]
        print(bundled["provenance"])
# catalog pricing revision 3 declaration rates
```

---

### `bundle_definition`

Record a snapshot (content + content hash + optional provenance) of a declaration already present in this recipe inside `bundled_definitions`.

#### Syntax

```python
recipe.bundle_definition(
    id: str,
    provenance: str | None = None,
) -> None
```

#### Arguments

- **`id`** *(required)*: ID of an existing source, relationship, or feature already declared in this recipe.
- **`provenance`** *(optional)*: Free-form provenance text (must not contain machine-local paths).

#### Returns

`None` (mutates this `Recipe` in place).

#### Usage Notes

- Raises [`IresiphiError`](../exceptions/README.md#iresiphierror) (`MISSING_REFERENCE`) if `id` is not declared in the recipe.

#### Example

```python
recipe.bundle_definition("orders", provenance="erp-export schema v2")
entry = recipe.to_dict()["bundled_definitions"]["orders"]
print(entry["provenance"], len(entry["content_hash"]))
```

---

### `save`

Write this recipe to a **new** `.iresiphi` file: the document [`to_json`](#to_json) returns, indented two spaces with one field or item to a line and a final newline. Saving the same recipe again gives identical bytes, and an older compact file loads with the same hash.

#### Syntax

```python
recipe.save(path: str | os.PathLike[str]) -> None
```

#### Arguments

- **`path`** *(required)*: Destination file path. **Must not already exist.**

#### Returns

`None`.

#### Usage Notes

- Creates `path` exclusively (`File::create_new` in Rust), so an existing file is never overwritten (`FileExistsError` is raised if `path` exists).
- Reopening the saved file with [`iresiphi.load()`](../functions/README.md#load) produces the exact same [`recipe.hash`](#hash).
- Equivalent to [`iresiphi.save(recipe, path)`](../functions/README.md#save).

#### Example

```python
from pathlib import Path
import iresiphi as rsp

out_path = Path(work_dir) / "orders.iresiphi"
recipe.save(out_path)
with rsp.load(out_path) as reopened:
    assert reopened.hash == recipe.hash
```

---

### `copy`

Create an independent [`Recipe`](recipe.md) handle over a deep Rust clone of this recipe.

#### Syntax

```python
recipe.copy() -> Recipe
```

#### Returns

A new [`Recipe`](recipe.md) handle with the same [`hash`](#hash).

#### Usage Notes

- Closing or mutating (`bundle_from`, `bundle_definition`) one handle does not affect its copy.

#### Example

```python
clone = recipe.copy()
recipe.close()
assert recipe.closed is True
assert clone.closed is False
print(clone.hash)
clone.close()
```

---

### `close`

Release the underlying Rust recipe.

#### Syntax

```python
recipe.close() -> None
```

#### Usage Notes

- Safe to call repeatedly.
- Automatically invoked on exit from a `with` block.
- Does not affect any in-progress execution that already snapshotted the recipe.

#### Example

```python
recipe.close()
assert recipe.closed is True
recipe.close()  # harmless
```

---

## Edge Cases & Gotchas

- **Use after close**: Reading `name`, `format_version`, `hash`, or calling any method other than `close()` on a closed `Recipe` raises [`HandleClosedError`](../exceptions/handle-closed-error.md) (`HANDLE_CLOSED`). `recipe.closed` remains safe to read.
- **Annotations and hash stability**: `annotations` are excluded from `canonical_json()` and `hash`, so changing annotations does not change a recipe's semantic identity; however, annotations still cannot contain machine-local paths.
- **Existing file on `save()`**: `recipe.save(path)` refuses to overwrite an existing file and raises `FileExistsError`.
- **`validate()` / `explain()` with `policy` alone**: Passing `policy` without `bindings` raises `IresiphiError` (`INVALID_ARGUMENT`). Passing `bindings` without `policy` is allowed.
- **Snapshot isolation**: Running a `Recipe` snapshots its Rust state before execution starts, so calling `recipe.close()` or `recipe.bundle_from(...)` in another thread does not affect an in-flight run.

---

## See Also

- [`Catalog`](catalog.md). Reusable declaration catalogs for [`bundle_from`](#bundle_from).
- [`Pipeline`](pipeline.md). Deferred execution wrapper over a recipe.
- [`build.recipe`](../builders/outputs-features-recipes.md#recipe). Build a recipe declaration dict.
- [`iresiphi.load`](../functions/README.md#load) and [`iresiphi.save`](../functions/README.md#save). Disk persistence.
- [`HandleClosedError`](../exceptions/handle-closed-error.md). Error raised on closed handle access.
