# Quickstart: one recipe, every month's files

Install the wheel into an empty directory, save a recipe, and run it on two monthly
deliveries without changing it. Then trace what did not resolve, recover from a bad
file, and repair the recipe when a source changes shape.

Every step is in [`examples/quickstart/quickstart.py`](../examples/quickstart/quickstart.py).
It writes its own synthetic files, prints what each step finds and checks it. The
release checks run it against each installed wheel, so the output below is what the
release prints.

## Install

You need Linux x86_64 with glibc 2.28 or later and CPython 3.12 or 3.13. A source
checkout also builds for CPython 3.14. See the
[support matrix](support.md) for everything else.

### From a source checkout

To install from a clone of this repository, you also need Rust 1.94.0 (pinned in
`rust-toolchain.toml`) and a C compiler. From the repository root:

```sh
python3.12 -m venv .venv
.venv/bin/pip install .
.venv/bin/python examples/quickstart/quickstart.py work
```

Use `python3.13` or `python3.14` for those versions. `pip` invokes the pinned `maturin` build backend in
`pyproject.toml` to compile the Rust extension; the first source build takes several
minutes.

### From a release wheel

Take the wheel for your Python and the release's `SHA256SUMS` file from the release
record, and copy [`examples/quickstart/quickstart.py`](../examples/quickstart/quickstart.py)
from the release's source into the same directory:

```sh
mkdir invoice-review && cd invoice-review
python3.12 -m venv .venv
grep cp312 SHA256SUMS | sed 's|ci-artifacts/dist/||' | sha256sum -c
.venv/bin/pip install iresiphi-0.1.0-cp312-cp312-manylinux_2_28_x86_64.whl
.venv/bin/python quickstart.py work
```

`SHA256SUMS` lists every file of the release under `ci-artifacts/dist/`, where the
release checks built them; the `sed` drops that directory so `sha256sum` checks the
wheel in the current directory. It must print `OK`.

In either setup, the installed package has no Python dependencies. The script creates
`work` and writes everything there. If `git` is installed, the script also keeps the
saved recipe in a Git repository, so you can see how a change looks in review.

## The files

A supplier sends one invoice a month as JSON, and the contract team sends an item
mapping and dated rates as CSV:

```
work/deliveries/2026-11/invoices.json   invoice A-1101: 4 lines
work/deliveries/2026-11/mapping.csv     supplier item text -> contract item
work/deliveries/2026-11/rates.csv       contract rates with start and end dates
work/deliveries/2026-12/...             the next month's files
```

Two November rates for fuel overlap, and November's mapping has no entry for
`pallet fee`.

## 1. Save the recipe

The recipe says what one record of each file is, how they relate and what to
calculate. It names no files.

```python
line = rsp.source("lines", InvoiceLine, array="/lines",
                  header={"supplier": "/supplier", "invoice": "/invoice", "date": "/date"})
mappings = rsp.source("mapping", ItemMapping)
rates = rsp.source("rates", Rate)

mapping = line.lookup(mappings, on={"supplier": line.supplier, "raw": line.item})
rate = line.lookup(rates, on={"supplier": line.supplier, "item": mapping.item},
                   when=rsp.valid_on(line.date, rates.start, rates.end))
expected = (line.quantity * rate.rate).round(2)

review = rsp.output("review", one_row_per=line, columns={
    "invoice": line.invoice, "id": line.id, "item": line.item,
    "billed": line.billed, "expected": expected, "variance": line.billed - expected,
})
by_invoice = rsp.output("by_invoice", one_row_per=review.invoice, columns={
    "lines": rsp.count(review), "billed": review.billed.sum(), "variance": review.variance.sum(),
})
rsp.recipe("Invoice review", [review, by_invoice]).save("work/review.iresiphi")
```

`review.iresiphi` is indented JSON, written the same way each time, so a change to the
recipe is a small diff. Its
hash identifies what the recipe means, and does not change when it is saved or reopened.

```text
== 1. Save the recipe and reopen it
saved review.iresiphi hash c4006538aabc
```

## 2. Run the November delivery

Name each source's file when you run the recipe. A `destination` writes a bundle
directory with one table for each output and the evidence tables.

```python
november = {
    "lines": rsp.json("work/deliveries/2026-11/invoices.json"),
    "mapping": rsp.csv("work/deliveries/2026-11/mapping.csv"),
    "rates": rsp.csv("work/deliveries/2026-11/rates.csv"),
}
recipe = rsp.load("work/review.iresiphi")
result = rsp.run(recipe, november, destination="work/bundles/2026-11")
tables = rsp.read_bundle("work/bundles/2026-11")
```

```text
== 2. Run the November delivery
status succeeded_with_unresolved
  warning LOOKUP_UNMATCHED relationship:lines_mapping - 1 line(s)
  warning LOOKUP_AMBIGUOUS relationship:lines_rates - 1 line(s)
  line 1 service A  billed  110 expected 100.00 variance 10.00 matched
  line 2 pallet fee billed   20 expected None variance None unmatched
  line 3 fuel       billed   30 expected None variance None ambiguous
  line 4 service A  billed   50 expected 50.00 variance 0.00 matched
  invoice A-1101: 4 lines, billed 210, unresolved
```

