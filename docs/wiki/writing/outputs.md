# Outputs

[Home](../README.md) · [Writing a Recipe](README.md) · [Records and sources](records-and-sources.md) · [Related rows](related-rows.md) · [Values](values.md) · **Outputs** · [Populations and shares](populations-and-shares.md)

An `output` is a table of results. A `recipe` is the outputs, with every source and
relationship they use.

---

## `output`

```python signature
rsp.output(id, *, one_row_per, columns, eligible=None, filter=None, include=())
```

| Argument | Meaning |
| --- | --- |
| `id` | The name of the table. |
| `one_row_per` | What one row stands for. See below. |
| `columns` | The columns, as `{"name": value}`. |
| `eligible` | A condition that picks the source rows that take part. It is decided before any lookup, so it reads the row's own fields and refuses totals in every case (`UNSUPPORTED_OPERATION`). |
| `filter` | A condition that picks the finished rows to keep. It can read [`status`](#status) and any total. It changes no total and no share. |
| `include` | Related rows that no column reads, to match them and list them in the evidence. |

`one_row_per` is one of these:

| Given | The output has |
| --- | --- |
| Rows of a source, of a [population](populations-and-shares.md#population) or of [`.details()`](related-rows.md#details) | One row for each |
| A column of an earlier output, or a list of them | A summary, with one row for each combination of their values. These columns come first. |
| `[]` | A summary with one row for everything, and no row when there is nothing to summarise |

In a summary every column is a [total](values.md#totals), or is calculated from totals.
`eligible` and `include` belong to the output it summarises.

Returns the output. Read a column as `review.billed`, or as `review["billed"]` when its
name is not a Python name. Its type is `rsp.Output`.

Every table also has `_status` and `_reason` after the columns: whether the row
[resolved](#status), and if not, why.

### Example

`lines.csv`:

```csv lines.csv
id,supplier,item,quantity,billed
1,s1,A,2,20.00
2,s1,A,3,33.00
3,s2,B,1,5.00
4,s2,Z,1,9.00
```

`suppliers.csv`:

```csv suppliers.csv
id,name
s1,Acme
s2,Best
```

`rates.csv`:

```csv rates.csv
item,rate
A,10.00
B,5.00
```

```python
import iresiphi as rsp


class Line(rsp.Record, identity="id"):
    id = rsp.text()
    supplier = rsp.text()
    item = rsp.text()
    quantity = rsp.decimal()
    billed = rsp.decimal()


class Supplier(rsp.Record, identity="id"):
    id = rsp.text()
    name = rsp.text()


class Rate(rsp.Record, identity="item"):
    item = rsp.text()
    rate = rsp.decimal()


line = rsp.source("lines", Line)
suppliers = rsp.source("suppliers", Supplier)
rates = rsp.source("rates", Rate)
supplier = line.lookup(suppliers, on={"id": line.supplier})
rate = line.lookup(rates, on={"item": line.item})

review = rsp.output("review", one_row_per=line, columns={
    "id": line.id,
    "supplier": line.supplier,
    "name": supplier.name,
    "variance": line.billed - line.quantity * rate.rate,
})
by_supplier = rsp.output("by_supplier", one_row_per=review.supplier, columns={
    "name": review.name.single(),
    "lines": rsp.count(review),
    "variance": review.variance.sum(),
})

recipe = rsp.recipe("Review", [review, by_supplier])
files = {name: rsp.csv(f"{name}.csv") for name in ("lines", "suppliers", "rates")}
with rsp.run(recipe, files) as result:
    for table in ("review", "by_supplier"):
        print(table)
        for row in result.rows(table):
            print(" ", *(value for name, value in row.items() if name != "_reason"))
```

```text
review
  1 s1 Acme 0.00 matched
  2 s1 Acme 3.00 matched
  3 s2 Best 0.00 matched
  4 s2 Best None unmatched
by_supplier
  s1 Acme 2 3.00 matched
  s2 Best 2 0.00 unresolved
```

Line 4 has no rate. It stays in the review with a null variance, and its supplier is
`unresolved`.

### Summaries of summaries

The earlier output may have a filter, or be a summary itself. List every output that
another one reads in the recipe. See
[the guide](../../authoring.md#summaries-of-summaries).

### Sources with different layouts

Use [`stack`](#stack) to make one table of outputs with the same columns. See
[the guide](../../authoring.md#sources-with-different-layouts).

---

## `stack`

One table of the rows of earlier outputs: the first output's rows, then the next's.

```python signature
rsp.stack(id, outputs)
```

| Argument | Meaning |
| --- | --- |
| `id` | The name of the table. |
| `outputs` | A list of two or more outputs with the same columns and types, each with one row for each record of a source or population. |

Returns an `rsp.Output`, read like any other. No row is merged or dropped. Raises
`TypeError` when `outputs` is not a list of two or more outputs, and `ValueError` when an
output is listed twice or the outputs have different columns. Rust refuses columns of
different types with `TYPE_MISMATCH`, and a summary, a detail output or another stack
as a part with `INVALID_GROUPING`.

### Example

More lines arrive as JSON, with the supplier given once for the file:

```json more_lines.json
{"supplier": "s2", "lines": [{"id": "5", "item": "B", "quantity": "2", "billed": "11.00"}]}
```

```python
more = rsp.source("more_lines", Line, array="/lines", header={"supplier": "/supplier"})
csv_lines = rsp.output("csv_lines", one_row_per=line, columns={
    "id": line.id, "supplier": line.supplier, "billed": line.billed,
})
json_lines = rsp.output("json_lines", one_row_per=more, columns={
    "id": more.id, "supplier": more.supplier, "billed": more.billed,
})
all_lines = rsp.stack("all_lines", [csv_lines, json_lines])
billed = rsp.output("billed", one_row_per=all_lines.supplier, columns={
    "lines": rsp.count(all_lines),
    "billed": all_lines.billed.sum(),
})

billing = rsp.recipe("Billed", [csv_lines, json_lines, all_lines, billed])
both = {"lines": rsp.csv("lines.csv"), "more_lines": rsp.json("more_lines.json")}
with rsp.run(billing, both) as result:
    for row in result.rows("billed"):
        print(row["supplier"], row["lines"], row["billed"])
```

```text
s1 2 53.00
s2 3 25.00
```

---

## `status`

Whether a row resolved, as text.

```python signature
rsp.status(rows=None)
```

| Argument | Meaning |
| --- | --- |
| `rows` | An earlier output: the status of each of its rows, for `where`. Without it: the status of the row being written, for `filter` and for the columns of a summary. |

| A row of a source has | When |
| --- | --- |
| `"matched"` | Every lookup found its row |
| `"unmatched"` | A lookup found nothing |
| `"ambiguous"` | A lookup found several rows that disagree |
| `"duplicate"` | The row shares a key that `unique` checks |

A row of a summary is `"matched"` too, unless one of its rows did not resolve, which
makes it `"unresolved"`, or a total left out a null, which makes it `"incomplete"`.

To find every row with a problem, write `rsp.status() != "matched"`. Comparing with a word
that the row cannot have, such as `"unresolved"` for a row of a source or `"Unmatched"`
with a capital, finds no rows. Validation lists it under `warnings` and a run among its
diagnostics, as `IMPOSSIBLE_STATUS`.

`_reason` then counts each cause in the rows it summarises, the most frequent first, and
names each total that left out a null. Supplier `s2` above has this one:

```text
1 of 2 rows: lines_rates unmatched: no candidate with an equal key; variance skipped 1 null input
```

A summary of a summary counts groups instead of rows. It names at most five causes and
says how many more there are. `_reason` is for people to read, so `rsp.status` is what a
recipe can test.

### Keep lines without a rate in an exceptions table

A variance is null when a line has no rate, and a filter drops a row whose condition is null.
`filter=variance != 0` therefore leaves out every unpriced line. Keep those lines by asking for
the status too:

```python
variance = line.billed - line.quantity * rate.rate
exceptions = rsp.output("exceptions", one_row_per=line, columns={"id": line.id, "variance": variance},
                        filter=(variance != 0) | (rsp.status() != "matched"))
read = {"lines": files["lines"], "rates": files["rates"]}
with rsp.run(rsp.recipe("Exceptions", exceptions), read) as result:
    for row in result.rows("exceptions"):
        print(row["id"], row["variance"], row["_status"])
```

```text
2 3.00 matched
4 None unmatched
```

### Example

```python
problems = rsp.output("problems", one_row_per=line, filter=rsp.status() != "matched", columns={
    "id": line.id,
    "rate": rate.rate,
})
checked = rsp.output("checked", one_row_per=[], columns={
    "variance": review.variance.sum(where=rsp.status(review) == "matched"),
    "left_out": rsp.count(review, where=rsp.status(review) != "matched"),
})
with rsp.run(rsp.recipe("Problems", [problems, review, checked]), files) as result:
    for row in result.rows("problems"):
        print(row["id"], row["_status"], "-", row["_reason"])
    for row in result.rows("checked"):
        print(row["variance"], row["left_out"])
```

```text
4 unmatched - lines_rates unmatched: no candidate with an equal key
3.00 1
```

---

## `recipe`

The finished recipe, checked.

```python signature
rsp.recipe(name, outputs, annotations=None)
```

| Argument | Meaning |
| --- | --- |
| `name` | The recipe's name. |
| `outputs` | An output or a list of them. One that reads another is made after it, whatever the order given. |
| `annotations` | Notes to keep with the recipe. They do not change its hash. |

Returns a [`Recipe`](../classes/recipe.md). Sources and relationships are collected from
what the outputs use. Raises [`IresiphiError`](../exceptions/README.md#iresiphierror)
when Rust refuses the recipe, and `ValueError` when an output that another one
summarises is missing from the list.

### Example

```python
recipe = rsp.recipe("Review", [review, by_supplier], annotations={"owner": "accounts"})
recipe.save("review.iresiphi")
print(rsp.load("review.iresiphi").hash == recipe.hash)
```

```text
True
```

---

## See Also

- [`run`](../functions/README.md#run) and [`plan`](../functions/README.md#plan): run the recipe
- [`RunResult`](../classes/run-result.md): read what it made
- [Trace a result back to its inputs](../../reconciliation.md)
- [Output builders](../builders/outputs-features-recipes.md): the same declarations in the document
