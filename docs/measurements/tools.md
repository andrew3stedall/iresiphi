# Iresiphi, DuckDB and dbt on the same files

Recorded on 24 December 2026. The question: from the same raw files to the same rows, how
does Iresiphi compare with DuckDB SQL and with dbt in run time, memory, and the work of
writing and keeping a pipeline?

- **Speed.** On FPL data of the API's real size, Iresiphi is level with DuckDB or slightly
  faster. On invoices it takes 1.2 to 2 times as long with four threads, and 2.8 to 4 times
  as long with one. On 100 times the FPL data it takes about twice as long with one thread
  and 2.3 times with four, and is slower than dbt too.
- **Memory.** Iresiphi used less than DuckDB on three of the four sizes. On the largest it
  used about 1.7 GiB, against 0.4 to 0.6 GiB.
- **Bad deliveries.** Iresiphi stopped on a renamed field, which DuckDB and dbt turned into
  empty totals without an error. dbt's tests failed the run for a missing record, which
  Iresiphi marks but does not fail.
- **Writing.** The three take a similar number of lines. A rolling average is shorter in SQL.

**No person who knows DuckDB or dbt has reviewed those two versions.** An AI agent wrote all
three, along with this report, so a specialist may find faster or shorter SQL.

## Method

| | |
| --- | --- |
| Iresiphi | 0.1.0, the manylinux cp312 release wheel that local checks built from `4715afa`. The commits up to the benchmark's do not change the library |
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
| 1 | Iresiphi | 0.41 (0.41–0.43) | 0.35 (0.34–0.39) | 95 |
| | DuckDB | 0.50 (0.47–0.52) | 0.35 (0.35–0.41) | 134 |
| | DuckDB with statuses | 0.51 (0.48–0.52) | 0.37 (0.36–0.41) | 134 |
| | dbt | 3.28 (3.25–4.63) | 1.06 (1.01–1.12) | 253 |
| 4 | Iresiphi | 0.22 (0.22–0.23) | 0.15 (0.15–0.15) | 158 |
| | DuckDB | 0.28 (0.28–0.31) | 0.17 (0.16–0.17) | 200 |
| | DuckDB with statuses | 0.29 (0.28–0.30) | 0.17 (0.17–0.18) | 207 |
| | dbt | 2.91 (2.87–4.24) | 0.75 (0.69–0.81) | 346 |

### FPL, 100 times

| Threads | Tool | From start, s | Warm, s | Peak memory, MiB |
| ---: | --- | ---: | ---: | ---: |
| 1 | Iresiphi | 39.2 (38.9–40.3) | 39.1 (38.7–40.3) | 1,727 |
| | DuckDB | 19.2 (18.9–19.6) | 19.1 (19.0–20.0) | 416 |
| | DuckDB with statuses | 19.6 (19.5–20.1) | 19.5 (19.5–19.9) | 446 |
| | dbt | 33.7 (33.6–35.4) | 31.8 (31.1–32.6) | 578 |
| 4 | Iresiphi | 16.0 (15.7–16.5) | 15.4 (15.3–15.8) | 1,815 |
| | DuckDB | 7.0 (6.8–7.2) | 7.0 (6.9–7.2) | 574 |
| | DuckDB with statuses | 7.2 (6.9–7.7) | 7.1 (6.9–7.5) | 643 |
| | dbt | 13.9 (13.5–14.8) | 11.4 (11.0–16.4) | 754 |

In one run with four threads, Iresiphi's outputs took 9.1 of 14.4 s, and it kept most of the
four cores busy. Part of that is repeated work: it calculates every line once for the list of
lines and again to group them into games
([#298](https://github.com/andrew3stedall/iresiphi/issues/298)). In an earlier check, about
1.1 GiB of its memory was in use before the first output started.

The first run of this comparison, on 23 December, took 97 s with one thread and 85 s with
four, and used 3.6 GiB. Three changes since then made the difference:

- opening a file no longer checks it against the path of every other file
  ([#286](https://github.com/andrew3stedall/iresiphi/issues/286));
- the small files of one source are read at the same time
  ([#292](https://github.com/andrew3stedall/iresiphi/issues/292));
- lines being grouped take less memory, and outputs that read other outputs are made on
  several threads ([#289](https://github.com/andrew3stedall/iresiphi/issues/289)).

This size also passes Iresiphi's default limits. It needed at least `input_bytes`,
`anchor_rows` and `output_bytes` raised, and stopped at each in turn.

### Invoice, 100k lines

| Threads | Tool | From start, s | Warm, s | Peak memory, MiB |
| ---: | --- | ---: | ---: | ---: |
| 1 | Iresiphi | 1.74 (1.73–1.83) | 1.72 (1.70–1.74) | 136 |
| | DuckDB | 0.63 (0.62–0.69) | 0.53 (0.50–0.56) | 173 |
| | DuckDB with statuses | 0.65 (0.65–0.69) | 0.54 (0.53–0.58) | 174 |
| | dbt | 3.19 (3.16–4.59) | 0.93 (0.87–0.93) | 274 |
| 4 | Iresiphi | 0.63 (0.62–0.64) | 0.59 (0.58–0.59) | 190 |
| | DuckDB | 0.51 (0.51–0.52) | 0.39 (0.38–0.39) | 202 |
| | DuckDB with statuses | 0.53 (0.53–0.54) | 0.42 (0.41–1.14) | 207 |
| | dbt | 3.04 (3.03–4.42) | 0.85 (0.81–0.86) | 342 |

### Invoice, 400k lines

| Threads | Tool | From start, s | Warm, s | Peak memory, MiB |
| ---: | --- | ---: | ---: | ---: |
| 1 | Iresiphi | 6.99 (6.89–7.09) | 7.01 (6.96–7.03) | 252 |
| | DuckDB | 1.86 (1.84–1.89) | 1.76 (1.73–1.79) | 367 |
| | DuckDB with statuses | 1.97 (1.95–2.00) | 1.85 (1.84–1.93) | 377 |
| | dbt | 4.48 (4.46–5.83) | 2.18 (2.14–2.26) | 423 |
| 4 | Iresiphi | 2.42 (2.37–2.44) | 2.41 (2.36–2.42) | 334 |
| | DuckDB | 1.33 (1.29–1.38) | 1.19 (1.16–1.20) | 433 |
| | DuckDB with statuses | 1.40 (1.37–1.41) | 1.27 (1.26–1.33) | 456 |
| | dbt | 4.02 (3.99–5.39) | 1.80 (1.78–1.83) | 605 |

Iresiphi gains more from extra cores but uses about four times DuckDB's processor time
(8.5 s against 2.1 s). Adding statuses costs DuckDB little, so statuses do not explain the
difference. Evidence, the manifest and checking every record were not timed separately.

dbt runs nearly the same SQL on the same engine. On the smaller sizes, most of its extra time
is starting up and parsing the project. On the largest, it still takes 1.6 to 1.7 times as
long as DuckDB in a warm process. The cause was not measured. One possible reason is that its
staging models are views, so a file that two models use is read twice.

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
  where Iresiphi was level or slightly faster.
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

It needs about 3 GB of disk and an hour. `--sizes fpl-1 invoice-100k` takes a few
minutes. Then `bench/bin/python scripts/bench/tools/faults.py bench/work` repeats the bad
deliveries. DuckDB and dbt are needed only here, not by the package or the local checks.
