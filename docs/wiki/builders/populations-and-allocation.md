# Populations & Allocation Builders

[Home](../README.md) · [Builders](README.md) · **Populations & Allocation**

> These functions write the recipe document. To write a recipe by hand, see [Populations and shares](../writing/populations-and-shares.md).

Builders for declaring explicit output populations (recipient × period grids) and conservation-checked allocation of coarse quantities onto population members.

| Builder | Summary |
| --- | --- |
| [`months`](#months) | Declare a finite calendar-month (`YYYY-MM`) period set for a population. |
| [`period_set`](#period_set) | Declare a finite period set for any supported calendar (`month`, `day`, `quarter`, `week`, or `custom`). |
| [`population`](#population) | Declare an explicit recipient × period output population. |
| [`allocation`](#allocation) | Allocate a coarse quantity onto population members with exact conservation. |

> **Required Capabilities**: Any recipe that declares a [`population`](#population) must include `"population"` in [`recipe(..., required_capabilities=[...])`](outputs-features-recipes.md#recipe). Any recipe that declares an [`allocation`](#allocation) must also include `"allocation"`. Omitting them fails static validation with `UNDECLARED_CAPABILITY`.

---

## `months`

Declare a finite period set of calendar months (`YYYY-MM`) for a [`population`](#population).

### Syntax

```python
iresiphi.build.months(
    field: str,
    values: Sequence[str] | None = None,
    from_: tuple[str, str] | None = None,
) -> dict
```

### Arguments

- **`field`** *(required)*: Name of the period field attached to each population member (e.g., `"month"`). Must not collide with any field name on the recipient source.
- **`values`** *(mutually exclusive with `from_`)*: Non-empty sequence of distinct `"YYYY-MM"` strings (e.g., `["2026-01", "2026-02"]`). Invalid strings fail validation with `INVALID_PERIOD`.
- **`from_`** *(mutually exclusive with `values`)*: A `(source_id, field_name)` 2-tuple taking the distinct values of a [`string_type`](../types/README.md#string_type) field from a declared source at run time. Nulls or malformed strings fail the run with `INVALID_PERIOD`.

### Returns

`{"field": field, "calendar": "month", "values": [...]}` or `{"field": field, "calendar": "month", "from": {"source": ..., "field": ...}}`.

### Usage Notes

- Provide **exactly one** of `values` or `from_`. Nothing infers the period set from observed activity.
- Shorthand for `period_set(field, values=values, from_=from_, calendar="month")`. For daily, weekly, quarterly, or custom calendars, use [`period_set`](#period_set).

### Example

```python
from iresiphi import build as b

# Explicit static list of months
fixed_months = b.months("month", values=["2026-01", "2026-02"])

# Dynamic finite set derived from a targets source column
target_months = b.months("month", from_=("targets", "Period"))
```

### See Also

- [`period_set`](#period_set) · [`population`](#population) · [`period_match`](relationships.md#period_match)

---

## `period_set`

Declare a finite period set for a [`population`](#population) under any supported calendar.

### Syntax

```python
iresiphi.build.period_set(
    field: str,
    values: Sequence[str] | None = None,
    from_: tuple[str, str] | None = None,
    *,
    calendar: str | Mapping[str, Any] = "month",
    boundaries: tuple[str, str] | None = None,
) -> dict
```

### Arguments

- **`field`** *(required)*: Name of the period field attached to each population member.
- **`values`** *(mutually exclusive with `from_`)*: Non-empty sequence of distinct period keys for `calendar` (`YYYY-MM` for `"month"`, `YYYY-MM-DD` for `"day"` or `"week"`, `YYYY-Q[1-4]` for `"quarter"`).
- **`from_`** *(mutually exclusive with `values`)*: A `(source_id, field_name)` 2-tuple taking distinct period keys from a declared source. Required for `calendar="custom"`.
- **`calendar`** *(keyword-only, optional, default `"month"`)*: `"month"`, `"day"`, `"quarter"`, `"custom"`, or `{"week": {"start": "monday"}}` (any weekday).
- **`boundaries`** *(keyword-only, optional, default `None`)*: Required for `calendar="custom"`: a `(start_field, end_field)` pair of date fields on the `from_` source defining half-open period intervals `[start, end)`.

### Returns

A period set `dict` ready for [`population`](#population).

### See Also

- [`months`](#months) · [`population`](#population) · [`period_match`](relationships.md#period_match)

---

## `population`

Declare an explicit output population: every record of `recipients` passing optional `filter`, crossed with the finite `period` set.

### Syntax

```python
iresiphi.build.population(
    id: str,
    recipients: str,
    period: dict,
    filter: dict | None = None,
) -> dict
```

### Arguments

- **`id`** *(required)*: Unique declaration identifier. Outputs anchor at `id`, relationships start at `id`, and expressions read member fields via `b.ref(id, "<field>")`.
- **`recipients`** *(required)*: ID of the recipient [`source`](sources-and-schema.md#source).
- **`period`** *(required)*: Finite period set built with [`months()`](#months) or [`period_set()`](#period_set).
- **`filter`** *(optional, default `None`)*: Boolean expression evaluated against recipient fields only (no relationship paths or aggregates) *before* crossing with `period`. Only records where `filter` evaluates to `True` enter the population.

### Returns

A population declaration `dict`.

### Usage Notes

- Each population member carries every projected field of its recipient record plus the period field named by `period["field"]`.
- Member identity and grain are the recipient's `identity` and `grain` followed by `period["field"]`.
- Before materializing members, Rust checks `len(filtered_recipients) * len(periods) <= policy.limits.anchor_rows` and fails with `RESOURCE_LIMIT` (`subject="population:<id>"`) if exceeded.
- A recipient with zero activity in a month stays in the population; finer activity records matching no member never widen the population and emit a `POPULATION_UNMATCHED` warning.
- Population-anchored outputs cannot declare `eligibility`, `detail=True`, `group_by`, or `aggregates`.
- Requires `"population"` in [`recipe(..., required_capabilities=[...])`](outputs-features-recipes.md#recipe).

### Example

```python
from iresiphi import build as b

north_customer_months = b.population(
    id="customer_month",
    recipients="customers",
    period=b.months("month", values=["2026-01", "2026-02"]),
    filter=b.equal(b.ref("customers", "SalesArea"), b.lit("North")),
)
```

### See Also

- [`months`](#months) · [`period_match`](relationships.md#period_match) · [`allocation`](#allocation) · [`output`](outputs-features-recipes.md#output) · [Explicit populations and allocation](../../allocation.md)

---

## `allocation`

Allocate a coarse-grain decimal quantity onto members of an output's [`population`](#population) with exact arbitrary-precision share math and post-run conservation checks.

### Syntax

```python
iresiphi.build.allocation(
    name: str,
    quantity: tuple[str, str],
    partition: Sequence[str],
    via: str,
    weight: dict,
    scale: int,
    residual: str,
    recipient_filter: dict | None = None,
    null_weight: str | None = None,
    unallocated: str | None = None,
) -> dict
```

### Arguments

- **`name`** *(required)*: Name of the output column added to the output table containing each member's assigned share.
- **`quantity`** *(required)*: `(source_id, field_name)` 2-tuple identifying a [`decimal_type`](../types/README.md#decimal_type) field on the coarse source.
- **`partition`** *(required)*: Sequence of field names matching the coarse source's `grain` keys (in any order). Each coarse record defines one allocation partition.
- **`via`** *(required)*: ID of a `many_to_one` [`relationship`](relationships.md#relationship) from the output's population to the coarse source (without `validity`, `period`, or `range_keys`) whose `to_keys` are the `partition` keys.
- **`weight`** *(required)*: An [`int64_type`](../types/README.md#int64_type) or [`decimal_type`](../types/README.md#decimal_type) expression evaluated at member grain (may read member fields, to-one paths, or member aggregates). Negative weights fail with `ALLOCATION_NEGATIVE_WEIGHT`.
- **`scale`** *(required)*: Integer decimal scale (`0` to `38`) for the allocated column. Any non-null source quantity with non-zero digits past `scale` fails with `INVALID_ALLOCATION`.
- **`residual`** *(required)*: Rounding and remainder policy:
  - `"largest_remainder"`: truncates shares toward zero, then distributes remaining last-place units one each in descending remainder order (ties broken by ascending member identity). Conservation holds with `residual == 0`.
  - `"report"`: rounds each share half-even and records `quantity - sum(assigned)` as residual per partition.
- **`recipient_filter`** *(optional, default `None`)*: Boolean expression at member grain applied *before* weight normalization. Members where it is `False` or null are excluded from receiving a share (changing the remaining recipients' shares).
- **`null_weight`** *(optional, default `None` / `"error"`)*: How null weights are handled:
  - `None` or `"error"`: fails the run with `ALLOCATION_NULL_WEIGHT`.
  - `"zero"`: treats null weights as `0`.
- **`unallocated`** *(optional, default `None` / `"error"`)*: How partitions with zero total weight or no eligible recipients are handled:
  - `None` or `"error"`: fails the run with `ALLOCATION_ZERO_WEIGHT` or `ALLOCATION_NO_RECIPIENTS`.
  - `"report"`: reports the partition's entire quantity as unallocated residual.

### Returns

An allocation declaration `dict` passed inside [`output(..., allocations=[...])`](outputs-features-recipes.md#output).

### Usage Notes

- Exact share formula: `quantity * weight / sum(recipient_weights_in_partition)` computed with exact integer arithmetic (no binary float).
- After every run, Rust verifies `sum(assigned) + residual == quantity` per partition (`ALLOCATION_CONSERVATION`) and records the check in `result.manifest["allocations"][output_id][name]` and `"allocation"` evidence (`result.evidence("allocation")`).
- Requires both `"population"` and `"allocation"` in [`recipe(..., required_capabilities=[...])`](outputs-features-recipes.md#recipe).

### Example

```python
from iresiphi import build as b

# Allocate regional monthly targets onto customer_month rows by customer Share
target_alloc = b.allocation(
    name="allocated_target",
    quantity=("targets", "Goal"),
    partition=["Territory", "Period"],
    via="region_target",
    weight=b.ref("customer_month", "Share"),
    scale=2,
    residual="largest_remainder",
    null_weight="zero",
    unallocated="report",
)

out = b.output(
    id="customer_targets",
    anchor="customer_month",
    columns=[
        b.column("CustNo", b.ref("customer_month", "CustNo")),
        b.column("month", b.ref("customer_month", "month")),
        b.column("sales", b.aggregate("sales", "sum", field="gross")),
        b.column("target_context", b.ref("targets", "Goal", path=["region_target"])),
    ],
    complete=["sales"],
    allocations=[target_alloc],
)
```

### See Also

- [`population`](#population) · [`output`](outputs-features-recipes.md#output) · [`RunResult.evidence`](../classes/run-result.md#evidence) · [Explicit populations and allocation](../../allocation.md)
