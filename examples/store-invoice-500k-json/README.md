# Nested JSON invoice fixture

This fixture carries the same 500,000 sales lines, 500 invoices, and 100
products as the CSV baseline. The five recipe bindings all use JSON.

In `invoices.json`, each invoice has a `header` with the declared invoice
total and a `products` array. Each product has a `store_totals` array.
Each store group records its subtotal and contains a `sales` array with the
individual lines. The other original inputs are `products.json`,
`store_states.json`, and `rate_card.json`.

The recipe reads invoice headers directly from the nested document with
pointers such as `/header/invoice_total`. The JSON adapter projects one
repeating array per source. The preparation script expands the nested sales
arrays into `sales_projection.json`, carrying invoice, product, and store keys
onto each line. The rate lookup and invoice rollup use that projection.
The recipe checks invoice totals and line charges. Store subtotals are
present in the source data.

`invoices.json`, `sales_projection.json`, and the bindings and policy files are
not checked in. In a new clone, generate `examples/store-invoice-500k` first,
then create them with the `--from-csv` option described below.

Run from the repository root:

```sh
fixture="$PWD/examples/store-invoice-500k-json"
python3 scripts/prepare_nested_store_invoice_fixture.py "$fixture"
cargo run --release --example run -- \
  "$fixture/recipe.iresiphi" "$fixture/bindings.json" "$fixture/policy.json" \
  "$fixture/run"
```

To recreate the nested inputs from the original fixture, pass
`--from-csv examples/store-invoice-500k` to the preparation script.
