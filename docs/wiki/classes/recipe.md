# `Recipe`

[Home](../README.md) · [Classes](README.md) · **`Recipe`**

A validated, Rust-owned `.iresiphi` recipe handle.

`Recipe` parses and statically validates a declaration built with [`iresiphi.build`](../builders/README.md) or serialized as `.iresiphi` JSON. Once constructed, the Rust core owns an independent copy of the recipe; mutating the original Python dictionary does not affect the handle.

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
| [`hash`](#hash) | `str` | Hex-encoded SHA-256 of [`canonical_json()`](#canonical_json) — the recipe's semantic identity. |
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
| [`bundle_from`](#bundle_from) | `recipe.bundle_from(catalog, id, alias=None)` | Copy and record a declaration from a [`Catalog`](catalog.md) into this recipe. |
| [`bundle_definition`](#bundle_definition) | `recipe.bundle_definition(id, provenance=None)` | Record an existing declaration in `bundled_definitions` with its content hash. |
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
- Used internally by [`iresiphi.save`](../functions/README.md#save).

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

- **`bindings`** *(optional)*: Mapping of source IDs to [`build.binding`](../builders/runtime-bindings-policy.md#binding) dicts. Must be passed together with `policy`.
- **`policy`** *(optional)*: Runtime policy dict built with [`build.policy`](../builders/runtime-bindings-policy.md#policy). Must be passed together with `bindings`.
- **`data_checks`** *(optional, default `"none"`)*: Controls source-data inspection during bound validation:
  - `"none"`: Checks access policy, adapter settings, and source schemas without scanning data rows.
  - `"full"`: Also reads sources (with the Python GIL released) to validate data types, identities, uniqueness, and intervals.

#### Returns

A structured validation report `dict` with keys including `valid` (`bool`), `checks` (`list[dict]`), and any diagnostic details.

#### Usage Notes

- Supplying only one of `bindings` or `policy` raises [`IresiphiError`](../exceptions/README.md#iresiphierror) (`INVALID_ARGUMENT`).
- Supplying `data_checks != "none"` without `bindings` and `policy` raises [`IresiphiError`](../exceptions/README.md#iresiphierror) (`MISSING_BINDING`).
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

Inspect the recipe's logical nodes, column lineage, and—when bindings are supplied—its bound execution plan, placement, transfers, and budgets.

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

An explanation `dict` containing logical `nodes`, lineage metadata, and (when bound) a `bound` section with `feasible`, `placement`, `transfers`, and source capabilities.

#### Usage Notes

- Does not read source rows or execute outputs.
- Supplying only one of `bindings` or `policy` raises [`IresiphiError`](../exceptions/README.md#iresiphierror) (`INVALID_ARGUMENT`).
- Also callable via [`iresiphi.explain`](../functions/README.md#explain) or [`Pipeline.explain`](pipeline.md#explain).

#### Example

```python
plan_info = recipe.explain(bindings, policy)
print("nodes:", len(plan_info["nodes"]))
print("feasible:", plan_info["bound"]["feasible"])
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

## See Also

- [`Catalog`](catalog.md) — reusable declaration catalogs for [`bundle_from`](#bundle_from)
- [`Pipeline`](pipeline.md) — deferred execution wrapper over a recipe
- [`build.recipe`](../builders/outputs-features-recipes.md#recipe) — build a recipe declaration dict
- [`iresiphi.load`](../functions/README.md#load) and [`iresiphi.save`](../functions/README.md#save) — disk persistence
- [`HandleClosedError`](../exceptions/README.md#handleclosederror) — error raised on closed handle access
