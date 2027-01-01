# Connecting datasets with an Iresiphi recipe

Start with the question the output should answer. Write down what one result row represents, which records should appear, and how each field gets its value. The examples below use hypothetical data to show three common patterns. They run on the Iresiphi 0.1 preview. They show the recipe document itself. To write one in Python, see [Write a recipe in Python](authoring.md).

## The recipe contract

| Decision | Declaration | Example |
| --- | --- | --- |
| What should one row represent? | Start with an output `anchor`. It supplies the eligible records and the starting grain. A grouped output explicitly names its grouping keys. | One order, including orders with no payments |
| What does each input record represent? | Declare a source's `grain` and the projected fields that form its `identity`. | One payment capture, identified by capture ID |
| How are fields read? | A `projection` maps raw paths or columns to typed recipe fields. A runtime binding gives the source a concrete file or table and adapter settings. | Map JSON `/position` to the field `id` |
| Which records correspond? | A named relationship declares its direction, typed keys, and cardinality. It can also qualify records by an effective-date window, a numeric range, or a population period. | Match the service, then select the rate in effect on the invoice date |
| How is each output value computed? | Select a field, follow a to-one relationship path, calculate an expression, aggregate details, or allocate a parent quantity. | Sum the payments for an order |

An identity identifies a particular record. Grain describes its business meaning. A rate can have a single `rate_id` as its identity and one row per supplier, item, and effective date as its grain. The lookup key can use the supplier and item, then use the date to qualify a rate. Keep all three decisions visible in the recipe.

The supported preview binds local JSON, NDJSON, CSV, XLSX, and SQLite sources in the same recipe. Experimental adapters also bind Parquet, Arrow IPC, Python dataframes (`arrow_table`), cloud object storage, PostgreSQL, and Snowflake. Once you declare the projections and relationships, rebind a source to compare a different dataset with compatible fields.

### Nested JSON arrays

The [nested invoice recipe](../examples/nested_invoices.iresiphi) reads three
grains from one invoice file. Bind `invoices`, `store_groups` and `sales_lines`
to that same raw JSON path. Bind `products`, `store_states` and `rate_card` to
their respective JSON arrays. Run the recipe with the [usual runner](preview.md).

Start at `projection.array`, a JSON Pointer to the first array. Use `""` for
an array at the document root, or a pointer such as `/data/invoices` for a
wrapped array. This sales projection follows three child arrays.

```json
{
  "array": "",
  "each": [
    {"path": "/products", "inherit": ["invoice_id"]},
    {"path": "/store_totals", "inherit": ["product_id"]},
    {"path": "/sales", "inherit": ["store_id"]}
  ],
  "fields": {
    "invoice_id": {"path": "/header/invoice_id", "data_type": {"kind":"string"}},
    "product_id": {"path": "/product_id", "data_type": {"kind":"string"}},
    "store_id": {"path": "/store_id", "data_type": {"kind":"string"}},
    "line_id": {"path": "/line_id", "data_type": {"kind":"string"}}
  }
}
```

Each step reads the named fields from the current element before passing
them to its descendants. Object key order makes no difference. A field can
be inherited at only one step. Fields marked `header` refer to the document
root. All remaining fields refer to the last array's elements. Each emitted
row carries its original pointer, such as `/6/products/25/store_totals/0/sales/1`.

