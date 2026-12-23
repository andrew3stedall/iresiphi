# Iresiphi, DuckDB and dbt on the same files

Recorded on 24 December 2026. The question: from the same raw files to the same rows, how
does Iresiphi compare with DuckDB SQL and with dbt in run time, memory, and the work of
writing and keeping a pipeline?

- **Speed.** On FPL data of the API's real size, Iresiphi and DuckDB are about level. On
  invoices Iresiphi takes 1.2 to 2 times as long with four threads, and 2.6 to 4 times as
  long with one. On 100 times the FPL data it takes 2.3 times as long with one thread and
  2.9 times with four, and is slower than dbt too.
- **Memory.** Iresiphi used less than DuckDB on three of the four sizes. On the largest it
  used about 3.6 GiB, against 0.4 to 0.6 GiB.
- **Bad deliveries.** Iresiphi stopped on a renamed field, which DuckDB and dbt turned into
  empty totals without an error. dbt's tests failed the run for a missing record, which
  Iresiphi marks but does not fail.
- **Writing.** The three take a similar number of lines. A rolling average is shorter in SQL.

**No person who knows DuckDB or dbt has reviewed those two versions.** An AI agent wrote all
three, along with this report, so a specialist may find faster or shorter SQL.

## Method

| | |
| --- | --- |
| Iresiphi | 0.1.0, the manylinux cp312 release wheel that local checks built from `665979a`. The commits up to the benchmark's do not change the library |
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
| 1 | Iresiphi | 0.41 (0.41–0.45) | 0.35 (0.35–0.35) | 107 |
| | DuckDB | 0.48 (0.47–0.49) | 0.35 (0.35–0.36) | 138 |
| | DuckDB with statuses | 0.48 (0.48–0.49) | 0.37 (0.35–0.41) | 145 |
| | dbt | 3.22 (3.22–4.62) | 1.02 (1.01–1.08) | 256 |
| 4 | Iresiphi | 0.26 (0.25–0.26) | 0.19 (0.19–0.19) | 157 |
| | DuckDB | 0.28 (0.28–0.31) | 0.16 (0.16–0.16) | 205 |
| | DuckDB with statuses | 0.29 (0.29–0.30) | 0.17 (0.17–0.18) | 206 |
| | dbt | 2.91 (2.87–4.30) | 0.74 (0.69–0.80) | 347 |

### FPL, 100 times

| Threads | Tool | From start, s | Warm, s | Peak memory, MiB |
| ---: | --- | ---: | ---: | ---: |
| 1 | Iresiphi | 43.8 (43.2–44.9) | 42.4 (41.5–42.8) | 3,646 |
| | DuckDB | 19.1 (19.0–20.1) | 18.9 (18.8–19.1) | 416 |
| | DuckDB with statuses | 19.5 (19.4–20.0) | 19.3 (19.3–19.4) | 446 |
| | dbt | 33.8 (33.7–36.2) | 31.0 (30.8–31.6) | 580 |
| 4 | Iresiphi | 19.7 (19.5–19.9) | 20.1 (19.7–20.6) | 3,724 |
| | DuckDB | 6.9 (6.8–7.4) | 6.8 (6.7–6.9) | 571 |
| | DuckDB with statuses | 7.0 (6.9–7.5) | 6.9 (6.8–7.0) | 637 |
| | dbt | 13.6 (13.5–14.8) | 11.3 (11.0–15.8) | 748 |

