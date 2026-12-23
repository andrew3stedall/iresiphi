# End-to-end pipeline profile at e6ea456

> **Historical snapshot (2026-12-07 at `e6ea456`).** Most bottlenecks listed
> below (single-core execution, JSON spill format, DataFusion fallback, and
> `spill_directory` handling) were later resolved during Roadmap steps 1 through 4
> and the native disk-join work. See [docs/roadmap.md](../roadmap.md) and
> [docs/measurements/disk-join.md](disk-join.md).

Recorded 2026-12-07 on x86_64 against `origin/main` at `e6ea456`, which
includes every merged fix through PR #81 (issues #67 to #70: evidence sizing,
key builders, reconciliation rows and bundle read-back). These are observations
from a shared development machine. Another session was compiling during part of
the work, and the same run took up to 40 % longer at load average 7 than at
load average 2. The figures below come from runs at load 2 to 4 unless marked.

## Setup

| Item | Value |
| --- | --- |
| Commit | `e6ea456`, clean detached worktree |
| Build | `cargo build --locked --release --examples` (opt-level 3, no debug info) |
| Harness | `examples/workload.rs` calling `ExecutionContext::run_bundle` |
| Machine | x86_64 Linux, 12 CPUs, 15 GiB RAM, `/tmp` on tmpfs with a quota |
| Fixtures | `scripts/generate_fixture.py`: invoice review at 100k, 200k and 400k lines, and customer/month at its defaults |
| Profiler | `eu-stack` samples of the main thread, about 2 per second: 119 samples over three 100k runs, 177 at 400k, 75 with full evidence, 33 for customer/month. Shares are accurate to about ±4 percentage points, and the customer/month shares to about ±8. |

The 200k and 400k fixtures need raised `anchor_rows`, `lookup_rows`,
`component_rows`, `worksheet_cells`, `candidate_pairs`, `output_bytes` and
`retained_bytes`. Every successful run reproduced the generator's expected
totals.

## Results

| Workload | Status | `run_bundle` wall | Peak RSS | Bundle bytes |
| --- | --- | ---: | ---: | ---: |
| Invoice 100k, default policy | `succeeded_with_unresolved` | 9.5 s, 9.8 s | 393 MiB | 4,862,696 |
| Invoice 100k, `evidence: full` | `succeeded_with_unresolved` | 28.1 s | 393 MiB | 803,531,680 |
| Invoice 200k, raised limits | `succeeded_with_unresolved` | 19.7 s, 20.0 s | 667 MiB | 9,912,771 |
| Invoice 400k, raised limits | `succeeded_with_unresolved` | 39.1 s | 1,212 MiB | 20,012,816 |
| Customer/month, default policy | `succeeded` | 9.3 s, 9.9 s | 700 MiB | 4,688,344 |

Phases of the 9.5 s invoice run: parse 2.91 s, conversion 0.44 s, data
validation 0.18 s, execution 5.32 s, evidence 0.39 s, delivery 0.01 s. The local
CI run at `0bfc067` took 12.5 s for the same workload and 10.8 s for
customer/month.

