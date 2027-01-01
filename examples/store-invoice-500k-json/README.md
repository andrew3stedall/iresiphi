# Nested JSON invoice fixture

This fixture carries the same 500,000 sales lines, 500 invoices, and 100
products as the CSV baseline, as JSON.

In `invoices.json`, each invoice has a `header` with the declared invoice
total and a `products` array. Each product has a `store_totals` array.
Each store group records its subtotal and contains a `sales` array with the
individual lines. The other inputs are `products.json`, `store_states.json`,
and `rate_card.json`.

The [nested invoice recipe](../nested_invoices.iresiphi) reads these files as
they are. Three of its sources are bound to `invoices.json`: one takes a record
per invoice, one per store group, and one per sales line. Each sales line
inherits its invoice, product, and store keys from the levels above it. The
recipe checks line charges against the rate card, and invoice totals and store
subtotals against their lines.

In a new clone, generate `examples/store-invoice-500k` first. Then generate the
JSON inputs, bindings and policy from the repository root:

```sh
python3 scripts/generate_nested_store_invoice_fixture.py \
  examples/store-invoice-500k examples/store-invoice-500k-json
```

Then run the recipe from Python (using `uv run` to fetch `iresiphi` from PyPI) or Rust.
To run it on another file of the same shape, change only the bindings.

```sh
fixture="$PWD/examples/store-invoice-500k-json"
uv run examples/run.py \
  examples/nested_invoices.iresiphi "$fixture/bindings.json" \
  "$fixture/policy.json" "$fixture/run"
```

Or from Rust:

```sh
fixture="$PWD/examples/store-invoice-500k-json"
cargo run --release --example run -- \
  examples/nested_invoices.iresiphi "$fixture/bindings.json" \
  "$fixture/policy.json" "$fixture/run-rs"
```

[Timings and totals](../../docs/measurements/nested-invoices.md) for this
fixture are recorded separately.
