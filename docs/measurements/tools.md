# Iresiphi, DuckDB and dbt on the same files

Recorded on 25 December 2026. The question: from the same raw files to the same rows, how
does Iresiphi compare with DuckDB SQL and with dbt in run time, memory, and the work of
writing and keeping a pipeline?

- **Speed.** Iresiphi was the fastest at every size. DuckDB took 3 to 6.5 times as long with
  four threads, and 3.1 to 7.6 times as long with one. On 100 times the FPL data, Iresiphi
  took 1.1 s with four threads and DuckDB 6.9 s.
- **Memory.** Iresiphi used the least at every size: a third of what DuckDB used at the
  smallest, and nine tenths on a million invoice lines.
- **Not everything is this fast.** Iresiphi calculates these recipes many records at a time.
  Some recipes and files it still handles one record at a time, which is
  [much slower](#limits-of-this-evidence).
- **Bad deliveries.** Iresiphi stopped on a renamed field, which DuckDB and dbt turned into
  empty totals without an error. dbt's tests failed the run for a missing record, which
  Iresiphi marks but does not fail.
- **Writing.** The three take a similar number of lines. A rolling average is shorter in SQL.

**No person who knows DuckDB or dbt has reviewed those two versions.** An AI agent wrote all
three, along with this report, so a specialist may find faster or shorter SQL.

## Method

| | |
| --- | --- |
| Iresiphi | 0.1.0, the manylinux cp312 release wheel, built as local checks build it from the sources that this page was updated with |
| Others | DuckDB 2.0.1, dbt-core 1.12.8, dbt-duckdb 1.12.0, CPython 3.12.16 |
| Machine | Intel Core i7-8750H laptop (6 cores), 15 GiB of memory, Linux 7.2.15, otherwise idle |

**FPL player form** is the [quickstart](../quickstart.md) recipe: nested score lines joined to
fixtures, players and teams, then games, season totals and a three-game rolling average.
**Invoice review** checks two suppliers' lines against dated rates, with a mapping, an Excel
sheet and a component table. All the data is invented.

| Size | Raw files | Input records |
| --- | --- | ---: |
| FPL, API size | 18 JSON files, 10 MB | 17,168 score lines |
| FPL, 100 times | 1,800 JSON files of the same size each, 1 GB | 1,716,383 score lines |
| Invoice, 100k | JSON, CSV and XLSX, 13 MB | 100,000 lines, 200 with no rate and 200 with two |
| Invoice, 400k | the same, 54 MB | 400,000 lines, 800 with no rate and 800 with two |

The invoice files are the standard fixtures with those unmatched and ambiguous lines added,
because the originals have one unmatched line and no ambiguous ones.

- **Same rows first.** The runner compares every output of every tool as whole rows, with
  their counts, and times nothing if one differs. All matched, with no exceptions to list.
  SQL needed `round_even` to round as Iresiphi does.
- **Same work.** Every tool reads the raw files and writes its outputs as CSV. Iresiphi also
  writes its manifest, its reconciliation and the evidence of unresolved lines, and an extra
  output that the rolling average needs. *DuckDB with statuses* gives each row the same
  status as Iresiphi, and a reason, but no evidence.
- **Same processors.** Each run is pinned to one or four physical cores. DuckDB and dbt are
  told to use as many threads. Iresiphi takes its number from the cores it may use.
- **Runs.** Five for each figure, with a pause before each and a different tool going first
  each round. Figures are medians, with the range in brackets. *From start* includes
  starting Python. *Warm* repeats the job in a process that has already run it once.
- **Memory** is the peak of the whole process and its children, sampled every 20 ms.
- **dbt** is timed with `dbt run`, without its tests. The first of each five was about 1.4 s
  slower on the smaller sizes, because dbt parsed the project again.

## Run time and memory

### FPL, API size

| Threads | Tool | From start, s | Warm, s | Peak memory, MiB |
| ---: | --- | ---: | ---: | ---: |
| 1 | Iresiphi | 0.10 (0.10–0.10) | 0.03 (0.03–0.03) | 48 |
| | DuckDB | 0.49 (0.48–0.49) | 0.36 (0.35–0.39) | 136 |
| | DuckDB with statuses | 0.51 (0.48–0.55) | 0.37 (0.35–0.40) | 145 |
| | dbt | 3.26 (3.20–4.77) | 1.06 (1.02–1.13) | 257 |
| 4 | Iresiphi | 0.09 (0.09–0.10) | 0.03 (0.02–0.03) | 69 |
| | DuckDB | 0.28 (0.28–0.28) | 0.16 (0.16–0.16) | 205 |
| | DuckDB with statuses | 0.29 (0.29–0.30) | 0.17 (0.17–0.17) | 207 |
| | dbt | 2.90 (2.85–4.28) | 0.78 (0.72–1.51) | 353 |

### FPL, 100 times

| Threads | Tool | From start, s | Warm, s | Peak memory, MiB |
| ---: | --- | ---: | ---: | ---: |
| 1 | Iresiphi | 2.52 (2.51–2.60) | 2.45 (2.42–2.47) | 280 |
| | DuckDB | 19.3 (19.1–19.7) | 19.4 (19.3–19.5) | 416 |
| | DuckDB with statuses | 19.7 (19.5–20.9) | 19.4 (19.4–19.6) | 446 |
| | dbt | 34.3 (33.5–36.4) | 31.3 (30.9–32.1) | 578 |
| 4 | Iresiphi | 1.07 (1.07–1.10) | 1.07 (1.00–1.09) | 289 |
| | DuckDB | 6.89 (6.83–7.12) | 6.92 (6.82–7.07) | 569 |
| | DuckDB with statuses | 7.02 (6.95–7.14) | 6.89 (6.85–6.94) | 611 |
| | dbt | 13.7 (13.5–14.6) | 11.4 (11.0–16.5) | 699 |

The version before, `48350e2`, took 34.8 s here with one thread and 14.0 s with four on the
same day (three runs each), and used 1.7 GiB. It read, matched and calculated one record
after another. Now Iresiphi
[holds its sources by column](../spec/slice-7.md#sources-held-by-column): each record is
decoded once into one column for each field, and lookups, lines and groups are calculated on
those columns, many records at a time.

This size also passes Iresiphi's default limits. It needs `input_bytes`, `anchor_rows`,
`output_bytes` and `retained_bytes` raised, and stops at each in turn until they are.

### Invoice, 100k lines

| Threads | Tool | From start, s | Warm, s | Peak memory, MiB |
| ---: | --- | ---: | ---: | ---: |
| 1 | Iresiphi | 0.18 (0.18–0.21) | 0.13 (0.13–0.13) | 73 |
| | DuckDB | 0.63 (0.62–0.68) | 0.53 (0.49–0.54) | 173 |
| | DuckDB with statuses | 0.70 (0.66–0.72) | 0.54 (0.53–0.58) | 177 |
| | dbt | 3.22 (3.18–4.57) | 0.93 (0.88–1.03) | 278 |
| 4 | Iresiphi | 0.11 (0.11–0.13) | 0.06 (0.06–0.07) | 125 |
| | DuckDB | 0.51 (0.50–0.55) | 0.39 (0.38–0.40) | 199 |
| | DuckDB with statuses | 0.54 (0.53–0.59) | 0.43 (0.42–0.47) | 206 |
| | dbt | 3.02 (2.99–4.41) | 0.82 (0.81–0.87) | 329 |

### Invoice, 400k lines

| Threads | Tool | From start, s | Warm, s | Peak memory, MiB |
| ---: | --- | ---: | ---: | ---: |
| 1 | Iresiphi | 0.60 (0.58–0.61) | 0.54 (0.54–0.55) | 167 |
| | DuckDB | 1.86 (1.82–1.92) | 1.79 (1.77–1.86) | 383 |
| | DuckDB with statuses | 1.96 (1.94–2.03) | 1.94 (1.90–1.95) | 385 |
| | dbt | 4.47 (4.44–5.96) | 2.21 (2.20–2.28) | 418 |
| 4 | Iresiphi | 0.27 (0.27–0.29) | 0.26 (0.24–0.32) | 317 |
| | DuckDB | 1.35 (1.34–1.39) | 1.25 (1.23–1.39) | 448 |
| | DuckDB with statuses | 1.42 (1.40–1.48) | 1.34 (1.32–1.36) | 456 |
| | dbt | 4.07 (4.02–5.40) | 1.87 (1.83–1.94) | 585 |

Iresiphi uses less processor time than DuckDB at every size, so its lead does not come from
keeping more cores busy. Here it uses 0.8 s against 2.2 s, with four threads. Adding statuses
costs DuckDB little.

dbt runs nearly the same SQL on the same engine. On the smaller sizes, most of its extra time
is starting up and parsing the project. On the largest, it still takes 1.6 to 1.7 times as
long as DuckDB in a warm process. The cause was not measured. One possible reason is that its
staging models are views, so a file that two models use is read twice.

### Larger and shuffled files

Iresiphi and DuckDB only, from start with four threads, after the same comparison of the rows.
Three runs each, and five for the shuffled files.

| Files | Iresiphi, s | DuckDB, s | Iresiphi, MiB | DuckDB, MiB |
| --- | ---: | ---: | ---: | ---: |
| FPL, 400 times: 7,200 JSON files, 3.9 GB, 6,862,822 score lines | 4.24 (4.23–5.76) | 27.6 (27.5–27.7) | 889 | 1,391 |
| Invoice, 1 million lines, 135 MB | 0.61 (0.60–0.65) | 2.99 (2.95–3.01) | 664 | 747 |
| Invoice, 400k lines, shuffled | 0.29 (0.29–0.30) | 1.33 (1.32–1.38) | 364 | 436 |

The standard invoice files list the lines and their components in the same order. In the
shuffled ones, both are in random order.

## Work

### Counted

Lines leave out blanks, comments and docstrings. DuckDB's include the 13 lines of Python that
run either SQL file, and dbt's the 29 lines of project settings that both workloads share.

| | Iresiphi | DuckDB | DuckDB with statuses | dbt |
| --- | ---: | ---: | ---: | ---: |
| Packages installed | 1 | 1 | 1 | 60 |
| FPL: files | 2 | 2 | 2 | 12 |
| FPL: lines | 69 | 54 | 76 | 84, of them 21 tests and descriptions |
| Invoice: files | 1 | 2 | 2 | 13 |
| Invoice: lines | 72 | 61 | 74 | 89, of them 17 tests and descriptions |
| Commands from install to first output | 2 | 2 | 2 | 2 |
| Edits for the next delivery | 0 | 0 | 0 | 0 |
| Places edited for one shared rule | 1 | 1 | 1 | 1 |

- **Install.** Iresiphi is not on PyPI yet. Its two commands assume a wheel you already have,
  and a source build takes several minutes. DuckDB downloads an extension the first time it
  reads an Excel file.
- **Next delivery.** Each version takes the directory as a setting, so none needed an edit
  between sizes. Iresiphi's limits had to be raised for the largest.
- **Shared rule.** The change was a minimum expected charge of 60. The obvious SQL,
  `greatest(quantity * rate, 60)`, gave 60 to every line with *no* rate, because DuckDB's
  `greatest` ignores a null. Iresiphi's `case` left those lines empty, as intended.

### What happened with a delivery that does not fit

`faults.py` changes one thing in the small FPL files and runs each version as it stands. dbt
runs as `dbt build`, with its tests.

| Change | Iresiphi | DuckDB | DuckDB with statuses | dbt |
| --- | --- | --- | --- | --- |
| `points` renamed to `pts` | **Stopped**, nothing written | Succeeded, all points empty | Succeeded, all points empty, every row `matched` | Succeeded, all points empty |
| A player missing from the list | Succeeded. 22 lines kept as `unmatched`, counted in the manifest | Succeeded, 22 lines without a name | Succeeded, 22 lines `unmatched` | **Failed** two tests |
| A player listed twice | **Stopped**, nothing written | Succeeded. 22 extra lines, and the player's points counted twice | Succeeded, 22 lines `ambiguous` | **Failed** a test |

- For the renamed field, Iresiphi names the source, the field and the place:
  `source:scores: file 1, /elements/0/explain/0/stats/0, field points: the record has nothing
  at /points, and the field is not nullable`.
- DuckDB and dbt give nulls because the SQL declares the JSON's columns, which it does to read
  only what it needs. A `not_null` test on `points` would catch it in dbt. The version here
  did not have one.
- A missing player does not fail an Iresiphi run by default. Someone has to look at the
  statuses or the manifest's count.
- In the invoices, two valid rates would give DuckDB and dbt two rows for a line. The SQL
  avoids that with `HAVING count(*) = 1`, which its author has to think of. Iresiphi does it
  without being asked, and says which rates were found.

### Tracing one value to its source record

- **Iresiphi:** for a row that did not resolve, look it up in the evidence table, which names
  the file, the position in it and the records that were candidates. For any other row, first
  run again with `evidence` set to `full`. On the small FPL size that writes 162 MB, against
  under 2 MB without it.
- **DuckDB and dbt:** write a query over the raw files that repeats the joins backwards.
  `filename = true` adds the file's name. The position in the file is not given.

### Opinion

This is the judgement of the agent that wrote the three versions, not a measurement of a
person's effort. No writing times are given, because an agent's do not say how long a person
takes. A count of errors met would not be fair either: the Iresiphi recipes started from
existing examples, while the SQL was new.

**Harder in Iresiphi**

- A rolling average needs one `lag` column for each earlier row, an output to hold them, and
  the sum written by hand. SQL has one window frame for any length
  ([#288](https://github.com/andrew3stedall/iresiphi/issues/288)).
- A lookup cannot read another output, so comparing a line with its group's average can take
  a second recipe.
- Two of the errors for passing a limit do not name the setting to raise
  ([#287](https://github.com/andrew3stedall/iresiphi/issues/287)).
- Its functions have to be learned. SQL is already widely known.

**Easier in Iresiphi**

- Declaring what identifies a record gives the duplicate and missing-field checks without
  more code. In SQL each check is written by hand, and in dbt each is a test to remember.
- Unmatched and ambiguous lines need no extra columns or guards.

## Which to use

- **Iresiphi** when a wrong or doubled value matters, files arrive from others and change
  without notice, or someone will ask where a number came from. It was also the fastest here,
  on up to 6.9 million lines.
- **DuckDB** when the work is exploratory or needs window functions, the files can be trusted,
  or the fields that a recipe reads do not fit in memory. Iresiphi then goes back to one
  record at a time.
- **dbt** when many models are kept by a team that knows SQL, and tests, documentation and
  scheduling matter. For one small pipeline its structure is most of the code and most of the
  run time.

## Limits of this evidence

- One laptop, two workloads and invented data. The invoice lines are very regular.
- The workloads are ones Iresiphi was built for, and its maintainers' agent chose them. It
  then made Iresiphi faster with these same workloads as the yardstick. The SQL has not been
  tuned since it was written.
- Iresiphi's lead is for what it calculates by column. With `evidence` set to `full` it goes
  one line at a time: with four threads, the 100k invoice lines then took 0.98 s and wrote
  804 MB, against 0.11 s and 8 MB. [Slice 7](../spec/slice-7.md#sources-held-by-column) lists
  the outputs that are calculated this way, and the
  [preview guide](../preview.md#support-and-deferral-matrix) the files that are read this way.
- The one-thread and four-thread runs ran in that order, not in turns.
- The shared-rule check, the larger and shuffled files, and full evidence were measured by
  hand and are not part of the runner.

## Run it again

On an otherwise idle machine, with a release wheel of Iresiphi:

```sh
python3.12 -m venv bench && bench/bin/pip install -r scripts/bench/tools/requirements.txt iresiphi-*.whl
bench/bin/python scripts/bench/tools/compare.py bench/work
```

It needs about 3 GB of disk and 40 minutes. `--sizes fpl-1 invoice-100k` takes a few
minutes. Then `bench/bin/python scripts/bench/tools/faults.py bench/work` repeats the bad
deliveries. DuckDB and dbt are needed only here, not by the package or the local checks.
