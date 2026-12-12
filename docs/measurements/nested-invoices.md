# Raw nested invoices, 500,000 sales

The [recipe](../../examples/nested_invoices.iresiphi) reads the invoice,
product, store mapping and rate card JSON files directly. The old preparation
step wrote an 81,892,734-byte sales projection. The native run writes only
the runner's saved recipe and result bundle.

## Reproduction

On Linux x86_64, from the repository root, point the benchmark at the raw
fixture directory containing `invoices.json`, `products.json`,
`store_states.json` and `rate_card.json` from [issue #108](https://github.com/andrew3stedall/iresiphi/issues/108).
The large data files are local fixtures and are excluded from this change.

```sh
cargo build --release --example run
python3 scripts/bench/nested_invoices.py examples/store-invoice-500k-json --pairs 3
```

The [benchmark](../../scripts/bench/nested_invoices.py) alternates which case
runs first in each pair. It measures the release example from process start
through exit, including recipe round trip, bound validation, explanation,
source access, decoding, rate lookups, both rollups and bundle delivery.
Compilation, input copies, checksum comparisons and cleanup are outside
the timer. Peak RSS comes from Linux wait4 in KiB. Bundle size counts the
file contents. The OS file cache stays enabled.

Independent runs bind three byte-identical files. Shared runs bind one path
at three grains. The shared case reads, preflights and fingerprints the file
once per schema check and once per execution. One projection checks all
keys during execution. Other projections skip unselected subtrees. Each
projection still traverses its own selected paths. A streamed anchor can
replay its immutable bytes. The decoder retains projected scalars and ranges
of descendants until parsing completes, then delivers ordered batches.

## Results

Intel Core i7-8750H, 6 cores, 12 logical CPUs, 15 GiB RAM. Medians of three
runs per case.

| Mode | Wall time | Peak RSS | Bundle bytes | Input bytes charged by execution |
| --- | ---: | ---: | ---: | ---: |
| Independent | 6.436 s | 900.3 MiB | 54,518,506 | 110,232,679 |
| Shared | 6.140 s | 862.5 MiB | 54,518,626 | 36,904,891 |

The [issue baseline](https://github.com/andrew3stedall/iresiphi/issues/108)
measured 12.27 seconds including external preparation and 5.15 seconds for
the prepared runner alone. That baseline produced just line and invoice
reviews. The native measurement adds 49,683 store reviews. The main saving
comes from eliminating the separate flattening job.

All runs resolved 550,183 rows with zero unresolved. The sales total was
15,308,893.33 against expected charges of 15,308,770.76. There were 67,741
nonzero line variances, net 122.57. All store subtotals matched. Of 500
invoices, 71 differed, net 7.55. CSV checksums matched across the two modes.
The line and invoice tables also matched the previous local prepared run
byte for byte. The large fixture has one store per invoice. The
[contract tests](../../tests/json_csv.rs) separately exercise multiple
stores and products per invoice, incorrect subtotals, empty groups, and
missing and conflicting rates.
