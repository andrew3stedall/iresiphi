# Records and Sources

[Home](../README.md) · [Writing a Recipe](README.md) · **Records and sources** · [Related rows](related-rows.md) · [Values](values.md) · [Outputs](outputs.md) · [Populations and shares](populations-and-shares.md)

A `Record` says what one row of a file holds. A `source` is a named input made of such
rows. Which file it is read from is decided when the recipe runs.

---

## `Record`

Base class for the description of a row. Declare each field with one of the
[field functions](#fields).

```python signature
class Name(rsp.Record, identity=None, grain=None)
```

| Argument | Meaning |
| --- | --- |
| `identity` | The field, or list of fields, that identifies one record. Two records with the same identity fail the run. A source needs one. |
| `grain` | The fields that say what a record stands for, when the identity does not. A price has an ID as its identity, and stands for an item in a period. |

A subclass has the fields of its parent. The class only describes rows: call
[`source`](#source) to get some.

### Example

```python
import iresiphi as rsp


class Price(rsp.Record, identity="id", grain=["sku", "start"]):
    id = rsp.text()
    sku = rsp.text()
    price = rsp.decimal()
    start = rsp.date()
    end = rsp.date(nullable=True)


prices = rsp.source("prices", Price)
print(prices.price)
```

```text
prices.price
```

---

## Fields

A field of a `Record`. Read from rows, as in `prices.price`, it is the value each row
holds.

```python signature
rsp.text(path=None, nullable=False)
rsp.decimal(path=None, nullable=False)
rsp.integer(path=None, nullable=False)
rsp.boolean(path=None, nullable=False)
rsp.date(path=None, nullable=False)
rsp.timestamp(path=None, nullable=False)
```

| Function | Holds | In a result |
| --- | --- | --- |
| `text` | Text | `str` |
| `decimal` | An exact decimal of up to 38 digits | `decimal.Decimal` |
| `integer` | A whole number of up to 64 bits | `int` |
| `boolean` | True or false | `bool` |
| `date` | A calendar date, written `YYYY-MM-DD` | `datetime.date` |
| `timestamp` | A UTC timestamp, written as RFC 3339 text | `str` |

| Argument | Meaning |
| --- | --- |
| `path` | The column name, or for JSON the pointer, when it differs from the field's name. The pointer `""` is the element itself, for an array of plain values such as `["INV-1", "INV-2"]`. In a CSV file, `""` is the column with a blank heading. |
| `nullable` | Whether the value may be missing. A missing value in any other field fails the run. |

A field cannot be called `lookup` or `details`, or start with an underscore. Give it
another name, and the original as `path`. Call the function once for each field:
`per_kg = minimum = rsp.decimal()` is refused, because one field reads one column.

[`month`](populations-and-shares.md#month) and [`period`](populations-and-shares.md#other-calendars-and-graduated-charges) are the period fields that a population adds.

### Example

`accounts.csv`:

```csv accounts.csv
Account No,opened,limit
A1,2026-01-05,500.00
A2,2026-02-11,
```

```python
class Account(rsp.Record, identity="number"):
    number = rsp.text("Account No")
    opened = rsp.date()
    limit = rsp.decimal(nullable=True)


accounts = rsp.source("accounts", Account)
listing = rsp.output("listing", one_row_per=accounts, columns={
    "number": accounts.number,
    "opened": accounts.opened,
    "limit": accounts.limit,
})
with rsp.run(rsp.recipe("Accounts", listing), {"accounts": rsp.csv("accounts.csv")}) as result:
    for row in result.rows("listing"):
        print(row["number"], row["opened"], row["limit"])
```

```text
A1 2026-01-05 500.00
A2 2026-02-11 None
```

---

## `source`

A named input, as rows of a record.

```python signature
rsp.source(id, record, *, array=None, header=None, fields=None, nested=(), unique=None)
```

| Argument | Meaning |
| --- | --- |
| `id` | The name of the source. [`run`](../functions/README.md#run) is given a file by this name. |
| `record` | The `Record` class of its rows. |
| `array` | JSON: where the array of rows is, as a pointer such as `"/lines"`. `""` when the document is the array. |
| `header` | JSON: the fields read from the document around the array, as `{"supplier": "/supplier"}`. Every row gets their value. |
| `fields` | The fields stored under another name in this source, as `{"id": "/position"}` or `{"id": "Line No"}`. |
| `nested` | JSON: arrays inside arrays, from the outermost in. Each is a pointer with the fields read at that level. Give it instead of `array`. |
| `unique` | Checks on business keys, as `{"billed_once": ["shipment", "charge"]}`. Rows that share a key are kept, and their status is `"duplicate"`. |

Returns the rows. Read a field as `lines.quantity`, or go on to
[related rows](related-rows.md).

`header`, `array` and `nested` are for JSON. A CSV file, a sheet or a table has one row
per record, and so has an NDJSON file: each line is a row, and a field is read from the
key that has its name. When those lines hold arrays, start `nested` from the line itself:
`nested=[("", {"invoice_id": "/id"}), ("/lines", {})]`.

### Example: rows in a JSON document

`invoice.json`:

```json invoice.json
{"supplier": "Acme", "lines": [
  {"id": "1", "item": "Bolt", "units": "4"},
  {"id": "2", "item": "Nut", "units": "9"}]}
```

```python
class InvoiceLine(rsp.Record, identity=["supplier", "id"]):
    supplier = rsp.text()
    id = rsp.text()
    item = rsp.text()
    quantity = rsp.decimal()


line = rsp.source("invoice", InvoiceLine, array="/lines",
                  header={"supplier": "/supplier"}, fields={"quantity": "/units"})
lines = rsp.output("lines", one_row_per=line, columns={
    "supplier": line.supplier, "item": line.item, "quantity": line.quantity})
with rsp.run(rsp.recipe("Lines", lines), {"invoice": rsp.json("invoice.json")}) as result:
    for row in result.rows("lines"):
        print(row["supplier"], row["item"], row["quantity"])
```

```text
Acme Bolt 4
Acme Nut 9
```

### Example: arrays inside arrays

`batch.json`:

```json batch.json
{"invoices": [
  {"supplier": "Acme", "lines": [{"id": "1", "item": "Bolt", "quantity": "4"}]},
  {"supplier": "Best", "lines": [{"id": "1", "item": "Nut", "quantity": "9"}]}]}
```

```python
line = rsp.source("batch", InvoiceLine,
                  nested=[("/invoices", {"supplier": "/supplier"}), ("/lines", {})])
lines = rsp.output("lines", one_row_per=line, columns={
    "supplier": line.supplier, "item": line.item})
with rsp.run(rsp.recipe("Batch", lines), {"batch": rsp.json("batch.json")}) as result:
    for row in result.rows("lines"):
        print(row["supplier"], row["item"])
```

```text
Acme Bolt
Best Nut
```

### Example: a business key that should not repeat

`charges.csv`:

```csv charges.csv
id,shipment,kind,amount
1,S1,fuel,10.00
2,S1,fuel,10.00
3,S2,fuel,12.00
```

```python
class Charge(rsp.Record, identity="id"):
    id = rsp.text()
    shipment = rsp.text()
    kind = rsp.text()
    amount = rsp.decimal()


charge = rsp.source("charges", Charge, unique={"billed_once": ["shipment", "kind"]})
billed = rsp.output("billed", one_row_per=charge, columns={"id": charge.id})
with rsp.run(rsp.recipe("Charges", billed), {"charges": rsp.csv("charges.csv")}) as result:
    for row in result.rows("billed"):
        print(row["id"], row["_status"])
```

```text
1 duplicate
2 duplicate
3 matched
```

---

## See Also

- [`json`, `ndjson`, `csv`, `xlsx` and `sqlite`](../builders/runtime-bindings-policy.md#json-ndjson-csv-xlsx-and-sqlite): the file each source is read from
- [Sources & schema builders](../builders/sources-and-schema.md): the same declarations in the document
- [Nested invoices](../../../examples/authoring/nested_invoices.py): a larger nested example
