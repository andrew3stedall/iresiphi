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
  options: {
    identity: (keyof F & string) | readonly (keyof F & string)[];
    grain?: (keyof F & string) | readonly (keyof F & string)[];
  },
): RecordType<F>
```

- **`fields`** *(required)*: Map of field names to [`Field`](../classes/field.md) descriptors (`lookup` and `details` are reserved).
- **`options.identity`** *(required)*: Field name(s) that uniquely identify each record (`DUPLICATE_IDENTITY` on clashes).
- **`options.grain`** *(optional, default `options.identity`)*: Conceptual grain field name(s) when different from `identity`.

Returns a [`RecordType<F>`](../classes/record-type.md) with `.with(more)` for extending schemas.

```ts
const Line = rsp.record({
  id: rsp.text(),
  sku: rsp.text(),
  qty: rsp.decimal(),
  sold: rsp.date(),
}, {identity: 'id'});
```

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

- **`options.path`** *(optional)*: Explicit column name or JSON pointer when it differs from the property name. The pointer `''` is the element itself, for an array of plain values such as `["INV-1", "INV-2"]`.
- **`options.nullable`** *(optional, default `false`)*: Permits missing (`null`) values in input data.

```ts
const Event = rsp.record({
  id: rsp.text({path: 'Event ID'}),
  count: rsp.integer(),
  amount: rsp.decimal(),
  active: rsp.boolean(),
  booked: rsp.date(),
  loggedAt: rsp.timestamp({nullable: true}),
}, {identity: 'id'});

const EventMonth = Event.with({month: rsp.month()});
const EventQuarter = Event.with({quarter: rsp.period()});
```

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
    unique?: {[check: string]: (keyof F & string) | readonly (keyof F & string)[]};
  },
): Row<F>
```

