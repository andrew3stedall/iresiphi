# Iresiphi

**Iresiphi** (isiZulu for “recipe”) is a planned data integration library for describing how differently structured datasets connect and how they become a useful output.

Instead of repeatedly reshaping every source into a standard schema, define reusable recipes over the raw fields. A recipe can describe relationships, transformations, changes in granularity, lineage, and the output you need.

The planned implementation has a Rust core with Python and TypeScript interfaces. A developer preview, version 0.1.0, implements one workflow in Rust and Python: an auditable invoice review over local JSON, CSV and XLSX files. Use the [invoice reconciliation quickstart](docs/reconciliation.md) to run a review and trace an invoice line through its mapping and rate. See the [preview guide](docs/preview.md) for supported features and limits. [docs/allocation.md](docs/allocation.md) adds explicit output populations and allocation of a coarse quantity onto them. Source-built Node.js bindings with TypeScript declarations are available; the broader design below remains illustrative.

Rust is preferred for validation, planning, and local execution, with thin language bindings. Performance work will cover complete recipes, including data movement and memory use, while retaining execution in databases or Spark where the plan calls for it. The [date-qualified join benchmarks](docs/measurements/temporal-join.md) record complete recipe times for invoice lookups across different rate histories.

## Design direction

- Keep source datasets in their native structure and field names.
- Compose inputs across formats and locations, including databases, dataframes, Spark dataframes, documents, and files, through extensible adapters.
- Declare how source fields correspond and how records relate.
- Select raw fields or define transformed features as recipe inputs.
- State the grain of each source and output.
- Make aggregation, broadcasting, and allocation explicit when data changes granularity.
- Track the source fields and operations behind each output for lineage and debugging.
- Plan execution at sources, through parallel ingestion and transformation, or across both, with explicit control over data movement and output destinations.

The cooking metaphor is a guide to the concepts: datasets and fields are ingredients, a recipe records the steps, and the specified output is the finished dish. Technical terms remain preferred where the metaphor would make behavior less clear.

The [dataset modeling guide](docs/modeling.md) shows how to choose the output grain, connect sources, and read the results in three runnable scenarios.

## Benchmarks over time

The chart follows the standard 100,000-line invoice fixture through the
December performance reviews. Each bar measures elapsed time to read the
sources, reconcile the invoices, and write the bundle on x86_64.

![Standard invoice workload, in milestone order: 9.837, 5.00, 4.882, 2.20, 2.338, and 1.885 seconds](docs/measurements/invoice-benchmark-history.svg)

The bars come from separate review runs with different machine loads and
temporary storage settings. For a controlled comparison, the XLSX review
reran the December baseline and the two latest points together using disk
for temporary files. The median fell from 9.837 s at the December baseline
to 2.338 s before that change and 1.885 s after it.

