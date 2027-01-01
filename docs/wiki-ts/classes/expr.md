# `Expr<K>`

[Home](../README.md) · [Classes](README.md) · **`Expr`**

Declarative typed expression type *(exported type-only: `export type {Expr}`)* representing a value computed for each row at run time. Because `Expr` is exported only as a TypeScript type, `value instanceof rsp.Expr` is not valid at runtime.

Obtain `Expr<K>` values by reading fields from a [`Row`](row.md) (`orders.qty`), reading columns from an [`Output`](output.md) (`review.billed`), wrapping a literal with [`rsp.constant()`](../writing/README.md#constant), or calling methods on an existing `Expr`.

Because JavaScript does not support operator overloading, all arithmetic, comparison, and boolean operations are methods on `Expr<K>`.

---

## Properties

| Property | Type | Description |
| --- | --- | --- |
| `kind` | `readonly K` | Logical type of the expression: `'text' \| 'decimal' \| 'integer' \| 'date' \| 'timestamp' \| 'boolean'`. |

---

## Methods

### Arithmetic

All arithmetic methods require `K` to be `'decimal'` or `'integer'` (`Numeric`). `other` accepts `Operand<K>` (another `Expr<K>` or a typed `Constant<K>`).

| Method | Signature | Parameters & Defaults | Returns |
| --- | --- | --- | --- |
| `plus` | `expr.plus(other: Operand<K>)` | `other`: same numeric type (`Expr<K>`, safe integer `number`/`bigint`, or exact decimal `string` for decimals). | `Expr<K>` |
| `minus` | `expr.minus(other: Operand<K>)` | `other`: same numeric type. | `Expr<K>` |
| `times` | `expr.times(other: Operand<K>)` | `other`: same numeric type. | `Expr<K>` |
| `divide` | `expr.divide(other: Operand<K>, options: Division)` | `other`: same numeric type. `options`: `{scale: number (0..38, required), rounding?: Rounding ('half_even' \| 'toward_zero' \| 'ceiling' \| 'away_from_zero' \| 'half_away_from_zero', default 'half_even'), onZero?: 'error' \| 'null' (default 'error')}`. | `Expr<'decimal'>` |
| `negate` | `expr.negate()` | *(none)* | `Expr<K>` |
| `abs` | `expr.abs()` | *(none)* | `Expr<K>` |
| `round` | `expr.round(scale: number, rounding?: Rounding)` | *(Decimal only)* `scale`: integer `0..38`. `rounding`: `'half_even'` (default), `'toward_zero'`, `'ceiling'`, `'away_from_zero'`, or `'half_away_from_zero'` ([compared below](#rounding-modes)). | `Expr<'decimal'>` |

```ts
const gross = line.qty.times(price.unitPrice);
const net = gross.minus(line.discount).plus(line.surcharge);
const unitCost = net.divide(line.qty, {scale: 4, rounding: 'half_even', onZero: 'null'});
const reversed = net.negate();
const magnitude = net.abs();
const rounded = net.round(2, 'half_even');
```

#### Rounding modes

Ordinary commercial rounding, which is what many invoices and Excel's `ROUND` do, is `'half_away_from_zero'`. `'away_from_zero'` is not: it moves every value that is not exact.

| Mode | 0.121 | 0.125 | -0.125 | Rule |
| --- | --- | --- | --- | --- |
| `'half_even'` (default) | 0.12 | 0.12 | -0.12 | To the nearest; an exact half goes to the even digit. |
| `'half_away_from_zero'` | 0.12 | 0.13 | -0.13 | To the nearest; an exact half goes away from zero. |
| `'toward_zero'` | 0.12 | 0.12 | -0.12 | Drops the digits past `scale`. |
| `'ceiling'` | 0.13 | 0.13 | -0.12 | Up, toward positive infinity. |
| `'away_from_zero'` | 0.13 | 0.13 | -0.13 | Away from zero, whatever is left over. |

---

### Comparisons and null checks

All comparison methods use SQL-style three-valued null logic (`null` on either side yields `null`).

| Method | Signature | Parameters | Returns |
| --- | --- | --- | --- |
| `equals` | `expr.equals(other: Operand<K>)` | `other`: same scalar type `K`. | `Expr<'boolean'>` |
| `lessThan` | `expr.lessThan(other: Operand<K>)` | `other`: same scalar type `K`. | `Expr<'boolean'>` |
| `atMost` | `expr.atMost(other: Operand<K>)` | `other`: same scalar type `K`. | `Expr<'boolean'>` |
| `moreThan` | `expr.moreThan(other: Operand<K>)` | `other`: same scalar type `K`. | `Expr<'boolean'>` |
| `atLeast` | `expr.atLeast(other: Operand<K>)` | `other`: same scalar type `K`. | `Expr<'boolean'>` |
| `isIn` | `expr.isIn(values: readonly Operand<K>[])` | `values`: non-empty array of `Expr<K>` or `Constant<K>`. | `Expr<'boolean'>` |
| `isNull` | `expr.isNull()` | *(none)*. Always returns `true` or `false`, never `null`. | `Expr<'boolean'>` |

```ts
const isAu = line.country.equals('AU');
const small = line.qty.lessThan('10');
const upToTen = line.qty.atMost('10');
const positive = line.qty.moreThan('0');
const atLeastOne = line.qty.atLeast('1');
const domestic = line.country.isIn(['AU', 'NZ']);
const missingNote = line.note.isNull();
```

---

### Boolean logic

Applies to `Expr<'boolean'>` only.

| Method | Signature | Parameters | Returns |
| --- | --- | --- | --- |
| `and` | `cond.and(other: Expr<'boolean'>)` | `other`: must be `Expr<'boolean'>` (plain JS `boolean` is rejected). | `Expr<'boolean'>` |
| `or` | `cond.or(other: Expr<'boolean'>)` | `other`: must be `Expr<'boolean'>` (plain JS `boolean` is rejected). | `Expr<'boolean'>` |
| `not` | `cond.not()` | *(none)* | `Expr<'boolean'>` |

```ts
const eligible = line.qty.moreThan('0').and(line.country.equals('AU'));
const flagged = line.note.isNull().or(line.amount.lessThan('0'));
const hasNote = line.note.isNull().not();
```

---

### Text

Applies to `Expr<'text'>` only. Each returns `null` when its input is `null`. Positions count Unicode code points from `0`, or back from the end when negative. Literal string parameters are written in the recipe (not expressions).

| Method | Signature | Parameters & Defaults | Returns |
| --- | --- | --- | --- |
| `trim` | `expr.trim()` | *(none)*. Removes Unicode whitespace from both ends. | `Expr<'text'>` |
| `upper` | `expr.upper()` | *(none)*. Converts to uppercase. | `Expr<'text'>` |
| `lower` | `expr.lower()` | *(none)*. Converts to lowercase. | `Expr<'text'>` |
| `slice` | `expr.slice(start: number, end?: number)` | `start`: safe integer index. `end`: optional exclusive safe integer index (default end of string). | `Expr<'text'>` |
| `part` | `expr.part(separator: string, index: number)` | `separator`: non-empty literal separator. `index`: safe integer 0-based (or negative from end); `null` if missing. | `Expr<'text'>` |
| `replace` | `expr.replace(old: string, by: string)` | `old`: non-empty literal substring to replace everywhere. `by`: replacement string (may be `''`). | `Expr<'text'>` |
| `padStart` | `expr.padStart(length: number, fill: string)` | `length`: integer `1..1000`. `fill`: single Unicode character placed before the text. | `Expr<'text'>` |
| `padEnd` | `expr.padEnd(length: number, fill: string)` | `length`: integer `1..1000`. `fill`: single Unicode character placed after the text. | `Expr<'text'>` |
| `regexMatch` | `expr.regexMatch(pattern: string)` | `pattern`: literal regex validated statically (`INVALID_REGEX` on syntax error). | `Expr<'boolean'>` |
| `regexExtract` | `expr.regexExtract(pattern: string, group?: number)` | `pattern`: literal regex. `group`: non-negative safe integer capture group (default `0`, whole match); `null` when unmatched. | `Expr<'text'>` |
| `regexReplace` | `expr.regexReplace(pattern: string, replacement: string)` | `pattern`: literal regex. `replacement`: literal replacement for the first match. | `Expr<'text'>` |

```ts
const clean = line.code.trim().upper();
const lower = line.email.lower();
const prefix = clean.slice(0, 3);
const segment = line.sku.part('-', 1);
const spaced = line.name.replace('_', ' ');
const paddedLeft = line.seq.toText().padStart(6, '0');
const paddedRight = prefix.padEnd(6, 'X');
const isInv = line.ref.regexMatch('^INV-\\d{4}$');
const invNum = line.ref.regexExtract('^INV-(\\d{4})$', 1);
const relabelled = line.ref.regexReplace('^INV-', 'REF-');
```

---

### Dates and timestamps

Applies to `Expr<'date'>` and `Expr<'timestamp'>`. Each returns `null` when any operand is `null`. Results outside years 1 to 9999 fail with `DATE_OUT_OF_RANGE`.

| Method | Signature | Parameters & Defaults | Returns |
| --- | --- | --- | --- |
| `addDays` | `expr.addDays(days: Operand<'integer'>)` | *(Date only)* `days`: whole number (`number`, `bigint`, or `Expr<'integer'>`; negative shifts earlier). | `Expr<'date'>` |
| `addMonths` | `expr.addMonths(months: Operand<'integer'>)` | *(Date only)* `months`: whole number; clamps to the target month's last day (Jan 31 + 1 month = Feb 28/29). | `Expr<'date'>` |
| `daysSince` | `expr.daysSince(earlier: Operand<'date'>)` | *(Date only)* `earlier`: `Expr<'date'>` or `'YYYY-MM-DD'`. Negative when `this < earlier`. | `Expr<'integer'>` |
| `addSeconds` | `expr.addSeconds(seconds: Operand<'integer'>)` | *(Timestamp only)* `seconds`: whole seconds (`number`, `bigint`, or `Expr<'integer'>`), preserving fractional seconds. | `Expr<'timestamp'>` |
| `secondsSince` | `expr.secondsSince(earlier: Operand<'timestamp'>)` | *(Timestamp only)* `earlier`: `Expr<'timestamp'>` or RFC 3339 string. | `Expr<'integer'>` |
| `year` | `expr.year(timezone?)` | `timezone`: optional IANA zone or `±HH:MM` (timestamps only, default UTC; passing on `date` throws `TypeError`). | `Expr<'integer'>` |
| `quarter` | `expr.quarter(timezone?)` | Same `timezone` rule; returns `1..4`. | `Expr<'integer'>` |
| `month` | `expr.month(timezone?)` | Same `timezone` rule; returns `1..12`. | `Expr<'integer'>` |
| `week` | `expr.week(timezone?)` | Same `timezone` rule; returns ISO week `1..53`. | `Expr<'integer'>` |
| `day` | `expr.day(timezone?)` | Same `timezone` rule; returns `1..31`. | `Expr<'integer'>` |
| `dayOfWeek` | `expr.dayOfWeek(timezone?)` | Same `timezone` rule; returns ISO weekday `1` (Mon) through `7` (Sun). | `Expr<'integer'>` |
| `hour` | `expr.hour(timezone?)` | *(Timestamp only)* `timezone`: optional IANA zone or `±HH:MM` (default UTC); returns `0..23`. | `Expr<'integer'>` |
| `truncate` | `expr.truncate(unit, timezone?)` | `unit`: `'year' \| 'quarter' \| 'month' \| 'week' \| 'day'` (dates or timestamps) or `'hour' \| 'minute' \| 'second'` (timestamps only). `timezone`: optional for timestamps (default UTC); forbidden on `date`. | `Expr<K>` |

```ts
const due = bill.issued.addDays(bill.terms);
const nextMonth = bill.issued.addMonths(1);
const daysLate = bill.paid.daysSince(due);

const expiresAt = event.at.addSeconds(3600);
const elapsedSec = event.closedAt.secondsSince(event.at);
const y = event.at.year('UTC');
const q = bill.issued.quarter();
const m = event.at.month('Australia/Sydney');
const w = event.at.week('UTC');
const d = event.at.day('UTC');
const dow = event.at.dayOfWeek('UTC');
const h = event.at.hour('Australia/Sydney');
const monthStart = event.at.truncate('month', 'UTC');
const dayTrunc = bill.issued.truncate('month');
```

---

### Type conversions

Applies to any `K`. Invalid runtime conversions fail with `INVALID_CAST`.

| Method | Overloads / Signature | Parameters | Returns |
| --- | --- | --- | --- |
| `toText` | `expr.toText()` | *(none)* | `Expr<'text'>` |
| `toInteger` | `expr.toInteger()` | *(none)* | `Expr<'integer'>` |
| `toDecimal` | `expr.toDecimal()` | *(none)* | `Expr<'decimal'>` |
| `toDate` | `expr.toDate()` *(non-timestamp)*; `expr.toDate(timezone: string)` *(timestamp)* | `timezone`: required IANA zone or `±HH:MM` on `Expr<'timestamp'>`; forbidden on other kinds. | `Expr<'date'>` |
| `toTimestamp` | `expr.toTimestamp()` *(timestamp)*; `expr.toTimestamp(timezone: string)` *(date)*; `expr.toTimestamp(timezone?: string)` *(text)* | `timezone`: required on `Expr<'date'>`, optional on `Expr<'text'>` (required when text has no offset), omitted on `Expr<'timestamp'>`. Not callable on `boolean`, `integer`, or `decimal`. | `Expr<'timestamp'>` |
| `toBoolean` | `expr.toBoolean()` | *(none)* | `Expr<'boolean'>` |

```ts
const idText = line.seq.toText();
const wholeQty = line.rawQty.toInteger();
const amount = line.count.toDecimal().times(price.unitPrice);
const localDate = event.at.toDate('Australia/Sydney');
const startUtc = bill.issued.toTimestamp('UTC');
const parsedTs = line.rawTs.toTimestamp('UTC');
const flag = line.rawFlag.toBoolean();
```

---

### Aggregations

Applies to `.details()` rows or columns of an earlier `Output`.

| Method | Signature | Parameters & Defaults | Returns |
| --- | --- | --- | --- |
| `sum` | `expr.sum(options?: Where & {perLine?: boolean})` | *(Numeric only)* `where` selects rows. Set `perLine: true` when a lookup-based charge applies once per output row. | `Expr<K>` |
| `min` | `expr.min(options?: Where)` | `options.where`: optional `Expr<'boolean'>`. | `Expr<K>` |
| `max` | `expr.max(options?: Where)` | `options.where`: optional `Expr<'boolean'>`. | `Expr<K>` |
| `average` | `expr.average(options: Average)` | *(Numeric only)* `options`: `{scale: number (0..38, required), rounding?: Rounding (default 'half_even'), where?: Expr<'boolean'>}`. Returns `null` when no non-null values exist. | `Expr<'decimal'>` |
| `median` | `expr.median(options: PercentileOptions)` | *(Numeric only)* `options`: `{scale: number (0..38, required), interpolation?: 'linear' \| 'lower' \| 'higher' (default 'linear'), rounding?: Rounding (default 'half_even'), where?: Expr<'boolean'>}`. | `Expr<'decimal'>` |
| `percentile` | `expr.percentile(fraction: string, options: PercentileOptions)` | *(Numeric only)* `fraction`: exact decimal string between `'0'` and `'1'`. `options`: same `PercentileOptions` as `median`. | `Expr<'decimal'>` |
| `countDistinct` | `expr.countDistinct(options?: Where)` | `options.where`: optional `Expr<'boolean'>`. Nulls are ignored; `'10.5'` and `'10.50'` count as one value. | `Expr<'integer'>` |
| `single` | `expr.single()` | *(Summary groups only, none)* Reads the single value shared by every row in the group; fails with `CONTEXT_NOT_CONSTANT` if values differ. | `Expr<K>` |

```ts
const byCustomer = rsp.output('by_customer', {
  oneRowPer: review.customer,
  columns: {
    region: review.region.single(),
    total: review.billed.sum({where: rsp.status(review).equals('matched')}),
    lowest: review.billed.min(),
    highest: review.billed.max(),
    avg: review.billed.average({scale: 2, rounding: 'half_even'}),
    med: review.billed.median({scale: 2, interpolation: 'linear'}),
    p95: review.billed.percentile('0.95', {scale: 2, interpolation: 'higher'}),
    distinctSkus: review.sku.countDistinct(),
  },
});
```

---

### Formatting and primitive trap

| Method | Signature | Behavior |
| --- | --- | --- |
| `toString` | `expr.toString(): string` | Readable expression preview (truncated at 80 chars). |
| `[Symbol.toPrimitive]` | *(internal)* | Returns `toString()` for `'string'` hint; throws `TypeError` for numeric/default coercion (catching accidental JS `+`, `-`, `*`, `/`, `<`, `>` on `Expr`). |

```ts
console.log(net.toString());
```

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
| `rsp.status(rows?)` | Row resolution status (`'matched'`, `'unmatched'`, `'ambiguous'`, `'duplicate'`, `'incomplete'`, `'unresolved'`). |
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
- A default sum rejects values that may repeat a lookup amount. Use `.single()` for a value every row in the group shares. Use `review.expected.sum({perLine: true})` for an expected charge incurred on each row.
- **`.single()` on `.details()` rows**: Throws `TypeError`; `.single()` only applies to summary groups of an earlier `Output`.

---

## See Also

- [`Row<F>`](row.md). Row handles that expose fields as `Expr`.
- [`Output<C>`](output.md). Building tables and summaries from `Expr`.
- [Writing a Recipe](../writing/README.md). `constant`, `coalesce`, `case`, `count`, `status`, `graduated`, `allocate`.
