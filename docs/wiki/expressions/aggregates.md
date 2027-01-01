# Aggregates Reference

[Home](../README.md) · [Expressions](README.md) · **Aggregates**

> These functions write the recipe document. To write a recipe by hand, see [Values](../writing/values.md).

Iresiphi makes grain changes explicit through two aggregation mechanisms:
1. **Per-record detail aggregates** via [`build.aggregate`](#aggregate): summarize a `one_to_many` relationship at parent (or population member) grain without fan-out.
2. **Grouped output aggregates** via [`output(..., group_by=[...], aggregates=[...])`](#grouped-output-aggregates-groupaggregate): summarize an entire anchor output into grouped summary rows.

---

## Supported Aggregate Functions

Both mechanisms support the exact same eight aggregate functions:

| Function | `field` / `expr` Required? | Input Types | Return Type | Empty Set Result |
| --- | --- | --- | --- | --- |
| `"count_records"` | Optional (`None` in `aggregate`) | Any | `int64` | `0` |
| `"count_non_null"` | Required | Any | `int64` | `0` |
| `"count_distinct"` | Required | Any | `int64` | `0` |
| `"sum"` | Required | `int64` or `decimal` | Same as input | `None` (or `0` when listed in `output(..., complete=[...])`) |
| `"min"` | Required | Any comparable scalar type | Same as input | `None` |
| `"max"` | Required | Any comparable scalar type | Same as input | `None` |
| `"median"` | Required (with `order_statistic`) | `int64` or `decimal` | `decimal` | `None` |
| `"percentile"` | Required (with `order_statistic`) | `int64` or `decimal` | `decimal` | `None` |

`count_distinct` counts each different value once and never counts null. Decimals that differ only in trailing zeros, such as `10.5` and `10.50`, are one value. There is no average function: an average is a `sum` divided by a `count_non_null` of the same input with [`divide`](arithmetic-and-precision.md#divide), which states the decimal places it keeps. `Expr.average(scale)` in the authoring API writes it that way.

---

## `aggregate`

Summarize records across a `one_to_many` [`relationship`](../builders/relationships.md#relationship) into a single scalar value at the parent or population member grain.

### Syntax

```python
iresiphi.build.aggregate(
    relationship: str,
    function: str,
    field: str | None = None,
    filter: dict | None = None,
    expr: dict | None = None,
    *,
    order_statistic: dict | None = None,
) -> dict
```

### Arguments

- **`relationship`** *(required)*: ID of a `one_to_many` [`relationship`](../builders/relationships.md#relationship) starting from the output's anchor.
- **`function`** *(required)*: One of `"count_records"`, `"count_non_null"`, `"count_distinct"`, `"sum"`, `"min"`, `"max"`, `"median"`, or `"percentile"`.
- **`field`** *(optional, default `None`)*: Name of the target source field to aggregate. All functions except `"count_records"` need `field` or `expr`, and not both; omit both for `"count_records"`.
- **`filter`** *(optional, default `None`)*: Optional Boolean predicate evaluated on each target detail record before aggregation. Only detail records where `filter` is `True` contribute to the aggregate.
- **`expr`** *(optional, default `None`)*: A calculation for each detail record, aggregated in place of a `field`, such as `b.multiply(b.ref("items", "quantity"), b.ref("items", "unit_price"))`. Like `filter`, it reads the detail record's own fields, directly or through a named feature, and no relationship path or other aggregate.
- **`order_statistic`** *(keyword-only, optional, default `None`)*: Required for `"median"` and `"percentile"`: `{"fraction": {"kind": "decimal", "value": "0.5"}, "interpolation": "linear" | "lower" | "higher", "scale": int, "rounding": "half_even" | ...}` (`fraction` is omitted for `"median"`, and is a tagged decimal dict from `build.tagged(Decimal(...))` for `"percentile"`).

### Returns

`{"op": "aggregate", "relationship": relationship, "function": function, ...}`.

### Usage Notes

- **Prevents fan-out**: Combining two independent `one_to_many` collections (such as payments and shipments for an order) via two `aggregate(...)` columns summarizes each collection independently at order grain instead of forming a Cartesian product.
- **Empty groups & completeness**: By default, an anchor record with zero matching detail records gets `0` for `count_records`/`count_non_null`/`count_distinct` and `None` for `sum`, `min`, `max`. On a population-anchored output, listing the relationship ID in [`output(..., complete=[...])`](../builders/outputs-features-recipes.md#output) makes `sum` return `0` when no records exist (while keeping `None` if records exist with all-null values).
- **Detail parent integrity**: If a detail record matches multiple parents under the same `one_to_many` relationship, execution fails with `DETAIL_MULTIPLE_PARENTS`.

### Example

```python
from decimal import Decimal
from iresiphi import build as b

# Order grain output combining independent payments and shipments
order_summary = b.output(
    id="order_summary",
    anchor="orders",
    columns=[
        b.column("order_id", b.ref("orders", "order")),
        b.column("payment_count", b.aggregate("order_payments", "count_records")),
        b.column("paid_total", b.aggregate("order_payments", "sum", field="amount")),
        b.column(
            "large_payment_total",
            b.aggregate(
                "order_payments",
                "sum",
                field="amount",
                filter=b.less_equal(b.lit(Decimal("50.00")), b.ref("payments", "amount")),
            ),
        ),
        b.column(
            "units_paid_for",
            b.aggregate("order_items", "sum", expr=b.multiply(b.ref("items", "quantity"), b.ref("items", "unit_price"))),
        ),
        b.column("units_shipped", b.aggregate("order_shipments", "sum", field="units")),
    ],
)
```

### See Also

- [`build.relationship`](../builders/relationships.md#relationship) · [`build.output`](../builders/outputs-features-recipes.md#output) · [Dataset modeling guide](../../modeling.md#scenario-2-combine-payments-and-shipments-at-order-grain)

---

## Grouped Output Aggregates (`GroupAggregate`)

When a source-anchored [`output`](../builders/outputs-features-recipes.md#output) specifies `group_by=[...]`, each measure in `aggregates=[...]` is declared as a dictionary with the `GroupAggregate` schema:

### Schema

```python
{
    "name": str,              # required: output measure column name
    "function": str,          # required: "count_records" | "count_non_null" | "count_distinct" | "sum" | "min" | "max" | "median" | "percentile"
    "expr": dict,             # required: expression at anchor (line) grain
    "order_statistic": dict,  # required for "median" and "percentile": fraction, interpolation, scale, rounding
    "filter": dict,           # optional: line-level predicate for this measure only
    "context": bool,          # optional (default False): constant-check reduction for broadcast min/max
    "per_line": bool,         # optional (default False): charge incurred on each line for sum
    "hidden": bool,           # optional (default False): read by computed columns and the filter, not a result column
}
```

### Usage Notes

- **Combining totals**: A grouped [`output`](../builders/outputs-features-recipes.md#output) calculates with its measures in `computed=[b.column("variance", b.subtract(b.ref("by_currency", "billed"), b.ref("by_currency", "expected")))]`.

- **Referencing line columns**: Inside `expr` and `filter`, you can reference the output's own line-level `columns` (including `"_status"`) using `b.ref("<output_id>", "<column_name>")`.
- **Measure-local `filter`**: Excludes lines from that specific measure without removing groups or changing the group population.
- **Broadcast protection (`context=True`)**:
  - A grouped sum of broadcast values requires `"per_line": True` when each input row incurs the charge.
  - A field inherited from an outer JSON level, or read from the document `header`, repeats in the same way. Summing it is rejected here and over a detail relationship. Its `"min"`, `"max"` and counts need nothing more.
  - Taking `"min"` or `"max"` of a broadcast value requires `"context": True`, which verifies at runtime that every non-null value within each group is identical (failing with `CONTEXT_NOT_CONSTANT` otherwise).
- Not allowed on population-anchored outputs. [Anchor another output](../builders/outputs-features-recipes.md#summarise-another-output) at that one to group its rows.

### Example

```python
from iresiphi import build as b

summary = b.output(
    id="by_currency",
    anchor="lines",
    columns=[
        b.column("currency", b.ref("lines", "currency")),
        b.column("billed", b.ref("lines", "billed")),
        b.column("expected", b.feature("expected_charge")),
    ],
    group_by=["currency"],
    aggregates=[
        {
            "name": "all_lines",
            "function": "count_records",
            "expr": b.ref("by_currency", "billed"),
        },
        {
            "name": "matched_billed",
            "function": "sum",
            "expr": b.ref("by_currency", "billed"),
            "filter": b.equal(b.ref("by_currency", "_status"), b.lit("matched")),
        },
        {
            "name": "matched_expected",
            "function": "sum",
            "expr": b.ref("by_currency", "expected"),
            "filter": b.equal(b.ref("by_currency", "_status"), b.lit("matched")),
        },
    ],
)
```

### See Also

- [`build.output`](../builders/outputs-features-recipes.md#output) · [`build.ref`](references-and-literals.md#ref) · [Exceptions & Error Codes](../exceptions/README.md#common-error-codes)
