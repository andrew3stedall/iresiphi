# Roadmap

Proposed 14 December 2026, at commit `c3b85bb`. Steps 1 through 5 are now complete, with results recorded under each section below. The baseline measurements and coverage gaps in "Where the library stood at `c3b85bb`" are kept as historical context for why those five steps were chosen.

## Where the library stood at `c3b85bb`

At `c3b85bb`, the 0.1.0 preview did what it set out to do: Python and TypeScript wrote the same recipe, one Rust core ran it, and a line that could not be matched stayed in the output with a reason. 577 Rust tests passed, reaching 91.8% of the lines in `src` (not counting the Python and Node suites). Nothing was published yet; pilot and two-workflow validation records were added later in [docs/release/0.1.0](release/0.1.0/README.md) (see [MVP validation](../DESIGN.md#mvp-validation)).

### Baseline coverage at `c3b85bb`

At that baseline, the engine was ahead of the file readers. A two-file recipe was run against small variations of one clean CSV file:

| The file has | Result at `c3b85bb` |
| --- | --- |
| ISO dates, plain decimals, UTF-8 with or without a byte order mark | Ran |
| `01/12/2026`, or `2026-12-01T00:00:00` | Refused |
| `1,234.50`, `$10.50` or `(10.50)` | Refused |
| Windows-1252 or UTF-16 text | Refused |
| A title above the header, or a total row at the end | Refused |
| A key with a trailing space, or in another case | Unmatched |
| Its records split over several files | Could not be bound as one source |

Refusing is right when nothing was declared. The gap at `c3b85bb` was that a recipe or a binding had no way to declare these rules, so someone had to clean the file first. Expressions also lacked text functions and date arithmetic, lookups matched on raw fields only, and totals lacked average and distinct count. Steps 2 and 3 below closed every item in this list.

### Performance

Measured on the i7-8750H laptop with the fixtures of `scripts/bench/workloads.py`. Each figure is the median of 9 runs, with the builds taking turns. The laptop was hot and slowed itself down, so compare within a row, not with older records.

| Workload | Now | Key index sized in advance | and jemalloc |
| --- | ---: | ---: | ---: |
| Invoice, 100k lines | 1.41 s | 1.23 s | 1.07 s |
| Invoice, 400k lines | 4.38 s | 3.81 s | 2.78 s |
| Customer by month | 1.98 s | 1.88 s | 1.64 s |

- **Two small changes save 17 to 37%.** The first is one line in `src/engine/pairs.rs`. The second was tried with `LD_PRELOAD`, without a code change. Peak memory moved by -2% to +15%. Output files were not compared, so that check is still to do.
- **More than four cores do not help.** The best 400k run took 7.6 s on one core, 5.0 s on two, 3.8 s on four and 3.9 s on twelve.
- **Building the key index is the largest wait.** In 95 stack samples of the 400k run, the main thread was in `find_pairs` about half the time. The index is built on one thread, and again for each relationship, even when two relationships use the same records and keys.
- **Memory is high.** The 400k run peaks at 826 MiB for 53 MiB of input.
- **DuckDB is a fair yardstick.** It took about 4.0 s and 490 MiB to read the same 400k files and write the same review columns. It did not produce statuses, reasons, evidence or reconciliation. A later [comparison](measurements/tools.md) covers DuckDB and dbt in full.

## 1. Take the cheap speed (S)

Tracked in [#178](https://github.com/andrew3stedall/iresiphi/issues/178).

- Size the key index in advance, and share one index between relationships with the same target and keys.
- Set an allocator in the Python and Node builds and in the examples. Compare jemalloc and mimalloc, and check the wheels on glibc 2.28.
- Give the benchmark a pause between runs, so heat does not decide a result.
- Make `tests/drawing.rs` skip ignored files. It fails in a checkout that holds old recipes under `examples/*/runs`.

**Done when** the 400k run takes at least 30% less time than `c3b85bb` in the same session, with identical output files.

**Result.** The index change and mimalloc took the 400k run from 4.20 s to 2.46 s, 41% less, with identical files. The 100k run took 26% less and customer by month 16% less. These are medians of 7 runs, each started on a cool, idle machine. Peak memory moved by -5% to +8% on these three, and rose by about a third with full evidence and with small batches. Over 12 runs in one Python process, memory now stays near 150 MiB where it used to pass 400 MiB.

## 2. Read files as suppliers send them (M to L)

Tracked in [#179](https://github.com/andrew3stedall/iresiphi/issues/179).

Every rule is declared and none is guessed. These describe a file, so they belong in the binding, as `header_row` and `decimal_quantization` already do. The recipe and its hash then stay the same when a supplier changes format. The manifest records the rules a run used.

1. Date formats, including a date with a time, and number formats: thousands separators, decimal comma, currency sign, brackets for negatives.
2. The header row of a CSV file, rows to leave out such as totals, and the text encoding. Rows left out are counted in the manifest.
3. Several files as one source, with each record's file kept in its evidence.
4. An `inspect` call that reports a file's columns, sheets, nested levels, likely types and whether a proposed key is unique. People and agents both need it before they can write a recipe. Returning sample values follows the data-value setting.

**Done when** every row of the table above runs with a declared rule, in all three languages, and still fails clearly without one.

**Result.** Every row of the table runs with a declared rule, in Rust, Python and TypeScript. `inspect` names the rule that a file needs, and lists each one that fits when there are several.

## 3. Match and calculate on what the files hold (M)

Tracked in [#180](https://github.com/andrew3stedall/iresiphi/issues/180).

1. Text: trim, change case, join, take part of, replace, pad. Built.
2. Lookup keys that are calculated, such as a trimmed code or two joined fields. `explain` and `draw` show the calculation beside the key. Built.
3. Average and distinct count, then days between dates and adding days or months. Built. An average is a sum divided by a count, and the recipe holds it that way.
4. Report every independent fault in a recipe at once. Say which fixes correct it and which loosen a check. Built.

**Done when** none of the example workflows needs a preparation script, and a calculated key costs less than 10% over a plain one at 400k lines.

**Result.** Every example workflow reads its input files as they are; the remaining scripts only generate test data. At 400k lines, the two calculated keys measured cost 5% and 3% over a plain one.

## 4. Larger runs in less memory (L)

Tracked in [#181](https://github.com/andrew3stedall/iresiphi/issues/181).

1. Build the key index on several threads.
2. Hold keys and number columns in compact arrays instead of one map per record. Try it on one path first, because it touches much of the engine.
3. Build customer-by-month keys without a map per member. That run gains little from more cores today.
4. Review the default limits against measurements. `anchor_rows` stopped at 100,000 lines, so the 500,000 sales example had to raise it.

**Done when** a run uses as many threads as still make it faster, the 400k run peaks under 400 MiB, and 2 million lines run on this laptop.

**Threads.** A stage uses up to six. Over five workloads on the six-core laptop, six took about 15% less time than four. Eight took about 5% more than six and more CPU time, though customer by month alone took 10% less. These are medians of 9 runs, with the counts taking turns.

**Allocator.** mimalloc keeps freed memory for a moment. Returning it at once took the 400k run on all cores from 443 to 363 MiB, but made runs on one core 7 to 55% slower, so it keeps its default.

**Memory.** The 400k run peaks at about 330 MiB on all cores and 280 MiB on one, against 850 and 760 MiB before this work. The last step reads a JSON file in batches of records instead of holding all its values at once, and keeps errors out of the buffers that the identity check fills. Records still wait for the end of a JSON file when a field around them is missing or comes after them.

**Limits.** An invoice review of 1 million lines now runs within the defaults, where one of 400,000 lines had to raise five of them. The limits on rows, cells and pairs went up tenfold, `file_bytes` to 256 MiB and `output_bytes` to 512 MiB. The limits that bound memory stayed, and `retained_bytes` now counts the memory a key record takes instead of its size as JSON. A lookup on a key that many records share used to take 1.9 GB before it failed at 1,000 records on each side; it now takes about 400 MiB. The most memory found within the new defaults is 2.8 GB, when every line matches the same million records.

**Populations.** Lookups over a population read each member's recipient fields and period on demand instead of building a map per member, and allocation builds a member's evidence and exact share only when that line is recorded. On 960,000 customer-by-month members, peak memory fell from 1,956 MiB to about 600 MiB and wall time from 7.2 s to 2.7 s, with identical output files (including with full evidence and spilled recipients).

**Key index.** Building an index over 8,192 or more records now hashes and splits them into 32 hash shards across worker threads, preserving source order and earliest error order. Across five alternating runs, median wall time fell by 9.4% on the 400k invoice review (2,181 to 1,975 ms; lookups 713 to 492 ms), 9.6% on customer by month (1,031 to 933 ms; lookups 137 to 74 ms), and 7.6% on dominant customer by month (1,312 to 1,213 ms; lookups 278 to 135 ms), with identical output files and peak memory of 326 MiB at 400k lines. All four items of #181 are now done.

## 5. More sources (L)

Tracked in [#182](https://github.com/andrew3stedall/iresiphi/issues/182).

Parquet and Arrow tables first, which also admits Polars and pandas data. A database server comes next, and the pilot's data should choose which one. XML waits for a supplier who sends it.

**Done when** the same recipe gives the same result from CSV, Parquet and a dataframe.

**Result.** Local Parquet (`parquet`), Arrow IPC (`arrow`), Python tables and dataframes (`arrow_table`), PostgreSQL over TCP or a local socket (`postgres`, with anchor eligibility pushdown and lookup key transfer), Snowflake table projections (`snowflake`, [snowflake.md](snowflake.md)), and files in cloud object storage are now implemented as experimental sources. `azure_sql`, `mssql`, and `onelake` exist as unwired `Adapter` stubs returning `UNSUPPORTED_CAPABILITY`. See the [support matrix](support.md#sources) for their current limits and check coverage.

## Deferred

These parts of the original specification ([#1](https://github.com/andrew3stedall/iresiphi/issues/1), now closed) have no issue and no date. Each waits for a pilot or a user who needs it.

- General Snowflake pushdown and remote execution (reading a table projection is experimental; see [snowflake.md](snowflake.md)).
- Spark dataframes.
- Staging data on a remote system: every transfer so far stays in the process.
- Publishing the Python and Node packages.

## Throughout

- Keep exact decimals, stable order and recipe hashes. Compare output files byte for byte in every performance change.
- Add each feature to Python and TypeScript together.
- Baseline coverage targets at `c3b85bb` (`engine.rs` 74%, `bundle.rs` 75%, `engine/pairs.rs` 75%, `engine/agreement.rs` 78%) guided test additions during steps 1 and 4.

## Decided

1. **Steps 1 and 2 do not wait for the pilot.** DESIGN.md says features that do not serve freight reconciliation wait, and so does most optimisation. These two serve the pilot directly. It runs on their result and may reorder the rest.
2. **File formats belong in the binding, not the recipe.** A recipe and its hash then stay the same when a supplier changes format. The cost is that a wrong date format is outside the approved recipe hash, so the manifest and any review have to show it.
