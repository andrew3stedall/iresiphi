# Store invoice fixture

This deterministic fixture models one invoice per store. Invoice headers carry
the declared invoice total; sales lines carry product, store, quantity, and
billed line total. `store_states.csv` maps stores to states, and `rate_card.csv`
has state/product rates with two effective date periods. Product popularity,
quantities, rates, and invoice dates vary. Most sales match the rate; a small
share have line variances, and every seventh invoice has a declared-total
mismatch so both checks have something to find.

The checked-in smoke fixture has 8 stores, 60 products, and 100 sales lines per
store. The generated `recipe.iresiphi`, `bindings.json`, and `policy.json` are
ready for the existing Rust example runner. `bindings.json` and `policy.json`
hold absolute paths, so they are not checked in; run the generator below to
write them. The recipe emits `line_review` with
the state, product, effective rate, expected amount, and variance, plus
`invoice_review` with the sum of line totals and the difference from the
declared invoice total. `fixture-manifest.json` records row counts, file
digests, and expected totals.

Regenerate the smoke fixture:

```sh
python3 scripts/generate_store_invoice_fixture.py examples/store-invoice-fixture
```

Run the fixture through validation, planning, and execution:

```sh
cargo run --example run -- \
  "$PWD/examples/store-invoice-fixture/recipe.iresiphi" \
  "$PWD/examples/store-invoice-fixture/bindings.json" \
  "$PWD/examples/store-invoice-fixture/policy.json" \
  "$PWD/examples/store-invoice-fixture/run"
```

Generate the full requested scale (500 stores × 10,000 lines = 5 million sales
lines across 1,000 products):

```sh
python3 scripts/generate_store_invoice_fixture.py /tmp/store-invoice-full \
  --stores 500 --products 1000 --lines-per-store 10000
```

The generator uses only Python's standard library and a fixed seed. The full
output is intentionally generated on demand. Its sales-line file can exceed the
default 64 MiB per-file and 256 MiB aggregate-input limits; a full engine run
needs suitable `file_bytes`, `input_bytes`, and `anchor_rows` policy limits.
