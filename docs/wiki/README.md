# Iresiphi Python Developer Reference (0.1.0)

[Home](README.md) · [All Symbols (A–Z)](all-symbols.md) · [Writing a Recipe](writing/README.md) · [Classes](classes/README.md) · [Functions](functions/README.md) · [Builders](builders/README.md) · [Expressions](expressions/README.md) · [Types](types/README.md) · [Exceptions](exceptions/README.md)

Welcome to the **Iresiphi Python API Developer Reference** for developer preview `0.1.0` (recipe format `0.1`).

A recipe says what to calculate: the records in each file, how they relate, and the tables to make. You write it as Python classes and expressions. A run then takes the recipe and the files, and gives the tables with exact values and a record of where each came from.

The recipe is data. Python builds a document, and Rust checks it, runs it and can save it for any other program to run.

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

## Reference Categories

| Category | Holds | Start at |
| --- | --- | --- |
| **Writing a recipe** | [Records and sources](writing/records-and-sources.md), [related rows](writing/related-rows.md), [values](writing/values.md), [outputs](writing/outputs.md), [populations and shares](writing/populations-and-shares.md). | [Writing a Recipe](writing/README.md) |
| **Functions and constants** | Running, checking, explaining, saving and loading a recipe, and reading a written result. | [Functions](functions/README.md) |
| **Files and policy** | [`json`, `ndjson`, `csv`, `xlsx` and `sqlite`](builders/runtime-bindings-policy.md#json-ndjson-csv-xlsx-and-sqlite) name the file of each source. [`policy`](builders/runtime-bindings-policy.md#policy) sets limits and access. | [Bindings and policy](builders/runtime-bindings-policy.md) |
| **Classes** | [`Recipe`](classes/recipe.md), [`RunResult`](classes/run-result.md), [`BatchIterator`](classes/batch-iterator.md), [`Pipeline`](classes/pipeline.md), [`ExecutionContext`](classes/execution-context.md), [`CancellationToken`](classes/cancellation-token.md) and [`Catalog`](classes/catalog.md). | [Classes](classes/README.md) |
| **Exceptions** | [`IresiphiError`](exceptions/README.md#iresiphierror) and its subclasses, the diagnostic record and the stable error codes. | [Exceptions](exceptions/README.md) |
| **All symbols** | Every public name, in alphabetical order. | [All Symbols (A–Z)](all-symbols.md) |

These describe the recipe document itself, for a program that writes recipes or for
reading a saved one:

| Category | Holds | Start at |
| --- | --- | --- |
| **Document builders** | `iresiphi.build`: functions that return the parts of the document as dictionaries. | [Builders](builders/README.md) |
| **Expressions** | The operations a document can hold, one by one. | [Expressions](expressions/README.md) |
| **Types** | The five exact types and how a value is written in the document. | [Types](types/README.md) |

---

## From Files to Results

```text
  records, lookups, outputs        rsp.recipe(...)             rsp.run(recipe, files)
 ┌─────────────────────────┐      ┌────────────────────┐      ┌─────────────────────────┐
 │ class Order(rsp.Record) │      │ Checked by Rust    │      │ Reads JSON, NDJSON, CSV,│
 │ rsp.source(...)         │─────▶│ One document,      │─────▶│ XLSX and SQLite files   │
 │ .lookup() .details()    │      │ with a hash        │      │ Rows with a status      │
 │ rsp.output(...)         │      │ .iresiphi file     │      │ Evidence and manifest   │
 └─────────────────────────┘      └────────────────────┘      └─────────────────────────┘
```

1. **Write** the records, what relates them and the outputs. See [Writing a Recipe](writing/README.md).
2. **Make the recipe** with [`recipe`](writing/outputs.md#recipe), or open a saved one with [`load`](functions/README.md#load).
3. **Check it against the files**, if you like, with [`validate`](functions/README.md#validate) and [`explain`](functions/README.md#explain). Neither reads the records unless you ask `validate` to.
4. **Run it** with [`run`](functions/README.md#run), or prepare the run for later with [`plan`](functions/README.md#plan).
5. **Read the rows** from the [`RunResult`](classes/run-result.md), or from a directory with [`read_bundle`](functions/README.md#read_bundle).

---

## Guides and Deeper Reading

- [Write a recipe in Python](../authoring.md) — the guide to everything under Writing a Recipe, in one page.
- [Dataset modeling guide](../modeling.md) — worked multi-source scenarios (invoice reconciliation, order payments & shipments, grain changes).
- [Invoice reconciliation quickstart](../reconciliation.md) — tracing invoice lines through mappings, rates, and evidence.
- [Explicit populations and allocation](../allocation.md) — calendar-month populations, completeness, and conservation-checked allocation.
- [SQLite sources and source placement](../sqlite.md) — pushing eligibility filters and lookup key transfers to SQLite.
- [Developer preview guide](../preview.md) — supported feature matrix, limits, and unresolved comparison contracts.
