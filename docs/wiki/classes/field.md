# `Field`

[Home](../README.md) · [Classes](README.md) · **`Field`**

Descriptor class representing one typed column or JSON pointer declared on a [`Record`](record.md) subclass.

You normally create `Field` instances using the top-level helper functions (`rsp.text()`, `rsp.decimal()`, `rsp.integer()`, `rsp.boolean()`, `rsp.date()`, `rsp.timestamp()`, `rsp.month()`, and `rsp.period()`) rather than calling `Field(...)` directly.

---

## Constructor & Helper Functions

### `Field(kind, path=None, nullable=False, month=False)`

```python
iresiphi.Field(
    kind: str,
    path: str | None = None,
    nullable: bool = False,
    month: bool = False,
) -> Field
```

#### Arguments

| Parameter | Type | Default | Description |
| --- | --- | --- | --- |
| `kind` | `str` | *(required)* | Format type name: `"string"`, `"decimal"`, `"int64"`, `"boolean"`, `"date"`, or `"timestamp"`. |
| `path` | `str \| None` | `None` | Source column name (for CSV, XLSX, SQLite, Parquet, Arrow, PostgreSQL, or Snowflake) or JSON pointer (for JSON/NDJSON, e.g. `"/customer/id"`) when it differs from the Python attribute name. |
| `nullable` | `bool` | `False` | Whether missing (`None`) values are allowed in input data. When `False`, a missing value in a source file fails the run (`NULL_REQUIRED`). |
| `month` | `bool` | `False` | Marks this field as the period column (`rsp.month()` or `rsp.period()`) of a [`population()`](../writing/populations-and-shares.md#population) record. |

### Recommended Field Helpers

| Helper | Equivalent `Field(...)` | Python Value Type |
| --- | --- | --- |
| `rsp.text(path=None, nullable=False)` | `Field("string", path, nullable)` | `str` (or `None`) |
| `rsp.decimal(path=None, nullable=False)` | `Field("decimal", path, nullable)` | `decimal.Decimal` (or `None`) |
| `rsp.integer(path=None, nullable=False)` | `Field("int64", path, nullable)` | `int` (or `None`) |
| `rsp.boolean(path=None, nullable=False)` | `Field("boolean", path, nullable)` | `bool` (or `None`) |
| `rsp.date(path=None, nullable=False)` | `Field("date", path, nullable)` | `datetime.date` (or `None`) |
| `rsp.timestamp(path=None, nullable=False)` | `Field("timestamp", path, nullable)` | `str` (UTC RFC 3339, or `None`) |
| `rsp.month()` | `Field("string", month=True)` | `str` (`"YYYY-MM"`) |
| `rsp.period()` | `Field("string", month=True)` | `str` (period key for any calendar) |

---

## Attributes

| Attribute | Type | Description |
| --- | --- | --- |
| `name` | `str` | Python attribute name assigned by `__set_name__` when attached to a [`Record`](record.md) subclass (empty string `""` before attachment). |
| `kind` | `str` | Underlying format type name (`"string"`, `"decimal"`, `"int64"`, `"boolean"`, `"date"`, or `"timestamp"`). |
| `path` | `str \| None` | Explicit source column name or JSON pointer, or `None` to default to its attribute name on the `Record` (after `"/"` for JSON sources with `array=`). |
| `nullable` | `bool` | `True` if missing values are permitted; `False` otherwise. |
| `month` | `bool` | `True` for a [`rsp.month()`](../writing/populations-and-shares.md#month) or [`rsp.period()`](../writing/populations-and-shares.md#other-calendars-and-graduated-charges) population period field. |

---

## Descriptor Protocol

| Method | Signature | Description |
| --- | --- | --- |
| `__set_name__` | `field.__set_name__(owner, name)` | Called automatically by Python when the `Record` class is created. Records `self.name = name` and rejects reserved names. |
| `__get__` | `field.__get__(rows, owner)` | Returns `self` (`Field`) when accessed on the class (`Order.qty`), or an [`Expr`](expr.md) bound to `rows` when accessed on a row handle (`orders.qty`). |

---

## Example

```python
import iresiphi as rsp


class InvoiceLine(rsp.Record, identity="line_id"):
    line_id = rsp.text(path="Line ID")
    lookup_code = rsp.text(path="lookup")  # avoids reserved attribute name "lookup"
    amount = rsp.decimal()
    note = rsp.text(nullable=True)


# Accessing on the class returns the Field descriptor:
print(InvoiceLine.line_id.name, InvoiceLine.line_id.kind, InvoiceLine.line_id.path)

# Accessing on a source handle returns an Expr:
lines = rsp.source("lines", InvoiceLine)
expr = lines.amount * 2
print(type(expr).__name__, expr)
```

---

## Edge Cases & Gotchas

- **Reserved attribute names**: Naming a field `lookup`, `details`, or anything starting with `_` raises `TypeError` during class definition, because row handles reserve those names. Give the Python attribute another name and pass `path="lookup"` (or override per source with `source(..., fields={"attr": "col"})`).
- **One field for each name**: Giving one `Field` object two names, as in `per_kg = minimum = rsp.decimal()`, raises `TypeError` during class definition, because a field reads one column. Call `rsp.decimal()` once for each. Two `Record` classes may share a `Field`, under the same name or another; its `name` attribute is then the last one it was given.
- **Missing parentheses**: `rate = rsp.decimal` raises `TypeError` during class definition; write `rate = rsp.decimal()`.
- **Using `MyRecord.field` instead of `rows.field`**: Accessing a field on the class returns a `Field`, not an [`Expr`](expr.md). Passing a `Field` into an expression or `on={...}` raises `TypeError` (`<name> is read from the record class; read it from rows, which source() and .lookup() return`).
- **Per-source `fields=` overrides `Field.path`**: When two files share the same `Record` class with different column headers, pass `fields={"amount": "Total Amount"}` to [`source()`](../writing/records-and-sources.md#source). Precedence is: `source(..., header= / fields= / nested=)` → `Field.path` → the field's attribute name on that `Record` class (prefixed with `"/"` for JSON arrays). An empty pointer `""` counts as given and reads the JSON element itself, as for each value of `["INV-1", "INV-2"]`.
- **CSV empty cells and `nullable`**: In CSV files, an empty cell is `None` for non-text fields (which fails if `nullable=False`), but is the empty string `""` for `rsp.text()` fields unless `""` is listed in `rsp.csv(..., null_tokens=[...])`.
- **`nullable=False` on `identity` fields**: An identity field can never be null in source data (`NULL_IDENTITY`), even if declared `nullable=True`.

---

## See Also

- [`Record`](record.md). Declaring schemas with `Field`.
- [`Expr`](expr.md). Expressions returned when reading a `Field` from rows.
- [Records and Sources](../writing/records-and-sources.md#fields). Field declarations and path mapping examples.
- [Data Types & Exact Values](../types/README.md). Exact scalar domains and type rules.
