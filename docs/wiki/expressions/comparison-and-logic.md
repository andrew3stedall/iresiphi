# Comparison, Logic, Nulls & Date Validity

[Home](../README.md) · [Expressions](README.md) · **Comparison & Logic**

> These functions write the recipe document. To write a recipe by hand, see [Values](../writing/values.md).

| Builder | Summary |
| --- | --- |
| [`equal`](#equal) | Exact equality comparison (`left == right`). |
| [`less`](#less) | Strict less-than comparison (`left < right`). |
| [`less_equal`](#less_equal) | Less-than-or-equal comparison (`left <= right`). |
| [`and_`](#and_) | Three-valued logical AND. |
| [`or_`](#or_) | Three-valued logical OR. |
| [`not_`](#not_) | Three-valued logical NOT. |
| [`is_null`](#is_null) | Return `True` if `expr` is null, else `False`. |
| [`coalesce`](#coalesce) | Return the first non-null expression value. |
| [`case`](#case) | Conditional expression (`if condition then ... else ...`). |
| [`valid_on`](#valid_on) | Half-open date validity predicate (`valid_from <= date < valid_to`). |

---

## `equal`

Compare two expressions of the same type for equality.

### Syntax

```python
iresiphi.build.equal(left: dict, right: dict) -> dict
```

### Arguments

- **`left`**, **`right`** *(required)*: Expressions of identical scalar type (`string`, `int64`, `decimal`, `date`, or `boolean`).

### Returns

`{"op": "equal", "left": left, "right": right}` (evaluates to `boolean` or null).

### Usage Notes

- Returns null if either operand is null (never `True` for `null == null`; use [`is_null`](#is_null) for null checks).
- Decimals are compared by mathematical value (`Decimal("10.0")` equals `Decimal("10.00")`).

### Example

```python
from iresiphi import build as b

is_north = b.equal(b.ref("customers", "SalesArea"), b.lit("North"))
```

### See Also

- [`less`](#less) · [`less_equal`](#less_equal) · [`not_`](#not_) · [`is_null`](#is_null)

---

## `less`

Compare `left < right` for two expressions of the same type.

### Syntax

```python
iresiphi.build.less(left: dict, right: dict) -> dict
```

### Arguments

- **`left`**, **`right`** *(required)*: Expressions of identical scalar type.

### Returns

`{"op": "less", "left": left, "right": right}` (evaluates to `boolean` or null).

### Usage Notes

- Returns null if either operand is null.
- Dates compare chronologically; strings compare lexicographically by UTF-8 code point; decimals compare by numeric value.
- Express `a > b` as `b.less(b, a)` and `a >= b` as `b.less_equal(b, a)`.

### Example

```python
from decimal import Decimal
from iresiphi import build as b

# Flag lines where billed > expected (i.e. expected < billed)
overbilled = b.less(b.feature("expected"), b.ref("invoice", "billed"))
```

### See Also

- [`less_equal`](#less_equal) · [`equal`](#equal)

---

## `less_equal`

Compare `left <= right` for two expressions of the same type.

### Syntax

```python
iresiphi.build.less_equal(left: dict, right: dict) -> dict
```

### Arguments

- **`left`**, **`right`** *(required)*: Expressions of identical scalar type.

### Returns

`{"op": "less_equal", "left": left, "right": right}` (evaluates to `boolean` or null).

### Usage Notes

- Returns null if either operand is null.

### Example

```python
import datetime
from iresiphi import build as b

# Orders booked on or after 2026-01-01
in_2026 = b.less_equal(b.lit(datetime.date(2026, 1, 1)), b.ref("orders", "booked"))
```

### See Also

- [`less`](#less) · [`equal`](#equal) · [`valid_on`](#valid_on)

---

## `and_`

Three-valued logical AND of two Boolean expressions.

### Syntax

```python
iresiphi.build.and_(left: dict, right: dict) -> dict
```

### Arguments

- **`left`**, **`right`** *(required)*: Boolean expressions.

### Returns

`{"op": "and", "left": left, "right": right}`.

### Usage Notes

- Follows SQL three-valued logic:
  - `False AND null` → `False`
  - `True AND null` → `null`
  - `True AND True` → `True`

### Example

```python
import datetime
from iresiphi import build as b

eligibility = b.and_(
    b.ref("orders", "open"),
    b.less_equal(b.lit(datetime.date(2026, 1, 1)), b.ref("orders", "booked")),
)
```

### See Also

- [`or_`](#or_) · [`not_`](#not_)

---

## `or_`

Three-valued logical OR of two Boolean expressions.

### Syntax

```python
iresiphi.build.or_(left: dict, right: dict) -> dict
```

### Arguments

- **`left`**, **`right`** *(required)*: Boolean expressions.

### Returns

`{"op": "or", "left": left, "right": right}`.

### Usage Notes

- Follows SQL three-valued logic:
  - `True OR null` → `True`
  - `False OR null` → `null`
  - `False OR False` → `False`

### Example

```python
from iresiphi import build as b

priority_region = b.or_(
    b.equal(b.ref("customers", "SalesArea"), b.lit("North")),
    b.equal(b.ref("customers", "SalesArea"), b.lit("South")),
)
```

### See Also

- [`and_`](#and_) · [`not_`](#not_)

---

## `not_`

Three-valued logical negation of a Boolean expression.

### Syntax

```python
iresiphi.build.not_(expr: dict) -> dict
```

### Arguments

- **`expr`** *(required)*: A Boolean expression.

### Returns

`{"op": "not", "expr": expr}`.

### Usage Notes

- `not_(True)` → `False`; `not_(False)` → `True`; `not_(null)` → `null`.
- Use `b.not_(b.equal(a, b))` for inequality (`a != b`).

### Example

```python
from iresiphi import build as b

not_cancelled = b.not_(b.equal(b.ref("orders", "state"), b.lit("CANCELLED")))
```

### See Also

- [`and_`](#and_) · [`or_`](#or_) · [`equal`](#equal)

---

## `is_null`

Test whether an expression evaluates to null.

### Syntax

```python
iresiphi.build.is_null(expr: dict) -> dict
```

### Arguments

- **`expr`** *(required)*: Any scalar expression.

### Returns

`{"op": "is_null", "expr": expr}` (always returns `True` or `False`, never null).

### Example

```python
from iresiphi import build as b

has_rate = b.not_(b.is_null(b.ref("rates", "rate", path=["a_rate"])))
```

### See Also

- [`coalesce`](#coalesce) · [`case`](#case)

---

## `coalesce`

Return the first non-null value from a sequence of same-typed expressions, or null if all evaluate to null.

### Syntax

```python
iresiphi.build.coalesce(*values: dict) -> dict
```

### Arguments

- **`*values`** *(required)*: One or more expressions of compatible scalar type.

### Returns

`{"op": "coalesce", "values": list(values)}`.

### Usage Notes

- Decimal branches preserve their own individual scales (no implicit rescaling).
- All branches are statically type-checked.

### Example

```python
from decimal import Decimal
from iresiphi import build as b

# Fall back to 0.00 when a nullable surcharge is absent
surcharge = b.coalesce(b.ref("invoice", "fuel_surcharge"), b.lit(Decimal("0.00")))
```

### See Also

- [`is_null`](#is_null) · [`case`](#case)

---

## `case`

Evaluate a conditional branch: returns `then` when `condition` is `True`, otherwise returns `otherwise` (including when `condition` is `False` or null).

### Syntax

```python
iresiphi.build.case(condition: dict, then: dict, otherwise: dict) -> dict
```

### Arguments

- **`condition`** *(required)*: Boolean expression.
- **`then`** *(required)*: Result expression when `condition` evaluates to `True`.
- **`otherwise`** *(required)*: Result expression when `condition` evaluates to `False` or null. Must have the same type as `then`.

### Returns

`{"op": "case", "condition": condition, "then": then, "otherwise": otherwise}`.

### Usage Notes

- Both `then` and `otherwise` are statically type-checked even if only one branch executes at runtime.
- Decimal branches preserve their own scales.
- Nest `case(...)` inside `otherwise` for multi-branch `CASE WHEN ... WHEN ... ELSE ...` logic.

### Example

```python
from decimal import Decimal
from iresiphi import build as b

band = b.case(
    b.less(b.ref("invoice", "billed"), b.lit(Decimal("100.00"))),
    b.lit("small"),
    b.case(
        b.less(b.ref("invoice", "billed"), b.lit(Decimal("1000.00"))),
        b.lit("medium"),
        b.lit("large"),
    ),
)
```

### See Also

- [`coalesce`](#coalesce) · [`is_null`](#is_null)

---

## `valid_on`

Scalar half-open date or timestamp validity predicate: evaluates `valid_from <= date < valid_to`, where a null `valid_to` means an open-ended upper bound (`valid_from <= date`).

### Syntax

```python
iresiphi.build.valid_on(
    date: dict,
    valid_from: dict,
    valid_to: dict,
) -> dict
```

### Arguments

- **`date`** *(required)*: [`date_type`](../types/README.md#date_type) or [`timestamp_type`](../types/README.md#timestamp_type) expression being tested.
- **`valid_from`** *(required)*: Matching-type inclusive start expression.
- **`valid_to`** *(required)*: Matching-type exclusive end expression (nullable for open-ended intervals).

### Returns

`{"op": "valid_on", "date": date, "valid_from": valid_from, "valid_to": valid_to}` (evaluates to `boolean` or null).

### Usage Notes

- If `date` or `valid_from` is null, returns null.
- If `valid_to` is non-null and `valid_to <= valid_from`, raises `INVALID_INTERVAL`.
- For qualifying a relationship join by effective dates, use [`build.validity`](../builders/relationships.md#validity) on [`build.relationship`](../builders/relationships.md#relationship).

### Example

```python
from iresiphi import build as b

in_window = b.valid_on(
    date=b.ref("invoice", "invoice_date"),
    valid_from=b.ref("contracts", "start_date", path=["inv_contract"]),
    valid_to=b.ref("contracts", "end_date", path=["inv_contract"]),
)
```

### See Also

- [`build.validity`](../builders/relationships.md#validity) · [`date_type`](../types/README.md#date_type) · [`less_equal`](#less_equal)
