# Recipe documents and builders

A recipe is a JSON document in format 0.1. [Write a recipe in Python](authoring.md) is the
usual way to make one. `iresiphi.build` makes the same document from plain dictionaries,
one function for each declaration. Use it to generate recipes from other metadata, or to
use named features and catalogs, which the authoring functions do not have.

The example builds the benchmark recipe from six local datasets. The fixture
generator also includes a second supplier A line with no item mapping.

## Sample input records

Supplier A's `a.json` stores invoice lines under `lines`:

```json
{"supplier":"A","date":"2026-11-12","currency":"AUD","lines":[
  {"invoice":"A1","id":"1","item":"service A","quantity":"2","billed":"110"}
]}
```

Supplier B's `b.json` uses different field names and stores lines under `details`:

```json
{"vendor":"B","issued":"2026-11-12","currency":"AUD","details":[
  {"invoice":"B1","position":"2","description":"service B","units":"1","charge":"50"}
]}
```

| Dataset | Column names | One record |
| --- | --- | --- |
| `mapping.csv` | `id, supplier, raw, item` | `m1, A, service A, shared` |
| `rates.csv` | `id, supplier, item, rate, start, end` | `r1, A, shared, 50, 2026-01-01, 2030-01-01` |
| `enrichment.xlsx` (sheet `Review`) | `id, amount, supplier` | `1, 7.00, A` |
| `components.csv` | `id, supplier, invoice, line, amount` | `c0-0, A, A1, 1, 1` |

## Define the recipe and joins

From the repository root, generate the inputs:

```sh
python3 scripts/generate_fixture.py invoice-demo
```

With `iresiphi` installed (`uv add iresiphi`, or run with `uv run --with iresiphi`),
use the builders below to declare the
source schemas. Both invoice layouts expose the same logical fields while
keeping their original files.

```python
from pathlib import Path

import iresiphi as rsp
from iresiphi import build as b

string = b.string_type()
decimal = b.decimal_type()
date_type = b.date_type()
line_key = ["supplier", "invoice", "id"]


def invoices(source, array, supplier, date, line, raw, quantity, billed):
    return b.source(source, {
        "supplier": b.field(supplier, string, header=True),
        "date": b.field(date, date_type, header=True),
        "currency": b.field("/currency", string, header=True),
        "invoice": b.field("/invoice", string),
        "id": b.field(line, string),
        "raw": b.field(raw, string),
        "quantity": b.field(quantity, decimal),
        "billed": b.field(billed, decimal),
    }, identity=line_key, array=array)


sources = [
    invoices("a", "/lines", "/supplier", "/date", "/id", "/item", "/quantity", "/billed"),
    invoices("b", "/details", "/vendor", "/issued", "/position", "/description", "/units", "/charge"),
    b.source("mapping", {
        name: b.field(name, string) for name in ("id", "supplier", "raw", "item")
    }, identity=["id"]),
    b.source("rates", {
        "id": b.field("id", string),
        "supplier": b.field("supplier", string),
        "item": b.field("item", string),
        "rate": b.field("rate", decimal),
        "start": b.field("start", date_type),
        "end": b.field("end", date_type, nullable=True),
    }, identity=["id"]),
    b.source("enrichment", {
        "id": b.field("id", string),
        "supplier": b.field("supplier", string),
        "amount": b.field("amount", decimal),
    }, identity=["supplier", "id"]),
    b.source("components", {
        "id": b.field("id", string),
        "supplier": b.field("supplier", string),
        "invoice": b.field("invoice", string),
        "line": b.field("line", string),
        "amount": b.field("amount", decimal),
    }, identity=["id"]),
]
```

For each supplier, match the raw item description to its contracted item
code, then follow that mapping into the rate table. The rate qualifies when
`start <= date < end`. Enrichment matches by supplier and line ID.
Components join by supplier, invoice, and line ID as detail records.
Each review output stays at one row per invoice line.

```python
joins, outputs = [], []
for source in ("a", "b"):
    mapping = f"{source}_mapping"
    rate = f"{source}_rate"
    enrichment = f"{source}_enrichment"
    joins.extend([
        b.relationship(mapping, source, "mapping",
                       ["supplier", "raw"], ["supplier", "raw"], "many_to_one"),
        b.relationship(rate, source, "rates",
                       ["supplier", f"{mapping}.item"], ["supplier", "item"],
                       "many_to_one", validity=b.validity("date", "start", "end")),
        b.relationship(enrichment, source, "enrichment",
                       ["supplier", "id"], ["supplier", "id"], "many_to_one"),
        b.relationship(f"{source}_components", source, "components",
                       line_key, ["supplier", "invoice", "line"], "one_to_many"),
    ])
    expected = b.quantize(b.multiply(
        b.ref(source, "quantity"), b.ref("rates", "rate", path=[rate])
    ), scale=2)
    outputs.append(b.output(f"{source}_review", source, [
        *[b.column(name, b.ref(source, name))
          for name in ("supplier", "invoice", "id", "currency", "billed")],
        b.column("enriched", b.ref("enrichment", "amount", path=[enrichment])),
        b.column("expected", expected),
        b.column("variance", b.subtract(b.ref(source, "billed"), expected)),
    ]))

recipe = rsp.Recipe(b.recipe("Invoice reconciliation", sources, outputs, relationships=joins))
```

## Bind the files and read the result

Supply file locations and access rules at run time. Continue in the
same script with a fresh bundle destination:

```python
root = Path("invoice-demo").resolve()
bindings = {
    "a": b.binding(str(root / "a.json"), "json"),
    "b": b.binding(str(root / "b.json"), "json"),
    "mapping": b.binding(str(root / "mapping.csv"), "csv"),
    "rates": b.binding(str(root / "rates.csv"), "csv"),
    "enrichment": b.binding(str(root / "enrichment.xlsx"), "xlsx",
                            sheet="Review", header_row=1),
    "components": b.binding(str(root / "components.csv"), "csv"),
}
policy = b.policy([str(root)], [str(root)])
bundle = root / "bundle"

with rsp.run(recipe, bindings, policy, destination=str(bundle)) as result:
    print(result.status)

tables = rsp.read_bundle(bundle)
columns = ("invoice", "id", "currency", "billed", "enriched", "expected", "variance")
print("table", *columns)
for table in ("a_review", "b_review"):
    for row in tables[table]:
        print(table, *(row[column] for column in columns))
```

```text
succeeded_with_unresolved
table invoice id currency billed enriched expected variance
a_review A1 1 AUD 110 7.00 100.00 10.00
a_review A1 3 AUD 20 7.00 None None
b_review B1 2 AUD 50 8.00 45.00 5.00
```

Line 1 has a quantity of two and a unit rate of 50 AUD, so the expected
charge is 100.00 AUD and the variance is 10.00 AUD. Line 3 stays in the
output with missing expected and variance values because its item has no
mapping. See [Trace a result back to its inputs](reconciliation.md)
for how to trace those results back to the inputs.
