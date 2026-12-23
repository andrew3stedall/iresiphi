# References & Literals

[Home](../README.md) · [Expressions](README.md) · **References & Literals**

> These functions write the recipe document. To write a recipe by hand, see [Values](../writing/values.md).

| Builder | Summary |
| --- | --- |
| [`lit`](#lit) | Wrap an exact Python scalar as a literal expression. |
| [`ref`](#ref) | Read a field on a source, population, output, or through a to-one relationship path. |
| [`feature`](#feature) | Reference a reusable feature declared via [`feature_declaration`](../builders/outputs-features-recipes.md#feature_declaration). |

---

## `lit`

Create a literal scalar expression from an exact Python value.

### Syntax

```python
iresiphi.build.lit(value: str | int | Decimal | datetime.date | datetime.datetime | bool | None) -> dict
```

### Arguments

- **`value`** *(required)*: Exact Python scalar (`str`, `int`, finite `decimal.Decimal`, `datetime.date`, offset-aware `datetime.datetime`, `bool`, or `None`).

### Returns

`{"op": "literal", "value": tagged(value)}`.

### Usage Notes

- Decimals preserve their exact written scale (e.g., `Decimal("10.50")` keeps `"10.50"`).
- Binary `float`, naive `datetime.datetime` (without a `tzinfo` offset), non-finite `Decimal`, and callables raise [`IresiphiError`](../exceptions/README.md#iresiphierror) (`NON_PORTABLE`) immediately via [`build.tagged`](../types/README.md#tagged). Offset-aware `datetime.datetime` values encode as `{"kind": "timestamp", "value": "..."}`.

### Example

```python
import datetime
from decimal import Decimal
from iresiphi import build as b

zero = b.lit(Decimal("0.00"))
cutoff = b.lit(datetime.date(2026, 1, 1))
label = b.lit("AUD")
missing = b.lit(None)
```

### See Also

- [`build.tagged`](../types/README.md#tagged) · [Data Types & Exact Values](../types/README.md)

---

## `ref`

Reference a field on a source, population, or grouped output, optionally traversing a named sequence of to-one [`relationship`](../builders/relationships.md#relationship) steps.

### Syntax

```python
iresiphi.build.ref(
    source: str,
    field: str,
    path: Sequence[str] = (),
) -> dict
```

### Arguments

- **`source`** *(required)*: ID of the source, [`population`](../builders/populations-and-allocation.md#population), or (inside grouped output `aggregates`) the enclosing [`output`](../builders/outputs-features-recipes.md#output).
- **`field`** *(required)*: Projected field name (or period field name on a population, or column name / `"_status"` on a grouped output).
- **`path`** *(optional, default `()`)*: Ordered sequence of to-one (`many_to_one` or `one_to_one`) relationship IDs from the output anchor to `source`.

### Returns

`{"op": "field", "source": source, "field": field, "path": list(path)}`.

### Usage Notes

- **Explicit paths only**: Competing routes between two sources are never chosen implicitly. If a field lives on a lookup target, you must specify `path=[...]` or validation fails with `INVALID_PATH`.
- **Grain safety**: You cannot follow a `one_to_many` relationship in `ref(..., path=...)` (`GRAIN_VIOLATION`); summarize finer records with [`build.aggregate`](aggregates.md#aggregate) instead.
- **Unresolved lookups**: If any relationship step along `path` is unmatched or ambiguous, `ref` evaluates to null (`None`) and marks the anchor line unresolved. This holds also when the field is read inside the calculated key of another lookup that the row reads, but not for totals over details.
- **Broadcast ownership**: Reading a field through a non-empty to-one `path` marks the resulting output column as `"broadcast"` ownership in `result.schema(...)`.

### Example

```python
from iresiphi import build as b

# Direct field on the anchor source
billed = b.ref("a", "billed")

# Field reached through a single many_to_one lookup
unit_rate = b.ref("rates", "rate", path=["a_rate"])

# Field reached through a multi-hop to-one chain (lines -> cities -> products)
product_class = b.ref("products", "class", path=["city_map", "z_product"])

# Reference an output's own column inside a grouped aggregate
line_status = b.ref("summary_by_currency", "_status")
```

### See Also

- [`build.relationship`](../builders/relationships.md#relationship) · [`build.aggregate`](aggregates.md#aggregate) · [`build.column`](../builders/outputs-features-recipes.md#column)

---

## `feature`

Reference a named reusable feature declared in the recipe's `features` list via [`build.feature_declaration`](../builders/outputs-features-recipes.md#feature_declaration).

### Syntax

```python
iresiphi.build.feature(id: str) -> dict
```

### Arguments

- **`id`** *(required)*: ID of a [`feature_declaration`](../builders/outputs-features-recipes.md#feature_declaration) in the same recipe.

### Returns

`{"op": "feature", "id": id}`.

### Usage Notes

- Referencing an undeclared feature fails validation with `MISSING_REFERENCE`.
- Features expand semantically in place at the referencing output's anchor grain.

### Example

```python
from iresiphi import build as b

features = [
    b.feature_declaration(
        "net_charge",
        b.quantize(b.multiply(b.ref("invoice", "qty"), b.ref("rates", "rate", ["inv_rate"])), 2),
    )
]

columns = [
    b.column("expected", b.feature("net_charge")),
    b.column("variance", b.subtract(b.ref("invoice", "billed"), b.feature("net_charge"))),
]
```

### See Also

- [`build.feature_declaration`](../builders/outputs-features-recipes.md#feature_declaration) · [`Catalog`](../classes/catalog.md)
