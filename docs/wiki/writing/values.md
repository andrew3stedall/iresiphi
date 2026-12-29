# Values

[Home](../README.md) · [Writing a Recipe](README.md) · [Records and sources](records-and-sources.md) · [Related rows](related-rows.md) · **Values** · [Outputs](outputs.md) · [Populations and shares](populations-and-shares.md)

A value is what a recipe calculates for each row. A field read from rows is one, and
operators and methods make others from it. Its type is `rsp.Expr`.

Nothing is calculated while the recipe is written. A value therefore has no truth:
`if line.quantity > 1` raises `TypeError`, and [`case`](#case) is the way to choose.

The examples on this page use one file, `lines.csv`:

```csv lines.csv
id,sku,quantity,paid,code
1,A,3,10.00,7
2,A,0,4.00,\N
3,B,8,2.25,9
```

```python
from decimal import Decimal

import iresiphi as rsp


class Line(rsp.Record, identity="id"):
    id = rsp.text()
    sku = rsp.text()
    quantity = rsp.decimal()
    paid = rsp.decimal()
    code = rsp.text(nullable=True)


lines = rsp.source("lines", Line)


def show(**columns):
    """Print columns of every line, in the order of the file."""
    output = rsp.output("example", one_row_per=lines, columns=columns)
    with rsp.run(rsp.recipe("Example", output), {"lines": rsp.csv("lines.csv")}) as result:
        for row in result.rows("example"):
            print(*(row[name] for name in columns))
```

---

## Operators

| Write | Meaning | Takes |
| --- | --- | --- |
| `a + b`, `a - b`, `a * b` | Exact arithmetic | Two decimals or two integers |
| `-a`, `abs(a)` | The other sign, the size without the sign | A number |
| `a == b`, `a != b`, `a < b`, `a <= b`, `a > b`, `a >= b` | Comparison | Two values of one type |
| `a & b`, `a \| b`, `~a` | And, or, not | Conditions |

Put each comparison in parentheses: `(line.quantity > 1) & (line.sku == "A")`. Python
gives `&` and `|` precedence over `>`.

A constant stands beside a value as it is: `str`, `int`, `Decimal`, `datetime.date`,
offset-aware `datetime.datetime`, or `bool`. A `float` or naive `datetime.datetime`
raises `TypeError`, because it is not exact or unambiguous. An `int` beside a decimal
becomes one. Two fields of different types need a [conversion](#conversions).

A null in a calculation or comparison gives null. A condition that is null does not count
as true.

`/` raises `TypeError`. Use [`.divide()`](#divide).

```python
show(id=lines.id, total=lines.quantity * 2 + Decimal("0.5"),
     large=(lines.quantity > 1) & (lines.sku == "A"))
```

```text
1 6.5 True
2 0.5 False
3 16.5 False
```

---

## `.round()`

Round a decimal.

```python signature
Expr.round(self, scale, rounding="half_even")
```

| Argument | Meaning |
| --- | --- |
| `scale` | Decimal places, from 0 to 38. |
| `rounding` | `"half_even"`: to the nearest, and an exact half to the even digit, so 0.125 becomes 0.12. `"half_away_from_zero"`: to the nearest, and an exact half away from zero, so 0.125 becomes 0.13 and -0.125 becomes -0.13. `"toward_zero"`, `"ceiling"` and `"away_from_zero"` round in one direction. |

```python
show(paid=lines.paid, even=lines.paid.round(1), up=lines.paid.round(1, "ceiling"))
```

```text
10.00 10.0 10.0
4.00 4.0 4.0
2.25 2.2 2.3
```

Many invoices, and Excel's `ROUND`, round an exact half away from zero. Use
`"half_away_from_zero"` to match them. `"away_from_zero"` is not ordinary commercial
rounding: it moves every value that is not exact, so 0.121 becomes 0.13.

---

## `.divide()`

The quotient as a decimal. The exact quotient is rounded once, to `scale` places.

```python signature
Expr.divide(self, other, scale, rounding="half_even", on_zero="error")
```

| Argument | Meaning |
| --- | --- |
| `other` | What to divide by: a value of the same type, or a constant. |
| `scale`, `rounding` | As for [`.round()`](#round). |
| `on_zero` | `"error"` fails the run when `other` is zero. `"null"` gives null. |

```python
show(id=lines.id, each=lines.paid.divide(lines.quantity, scale=4, on_zero="null"))
```

```text
1 3.3333
2 None
3 0.2812
```

---

## `.is_null()`

Whether the value is missing. `== None` raises `TypeError`.

```python signature
Expr.is_null(self)
```

```python
show(id=lines.id, missing=lines.code.is_null())
```

```text
1 False
2 True
3 False
```

---

## `.is_in()`

Whether the value equals one of several.

```python signature
Expr.is_in(self, values)
```

| Argument | Meaning |
| --- | --- |
| `values` | A list of constants or values of the same type, with at least one. |

```python
show(id=lines.id, known=lines.sku.is_in(["A", "C"]))
```

```text
1 True
2 True
3 False
```

---

## Text

Methods of a text value. Each gives text, and null for a null.

```python signature
Expr.trim(self)
Expr.upper(self)
Expr.lower(self)
Expr.slice(self, start, end=None)
Expr.part(self, separator, index)
Expr.replace(self, old, new)
Expr.pad_start(self, length, fill)
Expr.pad_end(self, length, fill)
```

| Write | Gives |
| --- | --- |
| `.trim()` | The text without the spaces, tabs and line ends at either end, also the non-breaking spaces of web pages and workbooks. |
| `.upper()`, `.lower()` | Capital or small letters. |
| `.slice(0, 3)`, `.slice(-4)` | Characters from `start` up to but not including `end`, as Python's `text[0:3]`. |
| `.part("-", 0)`, `.part("-", -1)` | The first or last part between separators, as Python's `text.split("-")[0]`. Null when there is no such part. |
| `.replace(" ", "")` | Every `old` replaced by `new`. `old` is text, not a pattern. |
| `.pad_start(6, "0")`, `.pad_end(6, " ")` | The text made `length` characters long, from 1 to 1000, with one character. A longer text is unchanged. |

A value of another type raises `TypeError`. [Convert it](#conversions) with `.to_text()`.

```csv parts.csv
id,code
1, eu-104
2,EU-7-B
3,us
```

```python
class Part(rsp.Record, identity="id"):
    id = rsp.text()
    code = rsp.text()


parts = rsp.source("parts", Part)
clean = parts.code.trim().upper()
output = rsp.output("example", one_row_per=parts, columns={
    "clean": clean, "region": clean.slice(0, 2), "number": clean.part("-", 1).pad_start(4, "0")})
with rsp.run(rsp.recipe("Example", output), {"parts": rsp.csv("parts.csv")}) as result:
    for row in result.rows("example"):
        print(row["clean"], row["region"], row["number"])
```

```text
EU-104 EU 0104
EU-7-B EU 0007
US US None
```

---

## `join_text`

Text values one after another.

```python signature
rsp.join_text(values, separator="")
```

| Argument | Meaning |
| --- | --- |
| `values` | A list of text values and constants, with at least one. |
| `separator` | The text to put between them. |

It is null when any value is null. Give a value that may be missing as
[`coalesce`](#coalesce)`(value, "")`.

```python
show(key=rsp.join_text([lines.sku, lines.id], "-"), code=rsp.join_text(["code ", lines.code]))
```

```text
A-1 code 7
A-2 None
B-3 code 9
```

---

## Dates

Methods of a date value. Each gives null when either of its values is null.

```python signature
Expr.add_days(self, days)
Expr.add_months(self, months)
Expr.days_since(self, earlier)
```

| Write | Gives |
| --- | --- |
| `.add_days(30)`, `.add_days(-1)` | The date that many days later, or earlier when negative. |
| `.add_months(1)`, `.add_months(-1)` | The same day of the month, that many months later or earlier. A month too short to have that day gives its last day. |
| `.days_since(other)` | How many days this date is after `other`, as an integer. Negative when it is before. |

The number of days or months is a whole number, or an integer value such as a customer's
payment terms. Convert a decimal with [`.to_integer()`](#conversions).

```csv bills.csv
id,issued,terms,paid
1,2026-01-31,30,2026-03-05
2,2026-02-10,14,2026-02-20
3,2026-03-31,30,
```

```python
class Bill(rsp.Record, identity="id"):
    id = rsp.text()
    issued = rsp.date()
    terms = rsp.integer()
    paid = rsp.date(nullable=True)


bills = rsp.source("bills", Bill)
due = bills.issued.add_days(bills.terms)
output = rsp.output("example", one_row_per=bills, columns={
    "due": due, "late": bills.paid.days_since(due), "next": bills.issued.add_months(1)})
with rsp.run(rsp.recipe("Example", output), {"bills": rsp.csv("bills.csv")}) as result:
    for row in result.rows("example"):
        print(row["due"], row["late"], row["next"])
```

```text
2026-03-02 3 2026-02-28
2026-02-24 -4 2026-03-10
2026-04-30 None 2026-04-30
```

Add two months in one step: `.add_months(1).add_months(1)` turns 31 January into 28 March,
because the first step ends in February. A date outside the years 1 to 9999 fails the run.

---

## Conversions

The value as another type. Text that does not hold the type fails the run.

```python signature
Expr.to_text(self)
Expr.to_integer(self)
Expr.to_decimal(self)
Expr.to_date(self, timezone=None)
Expr.to_boolean(self)
```

| Argument | Meaning |
| --- | --- |
| `timezone` | IANA time zone name (such as `"UTC"` or `"Australia/Sydney"`) or `±HH:MM` offset. Required when calling `.to_date()` on a `timestamp`; omit on other types. |

For converting dates or text into timestamps, see [`to_timestamp`](#timestamps-and-regular-expressions) below.

```python
show(id=lines.id, code=lines.code.to_integer(), paid=rsp.constant("paid ") == lines.sku)
```

```text
1 7 False
2 None False
3 9 False
```

---

## `constant`

A constant as a value, for where no other value stands before it.

```python signature
rsp.constant(value)
```

| Argument | Meaning |
| --- | --- |
| `value` | A `str`, `int`, `Decimal`, `datetime.date`, offset-aware `datetime.datetime`, or `bool`. |

```python
show(id=lines.id, share=rsp.constant(Decimal(1)).divide(lines.paid, scale=3))
```

```text
1 0.100
2 0.250
3 0.444
```

---

## `coalesce`

The first value that is not null.

```python signature
rsp.coalesce(value, *others)
```

| Argument | Meaning |
| --- | --- |
| `value` | The value to prefer. |
| `others` | What to take instead, in order. Values of the same type, or constants. |

```python
show(id=lines.id, code=rsp.coalesce(lines.code, "none"))
```

```text
1 7
2 none
3 9
```

---

## `case`

One of two values.

```python signature
rsp.case(when, then, otherwise)
```

| Argument | Meaning |
| --- | --- |
| `when` | A condition. |
| `then` | The value where the condition is true. |
| `otherwise` | The value where it is false or null. The same type as `then`. |

```python
show(id=lines.id, size=rsp.case(lines.quantity >= 5, "large", "small"))
```

```text
1 small
2 small
3 large
```

For more than two, put a `case` in `otherwise`.

---

## Totals

A total reads many rows and gives one value. It works in two places:

- over [`.details()`](related-rows.md#details) rows, as a column of the row they belong to
- over the rows of an earlier [output](outputs.md#output), as a column of a summary

Every total takes `where`, a condition that picks the rows counted in this total only.
Nulls are left out. A total of no values is null, and a count is zero.

The examples summarise this output:

```python
paid = rsp.output("paid", one_row_per=lines, columns={
    "id": lines.id, "sku": lines.sku, "paid": lines.paid, "code": lines.code})


def total(**columns):
    """Print a summary of the output `paid`, with a row for each sku."""
    output = rsp.output("example", one_row_per=paid.sku, columns=columns)
    with rsp.run(rsp.recipe("Example", [paid, output]), {"lines": rsp.csv("lines.csv")}) as result:
        for row in result.rows("example"):
            print(row["sku"], *(row[name] for name in columns))
```

### `.sum()`, `.min()` and `.max()`

```python signature
Expr.sum(self, where=None, *, per_line=False)
Expr.min(self, where=None)
Expr.max(self, where=None)
```

```python
total(paid=paid.paid.sum(), most=paid.paid.max(), small=paid.paid.sum(where=paid.paid < 5))
```

```text
A 14.00 10.00 4.00
B 2.25 2.25 2.25
```

In a summary, a value that came from a lookup raises `TypeError`, because several rows
repeat it. Read it with `.single()`, or total it in an output of the rows it comes from.
Write `.sum(per_line=True)` when the amount is a charge that applies once for each row.

### `.average()`

The mean of the values, with `scale` decimal places. It is always a decimal.

```python signature
Expr.average(self, scale, rounding="half_even", where=None)
```

```python
total(mean=paid.paid.average(scale=2), large=paid.paid.average(scale=1, where=paid.paid > 5))
```

```text
A 7.00 10.0
B 2.25 None
```

The recipe holds an average as the sum divided by the count of values, rounded once as
[`.divide()`](#divide) rounds. A reviewer reads it that way, and a summary of it gets one
hidden total for each part. A row without a value is left out of both, and with no values
the average is null.

### `.count_distinct()`

How many different values there are. A null is not counted, and decimals that differ only
in trailing zeros, such as `10.5` and `10.50`, are one value.

```python signature
Expr.count_distinct(self, where=None)
```

| Argument | Meaning |
| --- | --- |
| `where` | Optional boolean condition picking which detail or upstream output rows enter the distinct count. |

```python
total(codes=paid.code.count_distinct(), ids=paid.id.count_distinct())
```

```text
A 1 2
B 1 1
```

A value that came from a lookup may be counted this way, because counting what rows repeat
adds nothing up twice.

### `.single()`

The one value that every row of a group shares. The run fails if they differ.

```python signature
Expr.single(self)
```

Use it in a summary for a value read through a lookup, such as the name of the customer
that every line of the group belongs to. [`output`](outputs.md#output) has an example.

### `count`

```python signature
rsp.count(what, where=None)
```

| Argument | Meaning |
| --- | --- |
| `what` | `.details()` rows or an earlier output, to count its rows. One of their values, to count the rows where it is not null. |
| `where` | Which rows to count. |

```python
total(rows=rsp.count(paid), with_code=rsp.count(paid.code))
```

```text
A 2 1
B 1 1
```

---

## Timestamps and regular expressions

Use an offset-aware `datetime.datetime` or canonical UTC RFC 3339 text for timestamp
values. Calendar-part extraction and truncation accept an explicit business time zone
for timestamps. Timestamp arithmetic preserves fractional seconds. Regular expressions
use literal patterns; extraction returns the first match or the requested capture group,
and replacement changes the first match using literal text.

```python signature
Expr.add_seconds(self, seconds)
Expr.seconds_since(self, earlier)
Expr.year(self, timezone=None)
Expr.quarter(self, timezone=None)
Expr.month(self, timezone=None)
Expr.week(self, timezone=None)
Expr.day(self, timezone=None)
Expr.day_of_week(self, timezone=None)
Expr.hour(self, timezone=None)
Expr.truncate(self, unit, timezone=None)
Expr.to_timestamp(self, timezone=None)
Expr.regex_match(self, pattern)
Expr.regex_extract(self, pattern, group=0)
Expr.regex_replace(self, pattern, replacement)
```

| Argument | Meaning |
| --- | --- |
| `seconds` | Whole number of seconds (`int` or `integer` `Expr`) to shift a `timestamp`. Negative shifts earlier. |
| `earlier` | Earlier `timestamp` `Expr` or offset-aware `datetime.datetime` to subtract from `self`. |
| `timezone` | IANA zone name (such as `"UTC"` or `"Australia/Sydney"`) or fixed `±HH:MM` offset. Optional (default UTC) for timestamp part extractors and `truncate`; required for `to_timestamp` on a `date` or offset-free text; omitted on `date` expressions. |
| `unit` | `"year"`, `"quarter"`, `"month"`, `"week"`, `"day"` (dates or timestamps), or `"hour"`, `"minute"`, `"second"` (timestamps). |
| `pattern` | Literal regular-expression pattern string. |
| `group` | Capture group index for `regex_extract` (default `0` for the whole match). |
| `replacement` | Literal replacement text for the first match in `regex_replace`. |

`events.csv`:

```csv events.csv
id,at,ref
1,2026-06-15T14:30:00Z,INV-0042
2,2026-06-15T16:00:00Z,NOTE-99
```

```python
class Event(rsp.Record, identity="id"):
    id = rsp.text()
    at = rsp.timestamp()
    ref = rsp.text()


events = rsp.source("events", Event)
event_out = rsp.output("event_review", one_row_per=events, columns={
    "id": events.id,
    "later": events.at.add_seconds(3600),
    "elapsed": events.at.add_seconds(90).seconds_since(events.at),
    "parts": rsp.join_text([
        events.at.year("UTC").to_text(),
        events.at.quarter("UTC").to_text(),
        events.at.month("UTC").to_text(),
        events.at.week("UTC").to_text(),
        events.at.day("UTC").to_text(),
        events.at.day_of_week("UTC").to_text(),
        events.at.hour("UTC").to_text(),
    ], "-"),
    "day_start": events.at.truncate("day", "UTC"),
    "as_ts": events.at.to_date("UTC").to_timestamp("UTC"),
    "is_inv": events.ref.regex_match(r"^INV-\d+$"),
    "num": events.ref.regex_extract(r"^INV-(\d+)$", group=1),
    "rel": events.ref.regex_replace(r"^INV-", "REF-"),
})
with rsp.run(rsp.recipe("Events", event_out), {"events": rsp.csv("events.csv")}) as result:
    for row in result.rows("event_review"):
        print(
            row["id"], row["later"], row["elapsed"], row["parts"],
            row["day_start"], row["as_ts"], row["is_inv"], row["num"], row["rel"],
        )
```

```text
1 2026-06-15T15:30:00Z 90 2026-2-6-25-15-1-14 2026-06-15T00:00:00Z 2026-06-15T00:00:00Z True 0042 REF-0042
2 2026-06-15T17:00:00Z 90 2026-2-6-25-15-1-16 2026-06-15T00:00:00Z 2026-06-15T00:00:00Z False None NOTE-99
```

---

## Ordered reductions

Median and percentile reduce non-null detail or group values. `rsp.window` appends
partitioned and ordered calculations to the finished rows of an earlier output.
Include that earlier output in the recipe before the window output.

```python signature
Expr.median(self, *, scale, interpolation="linear", rounding="half_even", where=None)
Expr.percentile(self, fraction, *, scale, interpolation="linear", rounding="half_even", where=None)
rsp.window(id, *, over, columns)
```

| Argument | Meaning |
| --- | --- |
| `fraction` | Quantile between `0` and `1` inclusive (`Decimal` or decimal `str`, such as `"0.75"`). |
| `scale` | Decimal places (`0` to `38`) for the rounded result. |
| `interpolation` | `"linear"` (default), `"lower"`, or `"higher"`. |
| `rounding` | `"half_even"` (default), `"toward_zero"`, `"ceiling"`, `"away_from_zero"`, or `"half_away_from_zero"`. |
| `where` | Optional boolean condition picking which detail or upstream rows enter the calculation. |
| `id`, `over`, `columns` | For `rsp.window`: output name, upstream `Output`, and mapping of window column names to dicts with `function` (`"row_number"`, `"rank"`, `"dense_rank"`, `"lag"`, `"lead"`, `"running_sum"`, `"running_min"`, `"running_max"`, `"running_count"`), `order_by` (list of `{"field": str, "descending": bool = False}`), optional `partition_by`, `value`, and `offset` (default `1`). |

`scores.csv`:

```csv scores.csv
id,grp,amount
1,A,10.00
2,A,20.00
3,A,40.00
```

```python
class Score(rsp.Record, identity="id"):
    id = rsp.text()
    grp = rsp.text()
    amount = rsp.decimal()


scores = rsp.source("scores", Score)
base = rsp.output("base", one_row_per=scores, columns={
    "id": scores.id, "grp": scores.grp, "amount": scores.amount,
})
stats = rsp.output("stats", one_row_per=base.grp, columns={
    "med": base.amount.median(scale=2),
    "p75": base.amount.percentile("0.75", scale=2),
})
ranked = rsp.window("ranked", over=base, columns={
    "n": {"function": "row_number", "partition_by": ["grp"], "order_by": [{"field": "amount"}]},
    "running": {"function": "running_sum", "partition_by": ["grp"], "order_by": [{"field": "amount"}], "value": "amount"},
})
with rsp.run(rsp.recipe("Scores", [base, stats, ranked]), {"scores": rsp.csv("scores.csv")}) as result:
    for row in result.rows("stats"):
        print("stats", row["grp"], row["med"], row["p75"])
    for row in result.rows("ranked"):
        print("ranked", row["id"], row["n"], row["running"])
```

```text
stats A 20.00 30.00
ranked 1 1 10.00
ranked 2 2 30.00
ranked 3 3 70.00
```

---

## See Also

- [Expressions reference](../expressions/README.md): the same operations in the document
- [Types reference](../types/README.md): the exact types and their limits