The same workloads at `416afde` (local `main` before PRs #80 and #81) ran under
heavier load, so their times are not comparable. Their profiles are, and they
show what the merged fixes changed: decimal parsing fell from 9 to 13 % of
samples to under 3 %, and evidence sizing no longer appears.

### Growth with input size

| Lines | Read | Lookups | Outputs | Total |
| ---: | ---: | ---: | ---: | ---: |
| 100k | 3.6 s | 1.0 s | 4.7 s | 9.5 s |
| 200k | 7.7 s | 2.1 s | 9.6 s | 19.7 s |
| 400k | 15.0 s | 4.1 s | 19.2 s | 39.1 s |

Time grows linearly at about 0.1 ms per invoice line. Memory also grows
linearly, at about 3 KB per line, roughly 30 times the input size: the 13.5 MB
100k fixture peaks at 393 MiB.

## Bottlenecks

Shares are of main-thread samples in the default-policy 100k runs, with other
workloads noted where they differ.

1. **The run uses one core.** `user` time equals wall time, and no sample
   caught a second thread doing work. Sources are independent but are read one
   after another, and output rows are built one at a time. The admission
   profile's two partitions parallelize nothing in these workloads, so eleven
   of twelve cores stay idle.

2. **Spilled targets go through JSON (19 %; 33 % in customer/month).** A target
   over `target_bytes` writes each record to its temp file with
   `serde_json::to_writer` (12 %) and decodes it with `from_slice::<Row>` on
   every fetch (7 %; 21 % in customer/month). Freeing the decoded rows adds
   another 27 % of customer/month samples. This round trip is the largest cost
   in customer/month.

3. **Each JSON anchor gets six passes over its bytes (18 %).** Each JSON source
   is read twice (`reads: 2`: once for keys, once for outputs). Each read runs
   `json_preflight`, a full `UniqueJson` validation parse and a full
   `serde_json::Value` parse, both through `from_reader` over a
   cancellation-checking `Read` adapter, which is slower than `from_slice`.
   `read_json` then clones every raw value and string into the row.

4. **XLSX is the slowest source per byte (14 % decode plus 5 % preflight).**
   The 1.4 MB workbook takes about 1.4 s for 100k rows (14 µs per row), against
   0.5 s for each 4 MB JSON document. The preflight decompresses every part of
   the package, then calamine materializes the whole range before rows are
   built.

5. **Output expressions are rewritten through JSON (5 %; 8 % with full
   evidence).** For each output row and column that is not a plain field or
   literal, `engine::prepare` converts the expression to `serde_json::Value`,
   walks it, and deserializes it back into an `Expr`.
   Columns, measures and filters no longer do this: see
   [grouped outputs with many measures](summary-measures.md).

6. **Keys are JSON strings (3 % at 100k, 9 % at 400k).** `canonical_key` builds
   every lookup, identity and group key by serializing a `Vec<Value>` to a JSON
   string. Each lookup also counts candidates through a
   `BTreeMap<String, Vec<usize>>` over those keys before DataFusion runs the
   same equi-join, so each relationship joins twice.

7. **Arrow conversion is computed and discarded (0.44 s at 100k).**
   `TargetCollector::convert` and `KeyCollector::convert` call `typed_batch` on
   each batch and drop the result. The conversion phase only validates; the
   executor works on rows.

8. **Full evidence converts source rows to JSON values (about 50 % of that
   run).** Under `evidence: full`, 31 % of samples serialize candidate `Row`s
   into `serde_json::Value` observations, and another 19 % write those values
   to the bundle. The evidence phase takes 16 s of the 28 s run, and evidence
   is 99 % of the 804 MB bundle because each primary record repeats the
   candidate observations held in the candidate table.

9. **Limit failures arrive late.** On the 400k fixture with one limit left at
   its default, the run failed on the anchor row count after 1.6 s, on
   `worksheet_cells` after 9.5 s, and on `candidate_pairs` after 18.6 s. The
   XLSX preflight runs only when the workbook's turn comes, after the JSON and
   CSV sources are fully parsed. Running every source's preflight first would
   report the `worksheet_cells` failure within the first second.

10. **Spill files ignore the policy's roots.** `spill_file` writes to
    `std::env::temp_dir()`, not to an allowed output root. Here `/tmp` is a
    tmpfs with a quota: with leftover bundles on it, the 400k run failed with
    `RESOURCE_LIMIT` ("temporary file for a source over limits.target_bytes:
    Disk quota exceeded") and the full-evidence run with `OUTPUT_IO`. A caller
    cannot point spills at a larger disk except through `TMPDIR`.

## Reproducing

```sh
git worktree add --detach /tmp/iresiphi-main e6ea456 && cd /tmp/iresiphi-main
cargo build --locked --release --examples
python3 scripts/generate_fixture.py /tmp/w100k --lines 100000
target/release/examples/workload /tmp/w100k/recipe.iresiphi /tmp/w100k/bindings.json \
  /tmp/w100k/policy.json /tmp/w100k/bundle
```

Kernels with Yama `ptrace_scope=1` refuse `eu-stack -p` on a process that is
not a descendant. To sample, start the workload through a wrapper that calls
`prctl(PR_SET_PTRACER, PR_SET_PTRACER_ANY)` before `exec`, then run
`eu-stack -p PID -n 60` in a loop until it exits. Without debug info, inlined
functions are attributed to their callers.

## Full evidence follow-up

[#89](https://github.com/andrew3stedall/iresiphi/issues/89) writes evidence
from borrowed source records. Workers combine JSON serialization and CSV
escaping, then hand off one buffer per evidence table in each chunk. The
bundle format, including the repeated candidate observations, is unchanged.

Measured on the same x86_64 machine with the same generated 100,000-line
invoice fixture. All runs used release builds, the workload example, full
evidence, a 1 GiB output limit, and a fresh destination on the same filesystem.
The immediate baseline and new writer alternated for three runs each. The
historical commit was rerun once.

| Build | End-to-end time | Evidence phase |
| --- | ---: | ---: |
| Original profile commit `e6ea456` | 26.26 s | 15.02 s |
| Immediate baseline `c4ec9c3`, median | 7.29 s | 6.46 s |
| Direct evidence writer, median | 2.40 s | 1.29 s |

The direct writer ran in 2.31–2.50 s, compared with 6.52–8.09 s on the
immediate baseline. The medians give a 3.0× end-to-end speedup and a 5.0×
speedup in the manifest's estimate of evidence phase time. The full
pipeline was 10.9× faster than the original profile commit, including
the improvements already merged before #89.

Each run wrote 803,504,163 bytes of CSV, with 100,000 primary, 299,998
candidate and 150,000 detail evidence records. All six tables and
`schema.json` matched byte for byte across the three builds. Reconciliation
totals matched as well. Run manifests contain timing and run identity fields.