Every line stays in `review`. A line that could not be priced keeps its billed amount, has
no expected amount, and says why in `_status` and `_reason`. `by_invoice` reads `review`,
and the run writes both. The invoice is `unresolved` because two of its lines are.

## 3. Trace the unmapped line

By default a run records evidence for each line that did not resolve. The record names
the file, the place in it and the values read there:

```python
unmapped = next(e for e in map(json.loads, (r["record_json"] for r in tables["_evidence"]))
                if e["output"] == "review" and e["status"] == "unmatched")
```

```text
== 3. Trace the unmapped line (default evidence)
  source lines at /lines/1
  raw item 'pallet fee'
  reason lines_rates unmatched: requires lines_mapping (lines_mapping unmatched: no candidate with an equal key)
```

The rate is unmatched because the mapping before it is. Add a mapping row for
`pallet fee` to fix it.

## 4. Find both overlapping rates

A lookup with more than one candidate that disagree picks none of them.
`_candidate_evidence` lists every candidate, with the line in the rates file each
came from:

```text
== 4. Find both overlapping rate candidates
  line at /lines/2 -> record:3 of rates: r2 rate 25 from 2026-01-01 to 2027-01-01 - ambiguous
  line at /lines/2 -> record:4 of rates: r3 rate 28 from 2026-11-01 to open - ambiguous
```

`r2` should have ended when `r3` started. December's rates file corrects it.

## 5. Explain the overcharge on line 1

Line 1 matched, so default evidence does not record it. Run again with
`rsp.policy(evidence="full")` to record every line, and read the records that line 1
was priced from:

```python
rsp.run(recipe, november, rsp.policy(evidence="full"), destination="work/bundles/2026-11-full")
```

```text
== 5. Explain the matched overcharge (full evidence)
  line 1 quantity 2 billed 110 - matched
   lines_mapping matched -> mapping record:2 {'id': 'm1', 'item': 'svc', 'raw': 'service A', 'supplier': 'A'}
   lines_rates matched -> rates record:2 {'end': '', 'id': 'r1', 'item': 'svc', 'rate': '50', 'start': '2026-01-01', 'supplier': 'A'}
  expected 2 x 50 = 100.00, so the line is 10.00 over
```

## 6. Run December's files with the saved recipe

December's files have the same structure, so the saved recipe runs on them unchanged,
and the manifest records the same recipe hash:

```text
== 6. Rebind the December delivery to the saved recipe
status succeeded - recipe hash unchanged: True
  line 1 service A  expected 150.00 matched
  line 2 pallet fee expected 40.00 matched
  line 3 fuel       expected 56.00 matched
```

## 7. Recover from a bad file

January's invoice writes amounts with a decimal comma, such as `50,00`. The run stops
before it writes anything, names the record and field, and says how to fix it:

```text
== 7. Recover from invalid input
failed: INVALID_DECIMAL /lines/0, field billed: expected a decimal number such as 12.50; 2 records failed
  fix: If the file writes its numbers another way, say how in its binding, such as number_format {"thousands": ",", "symbol": "$"} for CSV, JSON and XLSX files.
  bundle written: False - staging left: []
with number_format decimal=',': succeeded - recipe hash unchanged: True
```

The run created no bundle directory and left no staging directory. The fix belongs in
the binding, `rsp.json(path, number_format={"decimal": ","})`, because it describes the
file. The recipe and its hash stay the same.

## 8. Repair the recipe when a source changes shape

February's rates file renames the `rate` column to `unit_rate`. Bound validation reads
only the files' headers and finds it before a run:

```python
report = rsp.validate(recipe, february)
```

```text
== 8. Repair the recipe after a source changes shape
valid False - INVALID_PROJECTION declared CSV column rate is not present in the source; the source has 1 column that no field reads
  affects ['review', 'by_invoice']
  fix: If the file now names the column differently, give the field that name as its path in the recipe, such as path="Rate" in Python or {path: 'Rate'} in TypeScript, and save it.
```

A binding cannot fix this, because the recipe reads a column that is not there. Before
changing the recipe, `rsp.explain` shows which output columns read the rate, so a
reviewer knows what the change can affect:

```python
schema = rsp.explain(recipe, february)["output_schema"]
```

```text
  columns that read rates.rate: by_invoice.variance, review.expected, review.variance
```

Change the field to `rate = rsp.decimal(path="unit_rate")` and save the recipe again.
`save` never overwrites a file, so save to a new name and move it into place. The saved
recipe changes by one line:

```text
  saved recipe diff:
    -            "path": "rate",
    +            "path": "unit_rate",
  new hash 5e157c25569e - was c4006538aabc
status succeeded
Done. The bundles are in work/bundles
```

The repaired recipe has a new hash, because it reads a different column. Runs record the
hash of the recipe they ran, so the November and December bundles still name the
revision that made them. To rerun one of them, check out that revision of
`review.iresiphi` and run it on the same files.

## Next

- [Write a recipe in Python](authoring.md) covers summaries, details, populations and stacks.
- [Python developer reference](wiki/README.md) documents every class, function and expression.
- [Node.js bindings](node.md) and [Use the Rust crate](rust.md) show how to run the same saved `.iresiphi` file from TypeScript or Rust.
- [Trace a result back to its inputs](reconciliation.md) explains each evidence table.
- The [support matrix](support.md) lists the supported sources, platforms and limits.
