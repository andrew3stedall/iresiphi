# `Expr<K>`

[Home](../README.md) · [Classes](README.md) · **`Expr`**

Declarative typed expression class representing a value computed for each row at run time.

Obtain `Expr<K>` values by reading fields from a [`Row`](row.md) (`orders.qty`), reading columns from an [`Output`](output.md) (`review.billed`), wrapping a literal with [`rsp.constant()`](../writing/README.md#constant), or calling methods on an existing `Expr`.

Because JavaScript does not support operator overloading, all arithmetic, comparison, and boolean operations are methods on `Expr<K>`.

---

## Properties

| Property | Type | Description |
| --- | --- | --- |
| `kind` | `readonly K` | Logical type of the expression: `'text' \| 'decimal' \| 'integer' \| 'date' \| 'timestamp' \| 'boolean'`. |

---

## Methods

### Arithmetic (`decimal` or `integer`)

| Method | Signature | Returns | Description |
| --- | --- | --- | --- |
| `plus` | `expr.plus(other)` | `Expr<K>` | Exact addition (`this + other`). |
| `minus` | `expr.minus(other)` | `Expr<K>` | Exact subtraction (`this - other`). |
| `times` | `expr.times(other)` | `Expr<K>` | Exact multiplication (`this * other`). |
| `divide` | `expr.divide(other, {scale, rounding?, onZero?})` | `Expr<'decimal'>` | Exact quotient rounded once to `scale` decimal places (`0..38`). `rounding` defaults to `'half_even'`; `onZero` is `'error'` (default) or `'null'`. |
| `negate` | `expr.negate()` | `Expr<K>` | Sign negation (`-this`). |
| `abs` | `expr.abs()` | `Expr<K>` | Absolute value (`abs(this)`). |
| `round` | `expr.round(scale, rounding = 'half_even')` | `Expr<'decimal'>` | *(Decimal only)* Round to `scale` (`0..38`) decimal places. `rounding`: `'half_even'`, `'toward_zero'`, `'ceiling'`, or `'away_from_zero'`. |

### Comparisons & Null Checks (Any `K`)

| Method | Signature | Returns | Description |
| --- | --- | --- | --- |
| `equals` | `expr.equals(other)` | `Expr<'boolean'>` | Exact equality (`this == other`). |
| `lessThan` | `expr.lessThan(other)` | `Expr<'boolean'>` | Strict less-than (`this < other`). |
| `atMost` | `expr.atMost(other)` | `Expr<'boolean'>` | Less-than-or-equal (`this <= other`). |
| `moreThan` | `expr.moreThan(other)` | `Expr<'boolean'>` | Strict greater-than (`this > other`). |
| `atLeast` | `expr.atLeast(other)` | `Expr<'boolean'>` | Greater-than-or-equal (`this >= other`). |
| `isIn` | `expr.isIn(values)` | `Expr<'boolean'>` | Whether `this` equals any element of the non-empty array `values`. |
| `isNull` | `expr.isNull()` | `Expr<'boolean'>` | Whether `this` is `null` (always `true` or `false`). |

### Boolean Logic (`Expr<'boolean'>` only)

| Method | Signature | Returns | Description |
| --- | --- | --- | --- |
| `and` | `cond.and(other)` | `Expr<'boolean'>` | Three-valued Kleene logical AND. |
| `or` | `cond.or(other)` | `Expr<'boolean'>` | Three-valued Kleene logical OR. |
| `not` | `cond.not()` | `Expr<'boolean'>` | Three-valued Kleene logical NOT. |

### Text (`Expr<'text'>` only)

Each gives null for a null. Positions count characters from 0, or back from the end when negative.

| Method | Signature | Returns | Description |
| --- | --- | --- | --- |
| `trim` | `expr.trim()` | `Expr<'text'>` | Without the spaces, tabs and line ends at either end, also non-breaking spaces. |
| `upper` | `expr.upper()` | `Expr<'text'>` | In capital letters. |
| `lower` | `expr.lower()` | `Expr<'text'>` | In small letters. |
| `slice` | `expr.slice(start, end?)` | `Expr<'text'>` | Characters from `start` up to but not including `end`. An emoji is one character here, and two in a JavaScript string. |
| `part` | `expr.part(separator, index)` | `Expr<'text'>` | One of the parts between separators. Null when there is no such part. |
| `replace` | `expr.replace(old, by)` | `Expr<'text'>` | *Every* `old` replaced by `by`, unlike JavaScript's `replace`. `old` is text, not a pattern. |
| `padStart` | `expr.padStart(length, fill)` | `Expr<'text'>` | Filled to `length` characters (`1..1000`) with one character before the text. A longer text is unchanged. |
| `padEnd` | `expr.padEnd(length, fill)` | `Expr<'text'>` | The same, with the character after the text. |
| `regexMatch` | `expr.regexMatch(pattern)` | `Expr<'boolean'>` | Whether the text matches the literal regular expression `pattern`. |
| `regexExtract` | `expr.regexExtract(pattern, group = 0)` | `Expr<'text'>` | First match or capture group `group`, or `null` when unmatched. |
| `regexReplace` | `expr.regexReplace(pattern, replacement)` | `Expr<'text'>` | Replace the first match of `pattern` with literal `replacement`. |

### Dates and Timestamps (`Expr<'date'>` / `Expr<'timestamp'>`)

Each gives null when either of its values is null.

| Method | Signature | Returns | Description |
| --- | --- | --- | --- |
| `addDays` | `expr.addDays(days)` | `Expr<'date'>` | The date `days` later, or earlier when negative. `days` is a whole number or an `Expr<'integer'>`, such as payment terms. |
| `addMonths` | `expr.addMonths(months)` | `Expr<'date'>` | The same day of the month, `months` later or earlier. A month too short to have that day gives its last day, so a month after 31 January is 28 or 29 February. |
| `daysSince` | `expr.daysSince(earlier)` | `Expr<'integer'>` | How many days this date is after `earlier`, which is an `Expr<'date'>` or text such as `'2026-01-31'`. Negative when it is before. |
| `addSeconds` | `expr.addSeconds(seconds)` | `Expr<'timestamp'>` | Shift a timestamp by whole seconds (`number`, `bigint`, or `Expr<'integer'>`), preserving fractional seconds. |
| `secondsSince` | `expr.secondsSince(earlier)` | `Expr<'integer'>` | Whole seconds this timestamp is after `earlier` (`Expr<'timestamp'>` or RFC 3339 string). |
| `year`, `quarter`, `month`, `week`, `day`, `dayOfWeek`, `hour` | `expr.<part>(timezone?)` | `Expr<'integer'>` | Extract calendar or time parts. On timestamps, `timezone` is optional (defaults to UTC) and accepts an IANA zone or `±HH:MM`. `hour` requires a timestamp. |
| `truncate` | `expr.truncate(unit, timezone?)` | `Expr<K>` | Truncate a date or timestamp to `'year'`, `'quarter'`, `'month'`, `'week'`, `'day'`, or (timestamps only) `'hour'`, `'minute'`, `'second'`. |

### Type Conversions (Any `K`)

| Method | Signature | Returns | Description |
| --- | --- | --- | --- |
| `toText` | `expr.toText()` | `Expr<'text'>` | Convert to text. |
| `toInteger` | `expr.toInteger()` | `Expr<'integer'>` | Convert to Int64 integer. |
| `toDecimal` | `expr.toDecimal()` | `Expr<'decimal'>` | Convert to exact decimal. |
| `toDate` | `expr.toDate()` / `expr.toDate(timezone)` | `Expr<'date'>` | Convert to calendar date (`timezone` required when converting `Expr<'timestamp'>`). |
| `toTimestamp` | `expr.toTimestamp(timezone?)` | `Expr<'timestamp'>` | Convert to UTC timestamp (`timezone` required for `date` or offset-free `text`). |
| `toBoolean` | `expr.toBoolean()` | `Expr<'boolean'>` | Convert to boolean. |

### Aggregations (On `.details()` Rows or Earlier `Output` Columns)

| Method | Signature | Returns | Description |
| --- | --- | --- | --- |
| `sum` | `expr.sum({where?} = {})` | `Expr<K>` | *(Numeric only)* Sum over detail rows or summary group rows. |
| `min` | `expr.min({where?} = {})` | `Expr<K>` | Smallest value over detail rows or summary group rows. |
| `max` | `expr.max({where?} = {})` | `Expr<K>` | Largest value over detail rows or summary group rows. |
| `average` | `expr.average({scale, rounding?, where?})` | `Expr<'decimal'>` | *(Numeric only)* Mean over detail rows or summary group rows with `scale` decimal places. The recipe holds it as the sum divided by the count of values, with `onZero: 'null'`, so no values give `null`. |
| `median` | `expr.median({scale, interpolation?, rounding?, where?})` | `Expr<'decimal'>` | *(Numeric only)* Median (50th percentile) over detail or group rows (`interpolation`: `'linear'`, `'lower'`, or `'higher'`). |
| `percentile` | `expr.percentile(fraction, {scale, interpolation?, rounding?, where?})` | `Expr<'decimal'>` | *(Numeric only)* Exact rank `(n - 1) * fraction` percentile over detail or group rows. |
| `countDistinct` | `expr.countDistinct({where?} = {})` | `Expr<'integer'>` | How many different non-null values there are. Decimals that differ only in trailing zeros, such as `10.5` and `10.50`, are one value. Works on a looked-up value too. |
| `single` | `expr.single()` | `Expr<K>` | *(Summary groups only)* Read the one value shared by every row in the group; fails with `CONTEXT_NOT_CONSTANT` if rows differ. Values that are equal as numbers, such as 10.5 and 10.50, are the same value. |

### Formatting & Primitive Trap

| Method | Behavior |
| --- | --- |
| `toString()` | Readable expression preview (truncated at 80 chars). |
| `[Symbol.toPrimitive](hint)` | Returns `toString()` when `hint === 'string'`; throws `TypeError` for numeric/default coercion (catching accidental `+`, `-`, `*`, `/`, `<`, `>` on `Expr` in JS). |

---

## Constants Beside an `Expr` (`Operand<K>`)

When passing a plain JS constant as `other` to a method on `Expr<K>`, the constant's required JS type depends on `K`:

| `K` | Accepted `Constant<K>` | Example |
| --- | --- | --- |
| `'text'` | `string` | `line.sku.equals('A')` |
| `'date'` | `'YYYY-MM-DD'` `string` | `line.sold.atLeast('2026-01-01')` |
| `'timestamp'` | RFC 3339 `string` with `Z` or `±HH:MM` offset | `line.createdAt.atLeast('2026-01-01T00:00:00Z')` |
| `'boolean'` | `boolean` | `line.active.equals(true)` |
| `'integer'` | Safe integer `number` or `bigint` | `line.count.plus(1)` |
| `'decimal'` | Exact decimal `string` (`'1.10'`), safe integer `number`, or `bigint` | `line.price.times('1.10')`, `line.price.plus(5)` |

To start an expression from a constant (e.g., `100 - share`), use [`rsp.constant(kind, value)`](../writing/README.md#constant):

```ts
const remaining = rsp.constant('decimal', 100).minus(share);
```

---

## Companion Functions

| Function | Purpose |
| --- | --- |
| `rsp.constant(kind, value)` | Lift a constant into an `Expr<K>`. |
| `rsp.coalesce(value, ...others)` | First non-null value among expressions/constants of type `K`. |
| `rsp.joinText(values, separator = '')` | Text values one after another, with `separator` between them. |
| `rsp.case(when, then, otherwise)` | Conditional expression (`then` where `when` is true, else `otherwise`). |
| `rsp.count(what, {where?} = {})` | Count detail rows, `Output` rows, or non-null values of an `Expr`. |
| `rsp.status(rows?)` | Row resolution status (`'matched'`, `'unmatched'`, `'ambiguous'`, `'duplicate'`, `'unresolved'`). |
| `rsp.graduated(quantity, options)` | Evaluate marginal charges across bands of a looked-up `.details()` tier schedule. |
| `rsp.allocate(quantity, options)` | Share a looked-up decimal quantity across population rows with exact conservation. |

---

## Edge Cases & Gotchas

- **Never use `&&`, `||`, or `!` on `Expr`**: In JavaScript, `a.moreThan(1) && b.equals('A')` evaluates to `b.equals('A')` alone (since objects are truthy) and silently drops the first condition! Always use `.and()`, `.or()`, and `.not()`.
- **Never use JS `+`, `-`, `*`, `/`, `<`, `>`**: Triggers `[Symbol.toPrimitive]` and throws `TypeError` (except `expr + ''` string concatenation, which calls `toString()`). Always use `.plus()`, `.minus()`, `.times()`, `.divide()`, `.lessThan()`, etc.
- **Fractional JS numbers are rejected**: `line.price.times(1.1)` throws `TypeError` because binary floats are not exact; write `line.price.times('1.1')`.
- **Null comparison**: `line.code.equals(null as any)` throws `TypeError`; write `line.code.isNull()`.
- **Mixing `integer` and `decimal` `Expr`**: `line.qtyInt.times(price.unitPrice)` is a TypeScript compile error and runtime `TypeError`; write `line.qtyInt.toDecimal().times(price.unitPrice)`.
- **Empty `isIn([])`**: Throws `TypeError`; `isIn` requires a non-empty array. Large arrays are automatically balanced into a binary tree of `or` nodes to avoid JSON depth limits.
- **Summing a looked-up value in a summary**: Calling `.sum()` on a column that came solely from a lookup throws `TypeError` to prevent double-counting; use `.single()` or multiply by a row-owned value first.
- **`.single()` on `.details()` rows**: Throws `TypeError`; `.single()` only applies to summary groups of an earlier `Output`.

---

## See Also

- [`Row<F>`](row.md). Row handles that expose fields as `Expr`.
- [`Output<C>`](output.md). Building tables and summaries from `Expr`.
- [Writing a Recipe](../writing/README.md). `constant`, `coalesce`, `case`, `count`, `status`, `graduated`, `allocate`.
