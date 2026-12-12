# Iresiphi Python Developer Reference (0.1.0)

[Home](README.md) · [All Symbols (A–Z)](all-symbols.md) · [Classes](classes/README.md) · [Functions](functions/README.md) · [Builders](builders/README.md) · [Expressions](expressions/README.md) · [Types](types/README.md) · [Exceptions](exceptions/README.md)

Welcome to the **Iresiphi Python API Developer Reference** for developer preview `0.1.0` (recipe format `0.1`).

Iresiphi separates **portable declarative recipes** (built as plain data via [`iresiphi.build`](builders/README.md) and validated by the Rust core in [`Recipe`](classes/recipe.md)) from **runtime execution inputs** ([`binding`](builders/runtime-bindings-policy.md#binding) and [`policy`](builders/runtime-bindings-policy.md#policy)). All validation, planning, canonical serialization, execution, and diagnostic reporting run in the shared Rust engine; Python holds opaque handles over Rust-owned objects.

---

## Reference Categories

To write a recipe, start with [Write a recipe in Python](../authoring.md). The
`iresiphi.build` functions below produce the same documents as plain dictionaries.

| Category | Description | Entry Point |
| --- | --- | --- |
| **All Symbols (Alphabetical)** | A–Z master directory of every class, method, property, function, builder, constant, and exception. | [All Symbols (A–Z)](all-symbols.md) |
| **Classes & Handles** | Rust-backed handles and execution objects: [`Recipe`](classes/recipe.md), [`Catalog`](classes/catalog.md), [`Pipeline`](classes/pipeline.md), [`ExecutionContext`](classes/execution-context.md), [`CancellationToken`](classes/cancellation-token.md), [`RunResult`](classes/run-result.md), and [`BatchIterator`](classes/batch-iterator.md). | [Classes Reference](classes/README.md) |
| **Top-Level Functions & Constants** | Module-level shortcuts for planning, validation, explanation, execution, persistence, bundle reading, staging cleanup, and tagged value decoding. | [Functions Reference](functions/README.md) |
| **Recipe Builders (`iresiphi.build`)** | Declarative dictionary constructors for sources, relationships, populations, allocations, features, outputs, recipes, bindings, and runtime policies. | [Builders Reference](builders/README.md) |
| **Data Types & Exact Values** | The five exact scalar types, tagged literal transport format, and Python-to-Iresiphi type conversions. | [Types Reference](types/README.md) |
| **Expressions & Aggregates** | Scalar expression operators, field/feature references, null and conditional logic, decimal quantization, date validity, and one-to-many / grouped aggregations. | [Expressions Reference](expressions/README.md) |
| **Exceptions & Diagnostics** | Structured error hierarchy ([`IresiphiError`](exceptions/README.md#iresiphierror), [`HandleClosedError`](exceptions/README.md#handleclosederror), [`RunCancelled`](exceptions/README.md#runcancelled), [`RunInterrupted`](exceptions/README.md#runinterrupted)), diagnostic record schema, and stable error codes. | [Exceptions Reference](exceptions/README.md) |

---

## How a Recipe Flows End-to-End

```text
  iresiphi.build.*           iresiphi.Recipe(...)           iresiphi.run(...) / Pipeline
 ┌──────────────────┐       ┌────────────────────┐         ┌────────────────────────────┐
 │ Sources          │       │ Static validation  │         │ Bindings (JSON/CSV/XLSX/   │
 │ Relationships    │──────▶│ Canonical JSON     │────────▶│   SQLite) + Policy         │
 │ Populations      │       │ SHA-256 hash       │         │ Rust execution (GIL free)  │
 │ Features/Outputs │       │ Catalog bundling   │         │ RunResult / Directory      │
 └──────────────────┘       └────────────────────┘         │   bundle + Evidence        │
                                                           └────────────────────────────┘
```

1. **Declare** sources ([`source`](builders/sources-and-schema.md#source), [`field`](builders/sources-and-schema.md#field)), joins ([`relationship`](builders/relationships.md#relationship)), optional [`population`](builders/populations-and-allocation.md#population) and [`allocation`](builders/populations-and-allocation.md#allocation) rules, [`feature_declaration`](builders/outputs-features-recipes.md#feature_declaration)s, and [`output`](builders/outputs-features-recipes.md#output)s using [`iresiphi.build`](builders/README.md).
2. **Compile & validate** the declaration with [`Recipe`](classes/recipe.md), or load an existing `.iresiphi` file with [`load`](functions/README.md#load).
3. **Inspect** plans and schemas before running using [`validate`](functions/README.md#validate) and [`explain`](functions/README.md#explain).
4. **Bind & execute** with [`binding`](builders/runtime-bindings-policy.md#binding) and [`policy`](builders/runtime-bindings-policy.md#policy) via [`run`](functions/README.md#run), [`plan`](functions/README.md#plan), or [`ExecutionContext.run`](classes/execution-context.md#run).
5. **Read exact results** from [`RunResult`](classes/run-result.md) (in bounded batches via [`batches`](classes/run-result.md#batches)) or from a committed output directory via [`read_bundle`](functions/README.md#read_bundle).

---

## Quick Start Example

```python
from pathlib import Path
from tempfile import TemporaryDirectory
import iresiphi
from iresiphi import build as b

with TemporaryDirectory() as tmp:
    root = Path(tmp)
    (root / "orders.csv").write_text("order_id,sku,qty\nO1,A,2\nO2,B,3\n", encoding="utf-8")
    (root / "prices.csv").write_text("sku,unit_price\nA,10.50\nB,4.25\n", encoding="utf-8")

    doc = b.recipe(
        name="order_totals",
        sources=[
            b.source(
                "orders",
                {
                    "order_id": b.field("order_id", b.string_type()),
                    "sku": b.field("sku", b.string_type()),
                    "qty": b.field("qty", b.decimal_type()),
                },
                identity=["order_id"],
            ),
            b.source(
                "prices",
                {
                    "sku": b.field("sku", b.string_type()),
                    "unit_price": b.field("unit_price", b.decimal_type()),
                },
                identity=["sku"],
            ),
        ],
        relationships=[
            b.relationship(
                "order_price", "orders", "prices", ["sku"], ["sku"], "many_to_one"
            ),
        ],
        outputs=[
            b.output(
                "totals",
                "orders",
                [
                    b.column("order_id", b.ref("orders", "order_id")),
                    b.column(
                        "total",
                        b.quantize(
                            b.multiply(
                                b.ref("orders", "qty"),
                                b.ref("prices", "unit_price", path=["order_price"]),
                            ),
                            scale=2,
                        ),
                    ),
                ],
            )
        ],
    )

    bindings = {
        "orders": b.binding(root / "orders.csv", "csv"),
        "prices": b.binding(root / "prices.csv", "csv"),
    }
    policy = b.policy(read_roots=[root])

    with iresiphi.Recipe(doc) as recipe:
        with iresiphi.run(recipe, bindings, policy) as result:
            for row in result.batch("totals"):
                print(row["order_id"], row["total"], row["_status"])
# O1 21.00 matched
# O2 12.75 matched
```

---

## Guides and Deeper Reading

- [Dataset modeling guide](../modeling.md) — worked multi-source scenarios (invoice reconciliation, order payments & shipments, grain changes).
- [Invoice reconciliation quickstart](../reconciliation.md) — tracing invoice lines through mappings, rates, and evidence.
- [Explicit populations and allocation](../allocation.md) — calendar-month populations, completeness, and conservation-checked allocation.
- [SQLite sources and source placement](../sqlite.md) — pushing eligibility filters and lookup key transfers to SQLite.
- [Developer preview guide](../preview.md) — supported feature matrix, limits, and unresolved comparison contracts.
