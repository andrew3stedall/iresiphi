# `Catalog`

[Home](../README.md) · [Classes](README.md) · **`Catalog`**

An in-memory, Rust-owned catalog of reusable source, relationship, and feature declarations.

Declarations are copied from a `Catalog` into a [`Recipe`](recipe.md) via [`Recipe.bundle_from`](recipe.md#bundle_from). Once bundled, the saved `.iresiphi` recipe is completely self-contained and never requires the catalog at runtime.

Supports Python's context manager protocol (`with Catalog(...) as catalog:`).

---

## Constructor

### `Catalog(document)`

```python
iresiphi.Catalog(document: dict | str) -> Catalog
```

#### Arguments

- **`document`** *(required)*: A portable dictionary or UTF-8 JSON string with the following keys:
  - `name` (`str`, *required*): Catalog name (recorded in provenance when bundling).
  - `revision` (`str`, *optional*): Revision label (e.g., `"7"` or `"2026-11"`), included in bundled provenance.
  - `sources` (`list[dict]`, *optional*): Reusable [`build.source`](../builders/sources-and-schema.md#source) declarations.
  - `relationships` (`list[dict]`, *optional*): Reusable [`build.relationship`](../builders/relationships.md#relationship) declarations.
  - `features` (`list[dict]`, *optional*): Reusable [`build.feature_declaration`](../builders/outputs-features-recipes.md#feature_declaration) declarations.

#### Returns

A validated [`Catalog`](catalog.md) handle.

#### Usage Notes

- Unknown keys in `document` are rejected with [`IresiphiError`](../exceptions/README.md#iresiphierror) (`INVALID_CATALOG`).
- Passing a closed `Catalog` to [`Recipe.bundle_from`](recipe.md#bundle_from) raises [`HandleClosedError`](../exceptions/README.md#handleclosederror).

#### Example

```python
import iresiphi
from iresiphi import build as b

catalog_doc = {
    "name": "freight_shared",
    "revision": "2026.11",
    "sources": [
        b.source(
            "service_map",
            {
                "id": b.field("id", b.string_type()),
                "raw": b.field("raw", b.string_type()),
                "item": b.field("item", b.string_type()),
            },
            identity=["id"],
        )
    ],
    "features": [
        b.feature_declaration("zero_amount", b.lit(0)),
    ],
}

with iresiphi.Catalog(catalog_doc) as catalog:
    print("closed inside with:", catalog.closed)
print("closed after with:", catalog.closed)
# closed inside with: False
# closed after with: True
```

---

## Properties

| Property | Type | Description |
| --- | --- | --- |
| [`closed`](#closed) | `bool` | `True` after [`close()`](#close) has been called; `False` while open. |

### `closed`

```python
catalog.closed -> bool
```

Returns `True` if [`close()`](#close) has been called, otherwise `False`.

---

## Methods

| Method | Signature | Description |
| --- | --- | --- |
| [`close`](#close) | `catalog.close()` | Release the underlying Rust catalog. |

### `close`

Release the Rust-owned catalog.

#### Syntax

```python
catalog.close() -> None
```

#### Usage Notes

- Idempotent: calling `close()` multiple times is harmless.
- Automatically invoked when exiting a `with` block.

#### Example

```python
catalog = iresiphi.Catalog({"name": "shared"})
catalog.close()
assert catalog.closed is True
```

---

## Edge Cases & Gotchas

- **Unknown keys**: Extra or misspelled keys in `document` raise [`IresiphiError`](../exceptions/iresiphi-error.md) (`INVALID_CATALOG`).
- **Use after close**: Passing a closed `Catalog` to [`Recipe.bundle_from()`](recipe.md#bundle_from) raises [`HandleClosedError`](../exceptions/handle-closed-error.md) (`HANDLE_CLOSED`). `catalog.closed` remains safe to read.
- **Self-contained bundling**: Once a declaration is copied via `recipe.bundle_from(catalog, id)`, closing or discarding the `Catalog` has no effect on the `Recipe`.

---

## See Also

- [`Recipe.bundle_from`](recipe.md#bundle_from). Copy a catalog declaration into a recipe.
- [`Recipe.bundle_definition`](recipe.md#bundle_definition). Record provenance for a recipe's own declaration.
- [`HandleClosedError`](../exceptions/handle-closed-error.md). Raised when using a closed catalog.
