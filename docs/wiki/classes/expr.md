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
| [`regex_match`, `regex_extract`, `regex_replace`](#regular-expressions) | `expr.regex_match(pattern)`, `expr.regex_extract(pattern, group=0)`, `expr.regex_replace(pattern, replacement)` | Match, extract a capture group, or replace the first match of a regular expression. |
| [`add_days`, `add_months`](#dates) | `expr.add_days(days)`, `expr.add_months(months)` | A `date` moved later, or earlier when negative. |
| [`days_since`](#dates) | `expr.days_since(earlier)` | How many days a `date` is after another, as an `integer`. |
| [`add_seconds`, `seconds_since`](#timestamps-and-date-parts) | `expr.add_seconds(seconds)`, `expr.seconds_since(earlier)` | Shift a `timestamp` by whole seconds or compute elapsed seconds as an `integer`. |
| [`year`, `quarter`, `month`, `week`, `day`, `day_of_week`, `hour`, `truncate`](#timestamps-and-date-parts) | `expr.<part>(timezone=None)`, `expr.truncate(unit, timezone=None)` | Extract calendar or time parts or truncate a `date` or `timestamp`. |
| [`to_text`](#conversions) | `expr.to_text()` | Convert to `text` (`string`). |
| [`to_integer`](#conversions) | `expr.to_integer()` | Convert to `integer` (`int64`). |
| [`to_decimal`](#conversions) | `expr.to_decimal()` | Convert to `decimal`. |
| [`to_date`](#conversions) | `expr.to_date(timezone=None)` | Convert to `date` (`timezone` required when converting a `timestamp`). |
| [`to_timestamp`](#conversions) | `expr.to_timestamp(timezone=None)` | Convert to `timestamp` (`timezone` required for dates or offset-free text). |
| [`to_boolean`](#conversions) | `expr.to_boolean()` | Convert to `boolean`. |
| [`sum`](#sum-min-max) | `expr.sum(where=None)` | Sum over `.details()` rows or over rows of an earlier [`Output`](output.md). |
| [`min`](#sum-min-max) | `expr.min(where=None)` | Minimum over `.details()` rows or over rows of an earlier [`Output`](output.md). |
| [`max`](#sum-min-max) | `expr.max(where=None)` | Maximum over `.details()` rows or over rows of an earlier [`Output`](output.md). |
| [`average`](#average) | `expr.average(scale, rounding="half_even", where=None)` | Mean over `.details()` rows or over rows of an earlier [`Output`](output.md), as a decimal with `scale` places. |
| [`median`, `percentile`](#ordered-reductions) | `expr.median(*, scale, interpolation="linear", rounding="half_even", where=None)`, `expr.percentile(fraction, *, scale, interpolation="linear", rounding="half_even", where=None)` | Order statistics over `.details()` rows or rows of an earlier [`Output`](output.md). |
| [`count_distinct`](#count_distinct) | `expr.count_distinct(where=None)` | How many different non-null values there are over `.details()` rows or over rows of an earlier [`Output`](output.md). |
| [`single`](#single) | `expr.single()` | Read the single value shared by all rows in a summary group (fails if they differ). |
| `__repr__` | `repr(expr)` | Readable representation of the expression node for debugging. |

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
- **`rounding`** *(optional, default `"half_even"`)*: One of `"half_even"`, `"toward_zero"`, `"ceiling"`, `"away_from_zero"`, or `"half_away_from_zero"`, as in [`round`](#round).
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
- **`rounding`** *(optional, default `"half_even"`)*: One of `"half_even"` (banker's rounding: `0.125` → `0.12`), `"half_away_from_zero"` (ordinary commercial rounding: `0.125` → `0.13`), `"toward_zero"`, `"ceiling"`, or `"away_from_zero"` (every inexact value: `0.121` → `0.13`).

#### Returns

A `decimal` [`Expr`](expr.md). Raises `TypeError` if called on a non-decimal expression (including `integer`).

#### Example

```python
net_total = (lines.quantity * rate.unit_price).round(2, rounding="half_even")
```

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

#### Example

```python
is_domestic = orders.country.is_in(["AU", "NZ"])
```

---

### `is_null`

Test whether `self` evaluates to `None`.

#### Syntax

```python
expr.is_null() -> Expr
```

#### Returns

A `boolean` [`Expr`](expr.md) (always `True` or `False`, never `None`).

#### Example

```python
missing_code = orders.promo_code.is_null()
has_code = ~orders.promo_code.is_null()
```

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

#### Example

```python
clean = orders.code.trim().upper()
prefix = clean.slice(0, 3)
segment = orders.sku.part("-", 1)
normalised = orders.name.replace("_", " ").lower()
padded_left = orders.seq.to_text().pad_start(6, "0")
padded_right = prefix.pad_end(6, "X")
```

---

### Regular expressions

Match, extract, or replace text using literal regular-expression patterns.

#### Syntax

```python
expr.regex_match(pattern: str) -> Expr
expr.regex_extract(pattern: str, group: int = 0) -> Expr
expr.regex_replace(pattern: str, replacement: str) -> Expr
```

#### Arguments

- **`pattern`** *(required)*: Regular-expression pattern written as a literal `str`.
- **`group`** *(optional, default `0`)*: Capture group index for `regex_extract` (`0` returns the entire match; `1`, `2`, ... return numbered capture groups).
- **`replacement`** *(required)*: Literal replacement text for the first match in `regex_replace`.

#### Usage Notes

- `pattern` and `replacement` are literal strings written in the recipe.
- `regex_match` returns `boolean`; `regex_extract` returns the first match (or capture group `group`) as `text` (or `None` when unmatched); `regex_replace` replaces the first match with literal text.
- Patterns are validated statically (`INVALID_REGEX` on syntax errors or patterns exceeding size limits).

#### Example

```python
is_invoice = orders.ref.regex_match(r"^INV-\d{4}$")
invoice_num = orders.ref.regex_extract(r"^INV-(\d{4})$", group=1)
redacted = orders.ref.regex_replace(r"^INV-", "REF-")
```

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

#### Example

```python
due_date = bills.issued.add_days(bills.terms)
next_month = bills.issued.add_months(1)
days_late = bills.paid.days_since(due_date)
```

---

### Timestamps and date parts

Shift timestamps, measure elapsed seconds, extract calendar/time components, or truncate to a calendar or time unit.

#### Syntax

```python
expr.add_seconds(seconds: Expr | int) -> Expr
expr.seconds_since(earlier: Expr | datetime.datetime) -> Expr
expr.year(timezone: str | None = None) -> Expr
expr.quarter(timezone: str | None = None) -> Expr
expr.month(timezone: str | None = None) -> Expr
expr.week(timezone: str | None = None) -> Expr
expr.day(timezone: str | None = None) -> Expr
expr.day_of_week(timezone: str | None = None) -> Expr
expr.hour(timezone: str | None = None) -> Expr
expr.truncate(unit: str, timezone: str | None = None) -> Expr
```

#### Arguments

- **`seconds`** *(required)*: Whole number of seconds (`int` or `integer` `Expr`) to shift a `timestamp`. Negative values shift earlier.
- **`earlier`** *(required)*: Earlier `timestamp` `Expr` or offset-aware `datetime.datetime` to subtract from `self`.
- **`unit`** *(required)*: Truncation unit: `"year"`, `"quarter"`, `"month"`, `"week"`, `"day"` (for `date` or `timestamp`), or `"hour"`, `"minute"`, `"second"` (for `timestamp`).
- **`timezone`** *(optional, default `None`)*: IANA time zone name (such as `"UTC"` or `"Australia/Sydney"`) or fixed offset (`"±HH:MM"`). Only allowed on `timestamp` expressions (defaults to `"UTC"`); omit on `date` expressions.

#### Usage Notes

- `add_seconds` and `seconds_since` operate on `timestamp` expressions and preserve fractional seconds.
- `year`, `quarter`, `month`, `week` (ISO week 1 to 53), `day` (1 to 31), and `day_of_week` (ISO 1=Monday to 7=Sunday) work on `date` (without `timezone`) or `timestamp` (with optional `timezone`, defaulting to UTC). `hour` (0 to 23) operates on `timestamp` (with optional `timezone`, defaulting to UTC).
- `truncate(unit, timezone=None)` returns the same type (`date` or `timestamp`).

#### Example

```python
expires_at = events.occurred_at.add_seconds(3600)
elapsed = events.closed_at.seconds_since(events.occurred_at)
local_hour = events.occurred_at.hour(timezone="Australia/Sydney")
iso_week = events.occurred_at.week(timezone="UTC")
month_start = events.occurred_at.truncate("month", timezone="UTC")
bill_quarter = bills.issued.quarter()
```

---

### Conversions

Explicitly convert `self` to another scalar type.

#### Syntax

```python
expr.to_text() -> Expr
expr.to_integer() -> Expr
expr.to_decimal() -> Expr
expr.to_date(timezone: str | None = None) -> Expr
expr.to_timestamp(timezone: str | None = None) -> Expr
expr.to_boolean() -> Expr
```

#### Arguments

- **`timezone`** *(optional, default `None`)*: IANA time zone name or `±HH:MM` offset. Required when calling `to_date` on a `timestamp` or `to_timestamp` on a `date` or offset-free `text`; omitted otherwise.

#### Usage Notes

- Conversion is explicit. Mixing an `integer` `Expr` and a `decimal` `Expr` in `+`, `-`, `*`, or `divide()` raises `TypeError` with a hint to call `.to_decimal()`.
- `to_date(timezone=...)` requires an explicit `timezone` when converting a `timestamp`; `to_timestamp(timezone=...)` requires `timezone` when converting a `date` or offset-free text.
- Invalid runtime conversions (for example, `"abc".to_integer()`) fail the run with `INVALID_CAST`.

#### Example

```python
label = orders.id.to_text()
whole = orders.raw_qty.to_integer()
amount = orders.count.to_decimal() * orders.unit_price
local_day = events.occurred_at.to_date(timezone="UTC")
start_utc = bills.issued.to_timestamp(timezone="UTC")
flag = orders.raw_flag.to_boolean()
```

---

### `sum`, `min`, `max`

Aggregate values across `.details()` rows or across the rows of a group when summarizing an earlier [`Output`](output.md).

#### Syntax

```python
expr.sum(where: Expr | None = None, *, per_line: bool = False) -> Expr
expr.min(where: Expr | None = None) -> Expr
expr.max(where: Expr | None = None) -> Expr
```

#### Arguments

- **`where`** *(optional, default `None`)*: Boolean `Expr` in the same detail/output scope picking which rows participate in this total only. The filter decides first: a line it leaves out cannot fail the measure, even when its value cannot be calculated. What the line read still counts toward its status.
- **`per_line`** applies to sums of output rows. Set it to `True` when a charge applies once for each input row, such as a looked-up base fee plus a weight-based charge or a charge subject to a minimum.

#### Returns

An [`Expr`](expr.md) in the parent (or summary group) scope.

#### Usage Notes

- `sum()` requires a numeric (`decimal` or `integer`) expression; `min()` and `max()` work on any comparable type.
- Calling `.sum()`, `.min()`, or `.max()` on a value that already has one value per row (not from `.details()` or an earlier `Output`) raises `TypeError`.
- On `.details()` rows, `expr` and `where` may only read fields of the detail source itself (not lookups or nested totals).
- When summarizing an earlier `Output`, the default sum rejects values that may repeat a lookup amount. Use [`.single()`](#single) for a value every row in the group shares. Use `review.expected.sum(per_line=True)` for an expected charge incurred on each row.

#### Example

```python
summary = rsp.output("by_customer", one_row_per=review.customer, columns={
    "billed_total": review.billed.sum(),
    "matched_billed": review.billed.sum(where=rsp.status(review) == "matched"),
    "min_billed": review.billed.min(),
    "max_billed": review.billed.max(),
})
```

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

#### Example

```python
avg_charge = review.billed.average(scale=2, rounding="half_even", where=rsp.status(review) == "matched")
```

---

### Ordered reductions

Compute the median or an arbitrary percentile over non-null `.details()` rows or rows of a summary group.

#### Syntax

```python
expr.median(
    *,
    scale: int,
    interpolation: str = "linear",
    rounding: str = "half_even",
    where: Expr | None = None,
) -> Expr

expr.percentile(
    fraction: Decimal | str,
    *,
    scale: int,
    interpolation: str = "linear",
    rounding: str = "half_even",
    where: Expr | None = None,
) -> Expr
```

#### Arguments

- **`fraction`** *(required for `percentile`)*: Quantile between `0` and `1` inclusive, passed as a `Decimal` or decimal `str` (for example, `Decimal("0.95")` or `"0.95"`).
- **`scale`** *(keyword-only, required)*: Decimal places (`0` to `38`) for the rounded result.
- **`interpolation`** *(keyword-only, optional, default `"linear"`)*: Rank interpolation rule: `"linear"`, `"lower"`, or `"higher"`.
- **`rounding`** *(keyword-only, optional, default `"half_even"`)*: Rounding mode (`"half_even"`, `"toward_zero"`, `"ceiling"`, `"away_from_zero"`, or `"half_away_from_zero"`).
- **`where`** *(keyword-only, optional, default `None`)*: Boolean `Expr` picking which detail or upstream output rows enter this measure.

#### Usage Notes

- `fraction` is between `0` and `1` (inclusive). `median` uses `0.5`.
- `interpolation` is `"linear"` (default), `"lower"`, or `"higher"`.
- Returns a `decimal` `Expr` rounded to `scale` places using `rounding`, or `None` if there are no non-null values.

#### Example

```python
stats = rsp.output("stats", one_row_per=review.customer, columns={
    "median_billed": review.billed.median(scale=2),
    "p95_billed": review.billed.percentile("0.95", scale=2, interpolation="higher"),
})
```

---

### `count_distinct`

How many different values there are over `.details()` rows or over the rows of a group.

#### Syntax

```python
expr.count_distinct(where: Expr | None = None) -> Expr
```

#### Arguments

- **`where`** *(optional, default `None`)*: Boolean `Expr` picking which detail or upstream output rows count toward this distinct count.

#### Returns

An `integer` [`Expr`](expr.md). No rows give `0`.

#### Usage Notes

- A null is not counted. Decimals that differ only in trailing zeros, such as `10.5` and `10.50`, are one value.
- It works on any type, and on a value that came from a lookup.

#### Example

```python
distinct_skus = review.sku.count_distinct(where=rsp.status(review) == "matched")
```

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

- Works on columns of an earlier [`Output`](output.md) being summarized, not on `.details()` rows (use `.min()` or `.max()` on detail rows).
- Use `.single()` for looked-up context columns (such as a customer's region or a contract rate) that should not be summed across lines.

#### Example

```python
by_customer = rsp.output("by_customer", one_row_per=review.customer, columns={
    "region": review.region.single(),
    "total_billed": review.billed.sum(),
})
```

---

## Companion Functions

These top-level `iresiphi` functions also produce `Expr` values:

| Function | Purpose | Reference |
| --- | --- | --- |
| `rsp.constant(value)` | Lift a Python literal (`str`, `int`, `Decimal`, `datetime.date`, offset-aware `datetime.datetime`, `bool`) into an `Expr` (e.g., `rsp.constant(1).divide(x, scale=4)`). | [Values](../writing/values.md#constant) |
| `rsp.coalesce(value, *others)` | First non-null value among arguments of one type. | [Values](../writing/values.md#coalesce) |
| `rsp.join_text(values, separator="")` | Text values one after another, with `separator` between them. | [Values](../writing/values.md#join_text) |
| `rsp.case(when, then, otherwise)` | Conditional value (`then` where `when` is true, else `otherwise`). | [Values](../writing/values.md#case) |
| `rsp.count(what, where=None)` | Count `.details()` rows, `Output` rows, or non-null values of an `Expr`. | [Values](../writing/values.md#count) |
| `rsp.status(rows=None)` | Row resolution status (`"matched"`, `"unmatched"`, `"ambiguous"`, `"duplicate"`; `"unresolved"` and `"incomplete"` for summary rows). `rsp.status() != "matched"` finds every problem row. | [Outputs](../writing/outputs.md#status) |
| `rsp.graduated(quantity, *, lower, upper, rate, bounds, scale, rounding="half_even")` | Evaluate marginal charges across bands of a looked-up `.details()` tier schedule. | [Populations and Shares](../writing/populations-and-shares.md#other-calendars-and-graduated-charges) |
| `rsp.allocate(quantity, *, by, scale, residual, among=None, null_weight=None, unallocated=None)` | Share a looked-up quantity across population rows with exact conservation. | [Populations and Shares](../writing/populations-and-shares.md#allocate) |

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

- [`Record`](record.md). Sources and lookups that produce `Expr` values.
- [`Output`](output.md). Tables built from `Expr` columns.
- [Values](../writing/values.md). Runnable examples for operators and methods.
- [Expressions (`iresiphi.build`)](../expressions/README.md). Low-level JSON expression builders.
