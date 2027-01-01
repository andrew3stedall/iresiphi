# Arithmetic, Rounding & Casting

[Home](../README.md) · [Expressions](README.md) · **Arithmetic & Precision**

> These functions write the recipe document. To write a recipe by hand, see [Values](../writing/values.md).

| Builder | Summary |
| --- | --- |
| [`add`](#add) | Exact integer or decimal addition (`left + right`). |
| [`subtract`](#subtract) | Exact integer or decimal subtraction (`left - right`). |
| [`multiply`](#multiply) | Exact integer or decimal multiplication (`left * right`). |
| [`divide`](#divide) | The exact quotient (`left / right`) as a decimal, rounded once to a declared scale. |
| [`quantize`](#quantize) | Explicit decimal rounding to a target scale and rounding mode. |
| [`cast`](#cast) | Explicit scalar type conversion. |

---

## `add`

Add two expressions of the same numeric type (`int64` + `int64` or `decimal` + `decimal`).

### Syntax

```python
iresiphi.build.add(left: dict, right: dict) -> dict
```

### Arguments

- **`left`** *(required)*: Numeric expression (`int64` or `decimal`).
- **`right`** *(required)*: Numeric expression of the **same** type as `left`.

### Returns

`{"op": "add", "left": left, "right": right}`.

### Usage Notes

- Returns null if either operand is null.
- Mixed `int64` and `decimal` fails with `TYPE_MISMATCH`; convert first with [`cast`](#cast).
- Decimal results use the maximum scale of the two operands; overflow beyond 38 digits (or 64-bit integer bounds) fails with `ARITHMETIC_OVERFLOW`.

### Example

```python
from iresiphi import build as b

total_charge = b.add(b.ref("invoice", "base_charge"), b.ref("invoice", "fuel_surcharge"))
```

### See Also

- [`subtract`](#subtract) · [`multiply`](#multiply) · [`cast`](#cast)

---

## `subtract`

Subtract `right` from `left` (`left - right`) for matching numeric types (`int64` or `decimal`).

### Syntax

```python
iresiphi.build.subtract(left: dict, right: dict) -> dict
```

### Arguments

- **`left`** *(required)*: Numeric expression (`int64` or `decimal`).
- **`right`** *(required)*: Numeric expression of the same type as `left`.

### Returns

`{"op": "subtract", "left": left, "right": right}`.

### Usage Notes

- Returns null if either operand is null.
- Overflow raises `ARITHMETIC_OVERFLOW`.

### Example

```python
from iresiphi import build as b

variance = b.subtract(b.ref("a", "billed"), b.feature("expected_charge"))
```

### See Also

- [`add`](#add) · [`multiply`](#multiply) · [`quantize`](#quantize)

---

## `multiply`

Multiply two expressions of the same numeric type (`int64` or `decimal`).

### Syntax

```python
iresiphi.build.multiply(left: dict, right: dict) -> dict
```

### Arguments

- **`left`** *(required)*: Numeric expression (`int64` or `decimal`).
- **`right`** *(required)*: Numeric expression of the same type as `left`.

### Returns

`{"op": "multiply", "left": left, "right": right}`.

### Usage Notes

- Returns null if either operand is null.
- Exact decimal multiplication adds the scales of both operands (e.g., scale `3` × scale `4` = scale `7`). Wrap with [`quantize`](#quantize) to round money or totals to an explicit scale and avoid exceeding the 38-digit limit (`ARITHMETIC_OVERFLOW` / `PRECISION_OVERFLOW`).

### Example

```python
from iresiphi import build as b

raw_expected = b.multiply(
    b.ref("invoice", "chargeable_kg"),
    b.ref("rates", "rate", path=["invoice_rate"]),
)
expected_cents = b.quantize(raw_expected, scale=2)
```

### See Also

- [`quantize`](#quantize) · [`add`](#add) · [`subtract`](#subtract)

---

## `divide`

Divide one expression by another of the same numeric type (`int64` or `decimal`). The result is always a `decimal`.

### Syntax

```python
iresiphi.build.divide(
    left: dict,
    right: dict,
    scale: int,
    rounding: str = "half_even",
    on_zero: str = "error",
) -> dict
```

### Arguments

- **`left`** *(required)*: Numeric expression to divide.
- **`right`** *(required)*: Numeric expression of the same type to divide it by.
- **`scale`** *(required)*: Number of decimal places to keep (`0` to `38`). There is no default, because most quotients never end.
- **`rounding`** *(optional, default `"half_even"`)*: A rounding mode of [`quantize`](#quantize).
- **`on_zero`** *(optional, default `"error"`)*: What dividing by zero gives. `"error"` fails the run with `DIVISION_BY_ZERO` and names the record; `"null"` gives null and leaves the row's `_status` as it was.

### Returns

`{"op": "divide", "left": left, "right": right, "scale": scale, "rounding": rounding, "on_zero": on_zero}`.

### Usage Notes

- Returns null if either operand is null, even when the other is zero.
- The exact quotient is rounded once. `1.2451 / 1` at scale `2` is `1.25`.
- A quotient belongs to the row when its numerator does. A looked-up fee divided by a line's quantity is still context, and cannot be summed.
- A result of more than 38 digits fails with `ARITHMETIC_OVERFLOW`.

### Example

```python
from iresiphi import build as b

unit_price = b.divide(b.ref("invoice", "charge"), b.ref("invoice", "quantity"), scale=4, on_zero="null")
```

### See Also

- [`quantize`](#quantize) · [`multiply`](#multiply) · [`build.allocation`](../builders/populations-and-allocation.md#allocation), which shares a total out without losing a cent

---

## `quantize`

Round a [`decimal_type`](../types/README.md#decimal_type) expression to an explicit number of decimal places using a named rounding mode.

### Syntax

```python
iresiphi.build.quantize(
    expr: dict,
    scale: int,
    rounding: str = "half_even",
) -> dict
```

### Arguments

- **`expr`** *(required)*: A `decimal` expression.
- **`scale`** *(required)*: Non-negative integer number of decimal places (`0` to `38`).
- **`rounding`** *(optional, default `"half_even"`)*: Rounding mode:
  - `"half_even"` *(default)*: banker's rounding (ties to even digit).
  - `"toward_zero"`: truncate fractional digits past `scale`.
  - `"ceiling"`: round toward $+\infty$.
  - `"away_from_zero"`: round ties and non-zero remainders away from zero, so `0.121` becomes `0.13` at scale `2`. This is not ordinary commercial rounding.
  - `"half_away_from_zero"`: round to the nearest, with ties away from zero, so `0.121` becomes `0.12`, `0.125` becomes `0.13` and `-0.125` becomes `-0.13`. This is ordinary commercial rounding, and what Excel's `ROUND` does.

### Returns

`{"op": "quantize", "expr": expr, "scale": scale, "rounding": rounding}`.

### Usage Notes

- Returns null if `expr` evaluates to null.
- Preserves trailing zeros up to `scale` (e.g., `Decimal("10")` quantized to scale `2` produces `Decimal("10.00")`).
- Non-decimal input fails static validation with `TYPE_MISMATCH`.

### Example

```python
from decimal import Decimal
from iresiphi import build as b

# Round expected charge to 2 decimal places (banker's rounding)
expected = b.quantize(
    b.multiply(b.ref("a", "quantity"), b.ref("rates", "rate", path=["a_rate"])),
    scale=2,
    rounding="half_even",
)

# Round chargeable weight up to whole kilograms
billed_kg = b.quantize(b.ref("invoice", "actual_kg"), scale=0, rounding="ceiling")
```

### See Also

- [`multiply`](#multiply) · [`decimal_type`](../types/README.md#decimal_type) · [`build.allocation`](../builders/populations-and-allocation.md#allocation)

---

## `cast`

Explicitly convert an expression to a target scalar type.

### Syntax

```python
iresiphi.build.cast(expr: dict, data_type: dict) -> dict
```

### Arguments

- **`expr`** *(required)*: Any scalar expression.
- **`data_type`** *(required)*: Target type descriptor from [Data Types](../types/README.md): [`string_type()`](../types/README.md#string_type), [`int64_type()`](../types/README.md#int64_type), [`decimal_type()`](../types/README.md#decimal_type), [`date_type()`](../types/README.md#date_type), [`timestamp_type()`](../types/README.md#timestamp_type), or [`boolean_type()`](../types/README.md#boolean_type).

### Returns

`{"op": "cast", "expr": expr, "data_type": data_type}`.

### Supported Conversions

| Target Type | Accepted Input Types & Rules |
| --- | --- |
| `string` | Any scalar type (`string`, `date`, `timestamp`, `int64`, `decimal`, and `boolean` formatted as `"true"` or `"false"`). |
| `int64` | `int64`, valid integer `string`, or **exact** whole-number `decimal` (fractional decimals fail with `INVALID_CAST`; out-of-range fails with `ARITHMETIC_OVERFLOW`). |
| `decimal` | `decimal`, `int64`, or valid decimal `string` (overflow fails with `ARITHMETIC_OVERFLOW`, invalid syntax with `INVALID_CAST`). |
| `date` | `date`, or strict ISO `YYYY-MM-DD` `string` (`INVALID_CAST` otherwise). To convert a `timestamp` to a `date` in an explicit time zone, use [`build.to_date`](dates.md#timestamps-and-date-parts). |
| `timestamp` | `timestamp`, or RFC 3339 `string` with explicit offset or `Z` (`INVALID_CAST` otherwise). To convert a `date` or offset-free `string` with a time zone, use [`build.to_timestamp`](dates.md#timestamps-and-date-parts). |
| `boolean` | `boolean`, or `string` strictly equal to `"true"` or `"false"` (`INVALID_CAST` otherwise). |

### Usage Notes

- Casting null to any type returns null.
- Unlike SQL casts that silently truncate decimals to integers, `cast(decimal, int64_type())` rejects non-integer decimals with `INVALID_CAST`; call [`quantize(..., scale=0)`](#quantize) first if you want explicit rounding.

### Example

```python
from iresiphi import build as b

# Promote an int64 count to decimal before multiplying by a decimal rate
qty_decimal = b.cast(b.ref("orders", "units"), b.decimal_type())
charge = b.multiply(qty_decimal, b.ref("rates", "unit_rate", path=["order_rate"]))

# Parse an ISO date stored in a string column
parsed_date = b.cast(b.ref("raw_events", "event_date_str"), b.date_type())
```

### See Also

- [Data Types & Exact Values](../types/README.md) · [`quantize`](#quantize)
