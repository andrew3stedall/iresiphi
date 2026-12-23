# 500k store invoice fixture

This generated scenario has 500 stores, 100 products, and 1,000 sales lines per
store (500,000 sales lines total). It includes invoice headers, a product master,
a store-to-state mapping, two effective rate periods per state/product, and
sales lines with invoice dates. The recipe joins each line through store state
to its effective rate and compares the line charge; a second output sums each
invoice's lines and compares the sum with the declared header total.

The deterministic data includes 71 invoice header mismatches and line-level
pricing variances. See `fixture-manifest.json` for file digests and exact totals.
The generated `policy.json` sets explicit `anchor_rows`, `candidate_pairs`,
`output_bytes`, and `retained_bytes` (raising `retained_bytes` to 512 MB above
the 256 MiB default for in-memory runs). The sales lines file is about 29 MiB.

`sales_lines.csv`, `bindings.json`, and `policy.json` are not checked in.
Regenerate this fixture from the repository root:

```sh
python3 scripts/generate_store_invoice_fixture.py examples/store-invoice-500k \
  --stores 500 --products 100 --lines-per-store 1000
```

Run it through the existing Rust example:

```sh
cargo run --release --example run -- \
  "$PWD/examples/store-invoice-500k/recipe.iresiphi" \
  "$PWD/examples/store-invoice-500k/bindings.json" \
  "$PWD/examples/store-invoice-500k/policy.json" \
  "$PWD/examples/store-invoice-500k/run"
```
