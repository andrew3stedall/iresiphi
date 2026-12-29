# Iresiphi

Iresiphi (isiZulu for "recipe") lets you write a reusable recipe that connects
datasets in their native layouts and produces the tables you need from them. A recipe
says what each source record is, how records relate, which transformations and
summaries apply, and which outputs to produce. You don't run each stage yourself or
keep intermediate datasets.

Save a recipe as a readable `.iresiphi` document you can review in a diff. Next
month, bind the same recipe to that month's files. If the files still fit the
recipe, it runs with the same recipe hash. If a column, or a required field of a
record, is missing, the error names it. Each run records evidence, so you can trace a
result, or a record that didn't resolve, back to its inputs.

0.1.1 is an alpha developer preview.

## Install

With [uv](https://docs.astral.sh/uv/):

```sh
uv add iresiphi
```

Or with `pip`:

```sh
pip install iresiphi
```

Wheels are published for CPython 3.12 to 3.15 on:

- Linux x86_64 with glibc 2.28 or later (manylinux_2_28)
- Linux ARM64 with glibc 2.28 or later, experimental
- macOS 11 or later on Apple Silicon, experimental
- Windows x86_64, experimental

There is no wheel, and no source distribution to build from, for any other platform or
Python version, so `uv` or `pip` reports that no matching distribution was found. The wheel
has no Python dependencies.

## From an API to finished tables

The [quickstart](https://github.com/andrew3stedall/iresiphi/blob/v0.1.1/docs/quickstart.md)
is one script with no input files and no other package. It fetches the raw JSON of the
Fantasy Premier League API, which needs no key. The scores are nested three levels deep, and
the gameweeks and names are in other responses. One recipe joins them and produces season
totals and a rolling average for each player:

```sh
curl -O https://raw.githubusercontent.com/andrew3stedall/iresiphi/v0.1.1/examples/quickstart/fpl.py
uv run --with iresiphi fpl.py
```

## A smaller recipe

This one reads two CSV files, `november/lines.csv` and `november/rates.csv`:

```python
import iresiphi as rsp


class Line(rsp.Record, identity=["invoice", "line"]):
    invoice = rsp.text()
    line = rsp.text()
    service = rsp.text()
    weight = rsp.decimal()
    charge = rsp.decimal()


class Rate(rsp.Record, identity="service"):
    service = rsp.text()
    per_kg = rsp.decimal()


lines = rsp.source("lines", Line)
rates = rsp.source("rates", Rate)
rate = lines.lookup(rates, on={"service": lines.service})
expected = (lines.weight * rate.per_kg).round(2)

recipe = rsp.recipe("Invoice review", rsp.output("review", one_row_per=lines, columns={
    "invoice": lines.invoice,
    "line": lines.line,
    "charge": lines.charge,
    "expected": expected,
    "variance": lines.charge - expected,
}))

recipe.save("review.iresiphi")
saved = rsp.load("review.iresiphi")
with rsp.run(saved, {
    "lines": rsp.csv("november/lines.csv"),
    "rates": rsp.csv("november/rates.csv"),
}) as result:
    for row in result.rows("review"):
        print(row)
```

[One recipe, every month's files](https://github.com/andrew3stedall/iresiphi/blob/v0.1.1/docs/monthly-files.md)
takes this further. It saves a recipe, runs it on two monthly deliveries,
recovers from bad input, and reviews a change as a Git diff.

## What 0.1.1 supports

- Sources: JSON (files with nested arrays and header fields, or bytes and parsed
  values held in memory), NDJSON, CSV, XLSX (by sheet name, position, named range, or
  table), and one table of a SQLite file. Parquet, Arrow IPC and dataframes (`arrow_table`)
  are experimental. The wheels include experimental PostgreSQL and cloud storage
  adapters. Release checks did not test them against live services. The PyPI wheels
  have no Snowflake connector.
- Outputs: one row per source record, detail rows, explicit populations, summaries,
  summaries of outputs, allocations, graduated pricing, window outputs, and stacks
  of outputs from differently shaped sources. Bundles write CSV (default), Parquet,
  or Arrow IPC tables.
- Authoring in Python. A TypeScript binding builds from source and compiles to the
  same recipes, but it is not published.

The [support matrix](https://github.com/andrew3stedall/iresiphi/blob/v0.1.1/docs/support.md)
lists every supported, experimental and unsupported path, the resource limits, and
how each claim is checked.

## Links

- [Source and issues](https://github.com/andrew3stedall/iresiphi)
- [Python developer reference](https://github.com/andrew3stedall/iresiphi/blob/v0.1.1/docs/wiki/README.md)
- [Authoring guide](https://github.com/andrew3stedall/iresiphi/blob/v0.1.1/docs/authoring.md)
- [Release notes](https://github.com/andrew3stedall/iresiphi/blob/v0.1.1/docs/release/0.1.1/notes.md)
- [License: Apache-2.0](https://github.com/andrew3stedall/iresiphi/blob/v0.1.1/LICENSE).
  The wheel includes third-party notices and a CycloneDX SBOM.
