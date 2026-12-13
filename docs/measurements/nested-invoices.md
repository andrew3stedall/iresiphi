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
at three grains. The shared case reads and preflights the file once during schema validation
and once during execution. Only execution needs the fingerprint. One projection checks all
keys during execution. Other projections skip unselected subtrees. Each
projection still traverses its own selected paths. A streamed anchor can
replay its immutable bytes. Large nested root arrays can be parsed in separate fragments and delivered
in source order. A header field that reads from the document root requires
the full document pass.

## Comparing release builds

Pass the executable built from `f19aa88` to measure both releases against
the same raw paths. Both use the default spill threshold and the same recipe.
The benchmark checks every CSV byte and compares counts, totals, reconciliation
metadata, and the retained result size after each run.

```sh
python3 scripts/bench/nested_invoices.py examples/store-invoice-500k-json --baseline /path/to/previous/run --pairs 5
```

On the same i7-8750H, five alternating pairs gave a 39.6% reduction in
median wall time and a 30.8% reduction in median peak RSS. All ten runs
produced identical CSV files, with 550,183 resolved rows, no unresolved
rows and the same totals detailed below.

| Release | Wall times in seconds, in run order | Median | Median peak RSS | Median bundle bytes |
| --- | --- | ---: | ---: | ---: |
| `f19aa88` | 7.080, 6.143, 6.215, 6.064, 6.150 | 6.150 s | 857.9 MiB | 54,518,626 |
| Optimised | 2.966, 3.749, 3.650, 3.714, 4.321 | 3.714 s | 593.9 MiB | 54,518,623 |

A separate full-evidence check used the first ten invoices, removed the
first store mapping and duplicated rates for product P00070 with new IDs
and a conflicting price. Both releases used 257-row batches and a one-byte
target threshold to exercise spill reads. Both reported 1,000 missing
store matches and 38 ambiguous rates. Every CSV, including source evidence,
matched byte for byte.

The decoder records outer object boundaries during its depth and token
checks. Workers parse complete groups of invoices and preserve the original
array indices. A failed speculative read retries serially to report errors
against the original file. Schema validation reuses the root span.

The rate join follows positions in earlier matches to borrow state values.
This removes a temporary copy of every sales row's join fields and reference.
The output stage sizes jobs by the average number of details per parent,
so the 500 invoices can use multiple cores. Contiguous reads from temporary
storage use direct indexing. Repeated unfiltered sums use a single result
per parent. Decimal addition promotes to arbitrary precision if an intermediate
sum exceeds the decimal limit, preserving cancellation between opposite amounts.
Ordinary bundle rows can use declaration order directly when it matches the CSV
schema.

### Results at `9e7c798`

Measured 2026-12-13 with `--pairs 7`, against the release before
[#166](https://github.com/andrew3stedall/iresiphi/pull/166). Median wall time
fell 23.6% and median peak RSS 19.8%. All 14 runs produced identical CSV files.

| Release | Wall times in seconds, in run order | Median | Median peak RSS | Median bundle bytes |
| --- | --- | ---: | ---: | ---: |
| `648cf90` | 3.477, 3.113, 3.102, 3.227, 2.936, 3.109, 3.047 | 3.109 s | 561.1 MiB | 54,518,653 |
| `9e7c798` | 2.474, 2.331, 2.263, 2.376, 2.504, 2.279, 2.458 | 2.376 s | 450.1 MiB | 54,518,505 |

Both binaries were built with line-table debug information.

## Initial native results at `f19aa88`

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
