# Writing a Recipe in TypeScript

[Home](../README.md) · [All Symbols (A–Z)](../all-symbols.md) · **Writing a Recipe** · [Classes](../classes/README.md) · [Functions & Files](../functions/README.md) · [Types & Document Schema](../types/README.md)

Everything used to write a recipe is exported from `@iresiphi/node`. Follow this page **top-down** in the order you write a recipe:

1. Declare schemas and fields: [`record`](#record), [`text` / `decimal` / `integer` / `boolean` / `date` / `timestamp` / `month` / `period`](#field-helpers).
2. Name inputs and populations: [`source`](#source), [`population`](#population).
3. Relate rows: [`.lookup()`](../classes/row.md#lookup), [`.details()`](../classes/row.md#details), [`validOn`](#validon), [`inRange`](#inrange), [`inMonth`](#inmonth), [`inPeriod`](#inperiod).
4. Compute values, tiers, and shares: [`Expr`](../classes/expr.md), [`constant`](#constant), [`coalesce`](#coalesce), [`joinText`](#jointext), [`case`](#case), [`count`](#count), [`status`](#status), [`graduated`](#graduated), [`allocate`](#allocate).
5. Assemble tables and compile: [`output`](#output), [`stack`](#stack), [`window`](#window), [`recipe`](#recipe).

TypeScript catches misspelled fields, bad lookup keys, and mixed types at compile time; structural errors (such as combining values from unrelated rows) throw `TypeError` on the line that holds them; Rust validates the finished document inside `recipe()` and throws [`IresiphiError`](../classes/iresiphi-error.md).

---

## `record`

```ts
rsp.record<F extends Fields>(
  fields: F & {lookup?: never; details?: never},
  options: {identity: Names<F>; grain?: Names<F>},
): RecordType<F>
```

Declares what one row of a dataset holds. Returns a [`RecordType<F>`](../classes/record-type.md) with `.with(more)` for extending schemas.

---

## Field Helpers

```ts
rsp.text(options?: {path?: string; nullable?: boolean}): Field<'text'>
rsp.decimal(options?: {path?: string; nullable?: boolean}): Field<'decimal'>
rsp.integer(options?: {path?: string; nullable?: boolean}): Field<'integer'>
rsp.boolean(options?: {path?: string; nullable?: boolean}): Field<'boolean'>
rsp.date(options?: {path?: string; nullable?: boolean}): Field<'date'>
rsp.timestamp(options?: {path?: string; nullable?: boolean}): Field<'timestamp'>
rsp.month(): Field<'text'>
rsp.period(): Field<'text'>
```

Create typed [`Field<K>`](../classes/field.md) descriptors inside `record()`.

---

## `source`

```ts
rsp.source<F extends Fields>(
  id: string,
  record: RecordType<F>,
  layout?: {
    array?: string;
    header?: {[N in keyof F]?: string};
    fields?: {[N in keyof F]?: string};
    nested?: readonly (readonly [path: string, fields: {[N in keyof F]?: string}])[];
    unique?: {[check: string]: Names<F>};
  },
): Row<F>
```

Declares a named input returning a [`Row<F>`](../classes/row.md) handle. Bind a file to `id` at run time with [`csv`, `json`, `ndjson`, `xlsx`, or `sqlite`](../functions/README.md#file-bindings).

- **`array`**: JSON pointer to the array of rows (`''` when the root JSON document is an array). Omit for CSV, XLSX, SQLite, and NDJSON.
- **`header`**: Fields read from the JSON object surrounding `array`.
- **`fields`**: Per-source column name or JSON pointer overrides.
- **`nested`**: Arrays inside arrays from outermost in, each paired with fields inherited at that level, e.g. `nested: [['/invoices', {invoiceId: '/id'}], ['/lines', {}]]`. Cannot be combined with `array`.
- **`unique`**: Business-key uniqueness checks, e.g. `{billedOnce: ['shipment', 'charge']}`. Clashing rows are kept with `_status === 'duplicate'`.

---

## `population`

```ts
rsp.population<F extends Fields>(
  id: string,
  record: RecordType<F>,
  options: {
    each: AnyRows;
    where?: Expr<'boolean'>;
  } & (
    | {months: string | readonly string[] | Expr<'text'>; periods?: never; calendar?: 'month'; boundaries?: never}
    | {periods: string | readonly string[] | Expr<'text'>; months?: never; calendar: Calendar; boundaries?: {start: string; end: string}}
  ),
): Row<F>
```

Creates one row for every `each` row in every declared period, even where no activity occurred.

- `record` must be `each`'s record extended with exactly one `rsp.month()` or `rsp.period()` field (e.g. `Store.with({month: rsp.month()})`).
- Pass `months` (shorthand for monthly calendars) or `periods` with `calendar` (`'month'`, `'day'`, `'quarter'`, `'custom'`, or `{week: {start: 'monday'}}`).
- For `calendar: 'custom'`, `periods` must be a source field and `boundaries` names the `{start, end}` date fields on that source (`start <= date < end`).
- `where` filters `each` rows before any lookup (cannot reference lookups).

---

## Relationship Conditions (`When`)

Pass these in `when` on [`.lookup()`](../classes/row.md#lookup) or [`.details()`](../classes/row.md#details). A field read through a lookup that is unmatched or ambiguous is `null` and marks the row unresolved. This holds also when the field is read inside the calculated key of another lookup that the row reads, but not for totals over details.

### `validOn`

```ts
rsp.validOn<K extends 'date' | 'timestamp'>(
  date: Expr<K>,
  validFrom: Expr<NoInfer<K>>,
  validTo: Expr<NoInfer<K>>,
): When
```

Matches target rows in effect on `date` (date or timestamp): `validFrom <= date < validTo`. A `null` `validTo` is open-ended.

### `inRange`

```ts
rsp.inRange<K extends 'decimal' | 'integer' | 'date' | 'timestamp'>(
  value: Expr<K>,
  lower: Expr<NoInfer<K>>,
  upper: Expr<NoInfer<K>>,
  bounds: 'half_open' | 'inclusive' | 'upper_inclusive' | 'exclusive' = 'half_open',
): When
```

Matches target rows whose band contains `value` (default `lower <= value < upper`). A `null` bound is open-ended. Multiple `inRange()` conditions may be passed in `when: [...]`.

### `inMonth`

```ts
rsp.inMonth(date: Expr<'date'>, month: Expr<'text'>): When
```

Matches target rows whose calendar `date` falls within a population row's `month` (`'YYYY-MM'`).

### `inPeriod`

```ts
rsp.inPeriod(date: Expr<'date'>, period: Expr<'text'>, calendar: Calendar): When
```

Matches target rows whose calendar `date` falls within a population row's `period` under the declared `calendar` (`'month'`, `'day'`, `'quarter'`, `'custom'`, or `{week: {start: ...}}`).

---

## Expression Helpers

### `constant`

```ts
rsp.constant<K extends Kind>(kind: K, value: Constant<K>): Expr<K>
```

Creates a typed literal [`Expr<K>`](../classes/expr.md) when no other `Expr` establishes the type (e.g. `rsp.constant('decimal', 100).minus(share)` or `rsp.constant('decimal', '0.00')` as a column value).

### `coalesce`

```ts
rsp.coalesce<K extends Kind>(value: Expr<K>, ...others: Operand<K>[]): Expr<K>
```

Returns the first non-null value among `value` and `others` (all of type `K`).

### `joinText`

```ts
rsp.joinText(values: readonly Operand<'text'>[], separator = ''): Expr<'text'>
```

Returns the text values one after another with `separator` between them: `rsp.joinText([line.region, line.code], '-')`. It is null when any value is null, so give one that may be missing as `rsp.coalesce(value, '')`. A value of another type needs `.toText()`.

### `case`

```ts
rsp.case<K extends Kind>(
  when: Expr<'boolean'>,
  then: Expr<K> | Constant<K>,
  otherwise: Expr<K> | Constant<K>,
): Expr<K>
```

Returns `then` where `when` is `true`, and `otherwise` where `when` is `false` or `null`. Note: `case` is a reserved keyword in JS, so access it as `rsp.case(...)` or `import {case as whenCase} from '@iresiphi/node'`.

### `count`

```ts
rsp.count(what: AnyRows | AnyOutput | Expr<Kind>, options?: {where?: Expr<'boolean'>}): Expr<'integer'>
```

Pass `.details()` rows or an earlier [`Output`](../classes/output.md) to count rows (`count_records`), or pass one of their field/column `Expr` values to count non-null values (`count_non_null`).

`where` picks the rows that count, here as in `.sum()` and the other totals. The filter decides first: a line it leaves out cannot fail the measure, even when its value cannot be calculated. What the line read still counts toward its status.

### `status`

```ts
rsp.status(rows?: AnyOutput): Expr<'text'>
```

- `rsp.status(lines)`: status of each row of output `lines`, for use in `where` when summarizing `lines`.
- `rsp.status()`: status of the row being written, for use in an output's `filter` and in summary columns.

Values: `'matched'`, `'unmatched'`, `'ambiguous'`, `'duplicate'` (and `'unresolved'` / `'incomplete'` on grouped outputs).

### `graduated`

```ts
rsp.graduated(
  quantity: Expr<'decimal' | 'integer'>,
  options: {
    lower: Expr<'decimal' | 'integer'>;
    upper: Expr<'decimal' | 'integer'>;
    rate: Expr<'decimal' | 'integer'>;
    bounds: RangeBounds;
    scale: number;
    rounding?: Rounding;
  },
): Expr<'decimal'>
```

Evaluates marginal charges across bands of a matched `.details()` tier schedule. Must stand alone as a column value in `output({columns})`; only the output's `filter` may reference it.

### `allocate`

```ts
rsp.allocate(
  quantity: Expr<'decimal'>,
  options: {
    by: Expr<'decimal'> | Expr<'integer'>;
    scale: number;
    residual: 'largest_remainder' | 'report';
    among?: Expr<'boolean'>;
    nullWeight?: 'zero';
    unallocated?: 'report';
  },
): Expr<'decimal'>
```

Shares a decimal `quantity` (read through a single `.lookup()` from a population) across matching population rows in proportion to `by`.

- `residual: 'largest_remainder'` distributes the rounding remainder deterministically so shares sum exactly to `quantity`; `'report'` rounds each share and records the remainder in evidence.
- `among` restricts which population rows receive a share.
- `nullWeight: 'zero'` and `unallocated: 'report'` opt into non-error handling for missing weights or unallocated partitions.
- Must stand alone as a column value in `output({columns})`; only the output's `filter` may reference that allocation expression.

---

## `output`

```ts
rsp.output<C extends Columns, P extends AnyRows | Expr<any> | readonly Expr<any>[]>(
  id: string,
  options: {
    oneRowPer: P;
    columns: C;
    eligible?: Expr<'boolean'>;
    filter?: Expr<'boolean'>;
    include?: AnyRows | readonly AnyRows[];
  },
): Output<C> & KeyColumns<P>
```

Defines a result table returning an [`Output`](../classes/output.md). See [`Output`](../classes/output.md) for grouping (`oneRowPer`), summary rules, and edge cases.

---

## `stack`

```ts
rsp.stack<O extends AnyOutput>(id: string, outputs: readonly [O, AnyOutput, ...AnyOutput[]]): O
```

One table of the rows of earlier outputs: the first output's rows, then the next's. Every output has the same columns with the same types, and one row for each record of a source or population: a summary, a detail output or another stack cannot be one of them. No row is merged or dropped, and each row's evidence names the record it came from. The result has the first output's columns. Throws `TypeError` when `outputs` is not two or more outputs, when one is listed twice, or when their columns differ. See [the guide](../../authoring.md#sources-with-different-layouts).

```ts
const lines = rsp.stack('lines', [aLines, bLines]);
const byCarrier = rsp.output('by_carrier', {oneRowPer: lines.carrier, columns: {charge: lines.charge.sum()}});
```

---

## `window`

```ts
rsp.window<O extends AnyOutput, W extends {[name: string]: WindowSpec}>(
  id: string,
  options: {over: O; columns: W},
): Output<...>
```

Computes partitioned ranking (`row_number`, `rank`, `dense_rank`), offset (`lag`, `lead`), and running aggregate (`running_sum`, `running_min`, `running_max`, `running_count`) columns over the finished rows of an earlier output `over`. Include `over` in `rsp.recipe(...)` before the window output.

---

## `recipe`

```ts
rsp.recipe(
  name: string,
  outputs: AnyOutput | readonly AnyOutput[],
  options?: {annotations?: {[name: string]: unknown}},
): Recipe
```

Collects all sources, populations, relationships, and required capabilities (`'population'`, `'allocation'`) from `outputs`, orders dependent summaries after the outputs they read, and returns a Rust-validated [`Recipe`](../classes/recipe.md). `annotations` are metadata notes that do not change `recipe.hash` (and cannot contain machine-local paths).

---

## See Also

- [Classes & Handle Types](../classes/README.md). Dedicated pages for `RecordType`, `Field`, `Row`, `Expr`, `Output`, `Recipe`.
- [Functions & Files](../functions/README.md). Binding files and executing the compiled `Recipe`.
