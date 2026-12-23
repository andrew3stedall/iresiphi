# Date-qualified joins with long rate histories

Measured on 2026-12-11 on x86_64 against `d843c70`. The benchmark runs the
standard Rust workload example through `ExecutionContext::run_bundle` on the
100,000-line invoice recipe. The prototype trials isolate how the engine finds rate
candidates. It still reads the same inputs, performs reconciliation and writes
the complete bundle.

## Original sweep release measurements

Release builds on the same x86_64 runner and six CPUs. The baseline is
`d843c70`. All comparisons matched bundle CSVs, schema, diagnostics, and totals.

| Fixture | Baseline | Sweep build | Runs per build |
| --- | ---: | ---: | ---: |
| 100,000 invoice lines, shuffled dates, 2,048 rates per supplier | 22.76 s | 1.80 s | 2 |
| 100,000 invoice lines, overlaps and gaps, full evidence | 22.71 s | 2.24 s | 1 baseline, 3 sweep |
| Original 100,000-line invoice fixture | 2.28 s | 2.10 s | 2 |
| Invoice fixture with unused long rate histories | 1.89 s | 1.85 s | 2 |
| Customer/month, no validity join | 2.65 s | 2.33 s | 4 |

The final build was **12.6× faster** for shuffled dates (`22.76 / 1.80 = 12.64`) and **10.1× faster**
for full evidence. The three full evidence runs took 2.10–4.03 s. On
customer/month, running the baseline first in every pair instead yielded
2.42 s baseline versus 2.69 s with the sweep build. In the balanced-order
control shown above, median lookup time was 0.955 s versus 0.957 s.
Most of the variation came from the read phase.

The Rust suite passed 506 tests, with 13 ignored. The added tests exercise
unsorted records, source-ordered evidence, open and touching validity
boundaries, exact candidate limits, and cancellation at join entry through
the public runner.

## Sweep behavior after the follow-up

The engine checks the equality buckets reached by the anchors and can use the
sweep when at least 16 anchors feed the relationship and a reached bucket has
at least 16 target versions. Inputs can arrive unsorted. The engine sorts dates
and interval boundaries internally, then writes output rows and candidate
evidence in source order. For a dated relationship with numeric range keys
such as weight bands, it applies those comparisons to the active date
candidates before emitting them.

The sweep reserves its probe and event buffers, result headers, and heap-backed
candidate lists against `limits.engine_bytes`. If the space cannot be
reserved, it releases the reservation and uses the existing join. If the
qualified pair count exceeds `limits.candidate_pairs`, it returns the usual
resource-limit diagnostic without repeating the join. It checks cancellation
at join entry and during the sweep.

## Why the rate join matters

The baseline builds an equality index and walks each matching key bucket
to count qualified pairs. It tests dates one candidate at a time. A long history
with few valid rates per date generates a large number of checks and a small
number of qualified pairs. With 2,048 rates per supplier and one unmapped line,
the first qualification pass examines about 205 million pairs across the two
rate relationships, even when only one rate qualifies per mapped invoice line.
[Engine qualification and relationship lookup](../../src/engine.rs)

