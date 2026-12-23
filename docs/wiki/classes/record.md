# `Record`

[Home](../README.md) · [Classes](README.md) · **`Record`**

Base class for describing what one row of a dataset holds, and the handle type returned by [`source()`](../writing/records-and-sources.md#source), [`population()`](../writing/populations-and-shares.md#population), [`.lookup()`](#lookup), and [`.details()`](#details).

Subclass `Record` to declare a dataset's schema (fields, `identity`, and optional `grain`). Calling `rsp.source("name", MyRecord)` returns a `MyRecord` row handle whose attributes yield [`Expr`](expr.md) values and whose [`.lookup()`](#lookup) and [`.details()`](#details) methods traverse related datasets.

---

## Subclassing (Schema Declaration)

```python
class MyRecord(rsp.Record, identity=..., grain=None):
    field_name = rsp.text()
    ...
```

### Class Keyword Arguments (`__init_subclass__`)

| Parameter | Type | Default | Description |
| --- | --- | --- | --- |
| `identity` | `str \| Sequence[str] \| None` | `None` | One field name or a sequence of field names that uniquely identify a single record in a source. Two records sharing the same identity fail the run (`DUPLICATE_IDENTITY`). Required when passing the class to [`source()`](../writing/records-and-sources.md#source). |
| `grain` | `str \| Sequence[str] \| None` | `None` | One field name or a sequence of field names describing what one record represents conceptually, when that differs from `identity` (for example, a rate row has `identity="id"` and `grain=["sku", "start"]`). Defaults to `identity` when omitted. |

### How Fields Are Declared

Assign [`Field`](field.md) descriptors as class attributes using the field helpers:
[`text()`](../writing/records-and-sources.md#fields),
[`decimal()`](../writing/records-and-sources.md#fields),
[`integer()`](../writing/records-and-sources.md#fields),
[`boolean()`](../writing/records-and-sources.md#fields),
[`date()`](../writing/records-and-sources.md#fields),
[`timestamp()`](../writing/records-and-sources.md#fields),
[`month()`](../writing/populations-and-shares.md#month), and
[`period()`](../writing/populations-and-shares.md#other-calendars-and-graduated-charges).

Subclasses inherit all fields from their parent class. This is how [`population()`](../writing/populations-and-shares.md#population) records are declared:

```python
import iresiphi as rsp


class Store(rsp.Record, identity="id"):
    id = rsp.text()
    region = rsp.text()


class StoreMonth(Store):
    month = rsp.month()
```

### Instantiation

You **cannot** instantiate a `Record` subclass directly with `MyRecord()`. Doing so raises `TypeError` (`MyRecord describes rows; get some with source() or population()`). Obtain row handles from:

- [`rsp.source(id, MyRecord, ...)`](../writing/records-and-sources.md#source)
- [`rsp.population(id, MyPopulationRecord, ...)`](../writing/populations-and-shares.md#population)
- [`rows.lookup(target, ...)`](#lookup)
- [`rows.details(target, ...)`](#details)

---

## Attribute Access & Protocols

| Operation | Return Type | Description |
| --- | --- | --- |
| `rows.<field_name>` | [`Expr`](expr.md) | Reading a declared [`Field`](field.md) on a row handle returns an [`Expr`](expr.md) bound to those rows' scope and lookup path. |
| `MyRecord.<field_name>` | [`Field`](field.md) | Reading a declared [`Field`](field.md) on the class itself returns the descriptor object (cannot be used in expressions). |
| `repr(rows)` | `str` | Human-readable handle summary, e.g. `"<Price rows of lines_prices>"`. |

Accessing a nonexistent attribute on a row handle raises `AttributeError` with a close-match typo suggestion when available (e.g., `Price has no field 'prce'; did you mean 'price'?`).

---

## Methods

| Method | Signature | Description |
| --- | --- | --- |
| [`lookup`](#lookup) | `rows.lookup(target, *, on, when=(), name=None, one_to_one=False, strict=False)` | Find the single matching row in `target` (`many_to_one` or `one_to_one`). |
| [`details`](#details) | `rows.details(target, *, on, when=(), name=None, complete=False)` | Find every matching row in `target` (`one_to_many`), to be totalled or used as detail output rows. |

---

### `lookup`

Find the one `target` row that matches each row of `self`.

#### Syntax

```python
rows.lookup(
    target: R,
    *,
    on: Mapping[str, Expr] | Sequence[tuple[str | Expr, Expr]],
    when: When | Sequence[When] = (),
    name: str | None = None,
    one_to_one: bool = False,
    strict: bool = False,
) -> R
```

#### Arguments

- **`target`** *(required)*: Row handle returned by [`rsp.source()`](../writing/records-and-sources.md#source) (not a `Record` class, not an [`Output`](output.md), and not an already-related handle from `.lookup()` or `.details()`).
- **`on`** *(keyword-only, required)*: Dictionary mapping each **target field name** (`str`) to the [`Expr`](expr.md) on `self` (or on a row reached by an earlier `.lookup()` from `self`) that it must equal. Where the target's side is [calculated](../writing/related-rows.md#calculated-keys) too, a list of pairs of the target's key and the value. May be `{}` only when `when` supplies at least one condition.
- **`when`** *(keyword-only, optional, default `()`)*: One condition or a sequence of conditions built with [`valid_on()`](../writing/related-rows.md#valid_on), [`in_range()`](../writing/related-rows.md#in_range), [`in_month()`](../writing/related-rows.md#in_month), or [`in_period()`](../writing/populations-and-shares.md#other-calendars-and-graduated-charges).
- **`name`** *(keyword-only, optional, default `None`)*: Explicit relationship ID. Defaults to `f"{self_source_id}_{target_source_id}"`. Required when two different lookups connect the same pair of sources (for example, `name="bill_region"` and `name="ship_region"`).
- **`one_to_one`** *(keyword-only, optional, default `False`)*: When `False`, creates a `many_to_one` relationship. When `True`, creates a `one_to_one` relationship that refuses to share one target row across multiple origin rows.
- **`strict`** *(keyword-only, optional, default `False`)*: When `False`, an unmatched or ambiguous lookup leaves target fields `None` and records the row's `_status` (`"unmatched"` or `"ambiguous"`) and evidence without dropping the row. When `True`, any lookup failure aborts the run with [`IresiphiError`](../exceptions/iresiphi-error.md).

#### Returns

A row handle of `type(target)` bound to `self`'s scope through this relationship step. Reading any field on the returned handle produces an [`Expr`](expr.md) whose values belong to `self`'s rows.

#### Chained Lookups

You can call `.lookup()` on the handle returned by another `.lookup()` to traverse multi-hop relationships (e.g., `line → sku_map → rate_card`). Each hop's `on` keys may reference fields of the current row or fields from earlier lookups in the same scope.

#### Example

```python
import iresiphi as rsp


class Order(rsp.Record, identity="id"):
    id = rsp.text()
    sku = rsp.text()
    ordered_on = rsp.date()
    qty = rsp.decimal()


class Price(rsp.Record, identity="id"):
    id = rsp.text()
    sku = rsp.text()
    unit_price = rsp.decimal()
    valid_from = rsp.date()
    valid_to = rsp.date(nullable=True)


orders = rsp.source("orders", Order)
prices = rsp.source("prices", Price)

price = orders.lookup(
    prices,
    on={"sku": orders.sku},
    when=rsp.valid_on(orders.ordered_on, prices.valid_from, prices.valid_to),
)

totals = rsp.output("totals", one_row_per=orders, columns={
    "id": orders.id,
    "amount": (orders.qty * price.unit_price).round(2),
})
```

---

### `details`

Find every `target` row that belongs to each row of `self` (`one_to_many`).

#### Syntax

```python
rows.details(
    target: R,
    *,
    on: Mapping[str, Expr] | Sequence[tuple[str | Expr, Expr]],
    when: When | Sequence[When] = (),
    name: str | None = None,
    complete: bool = False,
) -> R
```

#### Arguments

- **`target`** *(required)*: Row handle returned by [`rsp.source()`](../writing/records-and-sources.md#source).
- **`on`** *(keyword-only, required)*: Dictionary mapping each target field name (`str`) to the matching [`Expr`](expr.md) on `self`, or a list of pairs as for [`lookup`](#lookup).
- **`when`** *(keyword-only, optional, default `()`)*: Optional [`valid_on()`](../writing/related-rows.md#valid_on), [`in_range()`](../writing/related-rows.md#in_range), [`in_month()`](../writing/related-rows.md#in_month), or [`in_period()`](../writing/populations-and-shares.md#other-calendars-and-graduated-charges) conditions.
- **`name`** *(keyword-only, optional, default `None`)*: Explicit relationship ID; defaults to `f"{self_source_id}_{target_source_id}"`.
- **`complete`** *(keyword-only, optional, default `False`)*: Valid **only** when `self` is a [`population()`](../writing/populations-and-shares.md#population). Declares that the target dataset is complete for the population, so a population row with zero matching detail rows gets a sum of `0` instead of `None`.

#### Returns

A row handle of `type(target)` in a child detail scope. Because there may be zero, one, or many detail rows per parent row:

- To use detail values in an output of `self`, aggregate them with [`.sum()`](expr.md#sum-min-max), [`.min()`](expr.md#sum-min-max), [`.max()`](expr.md#sum-min-max), [`.average()`](expr.md#average), [`.median()`](expr.md#ordered-reductions), [`.percentile()`](expr.md#ordered-reductions), [`.count_distinct()`](expr.md#count_distinct), [`rsp.count()`](../writing/values.md#count), or evaluate a tier schedule with [`rsp.graduated()`](../writing/populations-and-shares.md#other-calendars-and-graduated-charges).
- To emit one output row per detail row, pass the detail handle to [`rsp.output(..., one_row_per=details)`](../writing/outputs.md#output).

#### Example

```python
import iresiphi as rsp


class Invoice(rsp.Record, identity="id"):
    id = rsp.text()


class Payment(rsp.Record, identity="id"):
    id = rsp.text()
    invoice_id = rsp.text()
    amount = rsp.decimal()


invoices = rsp.source("invoices", Invoice)
payments = rsp.source("payments", Payment)
inv_payments = invoices.details(payments, on={"invoice_id": invoices.id})

summary = rsp.output("invoice_payments", one_row_per=invoices, columns={
    "invoice_id": invoices.id,
    "payment_count": rsp.count(inv_payments),
    "paid": rsp.coalesce(inv_payments.amount.sum(), 0),
})
```

---

## Edge Cases & Gotchas

- **Missing `identity` on a source**: Defining `class Foo(rsp.Record): ...` without `identity=` is allowed for abstract base classes, but passing it to [`source()`](../writing/records-and-sources.md#source) raises `TypeError`.
- **Unknown field in `identity` or `grain`**: Raises `TypeError` immediately at class definition time, with a typo suggestion.
- **Reserved field names**: A `Record` cannot declare fields named `lookup`, `details`, or anything starting with `_` (raises `TypeError` in [`Field.__set_name__`](field.md#descriptor-protocol)). Rename the Python attribute and pass `path="lookup"` (or the original column/pointer name) instead.
- **Keys that read no field, or a total**: A key in `on` is calculated from the fields of one row. A constant (like `"A"`) or a total raises `TypeError`. `when` conditions take fields only, so a calculated value there raises `TypeError` too.
- **Type mismatch in `on`**: The expression's type must exactly match the target field's declared type (`text` vs `integer` raises `TypeError`).
- **`.details()` on a looked-up row**: Not permitted (`TypeError`); call `.details()` on the output's anchor rows (from `source()` or `population()`).
- **`complete=True` on a plain source**: Raises `TypeError`. Use `complete=True` only on a [`population()`](../writing/populations-and-shares.md#population); for a plain source, wrap the sum in `rsp.coalesce(details.amount.sum(), 0)`.
- **Two lookups to the same target without `name=`**: Both default to `f"{origin}_{target}"`. When `rsp.recipe()` collects them, conflicting definitions with the same ID raise `ValueError`; pass distinct `name=` arguments.
- **Agreeing duplicate lookup candidates**: If multiple target rows match a lookup but agree on every field the recipe actually reads, Iresiphi resolves the row (with a warning diagnostic) instead of marking it `"ambiguous"`.
- **Unmatched lookups are not dropped**: Unless `strict=True`, an unmatched or ambiguous row stays in the output with `None` for the looked-up fields and `_status` set to `"unmatched"` or `"ambiguous"`.

---

## See Also

- [`Field`](field.md). Field descriptors and `text`/`decimal`/`integer`/`boolean`/`date`/`timestamp`/`month`/`period` helpers.
- [`Expr`](expr.md). Expressions produced by reading fields from a `Record` handle.
- [Records and Sources](../writing/records-and-sources.md). Runnable guide to `Record` and `source()`.
- [Related Rows](../writing/related-rows.md). Runnable guide to `.lookup()`, `.details()`, `valid_on`, `in_range`, `in_month`.
- [Populations and Shares](../writing/populations-and-shares.md). Subclassing `Record` with `rsp.month()` or `rsp.period()`.
