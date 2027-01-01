# Preview implementation status

The 0.1.1 Python developer preview is published on [PyPI](https://pypi.org/project/iresiphi/);
the Rust crate (`crates.io`) and Node.js package (`npm`) have not been published.
[Checks](ci.md) run locally on x86_64 and are not required to merge.
Local CI does not test ARM, and ARM is not a supported release platform.

> **Scope note.** The sections below record the milestone history through Slice 7
> (November 2026) and summarize the features added since then. For the current
> feature list, defaults, and release claims, see the
> [preview guide](preview.md), the [support matrix](support.md), and the
> [0.1.1 release records](release/0.1.1/README.md).

## Implementation tickets

Tickets [#17](https://github.com/andrew3stedall/iresiphi/issues/17) through
[#23](https://github.com/andrew3stedall/iresiphi/issues/23) have implementations
and public Rust/Python tests on `main`. Follow-up integration work has fixed:

- Bundles overwriting outputs whose names collide with internal metadata tables.
- Mixed source-value errors inheriting the first error's code.
- Uninterruptible whole-document JSON execution parsing.
- Missing Python access to the safe abandoned-staging cleanup API.
- Delivery timing being added to a manifest already committed to disk.

The final source-reader changes add explicit capabilities to bound explanations
and source-read manifests, and inspect JSON schema through borrowed spans rather
than decoding invoice records. PR #25 merged after its full x86 workflow passed;
the [evidence record](measurements/ci-x86.md) identifies the tested commits.

[#24](https://github.com/andrew3stedall/iresiphi/issues/24) adds the executable
walkthrough, measured 100,000-line workload, notices and distributions. The first
x86 wheel/audit/clean-install run and the complete PR #25 Rust, packaging and
workload run passed. Evidence is linked in the
[x86 record](measurements/ci-x86.md); known contract limitations remain in
[unmet.md](measurements/unmet.md).

Earlier consolidation used hosted ARM and x86 verification and generated the
full-evidence workload with 1 GiB byte limits. The two interrupted local runs
at `72ffd6c` supplied no passing evidence. Current builds and acceptance
checks run locally on x86_64. [Current check jobs](ci.md)

## Slice 3: SQLite source and source placement

> **Historical note.** SQLite anchor eligibility pushdown, Slice 4 co-located target
> reduction, and Slice 5 SQLite key transfers were later removed so SQLite always reads
> whole tables into the local columnar executor ([sqlite.md](sqlite.md)). Anchor
> eligibility pushdown and lookup key transfers now apply to remote PostgreSQL sources
> (and eligibility planning to Snowflake). The sections below preserve Slices 3 through 5
> as originally delivered.

[docs/spec/slice-3.md](spec/slice-3.md) adds a SQLite table as a source and lets an
output's anchor eligibility run at that source under `policy.placement`
([sqlite.md](sqlite.md)). It is implemented with tests in `tests/sqlite.rs`. The
Python and Node suites exercise the SQLite/CSV fixture through validate, explain
and run, including placement parity and decimal fallback/refusal. The Rust
adversarial suite covers anchor relationship guards, field byte limits, unknown
collations, parameter limits, validation coverage, UTF-16, generated rowid
shadowing and safe static expression depth. UTF-8 validation covers scanned text
only under source placement, as disclosed in the contract and manifest.

Local ARM verification of the slice 3 fixes is recorded in
[unmet.md](measurements/unmet.md). The integrated slice 3 fixes and slice 4 implementation passed all eight hosted
checks at `61c5e0c`, including both architecture and runtime matrices; see the
[verified run](measurements/ci-x86.md#slice-3-fixes-and-slice-4-verified-on-both-architectures).
Slice 4 implementation is described below.

## Slice 4: same-database lookup reduction

[Slice 4](spec/slice-4.md) shares an independently admitted SQLite snapshot
between bindings with byte-for-byte equal declared paths, under every placement.
It adds many-to-one target reduction to the delivered from keys, including a
pushed eligibility where applicable. Connected candidate groups finish their
whole-table preflight before any filtered scan; a check failure falls the entire
group back locally. Matching and evidence remain in the executor.

The Rust acceptance and parity cases are in `tests/sqlite.rs`; Python and Node
exercise the co-located fixture through their public validate/explain/run APIs.
The manifest and bound validation disclose scanned-only target text checks.
Hosted ARM/x86, pinned Python and Node matrices, workloads and packaging gates
passed at `61c5e0c`. [The evidence record](measurements/ci-x86.md#slice-3-fixes-and-slice-4-verified-on-both-architectures)
links the run and immutable artifact identities. Later heads require their own
passing checks. Local evidence and remaining contract limitations are recorded
in [unmet.md](measurements/unmet.md).

## Slice 5: key transfer to a lookup target

[Slice 5](spec/slice-5.md) adds the first transfer. Under `transfers: keys` and a
placement other than `local`, a many-to-one lookup whose target is a SQLite table
and whose other end is a file or a different database sends the distinct keys of
the delivered `from` records to the target as bound parameters, and the target
returns only matching records. Transfers are off by default; `require_source`
demands one only when the policy permits it. Explain lists planned transfers
without opening a source, and the manifest records key counts, never values.

Rust acceptance and parity cases are in `tests/transfer.rs`; Python and Node run
the CSV-orders/SQLite-customers fixture through their public APIs. Hosted
ARM/x86, Python, Node and packaging gates passed at `a5b5578`; see the
[verified run](measurements/ci-x86.md#slice-5-verified-on-both-architectures).
Remaining limitations are in [unmet.md](measurements/unmet.md).

## Slice 6: evidence for problem lines by default

[Slice 6](spec/slice-6.md) records a developer decision: the library describes how
datasets connect and should not have to emit much data. A run now records
primary, candidate and detail evidence only for lines that did not resolve. A
policy asks for the earlier per-line trace with `evidence: full`. Output rows,
counts, totals and diagnostics are the same under both levels. The 100,000-line
workload no longer raises its byte limits.

Rust cases are in `tests/evidence.rs`; Python and Node check the default level on
the two-supplier fixture. The earlier suites state `evidence: full` and keep
their expectations. Hosted ARM/x86, Python, Node and packaging gates passed at
`a838be5`, the first hosted workload run under the default limits; see the
[verified run](measurements/ci-x86.md#slice-6-verified-on-both-architectures).

## Slice 7: deferred pipelines and bounded execution

[Slice 7](spec/slice-7.md) records a developer decision: Iresiphi should work like
other data platforms, where a caller builds a pipeline and nothing runs until it
is called, and a run should not hold every record in memory. It is delivered in
phases. Phase 1 adds `Pipeline` (Rust), `iresiphi.plan` (Python) and `plan`
(Node), which bind a recipe to its sources and policy without opening them. It
also stores each source's field names once instead of in every record, shares
source identity strings across records, streams lookup candidates out of the join
engine, and counts byte budgets without building serialized copies. Results and
serialized bytes are unchanged. Before phase 1 the 100,000-line workload held
1.11 GB right after reading its 350,004 records; on hosted x86 its process peak
fell from 1.41 GB to 0.84 GB at `b1774bc` (see the
[verified run](measurements/ci-x86.md#slice-7-phase-1-verified-on-both-architectures)).

Phase 2 streams delivery. A bundle run approves its destination before reading
any source, writes each output and evidence row to staging as it is produced,
and accumulates counts, totals and the result size as rows pass. Its report
carries no tables or evidence; the bundle does. Because it keeps no results,
`limits.retained_bytes` no longer bounds a bundle run's results, while
`limits.output_bytes` still does. Memory runs are unchanged. On hosted x86 the
workload's bundle matched phase 1 outside its manifest and its peak fell to
0.82 GB at `1a80353` (see the
[verified run](measurements/ci-x86.md#slice-7-phase-2-verified-on-both-architectures));
source records still set the peak.

Phases 3 to 7 are described here as they were delivered. Streaming and spilling have
since been replaced: every source is now held by column, and `limits.target_bytes` is
gone ([slice 7](spec/slice-7.md#sources-held-by-column)). The test and module names
below are those of the time.

Phase 3 streams anchors. A source read only as the anchor of outputs is checked
in full on its first read, which keeps only each record's identity and
relationship key fields and its reference. Lookups and the checks over every
anchor record run over those key records unchanged, and each output decodes
the source's bytes again in batches. `limits.retained_bytes` counts the key
records. Results, evidence, diagnostics and bundle tables are unchanged.
On hosted x86 the workload's results
matched phase 2 and its peak fell to 0.71 GB at `8f2c7d9` (see the
[verified run](measurements/ci-x86.md#slice-7-phase-3-verified-on-both-architectures)).
Lookup targets, detail sources and populations are still held whole and now set
the peak; spilling targets larger than memory is phase 4.

Phase 4 spills lookup targets. A target whose records pass `limits.target_bytes`
(16 MiB by default) keeps only its identity and relationship key fields and its
reference. Its records go to a temporary file that has no name in any directory;
under placement `prefer_source` or `require_source`, a SQLite target is queried
again at its snapshot by rowid instead. Each batch of anchor lines reads the
target records it reaches. `limits.retained_bytes` counts the key records.
Results, evidence, diagnostics and bundle tables are unchanged. Detail sources
and populations are still held whole. On hosted x86 the workload's
100,000-record enrichment workbook spilled, its results matched phase 3, and
its peak fell from 0.71 GB to 0.44 GB at `067b31f` (see the
[verified run](measurements/ci-x86.md#slice-7-phase-4-verified-on-both-architectures)).

Phase 5 spills detail sources. The developer chose it as the next item on
2026-11-17. A one-to-many detail over `limits.target_bytes` keeps its key records
and goes to the same stores as a phase 4 target. So does any relationship target
an output anchors at, and an output anchored at a spilled source, a detail
output included, reads its own records back in batches. A spilled detail can be
the parent of another detail. Populations, allocation quantities and the sources
an allocating or population output reaches are still held whole. Cases are in
`tests/spill.rs`. On hosted x86 the workload's 150,000-record component detail
spilled, its results matched phase 4, and its peak fell from 0.44 GB to 0.41 GB
at `ef87766` (see the
[verified run](measurements/ci-x86.md#slice-7-phase-5-verified-on-both-architectures)).
The saving is small because a component keeps four of its five fields as keys.

A spilled record read again that no longer decodes, sits at another position,
or is missing from the SQLite snapshot fails the run with `SOURCE_CHANGED`. A
source changed on disk is never seen, so unit tests in `src/adapters/streams.rs` damage
the run's own store to reach that check.

The developer decided on 2026-11-18 that explicit populations and allocations
should be bounded too, in phases 6 and 7. A customer/month workload (8,000
customers, 12 months, 350,000 transactions) landed first and recorded a
baseline with everything held. On hosted x86 its peak was 1.18 GB at
`12dc5a6`, from 11.5 MB of input (see the
[baseline run](measurements/ci-x86.md#customermonth-workload-baseline-verified-on-both-architectures)).

Phase 6 bounds population activity. Outputs anchored at an explicit
population read spilled sources in batches of members like any anchor, and
allocation reads its members in the same batches before it assigns any
partition, so the workload's 350,000 transactions can spill. Allocation keeps one entry per
member, each allocation's summary gives the entry count and bytes, and the
entries count toward `limits.retained_bytes`. A source read only for a
population's periods keeps only its distinct periods. Recipients, members and
allocation quantities are still held. Cases are in `tests/spill.rs`. On hosted
x86 the workload's transactions spilled, its results matched the baseline, and
its peak fell from 1.18 GB to 0.93 GB at `f409d2d`, while `run_bundle` rose
from 4.7 s to 6.5 s (see the
[verified run](measurements/ci-x86.md#slice-7-phase-6-verified-on-both-architectures)).

Phase 7 derives members from their recipient and period instead of storing
them. A population keeps the positions of its eligible recipients and its
periods; member `n` is recipient `n / P` in period `n mod P`. Each batch of
member lines and each allocation batch builds the members it reads, after
reading their recipients' records when the recipient source spilled. Each
relationship from a population builds its members' keys for the join and
drops them afterwards. A recipient source over `limits.target_bytes` spills
like a lookup target unless an allocation takes a quantity from it: its first
read evaluates the population filter on every full record, and its key
records also keep the fields that relationships from the population key on.
Members no longer count toward `limits.retained_bytes`, and each population
record in the manifest says they are derived. An allocation's quantity
source stays held, and allocation keeps one entry per member. Cases are in
`tests/spill.rs` and `tests/population.rs`. On hosted x86 the workload's
results matched phase 6 and its peak fell from 0.93 GB to 0.72 GB at
`8d01cfd`, while `run_bundle` rose from 6.5 s to 7.5 s (see the
[verified run](measurements/ci-x86.md#slice-7-phase-7-verified-on-both-architectures)).
Its customers stay under the default budget and are held.

## Work completed after Slice 7

After Slice 7, development completed all five steps of the [roadmap](roadmap.md)
and extended the recipe language, adapters, and delivery engine:

- **Columnar storage, unified readers, and columnar lookup search.** Every source
  (including cloud object files) is read into columns by one unified reader per format,
  and lookups, lines, groups, windows and allocations run on those columns many records
  at a time ([slice 7](spec/slice-7.md#sources-held-by-column)). This replaced DataFusion,
  the earlier row-by-row engine, source streaming and spilling, the disk-backed lookup
  join (`engine_join.rs` / `policy.spill_directory`), the 32-shard `KeyIndex`, and SQLite
  pushdown/co-located reduction/key transfers. Default byte and row limits now scale from
  available memory (and Linux cgroup v2 limits minus reclaimable cache), and Python/Node/example
  builds use `mimalloc`. `tests/by_column.rs` and `src/adapters/reader_cases/` compare
  random recipes and files against frozen digests. The [comparison](measurements/tools.md)
  has the figures.
- **File bindings and inspection.** Added `inspect`, in-memory JSON bindings
  (`rsp.json` with bytes or parsed values, and the live FPL [quickstart](quickstart.md)),
  XLSX sheet position, named ranges, and Excel tables, `date_format`,
  `timestamp_format`, `timezone`, `number_format`, CSV `encoding`/`header_row`/`leave_out`,
  and multi-file source bindings.
- **Language and grain features.** Added `timestamp`, regex functions, date and
  timestamp parts/truncation/arithmetic, calculated lookup keys, multi-fault
  validation, `unique` duplicate-key checks (`_duplicate_evidence`), `median` and
  `percentile` order statistics, `graduated` tier pricing, partitioned `window`
  outputs, `stack` outputs, non-month population calendars (`day`, `week`,
  `quarter`, `custom`), and `evidence: "full_compact"`.
- **Bundle formats and platforms.** Added Parquet and Arrow IPC bundle delivery
  (`bundle_format` / `bundleFormat` / `run_bundle_with_format`), CPython 3.14 and
  local `python-abi3` builds, and experimental Windows x86_64 source support
  ([windows.md](windows.md)).
- **Experimental remote and columnar sources.** Added Parquet, Arrow IPC, Python
  dataframes (`arrow_table`), cloud object storage (`az://`, `abfss://`, `s3://`,
  `gs://`), PostgreSQL (with anchor eligibility pushdown and key transfers), and
  Snowflake table projections ([snowflake.md](snowflake.md)).

## Remaining scope

The broad product specification
[#1](https://github.com/andrew3stedall/iresiphi/issues/1) remains a roadmap
umbrella. Still deferred: Azure SQL / MSSQL / OneLake connectors, general Snowflake
pushdown and remote execution, Spark dataframes, remote staging and wider hybrid
execution, cloud bundle sinks, and published packages on npm and crates.io
(Python wheels are published on [PyPI](https://pypi.org/project/iresiphi/)).

The release's supported, experimental and unsupported paths are listed in the
[support matrix](support.md), and the 0.1.1 qualification and go/no-go records
live in [docs/release/0.1.1](release/0.1.1/README.md).

Before publishing to npm or crates.io, recheck package/crate names and account ownership,
retain the exact release commit's CI artifacts durably, and review its dependency
inventory. The 100,000-line workload runs under the default limits and evidence
level; with `evidence: full` its evidence volume needs 1 GiB output/retention
limits (`generate_fixture.py --evidence full --byte-limit 1073741824`). Process
RSS remains a measurement, not a hard memory bound.
