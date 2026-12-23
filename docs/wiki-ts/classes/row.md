# `Row<F>`

[Home](../README.md) · [Classes](README.md) · **`Row`**

Typed row handle returned by [`rsp.source()`](../writing/README.md#source), [`rsp.population()`](../writing/README.md#population), [`.lookup()`](#lookup), and [`.details()`](#details).

Each declared field on the underlying [`RecordType<F>`](record-type.md) appears as a read-only property of type [`Expr<F[N]['kind']>`](expr.md), alongside `.lookup()` and `.details()` for relating datasets.

---

## Type Definition & `RowOf`

```ts
export type Row<F extends Fields> =
  {readonly [N in keyof F]: Expr<F[N]['kind']>}
  & AnyRows
  & {
    lookup<T extends Fields>(
      target: Row<T>,
      how: Match<T> & {oneToOne?: boolean; strict?: boolean},
    ): Row<T>;
    details<T extends Fields>(
      target: Row<T>,
      how: Match<T> & {complete?: boolean},
    ): Row<T>;
  };

export type RowOf<R> = R extends RecordType<infer F> ? Row<F> : never;
```

### `RowOf`

Use `rsp.RowOf<typeof MyRecord>` to type helper functions that accept rows of a record:

```ts
function lineTotal(line: rsp.RowOf<typeof Order>, price: rsp.RowOf<typeof Price>) {
  return line.qty.times(price.unit_price).round(2);
}
```

---

## Properties

| Property | Type | Description |
| --- | --- | --- |
| `row.<field>` | `Expr<F[N]['kind']>` | Every declared field of the record, bound to this row's scope and lookup path. |

Accessing a nonexistent property at runtime (in untyped JS or via `any`) throws a `TypeError` via a guarded `Proxy`, including a close-match typo suggestion (ignoring `then` and `toJSON` so `Promise` and `JSON.stringify` probes behave normally).

---

## Methods

| Method | Signature | Description |
| --- | --- | --- |
| [`lookup`](#lookup) | `row.lookup(target, {on?, when?, name?, oneToOne?, strict?})` | Find the single matching row in `target` (`many_to_one` or `one_to_one`). |
| [`details`](#details) | `row.details(target, {on?, when?, name?, complete?})` | Find every matching row in `target` (`one_to_many`), for totals or detail outputs. |

---

### `lookup`

Find the one `target` row that matches each row of `this`.

#### Syntax

```ts
row.lookup<T extends Fields>(
  target: Row<T>,
  how: {
    on?: Matching<T> | MatchingPairs<T>;
    when?: When | readonly When[];
    name?: string;
    oneToOne?: boolean;
    strict?: boolean;
  },
): Row<T>
```

#### Arguments

- **`target`** *(required)*: Row handle returned directly by [`rsp.source()`](../writing/README.md#source) (not a `RecordType`, not an `Output`, and not an already-related handle).
- **`how.on`** *(optional)*: Object mapping each target field name to the matching [`Expr`](expr.md) on `this` (or on an earlier `.lookup()` in the same scope). Where the target's side is calculated too, a list of pairs, the target's key first: `[[prices.sku.trim(), line.sku.trim()]]`. May be omitted only if `when` supplies at least one condition.
- **`how.when`** *(optional)*: One or more conditions built with [`rsp.validOn()`](../writing/README.md#validon), [`rsp.inRange()`](../writing/README.md#inrange), [`rsp.inMonth()`](../writing/README.md#inmonth), or [`rsp.inPeriod()`](../writing/README.md#inperiod).
- **`how.name`** *(optional)*: Explicit relationship ID; defaults to `` `${fromSourceId}_${toSourceId}` ``. Required when two different lookups reach the same target source.
- **`how.oneToOne`** *(optional, default `false`)*: When `true`, creates a `one_to_one` relationship refusing to share a target row across multiple origin rows.
- **`how.strict`** *(optional, default `false`)*: When `false`, unmatched or ambiguous lookups leave target fields `null` and mark `_status` (`'unmatched'` / `'ambiguous'`) without dropping the row. When `true`, lookup failures abort the run with [`IresiphiError`](iresiphi-error.md).

#### Returns

A `Row<T>` handle bound to `this`'s scope through the new relationship step. Supports chaining `.lookup()` across multiple hops.

---

### `details`

Find every `target` row that belongs to each row of `this` (`one_to_many`).

#### Syntax

```ts
row.details<T extends Fields>(
  target: Row<T>,
  how: {
    on?: Matching<T> | MatchingPairs<T>;
    when?: When | readonly When[];
    name?: string;
    complete?: boolean;
  },
): Row<T>
```

#### Arguments

- **`target`** *(required)*: Row handle returned by [`rsp.source()`](../writing/README.md#source).
- **`how.on`** *(optional)*: Target-field-to-source-field equality map.
- **`how.when`** *(optional)*: Additional [`validOn()`](../writing/README.md#validon), [`inRange()`](../writing/README.md#inrange), [`inMonth()`](../writing/README.md#inmonth), or [`inPeriod()`](../writing/README.md#inperiod) conditions.
- **`how.name`** *(optional)*: Explicit relationship ID.
- **`how.complete`** *(optional, default `false`)*: Valid **only** on a [`population()`](../writing/README.md#population) row handle. Declares that no matching detail records are missing from the source, so a population row with zero detail matches has a sum of `'0'` instead of `null`.

#### Returns

A `Row<T>` in a child detail scope. Total its fields with `.sum()`, `.min()`, `.max()`, `.average()`, `.median()`, `.percentile()`, `.countDistinct()`, or `rsp.count()`, evaluate a tier schedule with [`rsp.graduated()`](../writing/README.md#graduated), or emit one output row per detail record via `rsp.output('...', {oneRowPer: details, ...})`.

---

## Example

```ts
import * as rsp from '@iresiphi/node';

const Line = rsp.record({
  id: rsp.text(),
  sku: rsp.text(),
  sold: rsp.date(),
  qty: rsp.decimal(),
}, {identity: 'id'});

const Price = rsp.record({
  id: rsp.text(),
  sku: rsp.text(),
  price: rsp.decimal(),
  start: rsp.date(),
  end: rsp.date({nullable: true}),
}, {identity: 'id'});

const Refund = rsp.record({
  id: rsp.text(),
  lineId: rsp.text(),
  amount: rsp.decimal(),
}, {identity: 'id'});

const lines = rsp.source('lines', Line);
const prices = rsp.source('prices', Price);
const refunds = rsp.source('refunds', Refund);

const price = lines.lookup(prices, {
  on: {sku: lines.sku},
  when: rsp.validOn(lines.sold, prices.start, prices.end),
});
const lineRefunds = lines.details(refunds, {on: {lineId: lines.id}});

const review = rsp.output('review', {
  oneRowPer: lines,
  columns: {
    id: lines.id,
    gross: lines.qty.times(price.price).round(2),
    refunded: rsp.coalesce(lineRefunds.amount.sum(), '0.00'),
  },
});
```

---

## Edge Cases & Gotchas

- **Keys that read no field, or a total**: A key in `on` is calculated from the fields of one row, so a constant or a total throws `TypeError`. `when` conditions take fields only, not calculated values.
- **`.details()` on a looked-up row**: Throws `TypeError`; call `.details()` on the output's anchor rows (`source()` or `population()`).
- **`complete: true` on a plain source**: Throws `TypeError`; use `rsp.coalesce(details.amount.sum(), 0)` for plain sources.
- **Duplicate relationship names**: Two different lookups between the same two sources collide on the default ID `${from}_${to}` and throw `TypeError` when `output()` or `recipe()` collects them; pass distinct `name` options.
- **Duplicate `validOn()` or `inMonth()`**: Passing more than one `validOn()` or `inMonth()` in `when` throws `TypeError`; multiple `inRange()` conditions are allowed.
- **No `on` and no `when`**: Passing `{}` with neither `on` nor `when` throws `TypeError`.

---

## See Also

- [`RecordType<F>`](record-type.md). Declaring schemas.
- [`Expr<K>`](expr.md). Expressions returned by reading fields from a `Row`.
- [`Output<C>`](output.md). Building tables from `Row` handles.
- [Writing a Recipe](../writing/README.md). `validOn`, `inRange`, `inMonth`, `inPeriod`, `source`, `population`.
