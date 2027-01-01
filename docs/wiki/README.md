# Iresiphi Python Developer Reference (0.1.1)

[Home](README.md) · [All Symbols (A–Z)](all-symbols.md) · [Writing a Recipe](writing/README.md) · [Classes](classes/README.md) · [Functions](functions/README.md) · [Builders](builders/README.md) · [Expressions](expressions/README.md) · [Types](types/README.md) · [Exceptions](exceptions/README.md)

This is the **Iresiphi Python API Developer Reference** for developer preview `0.1.1` (recipe format `0.1`).

Iresiphi lets you write source-preserving, exact-arithmetic data recipes in Python and execute them in Rust. You declare what each file's rows look like ([`Record`](classes/record.md)), how datasets relate (`.lookup()`, `.details()`), and what tables to compute ([`Output`](classes/output.md)). Python compiles those declarations into a portable `.iresiphi` [`Recipe`](classes/recipe.md) document. Rust validates it, executes it deterministically over local files (`csv`, `json`, `ndjson`, `xlsx`, `sqlite`, plus experimental `parquet`, `arrow`, `arrow_table`, cloud object storage, `postgres`, and `snowflake` sources), and returns exact Python values (`Decimal`, `int`, `datetime.date`, UTC RFC 3339 `str` timestamps, `str`, `bool`, `None`) with full row-level status and audit evidence.

