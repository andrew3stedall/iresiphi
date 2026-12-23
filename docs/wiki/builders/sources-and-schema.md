# Sources & Schema Builders

[Home](../README.md) · [Builders](README.md) · **Sources & Schema**

> These functions write the recipe document. To write a recipe by hand, see [Records and sources](../writing/records-and-sources.md).

Builders for declaring source projections, typed fields, record identity, grain, and business-key uniqueness checks.

| Builder | Summary |
| --- | --- |
| [`field`](#field) | Project one raw column or JSON pointer into a typed recipe field. |
| [`unique_key`](#unique_key) | Declare a per-line business-key uniqueness check on a source. |
| [`source`](#source) | Declare a source's projection, record identity, grain, array path, and uniqueness checks. |

---

## `field`

Declare one projected field inside a [`source`](#source) projection.

### Syntax

```python
iresiphi.build.field(
    path: str,
    data_type: dict,
    nullable: bool = False,
    header: bool = False,
) -> dict
```

### Arguments

- **`path`** *(required)*: Location of the value in the raw source:
  - For **CSV**, **XLSX**, and **SQLite**: exact column header name (e.g., `"unit_rate"`, `"OrderNo"`).
  - For **NDJSON**: the key on each line (e.g., `"id"`), or a JSON Pointer relative to the line (e.g., `"/customer/id"`).
  - For **JSON**: RFC 6901 JSON Pointer relative to each array element (e.g., `"/id"`, `"/billed"`), or relative to the document root when `header=True` (e.g., `"/supplier"`, `"/date"`).
- **`data_type`** *(required)*: One of the six scalar type descriptors from [Types Reference](../types/README.md): [`string_type()`](../types/README.md#string_type), [`int64_type()`](../types/README.md#int64_type), [`boolean_type()`](../types/README.md#boolean_type), [`date_type()`](../types/README.md#date_type), [`timestamp_type()`](../types/README.md#timestamp_type), or [`decimal_type()`](../types/README.md#decimal_type).
- **`nullable`** *(optional, default `False`)*: If `True`, null/missing values are allowed for this field. If `False`, a null value fails with `NULL_REQUIRED`.
- **`header`** *(optional, default `False`)*: For nested JSON documents with `array=...` on [`source`](#source), `header=True` reads the field from the outer document header (repeating it onto every line record) instead of inside each array element.

### Returns

A field declaration `dict`: `{"path": path, "data_type": data_type, ...}`.

### Usage Notes

- `nullable=False` and `header=False` are omitted from the built dictionary (and default to `false` in Rust).
- Source identity fields must never be null (`NULL_IDENTITY`), even if marked `nullable=True`.

### Example

```python
from iresiphi import build as b

fields = {
    "supplier": b.field("/supplier", b.string_type(), header=True),
    "invoice_date": b.field("/date", b.date_type(), header=True),
    "line_id": b.field("/id", b.string_type()),
    "billed": b.field("/billed", b.decimal_type()),
    "notes": b.field("/notes", b.string_type(), nullable=True),
}
```

### See Also

- [`source`](#source) · [Data Types & Exact Values](../types/README.md) · [`build.ref`](../expressions/references-and-literals.md#ref)

---

## `unique_key`

Declare a business-key uniqueness check on a [`source`](#source).

### Syntax

```python
iresiphi.build.unique_key(
    id: str,
    keys: Sequence[str],
) -> dict
```

### Arguments

- **`id`** *(required)*: Unique identifier for this check within the source (must be non-empty and unique among the source's `unique` checks).
- **`keys`** *(required)*: Non-empty sequence of distinct projected field names declared on the same source.

### Returns

`{"id": id, "keys": list(keys)}`.

### Usage Notes

- Unlike `identity` (where duplicate identities **fail** the run with `DUPLICATE_IDENTITY`), a `unique_key` check **does not fail the run**. Instead, every record sharing a non-null key tuple with another record in the same source is flagged per line with `_status == "duplicate"`, emits a `DUPLICATE_BUSINESS_KEY` diagnostic, and the run records one duplicate evidence record per clashing group, read with `result.evidence("duplicate")`.
- Records where any component of `keys` is null are not flagged as duplicate by that check.
- Decimal and integer key components are compared by canonical value (so `"10.0"` and `"10.00"` match).

### Example

```python
from iresiphi import build as b

invoice_lines = b.source(
    "invoice",
    {
        "line_id": b.field("line_id", b.string_type()),
        "shipment_id": b.field("shipment_id", b.string_type()),
        "charge_type": b.field("charge_type", b.string_type()),
        "billed": b.field("billed", b.decimal_type()),
    },
    identity=["line_id"],
    unique=[b.unique_key("shipment_charge_once", ["shipment_id", "charge_type"])],
)
```

### See Also

- [`source`](#source) · [`RunResult.evidence`](../classes/run-result.md#evidence) · [Common Error Codes](../exceptions/README.md#common-error-codes)

---

## `source`

Declare a dataset source: its projected fields, unique record identity, business grain, optional JSON record array path, and optional uniqueness checks.

### Syntax

```python
iresiphi.build.source(
    id: str,
    fields: Mapping[str, dict],
    identity: Sequence[str],
    grain: Sequence[str] | None = None,
    array: str | None = None,
    unique: Sequence[dict] = (),
) -> dict
```

### Arguments

- **`id`** *(required)*: Unique declaration identifier across the recipe's sources, relationships, features, and outputs.
- **`fields`** *(required)*: Mapping of recipe field names (`str`) to [`field`](#field) dicts.
- **`identity`** *(required)*: Non-empty sequence of projected field names that uniquely identify each physical record in this source. Duplicate or null identity values fail the run (`DUPLICATE_IDENTITY` / `NULL_IDENTITY`).
- **`grain`** *(optional, default `identity`)*: Sequence of projected field names describing the business grain of one record (for example, `identity=["rate_id"]` vs. `grain=["supplier", "item", "start"]`, or a coarse target's `grain=["Territory", "Period"]` used as an [`allocation`](populations-and-allocation.md#allocation) `partition`). Defaults to `identity`.
- **`array`** *(optional, default `None`)*: For JSON documents whose records live inside a nested array (e.g., `{"supplier": "A", "lines": [...]}`), the RFC 6901 JSON Pointer to that array (e.g., `"/lines"`). Use `""` when the document is the array. Omit for NDJSON, CSV, XLSX, and SQLite sources.
- **`unique`** *(optional, default `()`)*: Sequence of [`unique_key`](#unique_key) checks to evaluate per line.

### Returns

A source declaration `dict`:
`{"id": id, "projection": {"fields": ..., ...}, "identity": [...], "grain": [...], ...}`.

### Usage Notes

- Keep raw source field names in `field(path=...)` and give them clean recipe field names in the `fields` mapping; this lets you compare multiple suppliers with different schemas without pre-transforming their files.
- Sources carry **no file paths or adapter types**. Those live exclusively in runtime [`build.binding`](runtime-bindings-policy.md#binding) so the same recipe can be rebound to new files or formats without changing [`Recipe.hash`](../classes/recipe.md#hash).

### Example

```python
from iresiphi import build as b

# Nested JSON invoice with header fields + line array
supplier_a = b.source(
    "a",
    {
        "supplier": b.field("/supplier", b.string_type(), header=True),
        "invoice": b.field("/invoice", b.string_type(), header=True),
        "date": b.field("/date", b.date_type(), header=True),
        "id": b.field("/id", b.string_type()),
        "raw": b.field("/item", b.string_type()),
        "quantity": b.field("/quantity", b.decimal_type()),
        "billed": b.field("/billed", b.decimal_type()),
    },
    identity=["supplier", "invoice", "id"],
    array="/lines",
)

# Tabular CSV/XLSX/SQLite rate card where identity != grain
rates = b.source(
    "rates",
    {
        "id": b.field("id", b.string_type()),
        "supplier": b.field("supplier", b.string_type()),
        "item": b.field("item", b.string_type()),
        "rate": b.field("rate", b.decimal_type()),
        "start": b.field("start", b.date_type()),
        "end": b.field("end", b.date_type(), nullable=True),
    },
    identity=["id"],
    grain=["supplier", "item", "start"],
)
```

### See Also

- [`field`](#field) · [`unique_key`](#unique_key) · [`relationship`](relationships.md#relationship) · [`binding`](runtime-bindings-policy.md#binding) · [`recipe`](outputs-features-recipes.md#recipe)