Declares a named input returning a [`Row<F>`](../classes/row.md) handle. Bind `id` at run time with [`csv`, `json`, `ndjson`, `xlsx`, `sqlite`](../functions/README.md#file-binding-functions) (or experimental `parquet`, `arrow`, `postgres`, `snowflake`).

- **`id`** *(required)*: Source ID used in runtime `Bindings`.
- **`record`** *(required)*: [`RecordType`](../classes/record-type.md) schema.
- **`layout.array`** *(optional)*: JSON pointer to the repeating array (`''` for a root array). Omit for CSV, XLSX, SQLite, Parquet, Arrow, databases, and NDJSON.
- **`layout.header`** *(optional, default `{}`)*: Fields inherited from the JSON object surrounding `array`.
- **`layout.fields`** *(optional)*: Per-source column name or JSON pointer overrides.
- **`layout.nested`** *(optional, default `[]`)*: Outermost-to-innermost nested array levels paired with fields inherited at each level (cannot be combined with `array`).
- **`layout.unique`** *(optional, default `{}`)*: Business-key uniqueness checks. Clashing rows are kept with `_status === 'duplicate'`.

```ts
const lines = rsp.source('lines', Line, {
  array: '/lines',
  header: {sold: '/date'},
  fields: {qty: '/quantity'},
  unique: {onePerSku: ['sku', 'sold']},
});
```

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

- **`id`** *(required)*: Population ID.
- **`record`** *(required)*: `each`'s record extended with one `rsp.month()` or `rsp.period()` field.
- **`options.each`** *(required)*: Recipient `source()` handle.
- **`options.months`** *(mutually exclusive with `periods`)*: Monthly period keys (`'YYYY-MM'`, array, or source field `Expr<'text'>`).
- **`options.periods` + `options.calendar`** *(mutually exclusive with `months`)*: Period keys under `'month'`, `'day'`, `'quarter'`, `'custom'`, or `{week: {start: 'monday'}}`.
- **`options.boundaries`** *(required for `calendar: 'custom'`)*: `{start, end}` date field names on the period source (`start <= date < end`).
- **`options.where`** *(optional)*: Pre-lookup boolean predicate filtering `each` rows.

```ts
const CustomerMonth = Customer.with({month: rsp.month()});
const pop = rsp.population('customer_month', CustomerMonth, {
  each: customers,
  months: ['2026-01', '2026-02'],
  where: customers.active.equals(true),
});

const CustomerQuarter = Customer.with({quarter: rsp.period()});
const qPop = rsp.population('customer_quarter', CustomerQuarter, {
  each: customers,
  periods: ['2026-Q1', '2026-Q2'],
  calendar: 'quarter',
});
```

---

## Relationship Conditions (`When`)

Pass these in `when` on [`.lookup()`](../classes/row.md#lookup) or [`.details()`](../classes/row.md#details).

### `validOn`

```ts
rsp.validOn<K extends 'date' | 'timestamp'>(
  date: Expr<K>,
  validFrom: Expr<NoInfer<K>>,
  validTo: Expr<NoInfer<K>>,
): When
```

Matches target rows in effect on `date`: `validFrom <= date < validTo` (`null` `validTo` is open-ended).

```ts
const rate = lines.lookup(rates, {
  on: {sku: lines.sku},
  when: rsp.validOn(lines.sold, rates.start, rates.end),
});
```

### `inRange`

```ts
rsp.inRange<K extends 'decimal' | 'integer' | 'date' | 'timestamp'>(
  value: Expr<K>,
  lower: Expr<NoInfer<K>>,
  upper: Expr<NoInfer<K>>,
  bounds: 'half_open' | 'inclusive' | 'upper_inclusive' | 'exclusive' = 'half_open',
): When
```

- **`bounds`** *(optional, default `'half_open'`)*:
  - `'half_open'`: `lower <= value < upper`
  - `'inclusive'`: `lower <= value <= upper`
  - `'upper_inclusive'`: `lower < value <= upper`
  - `'exclusive'`: `lower < value < upper`
- A `null` `lower` or `upper` is open-ended. Multiple `inRange()` conditions may be passed in `when: [...]`.

```ts
const band = shipments.lookup(bands, {
  on: {zone: shipments.zone},
  when: rsp.inRange(shipments.weight, bands.minKg, bands.maxKg, 'upper_inclusive'),
});
```

### `inMonth`

```ts
rsp.inMonth(date: Expr<'date'>, month: Expr<'text'>): When
```

Matches target rows whose calendar `date` falls within a population row's `month` (`'YYYY-MM'`).

```ts
const sales = pop.details(txns, {
  on: {customer: pop.id},
  when: rsp.inMonth(txns.booked, pop.month),
});
```

### `inPeriod`

```ts
rsp.inPeriod(date: Expr<'date'>, period: Expr<'text'>, calendar: Calendar): When
```

Matches target rows whose calendar `date` falls within a population row's `period` under `calendar` (`'month'`, `'day'`, `'quarter'`, `'custom'`, or `{week: {start: ...}}`).

```ts
const qSales = qPop.details(txns, {
  on: {customer: qPop.id},
  when: rsp.inPeriod(txns.booked, qPop.quarter, 'quarter'),
});
```

---

## Expression Helpers

### `constant`

```ts
rsp.constant<K extends Kind>(kind: K, value: Constant<K>): Expr<K>
```

Creates a typed literal [`Expr<K>`](../classes/expr.md) when no other `Expr` establishes the type.

```ts
const remaining = rsp.constant('decimal', 100).minus(share);
const zero = rsp.constant('decimal', '0.00');
const startDay = rsp.constant('date', '2026-01-01');
```

### `coalesce`

```ts
rsp.coalesce<K extends Kind>(value: Expr<K>, ...others: Operand<K>[]): Expr<K>
```

Returns the first non-null value among `value` and `others` (all of type `K`).

```ts
const note = rsp.coalesce(lines.note, lines.sku, 'none');
const total = rsp.coalesce(refunds.amount.sum(), '0.00');
```

### `joinText`

```ts
rsp.joinText(values: readonly Operand<'text'>[], separator = ''): Expr<'text'>
```

Concatenates text values with `separator` between them (returns `null` if any element is `null`; convert non-text values with `.toText()`).

```ts
const fullKey = rsp.joinText([lines.region, lines.sku], '-');
```

### `case`

```ts
// Overload 1: `then` is an Expr<K>
rsp.case<K extends Kind>(when: Expr<'boolean'>, then: Expr<K>, otherwise: Operand<K>): Expr<K>
// Overload 2: `otherwise` is an Expr<K>
rsp.case<K extends Kind>(when: Expr<'boolean'>, then: Constant<K>, otherwise: Expr<K>): Expr<K>
// Overload 3: both branches are plain JS constants (string | boolean | number | bigint; use rsp.constant() for decimals/dates/timestamps)
rsp.case<A extends string | boolean | number | bigint>(
  when: Expr<'boolean'>,
  then: A,
  otherwise: A,
): Expr<KindOf<A>>
```

Returns `then` where `when` is `true`, and `otherwise` where `when` is `false` or `null`. (`case` is a JS keyword, so call `rsp.case(...)` or `import {case as whenCase} from '@iresiphi/node'`.)

```ts
const band = rsp.case(lines.qty.atLeast('100'), 'bulk', 'standard');
const adjusted = rsp.case(lines.active, lines.qty.times('0.90'), lines.qty);
```

### `count`

```ts
rsp.count(what: AnyRows | AnyOutput | Expr<Kind>, options?: {where?: Expr<'boolean'>}): Expr<'integer'>
```

- **`what`** *(required)*: `.details()` rows or an earlier [`Output`](../classes/output.md) to count rows (`count_records`), or one of their `Expr` fields/columns to count non-null values (`count_non_null`).
- **`options.where`** *(optional)*: Boolean predicate selecting which rows count (decides before the value expression runs).

```ts
const summary = rsp.output('summary', {
  oneRowPer: review.customer,
  columns: {
    rows: rsp.count(review),
    matchedRows: rsp.count(review, {where: rsp.status(review).equals('matched')}),
    pricedRows: rsp.count(review.expected),
  },
});
```

### `status`

```ts
rsp.status(rows?: AnyOutput): Expr<'text'>
```

- `rsp.status(output)`: status of each row of `output` inside `where` when summarizing `output`.
- `rsp.status()`: status of the row being written inside an output's `filter` or summary columns.

Values: `'matched'`, `'unmatched'`, `'ambiguous'`, `'duplicate'`, `'incomplete'` (window/summary rows), `'unresolved'` (grouped outputs). To find every row with a problem, write `rsp.status().equals('matched').not()`. Comparing with a word that the row cannot have, such as `'unresolved'` for a row of a source or `'Unmatched'` with a capital, finds no rows. Validation lists it under `warnings` and a run among its diagnostics, as `IMPOSSIBLE_STATUS`.

A variance is null when a line has no rate, and a filter drops a row whose condition is null. To keep unpriced lines in an exceptions table, ask for the status too: `filter: variance.equals('0').not().or(rsp.status().equals('matched').not())`.

```ts
const problemsOnly = rsp.output('problems', {
  oneRowPer: lines,
  columns: {id: lines.id, expected},
  filter: rsp.status().equals('matched').not(),
});
```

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
    rounding?: Rounding; // default 'half_even'
  },
): Expr<'decimal'>
```

- **`quantity`** *(required)*: Anchor numeric expression to charge across tiers.
- **`options.lower`**, **`options.upper`**, **`options.rate`** *(required)*: Direct fields on a matched `.details()` tier schedule (`upper` may be nullable for an open top band).
- **`options.bounds`** *(required)*: `'half_open'`, `'inclusive'`, `'upper_inclusive'`, or `'exclusive'`. It changes the charge for an integer `quantity`, as shown below.
- **`options.scale`** *(required)*: Decimal places (`0..38`).
- **`options.rounding`** *(optional, default `'half_even'`)*: `'half_even'`, `'toward_zero'`, `'ceiling'`, `'away_from_zero'`, or `'half_away_from_zero'`. [Rounding modes](../classes/expr.md#rounding-modes) compares them.

Must stand alone as a column value in `output({columns})`; only the output's `filter` may reference it.

```ts
const schedule = usage.details(tiers, {on: {plan: usage.plan}});
const charges = rsp.output('charges', {
  oneRowPer: usage,
  columns: {
    id: usage.id,
    charge: rsp.graduated(usage.qty, {
      lower: schedule.lo,
      upper: schedule.hi,
      rate: schedule.rate,
      bounds: 'half_open',
      scale: 2,
      rounding: 'half_even',
    }),
  },
});
```

Many rows can share a schedule. That is reported as `DETAIL_MULTIPLE_PARENTS` only when something other than a graduated charge reads the schedule too, through the same details or another lookup.

A decimal `quantity` is a width, so `bounds` does not change its charge where one band ends and the next begins. An integer `quantity` counts units from 1, and `bounds` says which band has the unit at the end of one. With bands of 0 to 10 at 5.00 and from 10 at 3.00, 15 whole units are charged:

| `bounds` | At 5.00 | At 3.00 | Charge |
| --- | --- | --- | --- |
| `'half_open'` | 9 | 6 | 63.00 |
| `'upper_inclusive'` | 10 | 5 | 65.00 |

For bands that touch, `'inclusive'` counts the shared unit twice and `'exclusive'` leaves it out. An integer quantity gets no charge when any two bands of its schedule share a unit or leave one out between them, even beyond the quantity.

When the first ten units belong to the first band, use `'upper_inclusive'`:

```ts
// usage.qty is declared with rsp.integer()
const charge = rsp.graduated(usage.qty, {
  lower: schedule.lo,
  upper: schedule.hi,
  rate: schedule.rate,
  bounds: 'upper_inclusive',
  scale: 2,
});
```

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

- **`options.by`** *(required)*: Weight expression per population member.
- **`options.scale`** *(required)*: Target decimal places (`0..38`).
- **`options.residual`** *(required)*: `'largest_remainder'` distributes rounding remainder deterministically so shares conserve `quantity`; `'report'` rounds each share and records the remainder in evidence.
- **`options.among`** *(optional)*: Boolean predicate restricting eligible recipients.
- **`options.nullWeight`** *(optional)*: `'zero'` treats null weights as zero instead of failing.
- **`options.unallocated`** *(optional)*: `'report'` records unallocated partitions instead of failing.

Must stand alone as a column value in `output({columns})`; only the output's `filter` may reference it.

```ts
const target = pop.lookup(targets, {on: {region: pop.region, month: pop.month}});
const shares = rsp.output('shares', {
  oneRowPer: pop,
  columns: {
    customer: pop.id,
    month: pop.month,
    goal: rsp.allocate(target.goal, {
      by: pop.weight,
      scale: 2,
      residual: 'largest_remainder',
      nullWeight: 'zero',
    }),
  },
});
```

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

Defines a result table returning an [`Output`](../classes/output.md).

- **`id`** *(required)*: Unique table name across the recipe.
- **`options.oneRowPer`** *(required)*: Anchor `Row`, upstream `Column` / `Column[]` for grouped summaries, or `[]` for a grand total.
- **`options.columns`** *(required)*: Output column definitions.
- **`options.eligible`** *(optional)*: Pre-lookup boolean predicate on the anchor's own fields (refuses totals in every case with `UNSUPPORTED_OPERATION`).
- **`options.filter`** *(optional)*: Post-lookup boolean filter on finished rows.
- **`options.include`** *(optional)*: Extra `.lookup()` handle(s) to match and include in evidence.

```ts
const review = rsp.output('review', {
  oneRowPer: lines,
  eligible: lines.qty.moreThan('0'),
  columns: {
    id: lines.id,
    sku: lines.sku,
    expected: lines.qty.times(rate.rate).round(2),
  },
  filter: rsp.status().equals('matched'),
});
```

---

## `stack`

```ts
rsp.stack<O extends AnyOutput>(id: string, outputs: readonly [O, AnyOutput, ...AnyOutput[]]): O
```

Concatenates two or more source- or population-anchored outputs with identical column names and types (no summaries, detail outputs, or nested stacks). Rows keep their order and evidence.

```ts
const allLines = rsp.stack('lines', [aLines, bLines]);
const byCarrier = rsp.output('by_carrier', {
  oneRowPer: allLines.carrier,
  columns: {charge: allLines.charge.sum()},
});
```

---

## `window`

```ts
interface WindowSpec {
  function: 'row_number' | 'rank' | 'dense_rank' | 'lag' | 'lead' | 'running_sum' | 'running_min' | 'running_max' | 'running_count';
  partitionBy?: readonly string[];
  orderBy: readonly {field: string; descending?: boolean}[];
  value?: string;
  offset?: number; // default 1 for lag/lead
}