The trial combines two ideas. A sweep through sorted interval boundaries visits
each history once per equality key and retains only the currently valid
positions. Viewing the join as an output-sparse operation explains why this
works: the number of qualifying pairs determines how many positions must be
emitted. Each anchor gets its own list in original source order, including all
overlapping rates. The prototype applies these ideas directly to the engine's
date predicate. [Piatov et al., sweeping interval joins](https://arxiv.org/abs/2008.12665)
· [Abboud et al., fully sparse matrix multiplication](https://arxiv.org/abs/2309.06317)

The trial also separates reuse from the sweep. It compares a cache that scans a
bucket once per distinct lookup date, a sweep that reads its active set for
each output row, and a sweep that copies the active set to a contiguous buffer
once per distinct date. The last variant reuses that buffer for equal-date rows.
It still charges every emitted candidate and handles gaps and open ends.

## Prototype measurements

Times are seconds per bundle. The long histories have two confirmation runs
per configuration. The controls have three. Both sides use the same release
binary, with the experimental path switched off or on. The discovery runs also
checked against the unmodified `d843c70` binary. Each run used a fresh process and
bundle destination. The 78 measured runs across seven fixtures matched CSVs,
schema, diagnostics and totals within each fixture.

| Fixture | Current path | Sweep with reuse | Speedup | Peak RSS, before → after |
| --- | ---: | ---: | ---: | ---: |
| Original invoice, 1 rate per supplier | 2.15 | 2.03 | 1.06× | 358 → 366 MiB |
| Customer/month, no date-qualified lookup | 2.63 | 2.39 | 1.10× | 596 → 596 MiB |
| Invoice, 256 rate versions per supplier, one date | 4.49 | 2.19 | 2.06× | 365 → 360 MiB |
| Invoice, 2,048 versions per supplier, one date | 23.59 | 2.17 | 10.89× | 365 → 384 MiB |
| Invoice, 2,048 versions, shuffled dates | 23.93 | 1.96 | 12.18× | 393 → 403 MiB |
| Invoice, 2,047 versions, overlaps and gaps | 23.93 | 1.96 | 12.20× | 404 → 402 MiB |

The shuffled history's complete lookup phase fell from 22.80 s to 0.71 s.
The 2,048-version runs used 100,000 invoice lines and at most 4,096 rate records.
On the overlap fixture, one interval is missing, one overlaps later entries,
the last has an open upper bound, and probe dates include gaps and out of range
dates. Input rate records are shuffled independently of probe order.

### What each technique contributed

| Rate history | Cache only | Sweep only | Sweep and reuse |
| --- | ---: | ---: | ---: |
| One probe date per supplier | 2.03 s | 1.94 s | 2.08 s |
| Shuffled dates | 2.84 s | 1.92 s | 1.98 s |
| Overlaps and gaps | 2.70 s | 1.93 s | 1.88 s |

The table reports medians of two ablation runs. With one probe date, the
cache amortizes the history scan across almost every row. The interval sweep
keeps the many-date cases fast. The contiguous snapshot shows a smaller effect,
so it is optional when simplifying the first implementation.

### Allocator and CPU controls

The machine was an Intel i7-8750H with six physical cores and SMT. The release
build used rustc 1.94.0 and the repo profile. The main comparison ran on logical
CPUs 0–5, one thread per physical core. The following exploratory single runs
use the 2,048-version, single-date invoice fixture. The preload controls use
jemalloc 5.4.0 and gperftools 2.19.1. Dynamic linker tracing confirmed that the
executable's allocation symbols resolved to the selected allocator. Google
TCMalloc was outside this comparison.

| Configuration | Current path | Sweep and reuse | Speedup |
| --- | ---: | ---: | ---: |
| jemalloc, six cores | 23.23 s | 1.07 s | 21.8× |
| gperftools TCMalloc, six cores | 23.78 s | 1.58 s | 15.1× |
| System allocator, one core | 29.87 s | 3.18 s | 9.4× |

The algorithm also improves the single-core run with the existing task
scheduler.

### Candidate storage

An isolated layout experiment built 524,288 candidate groups, traversed each
index twelve times in order and then twelve times in shuffled order, and
checked a digest sensitive to candidate order. It compared the engine's
two-inline-slot lists with packed 32-bit offsets and positions. The packed
version appends directly into a flat array. It checks that both offsets and
positions fit in 32 bits. The following are medians of seven runs and retained
index capacities, excluding allocator metadata.

| Candidate distribution | Inline → packed | Ordered traversal | Shuffled traversal |
| --- | ---: | ---: | ---: |
| mostly misses | 16.00 → 2.03 MiB | 14.71 → 10.45 ms | 50.76 → 17.64 ms |
| one per row | 16.00 → 4.00 MiB | 22.74 → 17.49 ms | 112.25 → 38.29 ms |
| mixed | 21.00 → 5.00 MiB | 22.08 → 16.77 ms | 103.30 → 32.79 ms |

This experiment measures the index alone. Peak memory in the full recipe
also depends on how the join builds and holds the index. The interval sweep
measurement uses the existing per-row candidate representation.

### Output parity

The full evidence check compares all six CSVs and the schema byte for byte on
the overlapping history. That run went from 24.15 s to 2.12 s (11.4×). The
separate candidate limit check isolates the rate relationship and compares
the rejection diagnostics. Both variants reject it
without publishing a bundle.

## Application and limits

The evidence supports specializing date-only relationships with large equality
buckets and sparse qualified results. A short history offers little work to
remove. A history with widespread overlap still requires emitting and processing
every qualified candidate. Use a direct scan for short buckets and consider an
adaptive threshold based on bucket size and probe count. The sparse-workspace
literature reports similar representation tradeoffs as density changes, in its
own tensor workloads. [Zhang, Hsu and Kjolstad, sparse workspaces](https://arxiv.org/abs/2404.04541)

The local prototype branch is `experiment/sparse-temporal-join`. Its
`experiments/temporal-join/README.md` contains build and run commands, and
`experiments/temporal-join/results/` contains individual measurements and input
hashes. The fixture uses the repository invoice generator and replaces its
rate history. The times are for controlled fixtures, with no claim about
the prevalence of these histories in a customer workload.
