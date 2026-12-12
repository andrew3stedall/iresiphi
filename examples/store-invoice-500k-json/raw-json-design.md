# Reading nested invoices directly

This is a proposed recipe extension. The current reader supports one record
array and fields from the document root or the current record. The proposed
reader would follow a declared chain of arrays. Each step names the current
element so a field can reference any enclosing element.

## Proposed sales projection

The existing field types and identity still apply. This example shows the
proposed source traversal and field mappings for the sales source.

```json
{
  "input": "invoices",
  "each": [
    {"as": "invoice", "path": ""},
    {"as": "product", "path": "/products"},
    {"as": "store", "path": "/store_totals"},
    {"as": "sale", "path": "/sales"}
  ],
  "fields": {
    "invoice_id":   {"from": "invoice", "path": "/header/invoice_id", "data_type": {"kind": "string"}},
    "invoice_date": {"from": "invoice", "path": "/header/invoice_date", "data_type": {"kind": "date"}},
    "product_id":   {"from": "product", "path": "/product_id", "data_type": {"kind": "string"}},
    "store_id":     {"from": "store", "path": "/store_id", "data_type": {"kind": "string"}},
    "line_id":      {"from": "sale", "path": "/line_id", "data_type": {"kind": "string"}},
    "quantity":     {"from": "sale", "path": "/quantity", "data_type": {"kind": "decimal"}},
    "line_total":   {"from": "sale", "path": "/line_total", "data_type": {"kind": "decimal"}}
  }
}
```

Bind invoices, product master, store mapping, and rate card once each.
Declare the invoice source at the first step, store groups at the third,
and sales at the fourth. Each source emits one row per element at its own
level. A store group in this fixture means invoice × product × store.
For a supplier with invoice-wide store totals in a sibling array, declare
a second path from invoice and group sales by invoice × store. Never pair
sibling arrays by position or multiply them together.

## Execution choices

- A recipe-controlled staging step could generate temporary rows automatically.
  It is straightforward to prototype, but writing and parsing a second
  document adds I/O and requires mapping each row back to its original path.
- A generic unnest operation over nested Arrow arrays could reuse query
  planning for other nested formats. It would require preserving parent
  indices, original JSON number text and source locations through expansion.
- Prefer native JSON projection. Compile pointers once into the existing
  decoder's path tree. Read one immutable input snapshot and share traversal
  among projections with common prefixes. Resolve parent values once and
  emit typed rows to the existing row sink. Keep the current single-array
  path for existing recipes. Compare a simpler implementation with separate
  scans of the same snapshot against shared traversal before tuning.

JSON object order is arbitrary. When a header follows its children, retain
offsets into the input for that parent or defer resolving parent references
until the object closes. Bound temporary storage and in-flight batches by
policy. Parallelise independent invoices with deterministic source positions.
Keep cancellation, duplicate-key detection, exact decimals, and expanded
row limits. Report raw locations such as
`/6/products/25/store_totals/0/sales/1` for sale L-S0007-00047.

## Acceptance criteria

- The standard runner consumes four raw files with no preparation command or
  staged sales binding. A new file of the same shape needs only rebinding.
- Retain parents with empty child arrays. A required missing, null, or
  non-array collection produces a diagnostic at its exact path. An empty
  group has zero lines and a zero billed sum for this reconciliation.
- Compare each declared store subtotal with its own sales, each invoice
  total with all its sales, and each line with its effective rate. Count
  each parent amount once. Report unmatched rates separately from billed
  sums. Check each row by identity since offsetting errors can cancel.
- Expect 500 invoices, 49,683 product/store groups and 500,000 sales.
  The billed sum is 15,308,893.33, the contract sum is 15,308,770.76 and
  71 header totals disagree. The current fixture has only one store per
  invoice and derives subtotals from sales. Add a multi-store invoice,
  conflicting subtotal, empty group, late header, and adjacent rate boundary
  cases before claiming coverage.
- Benchmark the same two outputs first, then measure the additional store
  reconciliation separately. Include validation, input decoding, lookup,
  reconciliation and delivery. Track elapsed time and peak process RSS.

## Current end-to-end baseline

Five sequential runs on 12 December 2026 started with the raw JSON and
templates in a fresh temporary directory. Each timed the Python preparation
command and the release example through bundle delivery using a monotonic
clock. Input copying, fixture generation, compilation and cleanup were
outside the timer. The OS cache was left enabled. Preparation wrote
81,892,734 bytes of intermediate sales JSON per run.

| Run | Preparation (s) | Release runner (s) | Total (s) |
| --- | ---: | ---: | ---: |
| 1 | 7.185 | 5.090 | 12.275 |
| 2 | 7.108 | 5.157 | 12.266 |
| 3 | 7.030 | 5.151 | 12.182 |
| 4 | 7.037 | 4.967 | 12.004 |
| 5 | 7.112 | 5.267 | 12.379 |
| Median | 7.108 | 5.151 | 12.266 |

All runs resolved 500,500 output rows with zero unresolved rows, net rate
variance 122.57 and net invoice variance 7.55. The median total corresponds
to about 40,800 sales lines per second. Each column's median is independent.