New to Iresiphi? Install from [PyPI](https://pypi.org/project/iresiphi/) with `uv add iresiphi` (or follow the [install instructions](../../README.md#install) or the [quickstart](../quickstart.md)) before running the examples below.

---

## How Iresiphi Works (Top-Down)

```text
  1. Author (Python)               2. Compile & Check (Rust)      3. Bind & Execute (Rust)         4. Read Results (Python)
 ┌─────────────────────────┐      ┌─────────────────────────┐    ┌─────────────────────────┐      ┌─────────────────────────┐
 │ class Order(rsp.Record) │      │ rsp.recipe(...)         │    │ rsp.csv / json / ndjson │      │ result.rows("totals")   │
 │ rsp.source(...)         │─────▶│ Validated Recipe handle │───▶│ rsp.xlsx / sqlite       │─────▶│ result.batches(...)     │
 │ .lookup() / .details()  │      │ Canonical SHA-256 hash  │    │ rsp.policy(...) (opt.)  │      │ result.evidence(...)    │
 │ rsp.output(...)         │      │ .validate() / .explain()│    │ rsp.run(...) / plan(...)│      │ rsp.read_bundle(dir)    │
 └─────────────────────────┘      └─────────────────────────┘    └─────────────────────────┘      └─────────────────────────┘
```

Follow this reference **from top to bottom** in the order you build and run a recipe:

| Step | Goal | Start Here | Key Classes & Functions |
| --- | --- | --- | --- |
| **1. Author a Recipe** | Describe rows, join related datasets, write exact expressions, define outputs, windows, & populations. | [Writing a Recipe](writing/README.md) | [`Record`](classes/record.md), [`Field`](classes/field.md), [`Expr`](classes/expr.md), [`Output`](classes/output.md), `source`, `population`, `output`, `stack`, `window`, `graduated`, `recipe` |
| **2. Bind Files & Policy** | Point each source ID at a file, dataframe, or database table; optionally set access roots, limits, placement, and evidence level. | [Bindings & Policy](builders/runtime-bindings-policy.md) | `csv`, `json`, `ndjson`, `xlsx`, `sqlite`, `policy` (experimental: `pdf`, `parquet`, `arrow`, `arrow_table`, `postgres`, `snowflake`) |
| **3. Validate, Plan & Run** | Inspect plans without scanning rows, check data, save/load `.iresiphi` files, execute in memory or to a bundle. | [Functions](functions/README.md) · [Classes](classes/README.md) | [`Recipe`](classes/recipe.md), [`Catalog`](classes/catalog.md), [`Pipeline`](classes/pipeline.md), [`ExecutionContext`](classes/execution-context.md), [`CancellationToken`](classes/cancellation-token.md), `run`, `plan`, `validate`, `explain`, `load`, `save` |
| **4. Read Results & Bundles** | Iterate exact rows or bounded batches, inspect manifest/schema/evidence, or read a committed bundle directory. | [`RunResult`](classes/run-result.md) | [`RunResult`](classes/run-result.md), [`RowIterator`](classes/row-iterator.md), [`BatchIterator`](classes/batch-iterator.md), `read_bundle`, `cleanup_staging`, `from_tagged` |
| **5. Handle Errors** | Catch structured Rust diagnostics by stable `code`/`phase`, handle closed handles, cancellation, and Ctrl-C. | [Exceptions](exceptions/README.md) | [`IresiphiError`](exceptions/iresiphi-error.md), [`HandleClosedError`](exceptions/handle-closed-error.md), [`RunCancelled`](exceptions/run-cancelled.md), [`RunInterrupted`](exceptions/run-interrupted.md) |
| **Low-Level Document API** | Build or inspect raw `.iresiphi` 0.1 dictionaries directly (`iresiphi.build`). | [Builders](builders/README.md) · [Expressions](expressions/README.md) · [Types](types/README.md) | `iresiphi.build.*`, `tagged`, `lit`, `ref` |
| **Complete Lookup** | Find any public class, method, property, function, or builder alphabetically. | [All Symbols (A–Z)](all-symbols.md) | Every exported symbol in `iresiphi` |

---

## Quick Start

What does each order cost? `orders.csv`:

```csv orders.csv
order_id,sku,qty
O1,A,2
O2,B,3
```

`prices.csv`:

```csv prices.csv
sku,unit_price
A,10.50
B,4.25
```

```python
import iresiphi as rsp


class Order(rsp.Record, identity="order_id"):
    order_id = rsp.text()
    sku = rsp.text()
    qty = rsp.decimal()


class Price(rsp.Record, identity="sku"):
    sku = rsp.text()
    unit_price = rsp.decimal()


orders = rsp.source("orders", Order)
prices = rsp.source("prices", Price)
price = orders.lookup(prices, on={"sku": orders.sku})

recipe = rsp.recipe("Order totals", rsp.output("totals", one_row_per=orders, columns={
    "order_id": orders.order_id,
    "total": (orders.qty * price.unit_price).round(2),
}))

files = {"orders": rsp.csv("orders.csv"), "prices": rsp.csv("prices.csv")}
with rsp.run(recipe, files) as result:
    for row in result.rows("totals"):
        print(row["order_id"], row["total"], row["_status"])
```

```text
O1 21.00 matched
O2 12.75 matched
```

---

## Key Rules & Agent Quick-Reference

Keep these invariants in mind when writing or generating Iresiphi code:

1. **No binary floats anywhere**: Use `Decimal("1.25")` or `int`, never `1.25`. Floats raise `TypeError` (authoring) or `IresiphiError` (`NON_PORTABLE`).
2. **Division requires an explicit scale**: `a / b` raises `TypeError`. Write `a.divide(b, scale=2, rounding="half_even", on_zero="error")`.
3. **Expressions have no Python truth value**: Never use `if expr:`, `and`, `or`, `not`, or `in` on an [`Expr`](classes/expr.md). Use `rsp.case(cond, then, otherwise)`, `&`, `|`, `~`, and `.is_in([...])`, and always parenthesize comparisons: `(a > 1) & (b == "X")`.
4. **Test nulls with `.is_null()`**: `expr == None` raises `TypeError`. Use `expr.is_null()` or `~expr.is_null()`.
5. **Unmatched lookups are kept, not dropped**: Every output table has `_status` (`"matched"`, `"unmatched"`, `"ambiguous"`, `"duplicate"`, `"incomplete"` for window/summary rows, or `"unresolved"` for groups) and `_reason`. Pass `strict=True` to `.lookup()` only when lookup failures should abort the run.
6. **Always close Rust handles**: Use `with rsp.run(...) as result:` (and `with err.report:` in `except` handlers). Accessing a closed [`Recipe`](classes/recipe.md), [`Catalog`](classes/catalog.md), or [`RunResult`](classes/run-result.md) raises [`HandleClosedError`](exceptions/handle-closed-error.md).
7. **`policy` is optional for normal runs**: Omit `policy` to allow reading the files in `bindings` and writing to `destination` and nothing else. Pass `rsp.policy(...)` when restricting roots or URIs, raising `limits`, enabling PostgreSQL or Snowflake `placement` or PostgreSQL `transfers`, turning on `evidence="full"` or `"full_compact"`, or setting `diagnostic_values=True`. The PyPI wheels have no Snowflake connector.
8. **Branch on `err.code` and `err.phase`**: Human `err.message` text is not a stable API contract and never includes raw data values unless `diagnostic_values=True`.

---

## Guides and Deeper Reading

- [Quickstart](../quickstart.md). Install, and go from the raw responses of an API to finished tables.
- [One recipe, every month's files](../monthly-files.md). Save a recipe, run monthly deliveries, trace failures, and repair schema changes.
- [Write a recipe in Python](../authoring.md). End-to-end authoring guide in one page.
- [Dataset modeling guide](../modeling.md). Worked multi-source scenarios (invoice reconciliation, order payments and shipments, grain changes).
- [Trace a result back to its inputs](../reconciliation.md). Tracing invoice lines through mappings, rates, and evidence.
- [Explicit populations and allocation](../allocation.md). Period populations, completeness, and conservation-checked allocation.
- [PDF sources](../pdf.md). Reading the words, lines, blocks or table rows of PDF files, and where each is on its page.
- [SQLite sources](../sqlite.md). Reading ordinary rowid tables from SQLite files.
- [Developer preview guide](../preview.md). Supported feature matrix, limits, and unresolved comparison contracts.