rsp.window<O extends AnyOutput, C extends {[name: string]: WindowSpec}>(
  id: string,
  options: {over: O; columns: C},
): O & Output<{[N in keyof C]: Expr<any>}>
```

Appends partitioned ranking, offset, and running aggregate columns to the finished rows of an earlier output `over`. Include `over` in `rsp.recipe(...)` before the window output.

```ts
const ranked = rsp.window('ranked', {
  over: review,
  columns: {
    rowNum: {
      function: 'row_number',
      partitionBy: ['sku'],
      orderBy: [{field: 'expected', descending: true}],
    },
    prevExpected: {
      function: 'lag',
      partitionBy: ['sku'],
      orderBy: [{field: 'id'}],
      value: 'expected',
      offset: 1,
    },
  },
});
```

---

## `recipe`

```ts
rsp.recipe(
  name: string,
  outputs: AnyOutput | readonly AnyOutput[],
  options?: {annotations?: {[name: string]: unknown}},
): Recipe
```

- **`name`** *(required)*: Human-readable recipe name.
- **`outputs`** *(required)*: One `Output` or an ordered array of `Output`s (dependent summaries are ordered automatically).
- **`options.annotations`** *(optional)*: Metadata notes that do not change `recipe.hash` (must not contain machine-local paths).

Collects all sources, populations, relationships, and required capabilities (`'population'`, `'allocation'`) from `outputs` and returns a Rust-validated [`Recipe`](../classes/recipe.md).

```ts
const compiled = rsp.recipe('Invoice review', [review, ranked], {
  annotations: {owner: 'finance-ops'},
});
```

---

## See Also

- [Classes & Handle Types](../classes/README.md). Dedicated pages for `RecordType`, `Field`, `Row`, `Expr`, `Output`, `Recipe`.
- [Functions & Files](../functions/README.md). Binding files and executing the compiled `Recipe`.
