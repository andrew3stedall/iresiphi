# `Expr`

[Home](../README.md) · [Classes](README.md) · **`Expr`**

A declarative expression representing a value that Iresiphi computes for every row at run time.

You obtain `Expr` objects by reading a [`Field`](field.md) from a [`Record`](record.md) row handle (`orders.qty`), reading a column from an [`Output`](output.md) (`lines.billed`), wrapping a literal with [`rsp.constant()`](../writing/values.md#constant), or combining existing `Expr` values with operators and methods.

Nothing is evaluated while writing a recipe; `Expr` builds a typed expression tree that compiles to `.iresiphi` JSON and is validated and executed by Rust.

---

## Operators

| Category | Operator(s) | Operand Types | Result Type | Notes |
| --- | --- | --- | --- | --- |
| Arithmetic | `a + b`, `a - b`, `a * b` | Two `decimal` or two `integer` | Same numeric type | Exact arithmetic. A Python `int` beside a `decimal` `Expr` is promoted to `Decimal` automatically; a `float` raises `TypeError`. |
| Unary | `-a`, `abs(a)` | `decimal` or `integer` | Same numeric type | Negation and absolute value. |
| Comparison | `a == b`, `a != b`, `a < b`, `a <= b`, `a > b`, `a >= b` | Two values of the **same** type | `boolean` | Three-valued null semantics: comparing with `None` raises `TypeError` (use [`.is_null()`](#is_null)). |
| Logical | `a & b`, `a \| b`, `~a` | `boolean` (`Expr`) | `boolean` | Three-valued Kleene logic. Always parenthesize comparisons: `(a > 1) & (b > 1)`. |

### Disallowed Python Operators

| Operator | Why It Raises `TypeError` | What to Write Instead |
| --- | --- | --- |
| `a / b` | Exact decimal division requires an explicit output scale and rounding mode. | [`a.divide(b, scale=2)`](#divide) or `rsp.constant(1).divide(b, scale=4)` |
| `bool(a)`, `if a:`, `and`, `or`, `not`, `in` | An `Expr` has no value until the recipe runs. | [`rsp.case(cond, then, otherwise)`](../writing/values.md#case), `&`, `\|`, `~`, [`.is_in([...])`](#is_in) |

---

## Methods

| Method | Signature | Description |
| --- | --- | --- |
| [`divide`](#divide) | `expr.divide(other, scale, rounding="half_even", on_zero="error")` | Exact quotient as a `decimal`, rounded once to `scale` decimal places. |
| [`round`](#round) | `expr.round(scale, rounding="half_even")` | Round a `decimal` expression to `scale` decimal places. |
| [`is_in`](#is_in) | `expr.is_in(values)` | Boolean check whether `expr` equals any value in `values`. |
| [`is_null`](#is_null) | `expr.is_null()` | Boolean check whether `expr` is missing (`None`). |
| [`trim`](#text) | `expr.trim()` | `text` without white space at either end. |
| [`upper`, `lower`](#text) | `expr.upper()`, `expr.lower()` | `text` in capital or small letters. |
| [`slice`](#text) | `expr.slice(start, end=None)` | Some characters of a `text`, as Python's `text[start:end]`. |
| [`part`](#text) | `expr.part(separator, index)` | One of the parts of a `text` between separators, or `None`. |
| [`replace`](#text) | `expr.replace(old, new)` | `text` with every `old` replaced by `new`. |
| [`pad_start`, `pad_end`](#text) | `expr.pad_start(length, fill)`, `expr.pad_end(length, fill)` | `text` filled to `length` characters. |
| [`add_days`, `add_months`](#dates) | `expr.add_days(days)`, `expr.add_months(months)` | A `date` moved later, or earlier when negative. |
| [`days_since`](#dates) | `expr.days_since(earlier)` | How many days a `date` is after another, as an `integer`. |
| [`to_text`](#conversions) | `expr.to_text()` | Convert to `text` (`string`). |
| [`to_integer`](#conversions) | `expr.to_integer()` | Convert to `integer` (`int64`). |
| [`to_decimal`](#conversions) | `expr.to_decimal()` | Convert to `decimal`. |
| [`to_date`](#conversions) | `expr.to_date()` | Convert to `date`. |
| [`to_boolean`](#conversions) | `expr.to_boolean()` | Convert to `boolean`. |
| [`sum`](#sum-min-max) | `expr.sum(where=None)` | Sum over `.details()` rows or over rows of an earlier [`Output`](output.md). |
| [`min`](#sum-min-max) | `expr.min(where=None)` | Minimum over `.details()` rows or over rows of an earlier [`Output`](output.md). |
| [`max`](#sum-min-max) | `expr.max(where=None)` | Maximum over `.details()` rows or over rows of an earlier [`Output`](output.md). |
| [`average`](#average) | `expr.average(scale, rounding="half_even", where=None)` | Mean over `.details()` rows or over rows of an earlier [`Output`](output.md), as a decimal with `scale` places. |
| [`count_distinct`](#count_distinct) | `expr.count_distinct(where=None)` | How many different non-null values there are over `.details()` rows or over rows of an earlier [`Output`](output.md). |
| [`single`](#single) | `expr.single()` | Read the single value shared by all rows in a summary group (fails if they differ). |

---

### `divide`

Divide `self` by `other` and round the exact quotient once to `scale` decimal places.

#### Syntax

```python
expr.divide(
    other: Expr | int | Decimal,
    scale: int,
    rounding: str = "half_even",
    on_zero: str = "error",
) -> Expr
```

#### Arguments

- **`other`** *(required)*: Divisor (`Expr`, `int`, or `Decimal`). Must match `self`'s numeric type (a Python `int` is promoted to `Decimal` when `self` is a `decimal`).
- **`scale`** *(required)*: Whole number of decimal places from `0` to `38`.
- **`rounding`** *(optional, default `"half_even"`)*: One of `"half_even"`, `"toward_zero"`, `"ceiling"`, or `"away_from_zero"`.
- **`on_zero`** *(optional, default `"error"`)*: `"error"` fails the run on division by zero (`DIVISION_BY_ZERO`); `"null"` yields `None`.

#### Returns

A `decimal` [`Expr`](expr.md).

#### Example

```python
unit_cost = lines.paid.divide(lines.quantity, scale=2, on_zero="null")
```

---

### `round`

Round a `decimal` expression to `scale` decimal places.

#### Syntax

```python
expr.round(
    scale: int,
    rounding: str = "half_even",
) -> Expr
```

#### Arguments

- **`scale`** *(required)*: Whole number of decimal places from `0` to `38`.
- **`rounding`** *(optional, default `"half_even"`)*: One of `"half_even"` (banker's rounding: `0.125` → `0.12`), `"toward_zero"`, `"ceiling"`, or `"away_from_zero"`.

#### Returns

A `decimal` [`Expr`](expr.md). Raises `TypeError` if called on a non-decimal expression (including `integer`).

---

### `is_in`

Test whether `self` equals any element in `values`.

#### Syntax

```python
expr.is_in(values: Iterable[Expr | Constant]) -> Expr
```

#### Arguments

- **`values`** *(required)*: Non-empty iterable of constants or `Expr` values of the same type as `self`.

#### Returns

A `boolean` [`Expr`](expr.md).

#### Usage Notes

- Passing a bare `str` or `Expr` instead of a list raises `TypeError` (so `.is_in("AB")` does not accidentally match `"A"` or `"B"`).
- Passing an empty iterable `[]` raises `TypeError`.
- Internally builds a balanced tree of `|` comparisons so large lists do not exceed JSON nesting depth limits.

---

### `is_null`

Test whether `self` evaluates to `None`.

#### Syntax

```python
expr.is_null() -> Expr
```

#### Returns

A `boolean` [`Expr`](expr.md) (always `True` or `False`, never `None`).

---

### Text

Clean, cut or fill a `text` expression.

#### Syntax

```python
expr.trim() -> Expr
expr.upper() -> Expr
expr.lower() -> Expr
expr.slice(start: int, end: int | None = None) -> Expr
expr.part(separator: str, index: int) -> Expr
expr.replace(old: str, new: str) -> Expr
expr.pad_start(length: int, fill: str) -> Expr
expr.pad_end(length: int, fill: str) -> Expr
```

#### Arguments

- **`start`**, **`end`**: Character positions, counted from `0`, or back from the end when negative.
- **`separator`**, **`old`**, **`new`**: Text written in the recipe, not an `Expr` and not a pattern. Only `new` may be empty.
- **`index`**: The number of a part, from `0`, or back from the last when negative.
- **`length`**: From `1` to `1000` characters.
- **`fill`**: One character.

#### Returns

A `text` [`Expr`](expr.md). `None` gives `None`, and so does `part()` when the text has no such part.

#### Usage Notes

- Any other type raises `TypeError`; convert it with `.to_text()` first.
- A replaced or joined text over 1 MiB fails the run with `TEXT_TOO_LONG`.
- [Values](../writing/values.md#text) has a runnable example.

---

### Dates

Move a `date`, or count the days between two.

#### Syntax

```python
expr.add_days(days: Expr | int) -> Expr
expr.add_months(months: Expr | int) -> Expr
expr.days_since(earlier: Expr | datetime.date) -> Expr
```

#### Arguments

- **`days`**, **`months`**: A whole number, or an `integer` [`Expr`](expr.md) such as payment terms. Negative for an earlier date.
- **`earlier`**: The date to count from.

#### Returns

`add_days()` and `add_months()` give a `date`, and `days_since()` an `integer` that is negative when `self` is before `earlier`. `None` gives `None`.

#### Usage Notes

- `add_months()` keeps the day of the month. A month too short to have it gives its last day: a month after 31 January is 28 or 29 February.
- In a summary, the days between a row's own date and a looked-up one can be added up. Days between two looked-up dates repeat, so `.sum()` raises `TypeError`.
- A date outside the years 1 to 9999 fails the run with `DATE_OUT_OF_RANGE`.
- [Values](../writing/values.md#dates) has a runnable example.

---

### Conversions

Explicitly convert `self` to another scalar type.

#### Syntax

```python
expr.to_text() -> Expr
expr.to_integer() -> Expr
expr.to_decimal() -> Expr
expr.to_date() -> Expr
expr.to_boolean() -> Expr
```

#### Usage Notes

- Conversion is explicit — mixing an `integer` `Expr` and a `decimal` `Expr` in `+`, `-`, `*`, or `divide()` raises `TypeError` with a hint to call `.to_decimal()`.
- Invalid runtime conversions (for example, `"abc".to_integer()`) fail the run with `INVALID_CAST`.

---

### `sum`, `min`, `max`

Aggregate values across `.details()` rows or across the rows of a group when summarizing an earlier [`Output`](output.md).

#### Syntax

```python
expr.sum(where: Expr | None = None) -> Expr
expr.min(where: Expr | None = None) -> Expr
expr.max(where: Expr | None = None) -> Expr
```

#### Arguments

- **`where`** *(optional, default `None`)*: Boolean `Expr` in the same detail/output scope picking which rows participate in this total only. The filter decides first: a line it leaves out cannot fail the measure, even when its value cannot be calculated. What the line read still counts toward its status.

#### Returns

An [`Expr`](expr.md) in the parent (or summary group) scope.

#### Usage Notes

- `sum()` requires a numeric (`decimal` or `integer`) expression; `min()` and `max()` work on any comparable type.
- Calling `.sum()`, `.min()`, or `.max()` on a value that already has one value per row (not from `.details()` or an earlier `Output`) raises `TypeError`.
- On `.details()` rows, `expr` and `where` may only read fields of the detail source itself (not lookups or nested totals).
- When summarizing an earlier `Output`, summing a column that came purely from a lookup (repeated across rows) raises `TypeError` to prevent double-counting; use [`.single()`](#single) or multiply by a row-owned quantity first.

---

### `average`

The mean over `.details()` rows or over the rows of a group, as a decimal with `scale` decimal places.

#### Syntax

```python
expr.average(scale: int, rounding: str = "half_even", where: Expr | None = None) -> Expr
```

#### Arguments

- **`scale`** *(required)*: How many decimal places to keep, from 0 to 38.
- **`rounding`** *(optional, default `"half_even"`)*: How the exact quotient is rounded once, as in [`divide`](#divide).
- **`where`** *(optional, default `None`)*: Boolean `Expr` picking which rows count toward this average only.

#### Returns

A `decimal` [`Expr`](expr.md) in the parent (or summary group) scope.

#### Usage Notes

- The recipe holds it as `self.sum(where).divide(rsp.count(self, where), scale, rounding, on_zero="null")`, with the count converted to a decimal when `self` is one. There is no average function in the recipe format.
- Rows without a value are left out of the sum and the count. With no values the average is `None`.
- It requires a numeric expression, and a value that came from a lookup raises `TypeError` in a summary, as `.sum()` does.

---

### `count_distinct`

How many different values there are over `.details()` rows or over the rows of a group.

#### Syntax

```python
expr.count_distinct(where: Expr | None = None) -> Expr
```

#### Returns

An `integer` [`Expr`](expr.md). No rows give `0`.

#### Usage Notes

- A null is not counted. Decimals that differ only in trailing zeros, such as `10.5` and `10.50`, are one value.
- It works on any type, and on a value that came from a lookup.

---

### `single`

Read the one value shared by every row in a summary group.

#### Syntax

```python
expr.single() -> Expr
```

#### Returns

An [`Expr`](expr.md) in the summary group scope. At run time, if two rows in the same group have different non-null values, the run fails with `CONTEXT_NOT_CONSTANT`. Values that are equal as numbers, such as 10.5 and 10.50, are the same value.

#### Usage Notes

- Works on columns of an earlier [`Output`](output.md) being summarized — not on `.details()` rows (use `.min()` or `.max()` on detail rows).
- Use `.single()` for looked-up context columns (such as a customer's region or a contract rate) that should not be summed across lines.

---

## Companion Functions

These top-level `iresiphi` functions also produce `Expr` values:

| Function | Purpose | Reference |
| --- | --- | --- |
| `rsp.constant(value)` | Lift a Python literal (`str`, `int`, `Decimal`, `datetime.date`, `bool`) into an `Expr` (e.g., `rsp.constant(1).divide(x, scale=4)`). | [Values](../writing/values.md#constant) |
| `rsp.coalesce(value, *others)` | First non-null value among arguments of one type. | [Values](../writing/values.md#coalesce) |
| `rsp.join_text(values, separator="")` | Text values one after another, with `separator` between them. | [Values](../writing/values.md#join_text) |
| `rsp.case(when, then, otherwise)` | Conditional value (`then` where `when` is true, else `otherwise`). | [Values](../writing/values.md#case) |
| `rsp.count(what, where=None)` | Count `.details()` rows, `Output` rows, or non-null values of an `Expr`. | [Values](../writing/values.md#count) |
| `rsp.status(rows=None)` | Row resolution status (`"matched"`, `"unmatched"`, `"ambiguous"`, `"duplicate"`, `"unresolved"`). | [Outputs](../writing/outputs.md#status) |
| `rsp.allocate(quantity, *, by, scale, residual, ...)` | Share a looked-up quantity across population rows with exact conservation. | [Populations and Shares](../writing/populations-and-shares.md#allocate) |

---

## Edge Cases & Gotchas

- **Floats are always rejected**: `orders.qty * 1.1` raises `TypeError`; write `orders.qty * Decimal("1.1")`.
- **Operator precedence with `&` and `|`**: Python binds `&` and `|` tighter than `<`, `>`, `==`. Writing `orders.qty > 1 & orders.sku == "A"` parses as `orders.qty > (1 & orders.sku) == "A"` and raises `TypeError`. Always wrap comparisons in parentheses: `(orders.qty > 1) & (orders.sku == "A")`.
- **Null comparisons**: `orders.code == None` raises `TypeError`; write `orders.code.is_null()` or `~orders.code.is_null()`.
- **Three-valued logic**: In `(a == 1) & (b == 2)`, if `a` is `None` and `b` is `2`, the result is `None`; if `b` is `3`, the result is `False`. In `case(when, then, otherwise)`, `None` in `when` takes the `otherwise` branch.
- **Mixing rows from different sources**: Combining `orders.qty + prices.unit_price` directly raises `TypeError` because they belong to different sources; first match with `price = orders.lookup(prices, on=...)` and write `orders.qty + price.unit_price`.
- **Integer vs Decimal `Expr`**: An `int` literal beside a `decimal` `Expr` (e.g., `orders.price * 2`) is promoted to `Decimal(2)`, but an `integer` `Expr` beside a `decimal` `Expr` (e.g., `orders.count * orders.price`) raises `TypeError`; write `orders.count.to_decimal() * orders.price`.
- **Hashability**: `Expr` uses identity hashing (`__hash__ = object.__hash__`) even though `__eq__` returns an `Expr`, so `Expr` objects can still be tracked internally; do not use `Expr` values as dictionary keys expecting structural equality.

---

## See Also

- [`Record`](record.md) — sources and lookups that produce `Expr` values
- [`Output`](output.md) — tables built from `Expr` columns
- [Values](../writing/values.md) — runnable examples for every operator and method
- [Expressions (`iresiphi.build`)](../expressions/README.md) — low-level JSON expression builders