Sources: [parallel reads](https://github.com/andrew3stedall/iresiphi/pull/92),
[parallel decoding](https://github.com/andrew3stedall/iresiphi/pull/93),
[one-pass XLSX path](https://github.com/andrew3stedall/iresiphi/pull/96),
and [XLSX reader comparison](https://github.com/andrew3stedall/iresiphi/pull/98).

The standard fixture has one rate per supplier. A separate benchmark with
2,048 rates per supplier and shuffled invoice dates went from 22.76 s to
1.80 s (12.6× faster) after the date join changed. That benchmark also times the entire
bundle. See the [date-qualified join measurements](docs/measurements/temporal-join.md).

## Invoice reconciliation in Python

This example builds the benchmark recipe from six local datasets. The fixture
generator also includes a second supplier A line with no item mapping.

### Sample input records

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

### Define the recipe and joins

From the repository root, generate the inputs:

```sh
python3 scripts/generate_fixture.py invoice-demo
```

With the Python package installed, [write the recipe with records and
expressions](docs/authoring.md). The whole recipe for this example is
[invoice_review.py](examples/authoring/invoice_review.py), and its core reads:

```python
rate = line.lookup(
    rates,
    on={"supplier": line.supplier, "item": mapping.item},
    when=rsp.valid_on(line.date, rates.start, rates.end),
)
expected = (line.quantity * rate.rate).round(2)
```

Or use the lower-level builders below to declare the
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

### Bind the files and read the result

File locations and access rules are supplied at run time. Continue in the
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
mapping. See the [invoice reconciliation quickstart](docs/reconciliation.md)
for how to trace those results back to the inputs.

### Detailed date-qualified join measurements

The benchmark task is a complete invoice reconciliation: read JSON, CSV and
XLSX inputs, match 100,000 invoice lines against date-qualified rate histories,
build results and evidence, and write a bundle. Each figure is wall time for
the full `run_bundle` operation on the recorded x86_64 runner; the experimental
join trials used the same release binary with the sweep path switched off or on.

| Measurement | Task / fixture | Full bundle time |
| --- | --- | ---: |
| Original invoice fixture | 100,000 lines, one rate per supplier | 2.15 s current path; 2.03 s sweep with reuse |
| Longer rate history | 100,000 lines, 256 versions per supplier, one probe date | 4.49 s; 2.19 s |
| Long rate history | 100,000 lines, 2,048 versions per supplier, one probe date | 23.59 s; 2.17 s |
| Shuffled dates | 100,000 lines, 2,048 versions per supplier | 23.93 s; 1.96 s |
| Overlaps and gaps | 100,000 lines, 2,047 versions per supplier | 23.93 s; 1.96 s |

Times are shown as current path → sweep with reuse. The long-history fixtures
show the cost of scanning many versions per lookup: the sweep reduced complete
bundle time by up to 12.2× while preserving CSVs, schema, diagnostics and
totals. The original fixture has short histories and changed little. These are
measurements on one machine, not performance guarantees. The results and setup
are in the [date-qualified join benchmark record](docs/measurements/temporal-join.md).

The benchmark invokes the public Rust API like this:

```rust
let report = ExecutionContext::default().run_bundle(
    &recipe,
    &bindings,
    &policy,
    Path::new(bundle_destination),
    &cancel,
);
```

Here, `recipe` describes invoice reconciliation, `bindings` point to its JSON,
CSV and XLSX inputs, `policy` sets allowed reads and resource limits, and the
bundle destination receives result and evidence tables. See the full
[workload runner](examples/workload.rs) and [fixture generator](scripts/generate_fixture.py)
to run the same class of task.

## Illustrative API

The preview's real API is in [docs/preview.md](docs/preview.md), [examples/run.rs](examples/run.rs) and [examples/run.py](examples/run.py). The examples below show the longer-term naming direction only and do not run.

Python:

```python
import iresiphi as rsp

recipe = rsp.Recipe("customer_summary")
recipe.save("customer_summary.iresiphi")
```

TypeScript:

```typescript
import * as rsp from "iresiphi";

const recipe = new rsp.Recipe("customer_summary");
```

`rsp` is the preferred shorthand in both languages. The preview saves `.iresiphi`
documents using recipe format `0.1`; the Node package provides a lower-level portable recipe interface ([Node guide](docs/node.md)).

## Project status

Node.js 22/24 source bindings: [build and use the Node package](docs/node.md).

SQLite tables as sources, running an eligibility filter at the source, and sending lookup keys to a SQLite target under a transfer policy: [SQLite sources and source placement](docs/sqlite.md).

The 0.1.0 Rust/Python developer preview is implemented but has not been published
to crates.io or PyPI. Its scope and remaining limitations are described in the
[preview guide](docs/preview.md). Preview decisions are tracked in the
[developer-preview map](https://github.com/andrew3stedall/iresiphi/issues/2).
Its resolution comments govern preview contracts; the design direction above
preserves broader product intent.

The package name `iresiphi` returned no package record in direct checks of PyPI, npm, and crates.io on 11 November 2026. Registry availability can change, and this does not reserve the name.

## Name

“Iresiphi” is the isiZulu word for “recipe.” The name reflects the idea of a reusable set of instructions for turning raw data ingredients into a specified result.

## Design and research

- [Developer-preview decision map](https://github.com/andrew3stedall/iresiphi/issues/2) indexes the invoice-review workflow and resolved planning decisions.
- [Implementation status](docs/status.md) records completed work, verification gates and remaining scope.
- [Engine and bindings evidence](docs/research/preview-engine-bindings.md) records primary-source findings and implementation acceptance gates.

- [Initial design notes](DESIGN.md) record the current intent, the pilot gate that tests it, and the original design questions.
- [Shared terminology](CONTEXT.md) defines the domain language.
- [Sources and execution](docs/design/sources-and-execution.md) captures format/location independence, cross-source composition, and proposed execution strategies.
- [Domain grounding](docs/research/domain-grounding.md) examines related systems, documented tradeoffs, correctness pitfalls, lineage, and execution options. It includes a worked example and distinguishes evidence from hypotheses for Iresiphi.
- [Snowflake semantic views](docs/research/snowflake-semantic-views.md) studies reusable source mappings, relationship-aware metrics, level-of-detail calculations, and their implications for Iresiphi.

## Checks

There is no GitHub CI. `scripts/ci/local.sh` runs the formatting, Rust, workload,
wheel and Node checks on an x86_64 Linux machine. A passing run is not required
to merge. ARM is not supported or tested. See [Local checks](docs/ci.md).

## License

Iresiphi's code and documentation are licensed under the [Apache License 2.0](LICENSE). The Rust crates it depends on keep their own licenses; [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) lists them and reproduces their NOTICE files.

The `council`, `ux-council` and `code-council` skills under `.claude/skills` and `.agents/skills` are this project's own. The other agent skills vendored there are third-party material under their own MIT licenses (`MATT-POCOCK-LICENSE`, and `unslop/LICENSE` with `unslop/NOTICE.md`). Apache-2.0 does not apply to them, and they are not part of the crate or the Python distributions.