An inherited or `header` field has the same value on every row below its level.
A row can show it, match on it, or multiply it by a value of its own. Adding it
up would count it once per row, so a `sum` of it is refused with
`GRAIN_VIOLATION`, as is a `sum` of a value read through a lookup. Sum it in a
projection that ends at its own level, such as the invoice total in `invoices`
rather than in `sales_lines`. The labels of a PDF that are
[put on the rows of its tables](pdf.md#labels-on-the-rows-of-a-table) are such values too.

End a separate projection at any parent or follow a different sibling array.
Join by explicit keys. An empty array emits zero rows and leaves the parent
available in its own projection. Missing, null and non-array collections fail
the read. The example groups sales by invoice, product and store for subtotals
and by invoice alone for header totals. It uses `coalesce` to make an empty sum
zero. Rate differences use the invoice date and the state of the sale's store.

### How relationships resolve

In a relationship, the engine compares `from_keys[i]` with `to_keys[i]` for each key pair. The types must match. A key is a field name or an expression over the record's fields (such as a trimmed code) evaluated before comparison. A null equality key component yields no match. When supplied, validity (`date` or `timestamp`) and range (`decimal`, `int64`, `date`, or `timestamp`) predicates further restrict candidates. The compared value can be calculated from the starting record's fields, such as a weight converted to kilograms. Each bound is a field of the searched record. A null compared value yields no match. Validity uses `start <= value < end`, with a null end meaning open-ended. A from-key such as `a_mapping.item` follows a named to-one relationship before reading the key value. Give distinct roles distinct paths, such as `shipping_region` and `billing_region` to the same region table.

| Cardinality | What it means |
| --- | --- |
| `many_to_one` | Each starting record can resolve to one target. Several starting records can use the same target. |
| `one_to_one` | Each starting record can resolve to one target, and that target is exclusive to it. |
| `one_to_many` | Each starting record can have several details. Each detail belongs to one parent for that relationship. |

A detail output takes its parents from the relationship used to create its `.details()` rows.
In a recipe document, `detail_relationship` names that relationship on an output with
`detail: true`. A document that omits the name must have exactly one `one_to_many`
relationship reaching the detail source.

For a to-one lookup, zero qualified candidates give an unmatched result. When several qualify, the lookup can resolve if they agree on every field the recipe reads from that lookup, including downstream keys. Iresiphi records the agreeing candidates. Disagreeing candidates are ambiguous. For `one_to_one`, two starting records claiming the same target are also ambiguous. A strict lookup fails on a cardinality violation. Otherwise, an unresolved lookup leaves the anchor record in the output and dependent values are null. See [Lookup outcomes and evidence](preview.md#unresolved-comparisons) for details.

Use separate rules for changing grain. A **broadcast** reads a value on each related row while retaining its original measure ownership. An **aggregation** summarises finer records at the requested grain. An **allocation** assigns shares of a coarse quantity to eligible recipients.

## Scenario 1. Reconcile invoice lines against contract rates

**Question.** What should each supplier have billed for each invoice line?

| Source | One record represents | How it connects |
| --- | --- | --- |
| Supplier A JSON and supplier B JSON | An invoice line in the supplier's layout | Use a separate anchor and output for each layout |
| Service mapping CSV | A supplier's description linked to a contracted item | Match supplier and raw service description |
| Rate card CSV | A supplier's unit rate for an item and effective window | Match supplier and mapped item. Qualify the rate by invoice date. |
| Enrichment XLSX | An observed amount for a supplier's line | Look it up by supplier and line ID |

Both suppliers' descriptions can map to the same item. Supplier stays in the rate key, so the same item can have different rates. In the example, the invoice for A contains `"service A"`. The mapping resolves this to `"shared"`. That value comes into the rate lookup through `a_mapping.item`.

```json
[
  {
    "id": "a_mapping",
    "from": "a",
    "to": "mapping",
    "from_keys": ["supplier", "raw"],
    "to_keys": ["supplier", "raw"],
    "cardinality": "many_to_one"
  },
  {
    "id": "a_rate",
    "from": "a",
    "to": "rates",
    "from_keys": ["supplier", "a_mapping.item"],
    "to_keys": ["supplier", "item"],
    "cardinality": "many_to_one",
    "validity": {"date": "date", "valid_from": "start", "valid_to": "end"}
  }
]
```

The output reads the unit rate from the matched row through `a_rate`. It calculates `expected = quantity × unit rate`, rounded to cents, and `variance = billed − expected`.

Run the example from the repository root. It first uses the generated rate card, then rebinds the same recipe to a hypothetical schedule where A's unit rate increases from 50 to 52 on **12 November 2026**, the invoice date.

```sh
invoice_demo="$(mktemp -d)"
python3 scripts/generate_fixture.py "$invoice_demo"
cat > "$invoice_demo/proposed-rates.csv" <<'CSV'
id,supplier,item,rate,start,end
r1,A,shared,50,2026-01-01,2026-11-12
r1-new,A,shared,52,2026-11-12,2030-01-01
r2,B,shared,45,2026-01-01,2030-01-01
CSV
cargo run --locked --example run -- \
  "$invoice_demo/recipe.iresiphi" "$invoice_demo/bindings.json" \
  "$invoice_demo/policy.json" "$invoice_demo/review" \
  rates="$invoice_demo/proposed-rates.csv"
```

On the effective date, the old rate's window has closed and the new one qualifies. For the A line billed at 110 for two units, the expected charge changes from 100.00 to 104.00, leaving a variance of 6.00 in `review/bundle-2`. Supplier B still has an expected charge of 45.00. A's line with an unknown service stays in both bundles with its billed amount and a null expected charge. The run reports the same recipe hash for both bindings. See [Trace a result back to its inputs](reconciliation.md) for the full walkthrough.

If the contract also prices by weight, add a numeric `range_keys` predicate to the same lookup. For weight bands `(0, 2]` and `(2, 5]`, use `upper_inclusive` so that exactly 2 kg matches the first band. See [relationship options](preview.md#support-and-deferral-matrix) for every supported matching rule.

## Scenario 2. Combine payments and shipments at order grain

**Question.** How much has been paid and how many units have shipped for each order?

| Source | One record represents | Matching rule |
| --- | --- | --- |
| Orders JSON | An order identified by `OrderNo` | The output anchors here |
| Payments CSV | A payment capture identified by `capture_id` | `OrderNo = order_ref`, one-to-many |
| Shipments CSV | A shipment identified by `parcel_id` | `OrderNo = sales_order`, one-to-many |

Order `O1` has payments of 40.00 and 60.00 and three shipments of 1, 2, and 1 units. Pairing each payment with each shipment would generate six combinations. The recipe aggregates each detail collection independently at order grain. `O1` gets one row with 100.00 paid and 4 units shipped.

The example below uses `iresiphi.build` to show the underlying document structure; for the shorter authoring API in Python or TypeScript, see [Write a recipe in Python](authoring.md) and [examples/authoring/order_totals.py](../examples/authoring/order_totals.py).

Run this Python example with `uv run --with iresiphi` (or in an environment with `iresiphi` installed). It creates the inputs, declares the recipe, and prints the result.

```python
from pathlib import Path
from tempfile import TemporaryDirectory

import iresiphi
from iresiphi import build as b

string = b.string_type()
orders = b.source(
    "orders", {"order": b.field("/OrderNo", string)}, ["order"], array="/orders"
)
payments = b.source(
    "payments",
    {
        "capture": b.field("capture_id", string),
        "order": b.field("order_ref", string),
        "amount": b.field("captured", b.decimal_type()),
    },
    ["capture"],
)
shipments = b.source(
    "shipments",
    {
        "parcel": b.field("parcel_id", string),
        "order": b.field("sales_order", string),
        "units": b.field("units", b.int64_type()),
    },
    ["parcel"],
)
relationships = [
    b.relationship("order_payments", "orders", "payments", ["order"], ["order"], "one_to_many"),
    b.relationship("order_shipments", "orders", "shipments", ["order"], ["order"], "one_to_many"),
]
output = b.output("order_review", "orders", [
    b.column("order", b.ref("orders", "order")),
    b.column("paid", b.aggregate("order_payments", "sum", "amount")),
    b.column("shipped_units", b.aggregate("order_shipments", "sum", "units")),
    b.column("shipment_count", b.aggregate("order_shipments", "count_records")),
])
recipe = iresiphi.Recipe(b.recipe("Order review", [orders, payments, shipments], [output], relationships))

with TemporaryDirectory() as work:
    root = Path(work)
    (root / "orders.json").write_text('{"orders":[{"OrderNo":"O1"},{"OrderNo":"O2"}]}', encoding="utf-8")
    (root / "payments.csv").write_text(
        "capture_id,order_ref,captured\np1,O1,40.00\np2,O1,60.00\np3,O2,25.00\n", encoding="utf-8"
    )
    (root / "shipments.csv").write_text(
        "parcel_id,sales_order,units\ns1,O1,1\ns2,O1,2\ns3,O1,1\n", encoding="utf-8"
    )
    bindings = {
        "orders": b.binding(str(root / "orders.json"), "json"),
        "payments": b.binding(str(root / "payments.csv"), "csv"),
        "shipments": b.binding(str(root / "shipments.csv"), "csv"),
    }
    with iresiphi.run(recipe, bindings, b.policy([work])) as result:
        for row in result.rows("order_review"):
            print(row["order"], row["paid"], row["shipped_units"], row["shipment_count"])
```

| Order | Paid | Shipped units | Shipment count |
| --- | ---: | ---: | ---: |
| O1 | 100.00 | 4 | 3 |
| O2 | 25.00 | null | 0 |

`O2` has no shipment records. The observed count is zero and the sum is null. To report by customer, project a customer ID on the orders, declare it as the grouping key, and sum the per-order payment totals at that grain. Recipes also support `median`, `percentile`, `graduated` tier schedules, `window` outputs, and `stack` outputs; see [supported grain operations](preview.md#support-and-deferral-matrix).

## Scenario 3. Compare sales and targets by customer and month

**Question.** How much did each customer sell this month, and how much of their region's target should they carry?

| Source | One record represents | How it connects |
| --- | --- | --- |
| Customers CSV | A customer, their region, and their allocation weight | Cross the customers with the requested months to form an explicit population |
| Transactions CSV | One receipt, with customer ID, booking date, and amount | Match customer ID and the month derived from the booking date. Sum receipts per customer and month. |
| Targets CSV | A region's goal for one month | Match the customer's region and the output month |

In this example the customer/month rows exist even when a customer has no receipts. The recipe declares the sales activity complete, so a customer/month with zero receipts has sales of zero. The region's goal can be displayed as context on each customer row. For a customer's own target, allocate the regional amount using weights within each region and month.

The period relationship adds a month comparison to the customer key. The targets relationship uses the region and month already present on the customer/month row.

```json
[
  {
    "id": "sales",
    "from": "customer_month",
    "to": "transactions",
    "from_keys": ["CustNo"],
    "to_keys": ["buyer_ref"],
    "cardinality": "one_to_many",
    "period": {"key": "month", "date": "booked_at", "calendar": "month"}
  },
  {
    "id": "region_target",
    "from": "customer_month",
    "to": "targets",
    "from_keys": ["SalesArea", "month"],
    "to_keys": ["Territory", "Period"],
    "cardinality": "many_to_one"
  }
]
```

For North in January, A and B have weights 1 and 3. Each can see the 900 regional goal. A gets `900 × 1/4 = 225` of assigned target and B gets `900 × 3/4 = 675`. Sum the assigned targets to recover the region's goal. The displayed context has region/month ownership and is excluded from the totals.

```sh
target_demo="$(mktemp -d)"
cargo run --locked --example customer_month -- "$target_demo/data"
```

The example emits all six customer/month rows, including A and C in February with zero sales. It reports 470 total sales and assigns the full 2,400.00 of regional targets with zero residual. Populations also support daily, weekly, quarterly, and custom period calendars. See the [customer/month recipe](../examples/customer_month.iresiphi) and [population and allocation rules](allocation.md) for the full contract.

## Validate the model before using the results

Run static validation to check the recipe's structure and types. Bound validation can also check access and the source schemas. Explain shows which relationships and source fields each output uses. Run with representative data and inspect the row counts and evidence for missing mappings, overlapping rates, and unassigned quantities. These checks help distinguish a valid recipe from a run with unresolved records. See [Validate, explain, and run](preview.md#walkthrough-save-reopen-rebind-validate-explain-and-run) for an end-to-end example.

The examples follow the modeling sequence in [Snowflake's modeling guide](https://docs.snowflake.com/en/user-guide/views-semantic/best-practices-modeling). They identify the logical sources and relationships before asking for results at a chosen grain. Iresiphi expresses those decisions in a portable recipe and supplies concrete datasets through runtime bindings.
