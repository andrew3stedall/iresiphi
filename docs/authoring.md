# Write a recipe in Python

Describe the records in each file, say how they relate, and calculate with
ordinary Python operators. Install with `uv add iresiphi` (or run scripts with
`uv run --with iresiphi`). The result is an `iresiphi.Recipe`, the same document
[`iresiphi.build`](wiki/builders/README.md) makes from dictionaries, with the same
hash. Rust validates and runs it. The [reference](wiki/writing/README.md) has the signature,
arguments and an example of each function. [TypeScript](node.md#write-a-recipe) has the same
functions, with methods for the operators.

## A complete recipe

Each order line should have cost the price in effect on the day it was sold.

```python
from pathlib import Path
from tempfile import TemporaryDirectory

import iresiphi as rsp


class Line(rsp.Record, identity="id"):
    id = rsp.text()
    customer = rsp.text()
    sku = rsp.text()
    sold = rsp.date()
    quantity = rsp.decimal()
    charged = rsp.decimal()


class Price(rsp.Record, identity="id"):
    id = rsp.text()
    sku = rsp.text()
    price = rsp.decimal()
    start = rsp.date()
    end = rsp.date(nullable=True)


lines = rsp.source("lines", Line)
prices = rsp.source("prices", Price)

price = lines.lookup(
    prices,
    on={"sku": lines.sku},
    when=rsp.valid_on(lines.sold, prices.start, prices.end),
)
expected = (lines.quantity * price.price).round(2)

review = rsp.output("review", one_row_per=lines, columns={
    "id": lines.id,
    "customer": lines.customer,
    "charged": lines.charged,
    "expected": expected,
    "variance": lines.charged - expected,
})

by_customer = rsp.output("by_customer", one_row_per=review.customer, columns={
    "lines": rsp.count(review),
    "variance": review.variance.sum(where=rsp.status(review) == "matched"),
})

recipe = rsp.recipe("Price check", [review, by_customer])

with TemporaryDirectory() as folder:
    (Path(folder) / "lines.csv").write_text(
        "id,customer,sku,sold,quantity,charged\n"
        "1,Ada,A,2026-01-10,2,20.00\n"
        "2,Ada,A,2026-02-10,3,40.00\n"
        "3,Bo,Z,2026-02-10,1,5.00\n")
    (Path(folder) / "prices.csv").write_text(
        "id,sku,price,start,end\n"
        "p1,A,10.00,2026-01-01,2026-02-01\n"
        "p2,A,12.50,2026-02-01,\n")
    files = {name: rsp.csv(f"{folder}/{name}.csv") for name in ("lines", "prices")}
    with rsp.run(recipe, files) as result:
        for row in result.rows("review"):
            print(row["id"], row["expected"], row["variance"], row["_status"])
        for row in result.rows("by_customer"):
            print(row["customer"], row["lines"], row["variance"])
```

```text
1 20.00 0.00 matched
2 37.50 2.50 matched
3 None None unmatched
Ada 2 2.50
Bo 1 None
```

Line 3 has no price. It stays in the review with null values and the status
`unmatched`, and the summary leaves it out of the variance.

[examples/authoring](../examples/authoring) has six larger recipes: an
[invoice review](../examples/authoring/invoice_review.py), a
[summary of it](../examples/authoring/supplier_summary.py),
[order totals summarised twice](../examples/authoring/order_totals.py),
[sales and targets by customer and month](../examples/authoring/customer_month.py),
[nested JSON invoices](../examples/authoring/nested_invoices.py), and
[stacked freight layouts](../examples/authoring/stacked_freight.py).

## Records and sources

| Write | Meaning |
| --- | --- |
| `class Rate(rsp.Record, identity="id")` | What one row holds. `identity` names the field, or list of fields, that identifies a record. Add `grain` when a record stands for something its identity does not say. |
| `rsp.text()`, `decimal()`, `integer()`, `boolean()`, `date()`, `timestamp()` | A field. `nullable=True` allows missing values, and a first argument such as `rsp.text("Cust No")` gives the column name when it differs. |
| `rsp.source("rates", Rate)` | Rows of `Rate`. The name is what a file is bound to when the recipe runs. |

Two sources can share a record when their files store the same fields in
different places. For JSON, say where:

```python
rsp.source("b", InvoiceLine, array="/details",
           header={"supplier": "/vendor", "date": "/issued"},
           fields={"id": "/position", "quantity": "/units"})
```

`array` points at the array of rows, `header` at fields of the document around
it, and `fields` at keys with another name. `nested` reads an array inside an
array; see [nested invoices](../examples/authoring/nested_invoices.py).
`unique={"billed_once": ["shipment", "charge"]}` marks rows that share a
business key as `duplicate`.

## Related rows

`rows.lookup(target, on=...)` is the one `target` row that matches each row.
Read its fields, or look up from it again. `on` maps each target field to the
value it must equal. If nothing matches, or several different rows do, its values
are null and `_status` says why.

Either side of a match may be calculated. List pairs then, the target's key first:
`on=[(items.code.trim(), line.item.trim().upper())]`. A key reads at least one field,
so a fixed value such as a carrier a file leaves out goes into a calculated key on both
sides, as [calculated keys](wiki/writing/related-rows.md#calculated-keys) shows.

`rows.details(target, on=...)` is every `target` row that belongs to each row.
There are many, so total them:

```python
refund = lines.details(refunds, on={"line": lines.id})
refund.amount.sum()
refund.amount.sum(where=refund.reason == "damaged")
(refund.quantity * refund.unit_price).sum()
refund.amount.average(scale=2)
refund.reason.count_distinct()
rsp.count(refund)
```

A total like these reads the `target` rows' own fields. To total something a
`target` row looks up, make an output with one row per `target` row first.

To list them instead, pass `one_row_per=refund`.

`when` adds a condition, or a list of them:

| Write | Matches when |
| --- | --- |
| `rsp.valid_on(line.date, rates.start, rates.end)` | `start <= date < end` (for dates or timestamps). A null `end` has not ended. |
| `rsp.in_range(line.weight, bands.low, bands.high)` | `low <= weight < high` (for numbers, dates, or timestamps). `bounds="inclusive"` and others change which ends count. |
| `rsp.in_month(sales.date, store_month.month)` | The date falls in the population row's calendar month. |
| `rsp.in_period(sales.date, pop.period, calendar=...)` | The date falls in the population row's period for a daily, weekly, monthly, quarterly, or custom calendar. |

A relationship is called `<from>_<to>`. When two lookups reach the same target,
name them: `name="origin"` and `name="destination"`.

## Values

Use `+ - *`, `-value`, `abs(value)`, comparisons, and `& | ~` with each comparison in parentheses:
`(line.quantity > 1) & (line.sku == "A")`. Constants are `str`, `int`, `Decimal`,
`date`, offset-aware `datetime`, and `bool`. Floats and naive `datetime` values are
refused because they are not exact or unambiguous.

| Write | Meaning |
| --- | --- |
| `value.round(2)` | Rounds a decimal. An exact half goes to the even digit, so 0.125 becomes 0.12. |
| `value.divide(other, scale=4)` | The exact quotient, rounded once to 4 decimal places. Dividing by zero fails the run, or gives null with `on_zero="null"`. |
| `rsp.constant(1)` | A constant that starts a calculation, as in `rsp.constant(1).divide(line.count, scale=4)`. |
| `rsp.coalesce(value, 0)` | The first value that is not null. |
| `rsp.case(condition, then, otherwise)` | One of two values. A null condition is not true, so it gives `otherwise`. |
| `value.is_null()` | Whether the value is missing. |
| `value.is_in(["A", "B"])` | Whether it equals one of them. |
| `text.trim()`, `.upper()`, `.lower()` | The text without white space at its ends, in capital or in small letters. |
| `text.slice(0, 3)`, `text.part("-", 0)` | Some of its characters, or the first part between separators. Negative positions count from the end. |
| `text.replace(" ", "")`, `text.pad_start(6, "0")`, `.pad_end(6, " ")` | Every match replaced, or the text filled to a length. |
| `text.regex_match(pat)`, `.regex_extract(pat, group=0)`, `.regex_replace(pat, repl)` | Regular-expression match, capture extraction, or first-match replacement. |
| `rsp.join_text([line.region, line.code], "-")` | Text values one after another. Null when any of them is. |
| `date.add_days(customer.terms)`, `date.add_months(1)` | The date moved later, or earlier when negative. A month too short to have the day gives its last one. |
| `date.days_since(earlier)` | How many days one date is after another. |
| `ts.add_seconds(60)`, `ts.seconds_since(earlier)` | Shift a timestamp by whole seconds or compute elapsed seconds. |
| `d.year()`, `.quarter()`, `.month()`, `.week()`, `.day()`, `.day_of_week()`, `.hour()`, `.truncate(unit)` | Calendar parts and truncation (pass `timezone="UTC"` or an IANA zone for timestamps). |
| `value.to_decimal()`, `to_integer()`, `to_text()`, `to_date()`, `to_timestamp()`, `to_boolean()` | Converts the type (`to_date` and `to_timestamp` take `timezone` when converting timestamps or dates). |

`/` is refused, because most quotients never end and a recipe has to say where they
stop. A quotient is always a decimal, also of two integers. In a summary, divide the
totals: `rows.paid.sum().divide(rows.billed.sum(), scale=4)` is the share paid of the
whole group, which adding up a share per row does not give.

Name a calculation by assigning it to a variable. Share one between suppliers by
writing a function, as the [invoice review](../examples/authoring/invoice_review.py) does.

## Outputs

`one_row_per` says what each row of the output stands for.

- Given the rows of a source, a population or `.details()`, the output has one row
  for each. `eligible` picks the source rows that take part, before any lookup.
- Given columns of an earlier output, such as `[review.customer]`, the output is
  a summary. Each of its columns is a total, or is calculated from totals. A total is
  `sum`, `min`, `max`, `average`, `median`, `percentile`, `count_distinct`, `count`, or
  `single` for a looked-up value that every row of the group shares. `one_row_per=[]`
  gives one row for everything, and none when there are no rows to summarise.
- `rsp.graduated(quantity, lower=..., upper=..., rate=..., bounds=..., scale=...)`
  evaluates marginal charges across tiers of a `.details()` schedule.
- `rsp.window("ranked", over=review, columns=...)` computes partitioned ranking,
  offset (`lag`, `lead`), and running aggregate columns over a finished output.

The difference of two totals is not always the total of the differences:

```python
rsp.output("by_customer", one_row_per=review.customer, columns={
    "a": review.charged.sum() - review.expected.sum(),
    "b": review.variance.sum(),
})
```

A line without a price has no `expected` and no `variance`. Its charge counts in `a` and
not in `b`. Either way the customer's `_status` is `unresolved`. Pass `where` to
every total to leave such lines out.

`filter` picks the finished rows to keep. It can read `rsp.status()`, the
status of the row being written, and any total, whether or not it is a column. It changes no total and no allocated share.

`include` names related rows that no column reads, so that the run still
matches them and lists them in the evidence.

### Summaries of summaries

The earlier output can be filtered, a summary itself, or one row per population or `.details()` row.

```python
by_customer = rsp.output("by_customer", one_row_per=[review.region, review.customer], columns={
    "billed": review.billed.sum(),
})
by_region = rsp.output("by_region", one_row_per=by_customer.region, columns={
    "customers": rsp.count(by_customer),
    "billed": by_customer.billed.sum(),
    "largest": by_customer.billed.max(),
})
recipe = rsp.recipe("billing", [review, by_customer, by_region])
```

List every output that another one summarises. If one is missing, `recipe` raises an
error that shows the list to write. A run writes every output in the list, including
one that only feeds a summary.

A summary reads the rows that the earlier output's `filter` kept, and their `_status`
carries over. One `unresolved` row makes its group `unresolved`. Otherwise one
`incomplete` row, or a null that a total skipped, makes it `incomplete`. `_reason` says
which causes there were and how many of the rows had each, such as
`2 of 5 groups: lines_rates unmatched: no candidate with an equal key`.

A line that the filter left out and that did not resolve is not in the summary. The
run still counts it as unresolved and records it in the evidence with `"excluded": true`.
`result.manifest["counts"]["review"]["excluded_unresolved_rows"]` is how many there are.

A looked-up value stays a repeated one in every later summary, whatever it is called
and whatever is added to it. Read it with `single`. `sum` of it raises an error.

The finished rows that a later summary reads stay in memory until it has read them, and
count toward `limits.retained_bytes`.

### Sources with different layouts

Two suppliers can send the same kind of record in different shapes, for example one as
nested JSON and the other as a flat CSV file. Write one output for each layout, with the
same column names, and `stack` them into one table:

```python
def lines_of(source, id):
    return rsp.output(id, one_row_per=source, columns={
        "carrier": source.carrier, "invoice": source.invoice, "period": source.period,
        "line": source.line, "charge": source.charge,
    })

a_lines = lines_of(carrier_a, "a_lines")
b_lines = lines_of(carrier_b, "b_lines")
lines = rsp.stack("lines", [a_lines, b_lines])
by_carrier_period = rsp.output("by_carrier_period", one_row_per=[lines.carrier, lines.period], columns={
    "charge": lines.charge.sum(),
    "lines": rsp.count(lines),
})
recipe = rsp.recipe("Freight from two layouts", [a_lines, b_lines, lines, by_carrier_period])
```

[`examples/authoring/stacked_freight.py`](../examples/authoring/stacked_freight.py) is the
whole recipe. A delivery of either layout binds to its own source, and the recipe hash stays the same.

- The stack has the rows of the first output, then those of the next. No row is merged,
  deduplicated or dropped, so two rows with the same keys both stay.
- Every part has the same columns with the same types, and one row for each record of a
  source or population. A summary, a detail output or another stack cannot be a part:
  put every part in one stack, and summarise the stack in a later output.
- A stack keeps its parts' rows as they are. Filter or calculate in the parts, or in the
  output that reads the stack.
- Each part is an earlier output, and the recipe lists it.
- A row's `_status` and `_reason` carry over from its part. Its evidence names the source
  and the place in that source's file of the record it came from, such as
  `/invoices/0/lines/1` in the JSON file or `record:3` in the CSV file.
- A column is as restrictive as its most restrictive part. If one part repeats a value
  from a coarser record, such as a per-invoice surcharge on each line, `sum` of the
  stacked column raises an error even though the other part's value is its own.
- `manifest["counts"]["lines"]["stacked"]` lists the parts, and `explain` and the schema
  name every part a column comes from.
- A fault in one layout's file names the part, the stack and every summary of it in
  `affected_outputs`.

## Populations and shares

A population has a row for every record in every period, including periods where
nothing happened:

```python
class StoreMonth(Store):
    month = rsp.month()

store_month = rsp.population("store_month", StoreMonth, each=stores, months=["2026-01", "2026-02"])
```

`months` can also be a source field, such as `targets.month`. For daily, weekly,
quarterly, or custom calendars, declare the field with `rsp.period()`, pass `periods`,
`calendar`, and optional `boundaries` to `rsp.population`, and match activity with
`rsp.in_period`. Give `.details()` of a population `complete=True` when the data
leaves nothing out, so that a period without sales has a sum of zero instead of null.

`rsp.allocate(target.goal, by=store_month.size, scale=2, residual="largest_remainder")`
shares a looked-up quantity out. See [allocation](allocation.md) for what each
option decides.

## Look at a file first

`rsp.inspect` says what a file holds before there is a recipe for it. For this `sales.csv`:

```csv sales.csv
Invoice,Sold,Amount
A-1,01/02/2026,"$1,234.50"
A-2,03/04/2026,($10.00)
Total,,"$1,224.50"
```

```python
found = rsp.inspect(rsp.csv("sales.csv"), key="Invoice")
table = found["tables"][0]
for column in table["columns"]:
    print(column["name"], column["reads_as"])
print("unique:", table["key"]["unique"])
for note in table["notes"]:
    print(note["places"], note["remediation"])
```

```text
Invoice [{'type': 'string'}]
Sold [{'date_format': 'DD/MM/YYYY', 'type': 'date'}, {'date_format': 'MM/DD/YYYY', 'type': 'date'}, {'type': 'string'}]
Amount [{'number_format': {'negative': 'brackets', 'symbol': '$', 'thousands': ','}, 'type': 'decimal'}, {'type': 'string'}]
unique: True
['record:4'] To leave out such rows, say so in the binding: leave_out {"Invoice":"Total"}.
```

`reads_as` lists every type that reads all values of a column, the likeliest first, with
the options the file then needs. These dates fit two formats, and the file does not say
which is right, so ask whoever sent it. The same goes for a column of amounts such as
`1,250`, where the comma can mark thousands or decimals: a note names it.

Leave out the sheet of a workbook or the table of a database to see them all. Each sheet
lists its named ranges and tables as `ranges`. In a nested
JSON file, each level is a table. The report has no values of the file, unless the
policy sets `diagnostic_values`. [The reference](wiki/functions/README.md#inspect) lists
everything in it.

## Run it

`rsp.run(recipe, files)` takes the file for each source, by the source's name. A name
that the recipe does not have is an error:

| Write | Reads |
| --- | --- |
| `rsp.csv(path)` | A CSV file in UTF-8, with the column names on line 1. An empty cell is null, except in a text field, where it is empty text. `\N` is null in any field. `null_tokens` names other texts instead, and `""` among them makes blank text null too. Any other data cell that starts with two backslashes loses one, as the tables of a bundle need, so `\\server` reads as `\server`. |
| `rsp.json(path)` | A JSON file. The source's `array` says where its rows are. It also takes [JSON held in memory](#json-from-an-api). |
| `rsp.ndjson(path)` | An NDJSON file: one JSON value on each line, and each line is a row. The source needs no `array`. |
| `rsp.xlsx(path, sheet="Review")` | One sheet, by its name or its position: `sheet=1` is the first. The column names are in row 1 unless you pass `header_row`, and what is above them is not read. |
| `rsp.xlsx(path, range="Orders")` | A [named range or table](preview.md#xlsx-quantization-cached-values-and-limits) of a workbook, wherever it is on its sheet. |
| `rsp.sqlite(path, table="orders")` | One ordinary rowid table (views, virtual tables and `WITHOUT ROWID` tables are rejected). |
| `rsp.pdf(path, mode="words", ocr="never")` | *(Experimental)* The [words of a PDF file](pdf.md), or its `"lines"` or `"blocks"`, each with its page and its box. With `"table"`, the rows of its [tables](pdf.md#tables), and with `"document"` the values of its [labels](pdf.md#documents-with-labels). |

### JSON from an API

`rsp.json` takes the body of a response as well as a path, so an API needs no temporary file:

```python
with rsp.run(recipe, {"fixtures": rsp.json(response.read())}) as result:
    ...
```

Give it bytes, or the value that `response.json()` returns. Bytes are the exact option:
`json.loads` turns `1.10` into the float `1.1` before Iresiphi sees it.

A list always means several documents, read as one source in the order given. So
`rsp.json([page_1, page_2])` reads two pages, and a parsed response that is itself a list is
wrapped: `rsp.json([response.json()])`. Iresiphi makes no request itself. [The
reference](wiki/builders/runtime-bindings-policy.md#json-held-in-memory) has the details.

### Other bindings and formats

Experimental bindings are also available for Parquet (`rsp.parquet(path)`), Arrow
IPC (`rsp.arrow(path)`), PyArrow/pandas/Polars tables (`with rsp.arrow_table(frame) as source:`),
PostgreSQL tables over TCP or a local Unix socket
(`rsp.postgres(address, database=..., user=..., table=...)`), and Snowflake tables
([`rsp.snowflake(config, profile=..., database=..., table=...)`](snowflake.md)).
See the [support matrix](support.md#sources) and [preview guide](preview.md#parquet-and-arrow-sources)
for their limits and requirements.

Dates are read as `2026-12-31` and numbers as `-1234.50`. Say so when a file writes them
another way:

```python
rsp.csv("orders.csv", date_format="DD/MM/YYYY",
        number_format={"thousands": ",", "symbol": "$", "negative": "brackets"})
```

This reads `31/12/2026` and `($1,234.50)`. A value written any other way stops the run, so
a file that mixes `DD/MM` and `MM/DD` is caught wherever the day is above 12. Every file
binding (`csv`, `json`, `ndjson`, `xlsx`, `parquet`, `arrow`, and `arrow_table`) accepts
`date_format`, `timestamp_format`, `timezone`, and `number_format` (SQLite and PostgreSQL
accept `timezone`, and database bindings do not take `date_format` or `number_format`),
and [each field can have its
own](wiki/builders/runtime-bindings-policy.md#dates-and-numbers).

A CSV file can also have a title above its column names, another encoding, or rows that
are not records:

```python
rsp.csv("orders.csv", header_row=4, encoding="windows-1252",
        leave_out={"Invoice": ["Total", ""]})
```

This reads the names from line 4, and [leaves
out](wiki/builders/runtime-bindings-policy.md#rows-that-are-not-records) the rows where the
`Invoice` column holds `Total` or is blank. `rsp.xlsx` takes `leave_out` too. The run's
manifest counts the rows left out and records how each file was read. The recipe does not
change.

When the records are split over several files, such as one for each month, give a list:

```python
rsp.csv(sorted(Path("sales").glob("*.csv")))
```

The files are [read as one source](wiki/builders/runtime-bindings-policy.md#several-files-as-one-source), in the
order given. Every option applies to each of them, and the evidence of a record says which
file it is in. Cloud object URIs (`s3://`, `gs://`, `az://`, `abfss://`) also work with
file bindings when allowed by policy. Database bindings (`rsp.sqlite`, `rsp.postgres`,
`rsp.snowflake`) take one location.

`result.rows("review")` gives each row as a dictionary of exact values. Pass
`destination="review"` to `run` to write every output to a new directory of that name
(in `"csv"` by default, or `bundle_format="parquet"` or `"arrow"`), and
`rsp.read_bundle("review")` to read it back.

The run reads those files and writes to that destination, and nothing else. A
[policy](wiki/builders/runtime-bindings-policy.md#policy) changes the limits, or
allows only certain directories whatever files a caller names.

`recipe.save("review.iresiphi")` writes the recipe to a new file, readable in Git with one field or item to a line, and `rsp.load` opens it. Older compact files still open with the same hash.

### When a delivery changes shape

Bind next month's files to the same saved recipe and its hash stays the same. When a
file no longer has a column or a required JSON field that the recipe reads, `recipe.validate(files, data_checks="full")`
and the run both stop before any output is written. A nullable JSON field is looked for in
all files together, [as below](#nullable-json-fields). The diagnostic names the source and
the column or JSON pointer it expected, and lists the outputs that read it:

- A CSV or XLSX column that is not in the header says how many columns no field reads.
  Where the policy sets `diagnostic_values`, their names are listed too, at most ten.
  They are left out otherwise, because a header read from the wrong line holds data.
- A required JSON field beside the records that is not there fails with `INVALID_PROJECTION`, in
  validation and in the run. In a file without records only validation looks for it, and a
  run gives no rows for the file.
- A required JSON field of a record that is not there says `the record has nothing at /path`. One
  that is there and `null` says `the value at /path is null`. Validation reads only
  headers, so it finds these with `data_checks="full"` or in the run. When the whole
  file is one record, validation reads it and says the same as the run.

#### Nullable JSON fields

For a nonempty JSON or NDJSON source, at least one record must supply each
nullable field across all files. One record in any of the files is enough: when only
some records or files give the value another name, it reads as null in those and nothing
stops. Leave out `nullable=True` for a value that every record must have, and the run stops at
a record without it. An explicit null anywhere along its path
counts. A missing key does not. A parent with no child records supplies
nothing. If this delivery intentionally omits a field, name it on the binding,
for example `rsp.json(path, allow_absent_fields="discount")`. This leaves the
recipe hash unchanged. Use full validation to check fields inside arrays.

When the file now names the value differently, change the field's `path` in the recipe,
such as `rate = rsp.decimal(path="price")`, and save it. The repaired recipe has a new
hash, because it reads something new. Changing the binding alone cannot repair it.

## See it

`recipe.draw(files)` returns one HTML page that shows how the files become the outputs,
and which field matches which. A field of a nested file is under its level, so you can
see that one match happens for each product and another for each store. Give it a
finished run too, as `recipe.draw(files, result)`, and each step shows its row counts.

```python
Path("recipe.html").write_text(recipe.draw(files), encoding="utf-8")
```

## What it cannot say yet

Python variables and functions take the
place of the format's named features. To write those, or to bundle from a
`Catalog`, use `iresiphi.build`.

The package includes type information, so an editor completes field names and a
type checker reports a misspelled one.
