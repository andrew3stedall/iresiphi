# `Output<C>`

[Home](../README.md) · [Classes](README.md) · **`Output`**

Typed handle for a declared result table returned by [`rsp.output()`](../writing/README.md#output), [`rsp.stack()`](../writing/README.md#stack), or [`rsp.window()`](../writing/README.md#window).

Pass one or more `Output` handles to [`rsp.recipe()`](../writing/README.md#recipe) to compile a validated [`Recipe`](recipe.md). You can also read columns from an `Output` (`review.customer`, `review.billed`) to define a downstream grouped or grand-total summary `Output`.

---

## How It Is Created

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

| `oneRowPer` Value | What the `Output` Produces |
| --- | --- |
| A `source()`, `population()`, or `.details()` [`Row`](row.md) handle | One row per source, population, or detail record. |
| One `Column` from an earlier `Output`, or an array of them (`[review.customer]`) | A grouped summary table with one row per distinct combination of those key columns (included first automatically). |
| `[]` | A single-row grand-total summary across the entire upstream `Output`. |

Every table automatically appends `_status` and `_reason` columns after the declared columns.

---

## Properties & Column Access

| Property | Type | Description |
| --- | --- | --- |
| `out.<column>` | `Column<N, K>` (an [`Expr<K>`](expr.md) tagged with its column name) | Read a declared column of `out` for grouping (`oneRowPer`) or aggregating (`.sum()`, `.min()`, `.max()`, `.average()`, `.countDistinct()`, `.single()`, `rsp.count()`) in a downstream summary. |

Accessing a nonexistent column at runtime throws a `TypeError` (via guarded `Proxy`) with a close-match typo suggestion.

---

## Example

```ts
import * as rsp from '@iresiphi/node';

const Line = rsp.record({
  id: rsp.text(),
  customer: rsp.text(),
  billed: rsp.decimal(),
}, {identity: 'id'});

const lines = rsp.source('lines', Line);

const review = rsp.output('review', {
  oneRowPer: lines,
  columns: {
    id: lines.id,
    customer: lines.customer,
    billed: lines.billed,
  },
});

const byCustomer = rsp.output('by_customer', {
  oneRowPer: review.customer,
  columns: {
    line_count: rsp.count(review),
    total_billed: review.billed.sum(),
    matched_rows: rsp.count(review, {where: rsp.status(review).equals('matched')}),
  },
});

const grandTotal = rsp.output('grand_total', {
  oneRowPer: [],
  columns: {
    customers: rsp.count(byCustomer),
    total_billed: byCustomer.total_billed.sum(),
  },
});

const recipe = rsp.recipe('Customer billing', [review, byCustomer, grandTotal]);
```

---

## Edge Cases & Gotchas

- **Dependency ordering in `rsp.recipe()`**:
  - A summary of a **filtered**, **detail**, **population**, **graduated**, **stacked**, **window**, or **already-summarized** `Output` reads that earlier output's finished rows, so both outputs must be passed to `rsp.recipe(name, [...])` (otherwise `rsp.recipe()` throws `TypeError` telling you the exact array to pass).
  - When both are included, `rsp.recipe()` automatically orders dependent summaries after the outputs they read.
- **Duplicate key column name**: Columns named in `oneRowPer` are automatically emitted first in a summary; repeating any of those names inside `columns` throws `TypeError`.
- **`eligible` and `include` on summaries**: Passing `eligible` or `include` to a summary throws `TypeError`; put them on the upstream `Output`.
- **Summary with no totals**: Every summary must contain at least one aggregate (`.sum()`, `.min()`, `.max()`, `.average()`, `.median()`, `.percentile()`, `.countDistinct()`, `.single()`, or `rsp.count()`), otherwise `output()` throws `TypeError`.
- **Reading row status**: Do not read `out._status`; use `rsp.status(out)` inside `where` when summarizing `out`, or `rsp.status()` inside an output's own `filter` or summary columns.
- **`allocate()` and `graduated()` columns**: An `rsp.allocate(...)` or `rsp.graduated(...)` expression must stand alone as a column value; only the output's `filter` may reference that same expression.
- **Standalone constants in `columns`**: A plain JS `string`, `boolean`, safe integer `number`, or `bigint` is accepted directly in `columns`; for a decimal, date, or timestamp constant, wrap it with `rsp.constant('decimal', '0.00')`, `rsp.constant('date', '2026-01-01')`, or `rsp.constant('timestamp', '2026-01-01T00:00:00Z')`.

---

## See Also

- [`Recipe`](recipe.md). Compiled recipe produced by `rsp.recipe()`.
- [`Expr<K>`](expr.md). Expressions and aggregations used in columns.
- [Writing a Recipe](../writing/README.md). Full `output()`, `stack()`, `window()`, `status()`, and `recipe()` reference.
