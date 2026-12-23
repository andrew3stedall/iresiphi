# Iresiphi

**Iresiphi** (isiZulu for "recipe") is a library for authoring and maintaining reusable recipes across datasets. In a recipe, you describe what each source record represents, how records relate, which transformations and aggregations apply, and which outputs you want. The inputs can keep their native schemas and levels of detail.

Save the recipe as a reviewable `.iresiphi` document. Bind it to files or tables, validate it, and run its declared outputs directly from those sources. Iresiphi handles the execution stages. You can rebind the same recipe for fresh data that fits its declared source structure without maintaining intermediate datasets or running each stage yourself. Output evidence helps you trace results and identify unresolved records.

Author recipes in Python or TypeScript and run them with the shared Rust core. Iresiphi 0.1.0 is an unpublished developer preview, so install it from a source checkout (or from a release wheel). The [quickstart](docs/quickstart.md) goes from a clean install to a saved recipe that runs on each month's files. The [support matrix](docs/support.md) lists the supported platforms, sources and limits.

## Install

Iresiphi is not yet published to PyPI, npm or crates.io. You need Linux x86_64 (glibc 2.28 or later), Rust 1.94.0 (pinned in `rust-toolchain.toml`) and a C compiler to build from a checkout. See [Windows source builds](docs/windows.md) for experimental Windows instructions.

### Python (3.12 to 3.14)

From the repository root:

```sh
python3.12 -m venv .venv
.venv/bin/pip install .
```

