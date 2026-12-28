# Populations and Shares

[Home](../README.md) · [Writing a Recipe](README.md) · [Records and sources](records-and-sources.md) · [Related rows](related-rows.md) · [Values](values.md) · [Outputs](outputs.md) · **Populations and shares**

A population has a row for every record in every month, also where nothing happened. A
quantity that is known for a group, such as a region's target, can be shared out over
its rows.

The examples on this page use these files.

`stores.csv`:

```csv stores.csv
id,region,size
a,North,1
b,North,2
c,South,1
```

`sales.csv`:

```csv sales.csv
id,store,sold,amount
1,a,2026-01-03,10.00
2,a,2026-01-20,15.00
3,b,2026-02-11,40.00
```

`targets.csv`:

```csv targets.csv
region,month,goal
North,2026-01,100.00
North,2026-02,50.00
South,2026-01,30.00
South,2026-02,30.00
```

---

## `population`

```python signature
rsp.population(id, record, *, each, months=None, periods=None, calendar="month", boundaries=None, where=None)
```

| Argument | Meaning |
| --- | --- |
| `id` | The name of the population. |
| `record` | The `Record` class of its rows: a subclass of the one for `each`, with a [`month`](#month) or [`period`](#other-calendars-and-graduated-charges) field added. |
| `each` | The rows of a source, as [`source`](records-and-sources.md#source) returned them. |
| `months` | Shorthand for monthly calendars: a list such as `["2026-01", "2026-02"]`, or a source field such as `targets.month`. |
| `periods` | Period keys for any calendar (a list or a source field), instead of `months`. |
| `calendar` | `"month"` (default), `"day"`, `"quarter"`, `"custom"`, or `{"week": {"start": "monday"}}` (any weekday name). |
| `boundaries` | For `calendar="custom"`, a `(start_field, end_field)` pair of date fields on the period source (`start <= date < end`). |
| `where` | A condition that picks the `each` rows that take part. It reads their own fields. |

Returns the rows. Use them like the rows of a source: look up from them, take details, and
give them to [`output`](outputs.md#output) as `one_row_per`.

### Example

```python
import iresiphi as rsp


class Store(rsp.Record, identity="id"):
    id = rsp.text()
    region = rsp.text()
    size = rsp.integer()


class StoreMonth(Store):
    month = rsp.month()


class Sale(rsp.Record, identity="id"):
    id = rsp.text()
    store = rsp.text()
    sold = rsp.date()
    amount = rsp.decimal()


class Target(rsp.Record, identity=["region", "month"]):
    region = rsp.text()
    month = rsp.text()
    goal = rsp.decimal()


stores = rsp.source("stores", Store)
sales = rsp.source("sales", Sale)
targets = rsp.source("targets", Target)
files = {name: rsp.csv(f"{name}.csv") for name in ("stores", "sales", "targets")}

store_month = rsp.population("store_month", StoreMonth, each=stores, months=["2026-01", "2026-02"])
sold = store_month.details(sales, on={"store": store_month.id},
                           when=rsp.in_month(sales.sold, store_month.month), complete=True)

report = rsp.output("report", one_row_per=store_month, columns={
    "store": store_month.id, "month": store_month.month, "sales": sold.amount.sum()})
with rsp.run(rsp.recipe("Sales by month", report), {k: files[k] for k in ("stores", "sales")}) as result:
    for row in result.rows("report"):
        print(row["store"], row["month"], row["sales"])
```

```text
a 2026-01 25.00
a 2026-02 0
b 2026-01 0
b 2026-02 40.00
c 2026-01 0
c 2026-02 0
```

`complete=True` says that the file holds every sale, so a month without one has sold
nothing. Without it those sums are null.

---

## `month`

The field that holds the month of a population row, as text such as `"2026-01"`.

```python signature
rsp.month()
```

Declare one on the population's record, as `StoreMonth` does above.

---

## `allocate`

Each population row's share of a quantity.

```python signature
rsp.allocate(quantity, *, by, scale, residual, among=None, null_weight=None, unallocated=None)
```

| Argument | Meaning |
| --- | --- |
| `quantity` | A field read through one [`.lookup()`](related-rows.md#lookup). The rows that find the same record share its quantity. |
| `by` | The weight of each row. Shares are in proportion to it. |
| `scale` | Decimal places of each share. |
| `residual` | `"largest_remainder"`: the shares add up to the quantity exactly. `"report"`: each share is rounded by itself, and the run reports what is left. |
| `among` | A condition that picks the rows that take a share. |
| `null_weight` | `"zero"` counts a missing weight as zero. Otherwise it fails the run. |
| `unallocated` | `"report"` reports a quantity that no row can take. Otherwise it fails the run. |

Returns a value that is a column by itself: no calculation reads it, only the output's
`filter`. A later output can total it.

### Example

```python
target = store_month.lookup(targets, on={"region": store_month.region, "month": store_month.month})
shares = rsp.output("shares", one_row_per=store_month, columns={
    "store": store_month.id,
    "month": store_month.month,
    "region_goal": target.goal,
    "goal": rsp.allocate(target.goal, by=store_month.size, scale=2, residual="largest_remainder"),
})
with rsp.run(rsp.recipe("Goals", shares), {k: files[k] for k in ("stores", "targets")}) as result:
    for row in result.rows("shares"):
        print(row["store"], row["month"], row["region_goal"], row["goal"])
```

```text
a 2026-01 100.00 33.33
a 2026-02 50.00 16.67
b 2026-01 100.00 66.67
b 2026-02 50.00 33.33
c 2026-01 30.00 30.00
c 2026-02 30.00 30.00
```

---

## Other calendars and graduated charges

Declare a period field with `rsp.period()` and pass the same `calendar` to `rsp.population()` and `rsp.in_period()`. `rsp.graduated()` evaluates marginal charges across bands of a looked-up `.details()` schedule.

```python signature
rsp.period()
rsp.in_period(date, period, *, calendar)
rsp.graduated(quantity, *, lower, upper, rate, bounds, scale, rounding="half_even")
```

| Argument | Meaning |
| --- | --- |
| `date`, `period`, `calendar` | For `in_period`: date field on the joined source, `rsp.period()` field on the population, and calendar (`"day"`, `"month"`, `"quarter"`, `"custom"`, or `{"week": {"start": "monday"}}`). |
| `quantity` | Numeric `Expr` on the anchor record to split across bands. |
| `lower`, `upper`, `rate` | Direct field references on the `.details()` tier schedule (`upper` may be nullable for an open top band). |
| `bounds` | Band endpoint convention: `"half_open"`, `"inclusive"`, `"upper_inclusive"`, or `"exclusive"`. |
| `scale`, `rounding` | Decimal places (`0` to `38`) and rounding mode (`"half_even"`, `"toward_zero"`, `"ceiling"`, `"away_from_zero"`, or `"half_away_from_zero"`). |

Many rows can share a schedule. That is reported as `DETAIL_MULTIPLE_PARENTS` only when something other than a graduated charge reads the schedule too, through the same details or another lookup.

`usage.csv`:

```csv usage.csv
id,store,plan,booked,qty
u1,a,std,2026-02-10,15
```

`tiers.csv`:

```csv tiers.csv
id,plan,lo,hi,rate
t1,std,0,10,5.00
t2,std,10,,3.00
```

```python
class StoreQuarter(Store):
    quarter = rsp.period()


class Usage(rsp.Record, identity="id"):
    id = rsp.text()
    store = rsp.text()
    plan = rsp.text()
    booked = rsp.date()
    qty = rsp.decimal()


class Tier(rsp.Record, identity="id"):
    id = rsp.text()
    plan = rsp.text()
    lo = rsp.decimal()
    hi = rsp.decimal(nullable=True)
    rate = rsp.decimal()


usage = rsp.source("usage", Usage)
tiers = rsp.source("tiers", Tier)
store_q = rsp.population("store_q", StoreQuarter, each=stores, periods=["2026-Q1"], calendar="quarter")
q_usage = store_q.details(
    usage,
    on={"store": store_q.id},
    when=rsp.in_period(usage.booked, store_q.quarter, calendar="quarter"),
)
schedule = usage.details(tiers, on={"plan": usage.plan})
charges = rsp.output("charges", one_row_per=usage, columns={
    "id": usage.id,
    "charge": rsp.graduated(
        usage.qty,
        lower=schedule.lo,
        upper=schedule.hi,
        rate=schedule.rate,
        bounds="half_open",
        scale=2,
    ),
})
q_totals = rsp.output("q_totals", one_row_per=store_q, columns={
    "store": store_q.id,
    "quarter": store_q.quarter,
    "qty": q_usage.qty.sum(),
})
with rsp.run(
    rsp.recipe("Quarters and tiers", [charges, q_totals]),
    {"stores": files["stores"], "usage": rsp.csv("usage.csv"), "tiers": rsp.csv("tiers.csv")},
) as result:
    for row in result.rows("charges"):
        print("charge", row["id"], row["charge"])
    for row in result.rows("q_totals"):
        print("q", row["store"], row["quarter"], row["qty"])
```

```text
charge u1 65.00
q a 2026-Q1 15
q b 2026-Q1 None
q c 2026-Q1 None
```

### Whole units

A decimal `quantity` is a width, so `bounds` does not change its charge where one band
ends and the next begins. An integer `quantity` counts units from 1, and `bounds` says
which band has the unit at the end of one. With `"half_open"`, the tenth unit is in the
band from 10 and not in the band from 0 to 10. When the first ten units belong to the
first band, use `"upper_inclusive"`:

```python
class Parcels(Usage):
    qty = rsp.integer()


parcels = rsp.source("parcels", Parcels)
bands = parcels.details(tiers, on={"plan": parcels.plan})
by_bounds = rsp.output("by_bounds", one_row_per=parcels, columns={
    "id": parcels.id,
    **{
        bounds: rsp.graduated(
            parcels.qty, lower=bands.lo, upper=bands.hi, rate=bands.rate, bounds=bounds, scale=2,
        )
        for bounds in ("half_open", "upper_inclusive")
    },
})
with rsp.run(
    rsp.recipe("Whole units", by_bounds),
    {"parcels": rsp.csv("usage.csv"), "tiers": rsp.csv("tiers.csv")},
) as result:
    for row in result.rows("by_bounds"):
        print(row["id"], row["half_open"], row["upper_inclusive"])
```

```text
u1 63.00 65.00
```

Of these 15 units, `"half_open"` charges 9 at 5.00 and 6 at 3.00, and `"upper_inclusive"`
charges 10 at 5.00 and 5 at 3.00. For bands that touch, `"inclusive"` counts the shared
unit twice and `"exclusive"` leaves it out. An integer quantity gets no charge when any two
bands of its schedule share a unit or leave one out between them, even beyond the quantity.

---

## See Also

- [Explicit populations and allocation](../../allocation.md): what each option decides, and what a run checks
- [Population and allocation builders](../builders/populations-and-allocation.md): the same declarations in the document