Most of what remains is in Iresiphi's outputs. In one run with four threads they took 15 of
20.6 s. While it groups lines into games, Iresiphi holds every line as a separate object of
about 1.2 KB. That is about 1.9 GiB, half of its peak. The later outputs are mostly made on
one thread ([#289](https://github.com/andrew3stedall/iresiphi/issues/289)).

A first run of this comparison, a day earlier, took 97 s with one thread and 85 s with four.
It led to two fixes: opening a file no longer checks it against the path of every other file
([#286](https://github.com/andrew3stedall/iresiphi/issues/286)), and the small files of one
source are read at the same time
([#292](https://github.com/andrew3stedall/iresiphi/issues/292)).

This size also passes Iresiphi's default limits. It needed at least `input_bytes`,
`anchor_rows` and `output_bytes` raised, and stopped at each in turn.

### Invoice, 100k lines

| Threads | Tool | From start, s | Warm, s | Peak memory, MiB |
| ---: | --- | ---: | ---: | ---: |
| 1 | Iresiphi | 1.74 (1.71–1.81) | 1.69 (1.68–1.79) | 136 |
| | DuckDB | 0.66 (0.62–0.71) | 0.50 (0.50–0.52) | 173 |
| | DuckDB with statuses | 0.66 (0.65–0.67) | 0.54 (0.54–0.57) | 175 |
| | dbt | 3.16 (3.15–4.55) | 0.90 (0.88–0.94) | 277 |
| 4 | Iresiphi | 0.63 (0.62–0.65) | 0.59 (0.57–0.62) | 189 |
| | DuckDB | 0.51 (0.50–0.52) | 0.39 (0.39–0.42) | 204 |
| | DuckDB with statuses | 0.54 (0.53–0.56) | 0.42 (0.41–0.45) | 204 |
| | dbt | 3.08 (3.05–4.39) | 0.83 (0.80–0.90) | 341 |

### Invoice, 400k lines

| Threads | Tool | From start, s | Warm, s | Peak memory, MiB |
| ---: | --- | ---: | ---: | ---: |
| 1 | Iresiphi | 6.99 (6.92–7.02) | 7.01 (6.96–7.09) | 252 |
| | DuckDB | 1.87 (1.84–1.89) | 1.75 (1.73–1.76) | 394 |
| | DuckDB with statuses | 1.97 (1.93–2.12) | 1.88 (1.83–1.90) | 381 |
| | dbt | 4.45 (4.40–5.82) | 2.20 (2.16–2.28) | 429 |
| 4 | Iresiphi | 2.45 (2.44–2.48) | 2.40 (2.37–2.44) | 333 |
| | DuckDB | 1.33 (1.29–1.36) | 1.21 (1.19–1.25) | 443 |
| | DuckDB with statuses | 1.42 (1.38–1.45) | 1.31 (1.28–1.34) | 470 |
| | dbt | 4.07 (4.02–5.41) | 1.83 (1.77–1.89) | 590 |

Iresiphi gains more from extra cores but uses about four times DuckDB's processor time
(8.7 s against 2.1 s). Adding statuses costs DuckDB little, so statuses do not explain the
difference. Evidence, the manifest and checking every record were not timed separately.

dbt runs nearly the same SQL on the same engine. On the smaller sizes, most of its extra time
is starting up and parsing the project. On the largest, it is still about 1.7 times DuckDB
in a warm process. The cause was not measured. One possible reason is that its staging
models are views, so a file that two models use is read twice.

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

- **Iresiphi** when a wrong or doubled value matters more than speed, files arrive from
  others and change without notice, and someone will ask where a number came from. The sizes
  it suits today are up to several hundred thousand lines.
- **DuckDB** when the data is large, the work is exploratory or needs window functions, or
  the files can be trusted. It was clearly fastest everywhere except on the smallest size,
  where Iresiphi was level.
- **dbt** when many models are kept by a team that knows SQL, and tests, documentation and
  scheduling matter. For one small pipeline its structure is most of the code and most of the
  run time.

## Limits of this evidence

- One laptop, two workloads and invented data. The invoice lines are very regular.
- The workloads are ones Iresiphi was built for, and its maintainers' agent chose them.
- The one-thread and four-thread runs ran in that order, not in turns.
- The split of the largest run's time and memory, and the shared-rule check, were each
  measured once by hand and are not part of the runner.

## Run it again

On an otherwise idle machine, with a release wheel of Iresiphi:

```sh
python3.12 -m venv bench && bench/bin/pip install -r scripts/bench/tools/requirements.txt iresiphi-*.whl
bench/bin/python scripts/bench/tools/compare.py bench/work
```

It needs about 3 GB of disk and an hour and a quarter. `--sizes fpl-1 invoice-100k` takes a few
minutes. Then `bench/bin/python scripts/bench/tools/faults.py bench/work` repeats the bad
deliveries. DuckDB and dbt are needed only here, not by the package or the local checks.