Use `python3.13` or `python3.14` for those versions, or `.venv/bin/pip install -e .` for an editable install while developing. Release wheels target CPython 3.12 and 3.13 only; local source builds via `pyproject.toml` produce a `cp312-abi3` wheel with the optional `snowflake` feature enabled. The first source build compiles the Rust core and its bundled SQLite, and takes several minutes. Once installed, the package has no Python dependencies (`pyarrow` is needed only for the experimental `rsp.arrow_table` dataframe binding). If you have a prebuilt release wheel, follow the [quickstart](docs/quickstart.md#install).

### TypeScript / Node.js (Node 22 or 24)

Build the local addon from the repository root:

```sh
cd bindings/node
npm ci
npm run build
```

To use it from another local project, install the built directory: `npm install /path/to/iresiphi/bindings/node`. See [Node.js bindings](docs/node.md) for testing, typechecking and usage details.

### Rust (1.94.0)

Add `iresiphi` as a path or git dependency in `Cargo.toml`, or run the checked-in examples directly:

```sh
cargo run --example customer_month -- /tmp/iresiphi-customer-month
```

See [Use the Rust crate](docs/rust.md) for the Rust API and the optional `snowflake` feature.

## Example: check an invoice against contracted rates

Freight reconciliation is one use case for the recipe model. This example relates invoice lines, product mappings and dated rates while keeping the invoice-line grain.

A supplier bills for "service A". The contract lists that item as `shared`, at a rate that depends on the date. Was each line billed correctly?

| File | One record |
| --- | --- |
| `a.json` | supplier `A`, date `2026-11-12`, and lines such as invoice `A1`, id `1`, item `service A`, quantity `2`, billed `110` |
| `mapping.csv` | `id, supplier, raw, item`: `m1, A, service A, shared` |
| `rates.csv` | `id, supplier, item, rate, start, end`: `r1, A, shared, 50, 2026-01-01, 2030-01-01` |

Generate them from the repository root:

```sh
python3 scripts/generate_fixture.py invoice-demo
```

### Python

```python
import iresiphi as rsp


class InvoiceLine(rsp.Record, identity=["supplier", "invoice", "id"]):
    supplier = rsp.text()
    date = rsp.date()
    invoice = rsp.text()
    id = rsp.text()
    item = rsp.text()
    quantity = rsp.decimal()
    billed = rsp.decimal()


class ItemMapping(rsp.Record, identity="id"):
    id = rsp.text()
    supplier = rsp.text()
    raw = rsp.text()
    item = rsp.text()


class Rate(rsp.Record, identity="id"):
    id = rsp.text()
    supplier = rsp.text()
    item = rsp.text()
    rate = rsp.decimal()
    start = rsp.date()
    end = rsp.date(nullable=True)


line = rsp.source("lines", InvoiceLine, array="/lines",
                  header={"supplier": "/supplier", "date": "/date"})
mappings = rsp.source("mapping", ItemMapping)
rates = rsp.source("rates", Rate)

mapping = line.lookup(mappings, on={"supplier": line.supplier, "raw": line.item})
rate = line.lookup(
    rates,
    on={"supplier": line.supplier, "item": mapping.item},
    when=rsp.valid_on(line.date, rates.start, rates.end),
)
expected = (line.quantity * rate.rate).round(2)

recipe = rsp.recipe("Invoice review", rsp.output("review", one_row_per=line, columns={
    "invoice": line.invoice,
    "id": line.id,
    "billed": line.billed,
    "expected": expected,
    "variance": line.billed - expected,
}))

files = {
    "lines": rsp.json("invoice-demo/a.json"),
    "mapping": rsp.csv("invoice-demo/mapping.csv"),
    "rates": rsp.csv("invoice-demo/rates.csv"),
}
with rsp.run(recipe, files) as result:
    for row in result.rows("review"):
        print(row["invoice"], row["id"], row["billed"], row["expected"], row["variance"], row["_status"])
```

### TypeScript

```ts
import * as rsp from '@iresiphi/node';

const InvoiceLine = rsp.record({
  supplier: rsp.text(),
  date: rsp.date(),
  invoice: rsp.text(),
  id: rsp.text(),
  item: rsp.text(),
  quantity: rsp.decimal(),
  billed: rsp.decimal(),
}, {identity: ['supplier', 'invoice', 'id']});

const ItemMapping = rsp.record({
  id: rsp.text(),
  supplier: rsp.text(),
  raw: rsp.text(),
  item: rsp.text(),
}, {identity: 'id'});

const Rate = rsp.record({
  id: rsp.text(),
  supplier: rsp.text(),
  item: rsp.text(),
  rate: rsp.decimal(),
  start: rsp.date(),
  end: rsp.date({nullable: true}),
}, {identity: 'id'});

const line = rsp.source('lines', InvoiceLine, {
  array: '/lines',
  header: {supplier: '/supplier', date: '/date'},
});
const mappings = rsp.source('mapping', ItemMapping);
const rates = rsp.source('rates', Rate);

const mapping = line.lookup(mappings, {on: {supplier: line.supplier, raw: line.item}});
const rate = line.lookup(rates, {
  on: {supplier: line.supplier, item: mapping.item},
  when: rsp.validOn(line.date, rates.start, rates.end),
});
const expected = line.quantity.times(rate.rate).round(2);

const recipe = rsp.recipe('Invoice review', rsp.output('review', {
  oneRowPer: line,
  columns: {
    invoice: line.invoice,
    id: line.id,
    billed: line.billed,
    expected,
    variance: line.billed.minus(expected),
  },
}));

async function main() {
  const result = await rsp.run(recipe, {
    lines: rsp.json('invoice-demo/a.json'),
    mapping: rsp.csv('invoice-demo/mapping.csv'),
    rates: rsp.csv('invoice-demo/rates.csv'),
  });
  for (const row of result.rows('review'))
    console.log(row.invoice, row.id, row.billed, row.expected, row.variance, row._status);
}
main();
```

### What it prints

```text
A1 1 110 100.00 10.00 matched
A1 3 20 None None unmatched
```

TypeScript prints `null` where Python prints `None`. Line 1 was billed 10.00 too much. Line 3 bills an item that no mapping lists, so it stays in the output without an expected amount, and `_status` says it did not match.

Both programs build the same recipe, with the same hash. `recipe.save("review.iresiphi")` writes it to a file that either language opens with `rsp.load`.

### See the recipe

`recipe.draw(files)` returns one HTML page, in either language. It shows how the files become the outputs, and which field matches which. For nested JSON, it shows the level of each field.

### Files and access

A recipe holds no paths. You name the files when you run it, by the name each source has in the recipe: `rsp.json(path)`, `rsp.ndjson(path)`, `rsp.csv(path)`, `rsp.xlsx(path, sheet="Review")` or `rsp.sqlite(path, table="orders")`. In TypeScript, the options go in an object: `rsp.xlsx(path, {sheet: 'Review'})`.

Parquet (`rsp.parquet(path)`), Arrow IPC (`rsp.arrow(path)`), Python dataframes (`rsp.arrow_table(frame)`), PostgreSQL over TCP or a local socket (`rsp.postgres(...)`), Snowflake tables ([`rsp.snowflake(...)`](docs/snowflake.md)) and files in cloud object storage are experimental. The release checks do not run them on the installed wheel. The [support matrix](docs/support.md#sources) gives each source's status, memory and access limits.

A run reads the files you name and no others. Give it a `destination` to write the results to a new directory instead of keeping them in memory. To restrict a service to certain directories, or to change the resource limits, pass a [policy](docs/wiki/builders/runtime-bindings-policy.md#policy).

## Where to go next

- [Quickstart](docs/quickstart.md) installs the package, saves a recipe, runs it on monthly files, traces what did not resolve, and repairs it when a file changes shape.
- [Write a recipe in Python](docs/authoring.md) covers summaries, detail rows, populations, stacks and allocation. The [Python reference](docs/wiki/README.md) documents every exported symbol with runnable examples.
- [Node.js bindings](docs/node.md) and the [TypeScript reference](docs/wiki-ts/README.md) cover the same workflow in TypeScript.
- [Use the Rust crate](docs/rust.md) covers loading, validating, explaining and running recipes directly from Rust.
- [Larger examples](examples/authoring) include [an invoice review for two suppliers](examples/authoring/invoice_review.py), [stacked freight layouts](examples/authoring/stacked_freight.py) and four more recipes. The [TypeScript versions](bindings/node/examples) compile to the same recipes and hashes.
- [Trace a result back to its inputs](docs/reconciliation.md) through the evidence a run records.
- [Dataset modeling guide](docs/modeling.md) explains grain, relationships and status in three scenarios.
- [Explicit populations and allocation](docs/allocation.md) explains calendar-month populations, completeness and conservation-checked allocation.
- [SQLite sources and placement](docs/sqlite.md) covers reading SQLite tables, source-side filtering and key transfers.
- [Support matrix](docs/support.md) states what the release supports and how each claim is checked; the [preview guide](docs/preview.md) describes every feature and limit.
- [Recipe documents and builders](docs/builders.md) is for writing the `.iresiphi` document directly from Python dictionaries.
- [Releasing](docs/release.md) covers qualification, the rehearsal, publishing and yanking. The [0.1.0 records](docs/release/0.1.0/README.md) hold the evidence.

## Design direction

- Keep source datasets in their native structure and field names.
- Declare how source fields correspond and how records relate.
- State the grain of each source and output.
- Make aggregation, broadcasting and allocation explicit when data changes granularity.
- Track the source fields and operations behind each output for lineage and debugging.
- Add further sources, such as databases and dataframes, through adapters, and plan whether work runs at a source or locally.

Rust does the validation, planning and execution. Performance work covers complete recipes, including data movement and memory use.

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

Times are shown as current path, then sweep with reuse. The long-history fixtures
show the cost of scanning many versions per lookup. The sweep reduced complete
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

## Project status

The Node.js 22 and 24 bindings are [built from source](docs/node.md).

[SQLite sources and source placement](docs/sqlite.md) covers running an eligibility filter at the source and sending lookup keys to a SQLite target.

The 0.1.0 Rust/Python developer preview is implemented but has not been published
to crates.io or PyPI. The [support matrix](docs/support.md) states what a release
candidate supports and how it is qualified. The [preview guide](docs/preview.md)
describes the scope and remaining limitations. The [developer-preview map](https://github.com/andrew3stedall/iresiphi/issues/2)
tracks preview decisions; its resolution comments govern preview contracts, while
the design direction above preserves broader product intent.

The package name `iresiphi` returned no package record in direct checks of PyPI, npm, and crates.io on 11 November 2026. Registry availability can change, and this does not reserve the name.

## Name

"Iresiphi" is the isiZulu word for "recipe." The name reflects a reusable specification that turns source datasets into declared outputs.

## Design and research

- [Developer-preview decision map](https://github.com/andrew3stedall/iresiphi/issues/2) indexes the invoice-review workflow and resolved planning decisions.
- [Implementation status](docs/status.md) records completed work, verification gates and remaining scope.
- [Engine and bindings evidence](docs/research/preview-engine-bindings.md) records primary-source findings and implementation acceptance gates.
- [Code map](docs/code-map.md) follows one run through the code, for anyone about to change it.
- [Design notes](DESIGN.md) record the current intent, the workflows used to validate it, and the original design questions with their answers.
- [Shared terminology](CONTEXT.md) defines the domain language.
- [Sources and execution](docs/design/sources-and-execution.md) captures format/location independence, cross-source composition, and proposed execution strategies.
- [Domain grounding](docs/research/domain-grounding.md) examines related systems, documented tradeoffs, correctness pitfalls, lineage, and execution options. It includes a worked example and distinguishes evidence from hypotheses for Iresiphi.
- [Snowflake sources](docs/snowflake.md) describes the optional Rust adapter and live fixture.
- [Snowflake semantic views](docs/research/snowflake-semantic-views.md) studies reusable source mappings, relationship-aware metrics, level-of-detail calculations, and their implications for Iresiphi.

## Checks

There is no GitHub CI. `scripts/ci/local.sh` runs the formatting, Rust, workload,
wheel and Node checks on an x86_64 Linux machine. A passing run is not required
to merge. ARM is not tested in local CI or supported for release wheels; see the
[support matrix](docs/support.md) for experimental source-build platforms and
[Local checks](docs/ci.md) for the jobs.

## License

Iresiphi's code and documentation are licensed under the [Apache License 2.0](LICENSE). The Rust crates it depends on keep their own licenses; [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) lists them and reproduces their NOTICE files.

The `council`, `ux-council`, `code-council` and `tiered-council` skills under `.claude/skills` and `.agents/skills` are this project's own. The other agent skills vendored there are third-party material under their own MIT licenses (`MATT-POCOCK-LICENSE`, and `unslop/LICENSE` with `unslop/NOTICE.md`). Apache-2.0 does not apply to them, and they are not part of the crate or the Python distributions.
