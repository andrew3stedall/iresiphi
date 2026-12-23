# Relationships & Join Modifiers

[Home](../README.md) · [Builders](README.md) · **Relationships**

> These functions write the recipe document. To write a recipe by hand, see [Related rows](../writing/related-rows.md).

Builders for declaring typed, directional joins between sources or populations, with optional effective-date or timestamp windows, range bands, and period derivations.

| Builder | Summary |
| --- | --- |
| [`relationship`](#relationship) | Declare a directional join (`many_to_one`, `one_to_one`, or `one_to_many`). |
| [`validity`](#validity) | Qualify a relationship by a half-open effective-date or timestamp window (`valid_from <= value < valid_to`). |
| [`range_key`](#range_key) | Qualify a relationship by a numeric, date, or timestamp interval (such as weight breaks or price tiers). |
| [`period_match`](#period_match) | Match a population's period key against a target date field under a calendar. |

---

## `relationship`

Declare a named, directional relationship from one source or population (`from_`) to another source (`to`).

### Syntax

```python
iresiphi.build.relationship(
    id: str,
    from_: str,
    to: str,
    from_keys: Sequence[str | dict],
    to_keys: Sequence[str | dict],
    cardinality: str,
    validity: dict | None = None,
    strict: bool = False,
    period: dict | None = None,
    range_keys: Sequence[dict] = (),
) -> dict
```

### Arguments

- **`id`** *(required)*: Unique declaration ID across the recipe. Used in [`ref(..., path=[id])`](../expressions/references-and-literals.md#ref), chained dotted keys (`"<id>.<field>"`), and [`aggregate(id, ...)`](../expressions/aggregates.md#aggregate).
- **`from_`** *(required)*: Source ID or [`population`](populations-and-allocation.md#population) ID where the relationship starts.
- **`to`** *(required)*: Target [`source`](sources-and-schema.md#source) ID.
- **`from_keys`** *(required)*: Sequence of key field names on `from_`. May follow an earlier to-one relationship path using dot notation (e.g., `"a_mapping.item"` or `"city_map.z_product.class"`). A key may also be an expression over the record's own fields and those of earlier to-one relationships, such as `build.trim(build.ref("lines", "code"))`.
- **`to_keys`** *(required)*: Sequence of key field names on `to` matching `from_keys` position-by-position. Each paired `from_keys[i]` and `to_keys[i]` must have identical scalar types. A key may also be an expression over the target's own fields.
- **`cardinality`** *(required)*: One of:
  - `"many_to_one"`: each `from_` record resolves to at most one `to` target; multiple `from_` records may share a target.
  - `"one_to_one"`: each `from_` record resolves to at most one exclusive `to` target; two `from_` records claiming the same target are ambiguous.
  - `"one_to_many"`: each `from_` parent record matches zero or more `to` detail records; each detail belongs to at most one parent. Read via [`build.aggregate`](../expressions/aggregates.md#aggregate) or a `detail=True` [`output`](outputs-features-recipes.md#output).
- **`validity`** *(optional, default `None`)*: Date-window modifier built with [`validity()`](#validity). Cannot be combined with `period`.
- **`strict`** *(optional, default `False`)*: If `True`, a cardinality violation (ambiguous match) **fails the run** with `CARDINALITY_VIOLATION`. If `False`, unresolved lines stay in the output with null dependent values and `_status` set to `"unmatched"` or `"ambiguous"`.
- **`period`** *(optional, default `None`)*: Period-derived key built with [`period_match()`](#period_match). Valid only when `from_` is a [`population`](populations-and-allocation.md#population). Cannot be combined with `validity`.
- **`range_keys`** *(optional, default `()`)*: Sequence of [`range_key()`](#range_key) numeric interval predicates.

### Returns

A relationship declaration `dict`.

### Usage Notes

- **Null keys never match**: If any equality key component in `from_keys` or `to_keys` is null, that candidate does not match.
- **Calculated keys**: A key written as an expression reads at least one field and no aggregate. Matching runs in the local executor, so a SQLite target is neither reduced in the source nor sent keys. `validity`, `period` and `range_keys` name fields only.
- **Chained lookups**: `from_keys` can traverse one or more prior to-one relationships (`"mapping_rel.canonical_item"`). If an upstream bridge is ambiguous or unmatched, the downstream lookup records candidate evidence for the upstream relationship and marks the line unresolved.
- **Agreeing duplicate candidates**: For to-one lookups, if multiple target records qualify *and agree on every field the recipe reads from that target* (including downstream keys), the lookup resolves and emits a `LOOKUP_DUPLICATE_CANDIDATES` warning with candidate evidence. If candidates disagree on any read field, the line is marked `"ambiguous"` (`LOOKUP_AMBIGUOUS`).
- **Role-playing joins**: To join the same target twice in different roles (e.g., origin zone vs. destination zone), declare two relationships with distinct `id`s and name the desired `id` in [`ref(..., path=[...])`](../expressions/references-and-literals.md#ref).

### Example

```python
from iresiphi import build as b

# 1. Standard many-to-one mapping lookup
a_mapping = b.relationship(
    "a_mapping",
    from_="a",
    to="mapping",
    from_keys=["supplier", "raw"],
    to_keys=["supplier", "raw"],
    cardinality="many_to_one",
)

# 2. Chained rate lookup with effective-date validity and weight-break range
a_rate = b.relationship(
    "a_rate",
    from_="a",
    to="rates",
    from_keys=["supplier", "a_mapping.item"],
    to_keys=["supplier", "item"],
    cardinality="many_to_one",
    validity=b.validity("date", "start", "end"),
    range_keys=[b.range_key("chargeable_kg", "min_kg", "max_kg", bounds="half_open")],
)

# 3. One-to-many detail relationship for per-line component sums
a_components = b.relationship(
    "a_components",
    from_="a",
    to="components",
    from_keys=["supplier", "invoice", "id"],
    to_keys=["supplier", "invoice", "line"],
    cardinality="one_to_many",
)
```

### See Also

- [`validity`](#validity) · [`range_key`](#range_key) · [`period_match`](#period_match) · [`build.ref`](../expressions/references-and-literals.md#ref) · [`build.aggregate`](../expressions/aggregates.md#aggregate)

---

## `validity`

Qualify a [`relationship`](#relationship) by a half-open effective-date or timestamp interval (`valid_from <= date < valid_to`).

### Syntax

```python
iresiphi.build.validity(
    date: str,
    valid_from: str,
    valid_to: str,
) -> dict
```

### Arguments

- **`date`** *(required)*: Name of a [`date_type`](../types/README.md#date_type) or [`timestamp_type`](../types/README.md#timestamp_type) field on the `from_` source.
- **`valid_from`** *(required)*: Name of a matching-type field on the `to` target (inclusive lower bound).
- **`valid_to`** *(required)*: Name of a matching-type field on the `to` target (exclusive upper bound). May be `nullable=True`; a null `valid_to` means an open-ended upper bound (`valid_from <= date`).

### Returns

`{"date": date, "valid_from": valid_from, "valid_to": valid_to}`.

### Usage Notes

- Uses half-open semantics `[valid_from, valid_to)` so adjacent rate cards (e.g., `2026-01-01..2026-11-12` and `2026-11-12..2030-01-01`) hand off cleanly on the boundary date without overlapping.
- A target row where `valid_from >= valid_to` (with non-null `valid_to`) fails with `INVALID_INTERVAL`.
- A null `date` or null `valid_from` does not match.
- Cannot be used on the same relationship as [`period_match`](#period_match).
- For evaluating date validity inside a scalar expression rather than a join, see [`build.valid_on`](../expressions/comparison-and-logic.md#valid_on).

### Example

```python
from iresiphi import build as b

rate_lookup = b.relationship(
    "a_rate",
    from_="a",
    to="rates",
    from_keys=["supplier", "item"],
    to_keys=["supplier", "item"],
    cardinality="many_to_one",
    validity=b.validity("invoice_date", "effective_start", "effective_end"),
)
```

### See Also

- [`relationship`](#relationship) · [`build.valid_on`](../expressions/comparison-and-logic.md#valid_on) · [`date_type`](../types/README.md#date_type)

---

## `range_key`

Qualify a [`relationship`](#relationship) by matching a value on `from_` against a `[lower, upper]` interval on `to` (such as freight weight breaks, mileage bands, date ranges, or timestamp intervals).

### Syntax

```python
iresiphi.build.range_key(
    value: str,
    lower: str,
    upper: str,
    bounds: str = "half_open",
) -> dict
```

### Arguments

- **`value`** *(required)*: Ordered ([`decimal_type`](../types/README.md#decimal_type), [`int64_type`](../types/README.md#int64_type), [`date_type`](../types/README.md#date_type), or [`timestamp_type`](../types/README.md#timestamp_type)) field name on `from_`.
- **`lower`** *(required)*: Matching-type lower-bound field name on `to`.
- **`upper`** *(required)*: Matching-type upper-bound field name on `to`.
- **`bounds`** *(optional, default `"half_open"`)*: Interval inclusivity mode:
  - `"half_open"`: `lower <= value < upper` *(default, matches [`validity`](#validity))*.
  - `"inclusive"`: `lower <= value <= upper`.
  - `"upper_inclusive"`: `lower < value <= upper` (common for weight bands like `(0, 2]`, `(2, 5]`).
  - `"exclusive"`: `lower < value < upper`.

### Returns

`{"value": value, "lower": lower, "upper": upper, "bounds": bounds}`.

### Usage Notes

- A null `lower` or null `upper` on a target row represents an **open-ended** bound (no lower limit or no upper limit, e.g., `100+ kg`).
- A null `value` on the `from_` record never matches.
- Multiple `range_key` entries can be supplied on the same relationship (e.g., weight band *and* distance band); all must match.
- Overlapping target bands for the same equality keys cause an ambiguous match (`LOOKUP_AMBIGUOUS`) unless all matching bands agree on every read field.

### Example

```python
from iresiphi import build as b

# Weight breaks: [0, 45), [45, 100), [100, open)
weight_rate = b.relationship(
    "lane_weight_rate",
    from_="invoice",
    to="rates",
    from_keys=["lane"],
    to_keys=["lane"],
    cardinality="many_to_one",
    range_keys=[
        b.range_key("chargeable_kg", "min_kg", "max_kg", bounds="half_open"),
    ],
)

# Upper-inclusive parcel bands: (0, 2], (2, 5]
parcel_band = b.range_key("weight_kg", "min_kg", "max_kg", bounds="upper_inclusive")
```

### See Also

- [`relationship`](#relationship) · [`validity`](#validity)

---

## `period_match`

Derive a period join key on a [`relationship`](#relationship) starting from a [`population`](populations-and-allocation.md#population): matches when the population member's period field equals the period derived from a target [`date_type`](../types/README.md#date_type) field under `calendar`.

### Syntax

```python
iresiphi.build.period_match(
    key: str,
    date: str,
    *,
    calendar: str | Mapping[str, Any] = "month",
) -> dict
```

### Arguments

- **`key`** *(required)*: Name of the period field declared on the `from_` [`population`](populations-and-allocation.md#population) (via [`months`](populations-and-allocation.md#months) or [`period_set`](populations-and-allocation.md#period_set)).
- **`date`** *(required)*: Name of a [`date_type`](../types/README.md#date_type) field on the `to` source.
- **`calendar`** *(keyword-only, optional, default `"month"`)*: Calendar rule matching the population's calendar (`"month"`, `"day"`, `"quarter"`, `"custom"`, or `{"week": {"start": "monday"}}`).

### Returns

`{"key": key, "date": date, "calendar": calendar}`.

### Usage Notes

- Dates are business-local: the calendar month is the first 7 characters (`YYYY-MM`) of the ISO date, with no time-zone conversion (so `2026-01-31` matches `"2026-01"`).
- A target record with a null `date` matches no population member and is counted in `POPULATION_UNMATCHED`.
- Only valid when `from_` is a [`population`](populations-and-allocation.md#population). Cannot be combined with [`validity`](#validity).

### Example

```python
from iresiphi import build as b

sales = b.relationship(
    "sales",
    from_="customer_month",
    to="transactions",
    from_keys=["CustNo"],
    to_keys=["buyer_ref"],
    cardinality="one_to_many",
    period=b.period_match(key="month", date="booked_at"),
)
```

### See Also

- [`population`](populations-and-allocation.md#population) · [`months`](populations-and-allocation.md#months) · [`relationship`](#relationship) · [Explicit populations and allocation](../../allocation.md)
