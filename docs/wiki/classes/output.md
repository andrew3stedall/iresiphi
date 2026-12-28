# `Output`

[Home](../README.md) · [Classes](README.md) · **`Output`**

A declared result table produced by [`rsp.output()`](../writing/outputs.md#output), [`rsp.stack()`](../writing/outputs.md#stack), or [`rsp.window()`](../writing/values.md#ordered-reductions).

Pass one or more `Output` objects to [`rsp.recipe()`](../writing/outputs.md#recipe) to compile a validated [`Recipe`](recipe.md). You can also read columns from an `Output` (`lines.billed` or `lines["billed"]`) to build a downstream summary `Output` grouped by those columns.

---

## How It Is Created

You do not construct `Output` directly; call [`rsp.output()`](../writing/outputs.md#output), [`rsp.stack()`](../writing/outputs.md#stack), or [`rsp.window()`](../writing/values.md#ordered-reductions):

```python
iresiphi.output(
    id: str,
    *,
    one_row_per: Record | Expr | Sequence[Expr],
    columns: Mapping[str, Expr | Constant],
    eligible: Expr | None = None,
    filter: Expr | None = None,
    include: Record | Sequence[Record] = (),
) -> Output
```

#### Arguments for `rsp.output`

- **`id`** *(required)*: Unique table name across the recipe.
- **`one_row_per`** *(keyword-only, required)*: Anchor record, population, `.details()`, upstream column(s) to group by, or `[]` for a grand total (see table below).
- **`columns`** *(keyword-only, required)*: Mapping of column names to `Expr` or constant values.
- **`eligible`** *(keyword-only, optional, default `None`)*: Pre-lookup boolean predicate over the anchor's own fields. Refuses totals in every case (`UNSUPPORTED_OPERATION`). Not allowed on summaries or populations.
- **`filter`** *(keyword-only, optional, default `None`)*: Post-lookup boolean predicate filtering finished rows (may reference `rsp.status()` and measures).
- **`include`** *(keyword-only, optional, default `()`)*: Related `lookup()` handle(s) not referenced in `columns` that should still be matched and recorded in evidence. Not allowed on summaries.

| `one_row_per` Value | What the `Output` Produces |
| --- | --- |
| A [`source()`](../writing/records-and-sources.md#source), [`population()`](../writing/populations-and-shares.md#population), or [`.details()`](record.md#details) handle | One row per source, population, or detail record. |
| One column `Expr` of an earlier `Output`, or a sequence of them (`[lines.customer]`) | A grouped summary table with one row per distinct combination of those key columns (which appear first in the table). |
| `[]` | A grand-total summary table: one group of all rows of the summarized `Output`, which gives a single row, or none when there are no rows or its own `filter` leaves it out. |

Every output table automatically includes system columns `_status` and `_reason` after the declared columns (and `_parent` on detail outputs).

You can also create an `Output` by stacking or windowing earlier outputs:

```python
iresiphi.stack(id: str, outputs: Sequence[Output]) -> Output
iresiphi.window(id: str, *, over: Output, columns: Mapping[str, Mapping[str, Any]]) -> Output
```

- **`stack(id, outputs)`**: Concatenates two or more source- or population-anchored outputs with identical column names and types (for example, `all_lines = rsp.stack("all_lines", [supplier_a, supplier_b])`).
- **`window(id, *, over, columns)`**: Adds partitioned window columns to an earlier output `over`. Each column spec in `columns` takes `function` (`"row_number"`, `"rank"`, `"dense_rank"`, `"lag"`, `"lead"`, `"running_sum"`, `"running_min"`, `"running_max"`, `"running_count"`), `order_by` (list of `{"field": str, "descending": bool = False}`), optional `partition_by` (list of column names), optional `value` (column name for `lag`/`lead`/`running_*`), and optional `offset` (positive integer for `lag`/`lead`, default `1`).

```python
ranked = rsp.window("ranked", over=review, columns={
    "row_num": {"function": "row_number", "partition_by": ["customer"], "order_by": [{"field": "billed", "descending": True}]},
    "prev_billed": {"function": "lag", "partition_by": ["customer"], "order_by": [{"field": "id"}], "value": "billed", "offset": 1},
})
```

---

## Column Access and Protocols

| Operation | Return Type | Description |
| --- | --- | --- |
| `out.<column_name>` | [`Expr`](expr.md) | Read a declared column of `out` as an [`Expr`](expr.md) for use in a downstream summary `output(...)`. |
| `out["<column_name>"]` | [`Expr`](expr.md) | Subscript access to any declared column. Use this when a column name is not a valid Python identifier (for example, contains spaces or hyphens). |
| `dir(out)` | `list[str]` | Includes all declared column names alongside standard attributes. |
| `repr(out)` | `str` | Summary string listing the output ID and column names, e.g. `"<output review: id, billed, expected>"`. |

---

## Summarizing an `Output`

Reading columns from an `Output` lets you build grouped or grand-total summaries:

```python
import iresiphi as rsp


class Line(rsp.Record, identity="id"):
    id = rsp.text()
    customer = rsp.text()
    billed = rsp.decimal()


lines = rsp.source("lines", Line)

review = rsp.output("review", one_row_per=lines, columns={
    "id": lines.id,
    "customer": lines.customer,
    "billed": lines.billed,
})

by_customer = rsp.output("by_customer", one_row_per=review.customer, columns={
    "line_count": rsp.count(review),
    "total_billed": review.billed.sum(),
    "matched_rows": rsp.count(review, where=rsp.status(review) == "matched"),
})

grand_total = rsp.output("grand_total", one_row_per=[], columns={
    "customers": rsp.count(by_customer),
    "total_billed": by_customer.total_billed.sum(),
})

recipe = rsp.recipe("Customer billing", [review, by_customer, grand_total])
```

---

## Edge Cases & Gotchas

- **Missing column lookup**: `out["missing"]` raises `KeyError` and `out.missing` raises `AttributeError`, both with a close-match typo suggestion when available.
- **Reading `_status` on an `Output`**: Do not access `out._status` (attributes starting with `_` raise `AttributeError`); use [`rsp.status(out)`](../writing/outputs.md#status) inside `where=` when summarizing `out`, or `rsp.status()` inside the output's own `filter=` or summary columns.
- **Including dependency outputs in `rsp.recipe()`**:
  - A simple summary of an unfiltered, non-detail, non-population `Output` can read the source directly and does not require the earlier `Output` to be listed in `rsp.recipe()`.
  - A summary of a **filtered**, **detail**, **population**, **graduated**, **stacked**, **window**, or **already-summarized** `Output` reads that earlier output's finished rows. If you omit the earlier `Output` from `rsp.recipe(...)`, `rsp.recipe()` raises `ValueError` with the exact ordered list to pass.
  - When both outputs are passed to `rsp.recipe(...)`, `rsp.recipe()` automatically orders a dependent summary after the output it reads.
- **Duplicate column name with `one_row_per`**: Key columns passed in `one_row_per` are automatically included at the start of a summary table. Repeating one of those names in `columns={...}` raises `ValueError`.
- **Passing an `Output` to `.lookup()` or `.details()`**: Not supported (`TypeError`). Relationships join `source()` or `population()` handles; summaries aggregate an `Output` via `one_row_per`.
- **`eligible` and `include` on summaries**: A summary takes its rows from an earlier `Output`, so passing `eligible=` or `include=` to a summary raises `TypeError`; put them on the upstream `Output`.
- **Summary with no totals**: Every summary must contain at least one aggregate (`.sum()`, `.min()`, `.max()`, `.average()`, `.median()`, `.percentile()`, `.count_distinct()`, `.single()`, or `rsp.count()`), otherwise `output()` raises `TypeError`.
- **`allocate()` and `graduated()` columns**: An [`rsp.allocate()`](../writing/populations-and-shares.md#allocate) or [`rsp.graduated()`](../writing/populations-and-shares.md#other-calendars-and-graduated-charges) expression must stand alone as a column value; only the output's `filter=` may reference that same expression.

---

## See Also

- [`Recipe`](recipe.md). Compiled recipe produced by `rsp.recipe()`.
- [`Expr`](expr.md). Column expressions, totals (`.sum()`, `.min()`, `.max()`, `.average()`, `.median()`, `.percentile()`, `.count_distinct()`, `.single()`), and `rsp.status()`.
- [Outputs](../writing/outputs.md). Runnable examples of `output()`, `stack()`, `status()`, and `recipe()`.
- [Outputs, Features & Recipes (`iresiphi.build`)](../builders/outputs-features-recipes.md). Low-level dictionary builders.
