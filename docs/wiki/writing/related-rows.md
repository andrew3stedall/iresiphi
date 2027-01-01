# Related Rows

[Home](../README.md) · [Writing a Recipe](README.md) · [Records and sources](records-and-sources.md) · **Related rows** · [Values](values.md) · [Outputs](outputs.md) · [Populations and shares](populations-and-shares.md)

Rows of one source reach rows of another in two ways. `.lookup()` is the one row that
matches. `.details()` is every row that belongs to this one, to be totalled.

The examples on this page use these records and files.

`lines.csv`:

```csv lines.csv
id,sku,sold,weight
1,A,2026-01-10,4
2,A,2026-02-10,12
3,Z,2026-02-10,1
```

`prices.csv`:

```csv prices.csv
id,sku,price,start,end
p1,A,10.00,2026-01-01,2026-02-01
p2,A,12.50,2026-02-01,
```

`bands.csv`:

```csv bands.csv
id,low,high,fee
light,0,10,5.00
heavy,10,,9.00
```

`refunds.csv`:

```csv refunds.csv
id,line,reason,amount
r1,1,damaged,2.00
r2,1,late,1.50
```

```python
import iresiphi as rsp


class Line(rsp.Record, identity="id"):
    id = rsp.text()
    sku = rsp.text()
    sold = rsp.date()
    weight = rsp.decimal()


class Price(rsp.Record, identity="id"):
    id = rsp.text()
    sku = rsp.text()
    price = rsp.decimal()
    start = rsp.date()
    end = rsp.date(nullable=True)


class Band(rsp.Record, identity="id"):
    id = rsp.text()
    low = rsp.decimal()
    high = rsp.decimal(nullable=True)
    fee = rsp.decimal()


class Refund(rsp.Record, identity="id"):
    id = rsp.text()
    line = rsp.text()
    reason = rsp.text()
    amount = rsp.decimal()


lines = rsp.source("lines", Line)
prices = rsp.source("prices", Price)
bands = rsp.source("bands", Band)
refunds = rsp.source("refunds", Refund)


def show(output, *sources):
    """Run a recipe of one output, and print its rows without the reason for their status."""
    files = {name: rsp.csv(f"{name}.csv") for name in sources}
    with rsp.run(rsp.recipe("Example", output), files) as result:
        for row in result.rows("example"):
            print(*(value for name, value in row.items() if name != "_reason"))
```

---

## `.lookup()`

The one row of `target` that matches each row.

```python signature
Record.lookup(self, target, *, on, when=(), name=None, one_to_one=False, strict=False)
```

