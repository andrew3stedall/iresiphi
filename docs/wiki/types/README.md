# Data Types & Exact Values

[Home](../README.md) · [All Symbols (A–Z)](../all-symbols.md) · [Writing a Recipe](../writing/README.md) · [Classes](../classes/README.md) · [Functions](../functions/README.md) · [Builders](../builders/README.md) · [Expressions](../expressions/README.md) · **Types** · [Exceptions](../exceptions/README.md)

Iresiphi uses **six exact scalar types** plus null. Binary floating point (`float`) cannot represent exact decimal values.

---

## Type Mapping Summary

| Builder (`iresiphi.build`) | Recipe Type JSON | Tagged Value JSON | Python Scalar Type | Notes |
| --- | --- | --- | --- | --- |
| [`string_type()`](#string_type) | `{"kind": "string"}` | `{"kind": "string", "value": "abc"}` | `str` | UTF-8 text. |
| [`int64_type()`](#int64_type) | `{"kind": "int64"}` | `{"kind": "int64", "value": "42"}` | `int` | Signed 64-bit integer (`-2**63` to `2**63 - 1`), transported as decimal text to avoid JSON precision loss. |
| [`decimal_type()`](#decimal_type) | `{"kind": "decimal"}` | `{"kind": "decimal", "value": "12.50"}` | `decimal.Decimal` | Exact base-10 decimal up to **38 digits**; preserves written scale. |
| [`date_type()`](#date_type) | `{"kind": "date"}` | `{"kind": "date", "value": "2026-11-12"}` | `datetime.date` | Business-local ISO-8601 calendar date (`YYYY-MM-DD`). No timezone conversion. |
| [`timestamp_type()`](#timestamp_type) | `{"kind": "timestamp"}` | `{"kind": "timestamp", "value": "2024-02-29T12:00:00.123456789Z"}` | `str` | UTC RFC 3339 text preserves nanosecond precision. |
| [`boolean_type()`](#boolean_type) | `{"kind": "boolean"}` | `{"kind": "boolean", "value": true}` | `bool` | `True` or `False`. |
| *(Null)* | *(nullable field)* | `{"kind": "null"}` | `None` | Supported when a field is `nullable=True` or from unresolved lookups. |

---

## Type Constructors (`iresiphi.build`)

Used in [`build.field`](../builders/sources-and-schema.md#field) and [`build.cast`](../expressions/arithmetic-and-precision.md#cast).

### `string_type`

```python
iresiphi.build.string_type() -> dict
```

Returns `{"kind": "string"}`.

#### Example

```python
from iresiphi import build as b

b.field("customer_id", b.string_type())
```

---

### `int64_type`

```python
iresiphi.build.int64_type() -> dict
```

Returns `{"kind": "int64"}`.

#### Usage Notes

- Arithmetic overflow on `int64` values fails with `ARITHMETIC_OVERFLOW` rather than wrapping silently.

#### Example

```python
from iresiphi import build as b

b.field("share", b.int64_type())
```

---

### `boolean_type`

```python
iresiphi.build.boolean_type() -> dict
```

Returns `{"kind": "boolean"}`.

#### Example

```python
from iresiphi import build as b

b.field("is_open", b.boolean_type())
```

---

### `date_type`

```python
iresiphi.build.date_type() -> dict
```

Returns `{"kind": "date"}`.

#### Usage Notes

- Dates are business-local ISO-8601 `YYYY-MM-DD` dates (`0001-01-01` through `9999-12-31`).
- Used by [`build.validity`](../builders/relationships.md#validity), [`build.period_match`](../builders/relationships.md#period_match), and [`build.valid_on`](../expressions/comparison-and-logic.md#valid_on).

#### Example

```python
from iresiphi import build as b

b.field("invoice_date", b.date_type(), nullable=True)
```

---

### `timestamp_type`

```python
iresiphi.build.timestamp_type() -> dict
```

Returns `{"kind": "timestamp"}`.

#### Usage Notes

- Timestamps are stored as UTC instants (`0001-01-01T00:00:00Z` through `9999-12-31T23:59:59.999999999Z`) and materialized in Python as canonical UTC RFC 3339 strings.
- Offset-aware `datetime.datetime` values are accepted by `build.tagged` and `build.lit`; naive `datetime.datetime` values are rejected with `NON_PORTABLE`.
- Sources with offset-free timestamps require an explicit `timezone` in their binding settings.

#### Example

```python
from iresiphi import build as b

b.field("created_at", b.timestamp_type())
```

---

### `decimal_type`

```python
iresiphi.build.decimal_type() -> dict
```

Returns `{"kind": "decimal"}`.

#### Usage Notes

- Exact base-10 arithmetic up to 38 significant digits. Exceeding 38 digits raises `PRECISION_OVERFLOW` or `ARITHMETIC_OVERFLOW`; use [`build.quantize`](../expressions/arithmetic-and-precision.md#quantize) to round intermediate products explicitly.
- Unlike SQL `DECIMAL(p, s)`, a `decimal` field does not silently rescale values on read; each value keeps its own scale until explicitly quantized.
- A file has to write the number out. One with an exponent, such as `1.5E2` or the `1e-05` that Python's `json` writes for a small float, fails with `INVALID_DECIMAL`. Only a number cell in an XLSX file may be stored that way, because Excel decides how it is written.

#### Example

```python
from iresiphi import build as b

b.field("unit_rate", b.decimal_type())
```

---

## Tagged Exact Value Helpers

### `tagged`

Convert an exact Python scalar into its portable tagged transport dictionary.

#### Syntax

```python
iresiphi.build.tagged(value: str | int | Decimal | datetime.date | datetime.datetime | bool | None) -> dict
```

#### Arguments

- **`value`** *(required)*: One of `None`, `bool`, `int`, `str`, `decimal.Decimal` (finite only), `datetime.date`, or an offset-aware `datetime.datetime`.

#### Returns

A tagged dictionary: `{"kind": "null"}` or `{"kind": <kind>, "value": <encoded>}`.

#### Usage Notes

- **Rejected types** raise [`IresiphiError`](../exceptions/README.md#iresiphierror) (`code="NON_PORTABLE"`, `phase="portability"`):
  - `float`: binary floating point cannot carry exact decimals; pass `decimal.Decimal("...")`.
  - A naive `datetime.datetime`: requires an explicit UTC offset.
  - `Decimal("NaN")`, `Decimal("Infinity")`, `Decimal("-Infinity")`: non-finite decimals are not values.
  - Callables and arbitrary objects: host-only objects cannot be saved or executed portably.
- Inverse of [`iresiphi.from_tagged`](../functions/README.md#from_tagged).
- Called automatically by [`build.lit`](../expressions/references-and-literals.md#lit).

#### Example

```python
import datetime
from decimal import Decimal
import iresiphi
from iresiphi import build as b

t = b.tagged(Decimal("12.50"))
assert t == {"kind": "decimal", "value": "12.50"}
assert iresiphi.from_tagged(t) == Decimal("12.50")

assert b.tagged(datetime.date(2026, 11, 12)) == {"kind": "date", "value": "2026-11-12"}
assert b.tagged(None) == {"kind": "null"}
```

---

## See Also

- [`build.lit`](../expressions/references-and-literals.md#lit). Create literal expressions from Python values.
- [`iresiphi.from_tagged`](../functions/README.md#from_tagged). Convert tagged values back to Python scalars.
- [`build.cast`](../expressions/arithmetic-and-precision.md#cast). Cast between Iresiphi types in expressions.
- [`build.quantize`](../expressions/arithmetic-and-precision.md#quantize). Explicit decimal rounding.
