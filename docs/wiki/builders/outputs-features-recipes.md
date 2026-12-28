# Outputs, Features & Recipes Builders

[Home](../README.md) · [Builders](README.md) · **Outputs, Features & Recipes**

> These functions write the recipe document. To write a recipe by hand, see [Outputs](../writing/outputs.md).

Builders for reusable named features, output columns, output tables (line-level, detail, grouped, or population-anchored), and the top-level `.iresiphi` recipe document.

| Builder | Summary |
| --- | --- |
| [`feature_declaration`](#feature_declaration) | Declare a named reusable expression inside a recipe. |
| [`column`](#column) | Declare one named column expression on an output. |
| [`output`](#output) | Declare an output table anchored at a source or population. |
| [`recipe`](#recipe) | Assemble a complete portable `.iresiphi` format `0.1` recipe dictionary. |

---

## `feature_declaration`

Declare a named reusable expression in a recipe's `features` list, referenced elsewhere via [`build.feature(id)`](../expressions/references-and-literals.md#feature).

### Syntax

```python
iresiphi.build.feature_declaration(
    id: str,
    expr: dict,
) -> dict
```

### Arguments

- **`id`** *(required)*: Unique declaration identifier across the recipe.
- **`expr`** *(required)*: Any valid scalar expression built with [`iresiphi.build`](../expressions/README.md).

### Returns

`{"id": id, "expr": expr}`.

### Usage Notes

- Features are evaluated in the context of the anchor where they are referenced; circular feature references are rejected statically.
- Reusable features can also be stored in a [`Catalog`](../classes/catalog.md) and bundled into recipes via [`Recipe.bundle_from`](../classes/recipe.md#bundle_from).

### Example

```python
from iresiphi import build as b

expected_feat = b.feature_declaration(
    "expected_charge",
    b.quantize(
        b.multiply(b.ref("a", "quantity"), b.ref("rates", "rate", path=["a_rate"])),
        scale=2,
    ),
)

# Reference the feature in multiple output columns:
cols = [
    b.column("expected", b.feature("expected_charge")),
    b.column("variance", b.subtract(b.ref("a", "billed"), b.feature("expected_charge"))),
]
```

### See Also

- [`build.feature`](../expressions/references-and-literals.md#feature) · [`Catalog`](../classes/catalog.md) · [`recipe`](#recipe)

---

## `column`

Declare one named column on an [`output`](#output).

### Syntax

```python
iresiphi.build.column(
    name: str,
    expr: dict,
) -> dict
```

### Arguments

- **`name`** *(required)*: Output column name (must be unique within the output, and must not collide with allocation column names or system columns like `_status`).
- **`expr`** *(required)*: Expression computing the column value at the output's anchor grain (see [Expressions Reference](../expressions/README.md)).

### Returns

`{"name": name, "expr": expr}`.

### Example

```python
from iresiphi import build as b

b.column("variance", b.subtract(b.ref("invoice", "billed"), b.ref("invoice", "expected")))
```

### See Also

- [`output`](#output) · [Expressions Reference](../expressions/README.md)

---

## `output`

Declare a result table anchored at a [`source`](sources-and-schema.md#source), a [`population`](populations-and-allocation.md#population) or an output declared before it.

### Syntax

```python
iresiphi.build.output(
    id: str,
    anchor: str,
    columns: Sequence[dict],
    eligibility: dict | None = None,
    filter: dict | None = None,
    detail: bool = False,
    group_by: Sequence[str] = (),
    aggregates: Sequence[dict] = (),
    complete: Sequence[str] = (),
    allocations: Sequence[dict] = (),
    computed: Sequence[dict] = (),
    stack: Sequence[str] = (),
    *,
    windows: Sequence[dict] = (),
    graduated: Sequence[dict] = (),
    detail_relationship: str | None = None,
) -> dict
```

### Arguments

- **`id`** *(required)*: Unique output table name across the recipe. Used when reading results via [`RunResult.batch(id)`](../classes/run-result.md#batch) or [`read_bundle`](../functions/README.md#read_bundle).
- **`anchor`** *(required)*: ID of the [`source`](sources-and-schema.md#source) or [`population`](populations-and-allocation.md#population) defining one row's starting grain, or of an earlier output whose finished rows this one [summarises](#summarise-another-output).
- **`columns`** *(required)*: Sequence of [`column()`](#column) dicts.
- **`eligibility`** *(optional, default `None`)*: Boolean expression evaluated on the anchor source *before* joins to select the eligible anchor population. On PostgreSQL (and planned on Snowflake) bindings with `placement="prefer_source"` or `"require_source"`, eligibility filters can target the source. Totals and detail aggregates are refused in `eligibility` in every case (`UNSUPPORTED_OPERATION`). Not allowed on population-anchored outputs (use `population(..., filter=...)` instead).
- **`filter`** *(optional, default `None`)*: Boolean post-lookup row filter expression.
- **`detail`** *(optional, default `False`)*: If `True`, marks this output as a detail-grain table (preserving finer-grained records linked to parent records, checking `ORPHAN_DETAIL` / `DETAIL_MULTIPLE_PARENTS`). Not allowed on population-anchored outputs.
- **`detail_relationship`** *(optional)* names the one-to-many relationship that supplies the parent of each detail row. Omit it when exactly one such relationship reaches the anchor.
- **`group_by`** *(optional, default `()`)*: Sequence of column names (declared in `columns`) to group rows by. When non-empty, the output becomes a grouped summary table; combine with `aggregates`. Not allowed on population-anchored outputs.
- **`aggregates`** *(optional, default `()`)*: Sequence of grouped-output measure dicts (`GroupAggregate`) computed over each `group_by` group. Each dict has:
  - `name` (`str`, *required*): Output measure column name. It may be the name of a line column that is not in `group_by`: `expr` and the measure's `filter` then read the line column, and the output's `filter` reads the measure.
  - `function` (`str`, *required*): `"count_records"`, `"count_non_null"`, `"count_distinct"`, `"sum"`, `"min"`, `"max"`, `"median"`, or `"percentile"`.
  - `order_statistic` (`dict`, *optional*): Required for `"median"` and `"percentile"`, specifying `interpolation` (`"linear"`, `"lower"`, or `"higher"`), `scale`, `rounding`, and (for `"percentile"`) `fraction` as a tagged decimal dict (`{"kind": "decimal", "value": "..."}`; omitted for `"median"`).
  - `expr` (`dict`, *required*): Expression evaluated at anchor (line) grain; may reference this output's own line columns (including `"_status"`) via `b.ref(output_id, col_name)`.
  - `filter` (`dict`, *optional*): Per-measure line predicate (excludes lines from this measure only without changing the group population).
  - `context` (`bool`, *optional*, default `False`): Named context reduction for `"min"`/`"max"` of a broadcast value; verifies every non-null value in the group is equal (`CONTEXT_NOT_CONSTANT` otherwise).
  - `per_line` (`bool`, *optional*, default `False`): For `"sum"`, asserts that a lookup-based charge applies once for each input row.
  - `hidden` (`bool`, *optional*, default `False`): Only `computed` and the output's `filter` read the measure; it is not a result column. It still counts toward `_status`, null counts and evidence.
  See [Aggregates Reference](../expressions/aggregates.md#grouped-output-aggregates-groupaggregate) for details.
- **`computed`** *(optional, default `()`)*: For grouped outputs only: sequence of [`column()`](#column) dicts calculated after grouping. Each `expr` reads this output's group keys, measures and `_status` as `b.ref(output_id, name)`. It reads no line value (`GRAIN_VIOLATION`) and no other computed column (`INVALID_GROUPING`). A null total gives a null result, and computed columns never change `_status`. The output's `filter` can read them.
- **`stack`** *(optional, default `()`)*: IDs of earlier outputs whose rows follow the anchor's. See [Stack outputs](#stack-outputs).
- **`complete`** *(optional, default `()`)*: For population-anchored outputs only: sequence of `one_to_many` relationship IDs from the anchor population declared complete, so members with zero joined records yield `0` for `sum` instead of `None`.
- **`allocations`** *(optional, default `()`)*: For population-anchored outputs only: sequence of [`allocation()`](populations-and-allocation.md#allocation) dicts.
- **`windows`** *(keyword-only, optional, default `()`)*: Sequence of partitioned window column dicts computed over an earlier output anchored by `anchor`. Each dict has:
  - `name` (`str`, *required*): Output window column name.
  - `function` (`str`, *required*): `"row_number"`, `"rank"`, `"dense_rank"`, `"lag"`, `"lead"`, `"running_sum"`, `"running_min"`, `"running_max"`, or `"running_count"`.
  - `partition_by` (`list[str]`, *optional*): Column names partitioning the window.
  - `order_by` (`list[dict]`, *required*): Sequence of `{"field": str, "descending": bool = False}` ordering keys.
  - `value` (`str`, *optional*): Column name read by `lag`, `lead`, and `running_*`.
  - `offset` (`int`, *optional*, default `1`): Positive integer row offset for `lag` and `lead`.
- **`graduated`** *(keyword-only, optional, default `()`)*: Sequence of graduated marginal-pricing column dicts evaluating a quantity across a matched `one_to_many` tier schedule. Each dict has `name` (`str`), `quantity` (expression dict), `relationship` (`str`), `lower` (`str`), `upper` (`str`), `rate` (`str`), `bounds` (`"half_open"`, `"inclusive"`, `"upper_inclusive"`, or `"exclusive"`), `scale` (`int`, `0..=38`), and optional `rounding` (`"half_even"` default, `"toward_zero"`, `"ceiling"`, `"away_from_zero"`, `"half_away_from_zero"`).

### Returns

An output declaration `dict`.

### Usage Notes

- Standard source-anchored outputs automatically include `_status` and `_reason` columns reflecting lookup resolution and `unique_key` checks.
- Columns read along a to-one relationship path are tracked as `"broadcast"` ownership in `result.schema(id)` and are excluded from summed totals on population outputs (and guarded against double-counting in grouped `aggregates`). A field from an outer JSON level or the document `header` is tracked as `"repeated"` and cannot be summed either.

### Example

```python
from iresiphi import build as b

# 1. Line-level invoice review with eligibility filter
open_orders = b.output(
    id="open_orders",
    anchor="orders",
    columns=[
        b.column("order_no", b.ref("orders", "order_no")),
        b.column("net", b.ref("orders", "net")),
        b.column("area", b.ref("customers", "SalesArea", path=["order_customer"])),
    ],
    eligibility=b.ref("orders", "open"),
)

# 1b. Window output over an earlier output
ranked_orders = b.output(
    id="ranked_orders",
    anchor="open_orders",
    columns=[
        b.column("order_no", b.ref("open_orders", "order_no")),
        b.column("net", b.ref("open_orders", "net")),
    ],
    windows=[
        {
            "name": "rank_in_area",
            "function": "rank",
            "partition_by": ["area"],
            "order_by": [{"field": "net", "descending": True}],
        },
        {
            "name": "running_net",
            "function": "running_sum",
            "partition_by": ["area"],
            "order_by": [{"field": "order_no"}],
            "value": "net",
        },
    ],
)

# 1c. Graduated pricing column on an anchor output
tiered_billing = b.output(
    id="tiered_billing",
    anchor="usage",
    columns=[b.column("account", b.ref("usage", "account"))],
    graduated=[{
        "name": "charge",
        "quantity": b.ref("usage", "units"),
        "relationship": "usage_tiers",
        "lower": "min_units",
        "upper": "max_units",
        "rate": "unit_rate",
        "bounds": "half_open",
        "scale": 2,
        "rounding": "half_even",
    }],
)

# 2. Grouped summary output by currency
by_currency = b.output(
    id="summary_by_currency",
    anchor="invoice",
    columns=[
        b.column("currency", b.ref("invoice", "currency")),
        b.column("billed", b.ref("invoice", "billed")),
    ],
    group_by=["currency"],
    aggregates=[
        {
            "name": "line_count",
            "function": "count_records",
            "expr": b.ref("summary_by_currency", "billed"),
        },
        {
            "name": "total_billed",
            "function": "sum",
            "expr": b.ref("summary_by_currency", "billed"),
        },
    ],
)
```

### Summarise another output

An output anchored at an earlier output reads that output's finished rows, after its final filter:

```python
totals = b.output(
    id="totals_by_region",
    anchor="summary_by_customer",
    columns=[b.column("region", b.ref("summary_by_customer", "region"))],
    group_by=["region"],
    aggregates=[
        {"name": "billed", "function": "sum", "expr": b.ref("summary_by_customer", "total_billed")},
    ],
)
```

- It must declare `aggregates`. It has no `eligibility`, `detail`, `complete` or `allocations`, and no relationship starts or ends at an output. Leave `group_by` out for one row in all.
- The output it reads is declared before it. A later one fails with `FORWARD_REFERENCE`, and outputs that read each other fail with `DEPENDENCY_CYCLE`.
- `b.ref(<its own id>, "_status")` in an aggregate's `filter` is the status of the row it reads. A group is `unresolved` if any of its rows is, whatever the filters leave out. Otherwise it is `incomplete` if a row is, or if a measure skipped a null.
- A grouped output also has a `_reason` column: null for a `matched` group, and otherwise the causes, with how many of its rows had each. Its `computed` columns and `filter` cannot read it.
- A column keeps its ownership. A value read through a lookup, or a `context` measure, stays broadcast under another name, as a group key, in a `computed` column and in later summaries. A value from an outer JSON level stays repeated in the same way.
- `manifest["counts"]` gives each such output its own `resolved_rows`, `unresolved_rows` and `incomplete_rows`, counted in rows it read. The run's `resolved_rows` and `unresolved_rows` count each source line once and do not include them.
- An evidence record's `source` has the ID of the output that was read, and the location of the line or the key values of the group the row was made from. When the output that was read has a final filter, its lines that did not resolve and were left out are recorded with `"excluded": true` and counted as `excluded_unresolved_rows`.

### Stack outputs

An output anchored at an earlier output, with `stack` naming more earlier outputs, has the rows of all of them, the anchor's first:

```python
lines = b.output(
    id="lines",
    anchor="a_lines",
    stack=["b_lines"],
    columns=[b.column(name, b.ref("a_lines", name)) for name in ("carrier", "invoice", "period", "line", "charge")],
)
```

- The anchor and every entry of `stack` are outputs declared before it, each listed once (`MISSING_REFERENCE`, `INVALID_GROUPING`). Their finished columns have the same names (`INVALID_GROUPING`) and types (`TYPE_MISMATCH`).
- Each of them has one row for each record of a source or population: not a summary, a detail output or another stack (`INVALID_GROUPING`).
- The stack has each of the anchor's columns as `b.ref(<anchor>, <name>)` under the same name, and nothing else: no `aggregates`, `computed`, `filter`, `eligibility`, `detail`, `group_by`, `complete` or `allocations` (`INVALID_GROUPING`). Summarise it in a later output, as [Summarise another output](#summarise-another-output) describes.
- No row is merged or dropped. A row keeps its `_status` and `_reason`, and its evidence `source` names the record it came from.
- A column takes the most restrictive ownership of its parts: a value repeated or broadcast in one part stays so in the stack.
- `manifest["counts"][<id>]["stacked"]` lists the parts. The stack's rows are not totalled again in `manifest["totals"]`, because its parts are. A recipe without `stack` has the hash it had before the field existed.

### See Also

- [`column`](#column) · [`allocation`](populations-and-allocation.md#allocation) · [`population`](populations-and-allocation.md#population) · [Aggregates Reference](../expressions/aggregates.md)

---

## `recipe`

Assemble a complete portable `.iresiphi` format `0.1` recipe dictionary.

### Syntax

```python
iresiphi.build.recipe(
    name: str,
    sources: Sequence[dict],
    outputs: Sequence[dict],
    relationships: Sequence[dict] = (),
    features: Sequence[dict] = (),
    required_capabilities: Sequence[str] = (),
    annotations: Mapping[str, Any] | None = None,
    populations: Sequence[dict] = (),
) -> dict
```

### Arguments

- **`name`** *(required)*: Human-readable recipe name (exposed as [`Recipe.name`](../classes/recipe.md#name)).
- **`sources`** *(required)*: Sequence of [`source()`](sources-and-schema.md#source) declarations.
- **`outputs`** *(required)*: Sequence of [`output()`](#output) declarations.
- **`relationships`** *(optional, default `()`)*: Sequence of [`relationship()`](relationships.md#relationship) declarations.
- **`features`** *(optional, default `()`)*: Sequence of [`feature_declaration()`](#feature_declaration) declarations.
- **`required_capabilities`** *(optional, default `()`)*: Sequence of capability names required by this recipe. Supported capabilities in `0.1.0`:
  `"sqlite"`, `"postgres"`, `"population"`, `"allocation"`, `"local"`, `"json"`, `"ndjson"`, `"parquet"`, `"arrow"`, `"csv"`, `"xlsx"`, `"exact_decimal"`, `"date"`, `"lookup"`, `"aggregate"`, `"broadcast"`, `"memory"`, `"bundle"`.
  - Must include `"population"` whenever `populations` is non-empty.
  - Must include `"allocation"` whenever any output has `allocations`.
- **`annotations`** *(optional, default `None`)*: Arbitrary JSON-serializable metadata dictionary (e.g., author, ticket ID, description). Must not contain machine-local filesystem paths.
- **`populations`** *(optional, default `()`)*: Sequence of [`population()`](populations-and-allocation.md#population) declarations.

### Returns

A recipe `dict` with `"format_version": "0.1"` ready to pass to [`iresiphi.Recipe(doc)`](../classes/recipe.md).

### Usage Notes

- Empty `populations`, `required_capabilities`, and `annotations` are omitted so recipes not using them preserve identical canonical JSON and [`Recipe.hash`](../classes/recipe.md#hash).
- All IDs across `sources`, `relationships`, `features`, and `outputs` must be non-empty and globally unique within the recipe (`DUPLICATE_ID`).

### Example

```python
import iresiphi
from iresiphi import build as b

doc = b.recipe(
    name="customer_month_targets",
    sources=[customers, transactions, targets],
    relationships=[sales, region_target],
    populations=[customer_month],
    outputs=[customer_targets],
    required_capabilities=["population", "allocation"],
    annotations={"owner": "revops", "version_note": "FY26 Q1"},
)

with iresiphi.Recipe(doc) as compiled:
    print(compiled.name, compiled.hash)
```

### See Also

- [`Recipe`](../classes/recipe.md) · [`source`](sources-and-schema.md#source) · [`relationship`](relationships.md#relationship) · [`output`](#output) · [`population`](populations-and-allocation.md#population)

### Column order

A line keeps the declared columns in order. A summary starts with grouping keys
in key order, then its visible values in declaration order, then `_status` and
`_reason`. The authoring helpers add `column_order` only when the values would
otherwise move. It lists each visible aggregate and calculated name exactly once.
Saved recipes without it retain their hash and put aggregates before calculations.
Rebuilding a mixed summary can therefore change its hash. CSV, Arrow and Parquet
bundles follow the schema. Reading an existing bundle uses its stored order.