| Argument | Meaning |
| --- | --- |
| `target` | The rows to search, as `source` returned them. |
| `on` | What each target field must equal, as `{"sku": lines.sku}`. Both sides have the same type. The value may be read through an earlier lookup, and may be [calculated](#calculated-keys). Where the target's side is calculated too, give pairs. |
| `when` | A further condition, or a list of them: [`valid_on`](#valid_on), [`in_range`](#in_range), [`in_month`](#in_month), or [`in_period`](populations-and-shares.md#other-calendars-and-graduated-charges). |
| `name` | The name of the relationship, `<from>_<to>` unless given. Two lookups that reach the same target need different names. |
| `one_to_one` | Whether a target row may match one row only. |
| `strict` | Whether a row with no match, or with several, fails the run. |

Returns the matched row. Read its fields, or call `.lookup()` on it again.

When nothing matches, the values read from it are null and the row's status is
`"unmatched"`. When several rows match and disagree on a field the recipe reads, the
status is `"ambiguous"`. The row stays in the output either way.

### Example

```python
price = lines.lookup(
    prices,
    on={"sku": lines.sku},
    when=rsp.valid_on(lines.sold, prices.start, prices.end),
)
show(rsp.output("example", one_row_per=lines, columns={"id": lines.id, "price": price.price}),
     "lines", "prices")
```

```text
1 10.00 matched
2 12.50 matched
3 None unmatched
```

### Calculated keys

Two files often write one code in different ways. List pairs in `on`, the target's key
first, and calculate either side.

`raw_lines.csv` and `items.csv`:

```csv raw_lines.csv
id,item
1,eu-104 
2,US-104
3,eu-105
```

```csv items.csv
id,region,code,name
a,EU,104 ,Crate
b,US,104,Pallet
```

```python
class RawLine(rsp.Record, identity="id"):
    id = rsp.text()
    item = rsp.text()


class Item(rsp.Record, identity="id"):
    id = rsp.text()
    region = rsp.text()
    code = rsp.text()
    name = rsp.text()


raw_lines = rsp.source("raw_lines", RawLine)
items = rsp.source("items", Item)
item = raw_lines.lookup(items, on=[
    (rsp.join_text([items.region, items.code.trim()], "-"), raw_lines.item.trim().upper()),
])
show(rsp.output("example", one_row_per=raw_lines, columns={"id": raw_lines.id, "name": item.name}),
     "raw_lines", "items")
```

```text
1 Crate matched
2 Pallet matched
3 None unmatched
```

A key is calculated from the fields of one row: the target's own, and on the other side
also those of rows it looked up. It cannot read a total. A key that comes out null matches
nothing, and one that cannot be calculated fails the run and names the record. The row's
`_reason`, `explain` and the drawing show the calculation, such as `upper(trim(raw_lines.item))`.

A key may read a lookup that did not resolve and still match through a fallback such as
`coalesce`. The row keeps that match, and its `_status` and `_reason` name the lookup that
did not resolve, as a column that read it would. Totals over
[details](#details) and graduated charges do not report a lookup that their keys read.

A key must read at least one field: `on={"carrier": "Y"}` is refused, because a fixed
value reads nothing. To match a value that a file leaves out, such as the carrier of a
file that holds one carrier's lines, put it into a calculated key on both sides:
`on=[(rsp.join_text([services.carrier, services.code], ":"), rsp.join_text(["Y", lines.code], ":"))]`.

`when` conditions read fields, not calculations.

---

## `.details()`

Every row of `target` that belongs to each row.

```python signature
Record.details(self, target, *, on, when=(), name=None, complete=False)
```

| Argument | Meaning |
| --- | --- |
| `target`, `on`, `when`, `name` | As for [`.lookup()`](#lookup). |
| `complete` | For the rows of a [population](populations-and-shares.md#population): declares that the data leaves nothing out, so that a month without rows has a sum of zero and not null. |

Returns the detail rows. Total their values with
[`.sum()`, `.min()` or `.max()`](values.md#sum-min-and-max) or
[`.average()`](values.md#average), or count them with [`count`](values.md#count) or
[`.count_distinct()`](values.md#count_distinct). A total reads the target's own fields, not ones it looks up.

To list the rows instead, pass them to `output` as `one_row_per`. Each row can then also
read the row it belongs to.

### Example

```python
refund = lines.details(refunds, on={"line": lines.id})
show(rsp.output("example", one_row_per=lines, columns={
    "id": lines.id,
    "refunds": rsp.count(refund),
    "total": rsp.coalesce(refund.amount.sum(), 0),
    "damaged": refund.amount.sum(where=refund.reason == "damaged"),
}), "lines", "refunds")
```

```text
1 2 3.50 2.00 matched
2 0 0 None matched
3 0 0 None matched
```

---

## `valid_on`

A condition for `when`: the target row is in effect on a date or timestamp.

```python signature
rsp.valid_on(date, valid_from, valid_to)
```

| Argument | Meaning |
| --- | --- |
| `date` | A date or timestamp of the row that looks up, or one calculated from its fields, such as `lines.sold.add_days(1)`. |
| `valid_from` | The target's start date or timestamp (same type as `date`). |
| `valid_to` | The exclusive end date or timestamp. Null means it has not ended. |

Matches when `valid_from <= date < valid_to`, so a price that ends on the day or instant the next
one starts does not overlap it. The example of [`.lookup()`](#lookup) uses it.

---

## `in_range`

A condition for `when`: a number, date, or timestamp falls in the target's band.

```python signature
rsp.in_range(value, lower, upper, bounds="half_open")
```

| Argument | Meaning |
| --- | --- |
| `value` | A decimal, integer, date, or timestamp of the row that looks up, or one calculated from its fields, such as pounds converted to kilograms. |
| `lower`, `upper` | The ends of the target's band (same type as `value`). Null leaves that end open. |
| `bounds` | `"half_open"`: `lower <= value < upper`. `"inclusive"`: both ends count. `"upper_inclusive"`: `lower < value <= upper`. `"exclusive"`: neither end counts. |

### Example

```python
band = lines.lookup(bands, on={}, when=rsp.in_range(lines.weight, bands.low, bands.high))
show(rsp.output("example", one_row_per=lines, columns={"id": lines.id, "fee": band.fee}),
     "lines", "bands")
```

```text
1 5.00 matched
2 9.00 matched
3 5.00 matched
```

---

## `in_month`

A condition for `when`: the target's date falls in the month of a population row.

```python signature
rsp.in_month(date, month)
```

| Argument | Meaning |
| --- | --- |
| `date` | A date of the target. |
| `month` | The [`month`](populations-and-shares.md#month) of the population row. |

[`population`](populations-and-shares.md#population) has an example.

---

## See Also

- [Relationship builders](../builders/relationships.md): the same declarations in the document
- [Dataset modeling guide](../../modeling.md): choosing grain and cardinality
