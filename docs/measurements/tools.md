# Iresiphi, DuckDB and dbt on the same files

Recorded on 23 December 2026. The question: from the same raw files to the same rows, how
does Iresiphi compare with DuckDB SQL and with dbt in run time, memory, and the work of
writing and keeping a pipeline?

- **Speed.** On FPL data of the API's real size, Iresiphi is about level with DuckDB on
  one thread and 0.08 s slower on four. On invoices it takes 1.3 to 1.8 times as long with
  four threads, and about 3 to 4 times as long with one. On 100 times the FPL data it takes
  5 times as long with one thread and 12 times with four.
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
| Iresiphi | 0.1.0, the manylinux cp312 release wheel that local checks built from `a4a5cd0`. The commits up to the benchmark's do not change the library |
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
| 1 | Iresiphi | 0.45 (0.44–0.47) | 0.38 (0.37–0.40) | 104 |
| | DuckDB | 0.48 (0.47–0.48) | 0.36 (0.35–0.39) | 142 |
| | DuckDB with statuses | 0.48 (0.48–0.52) | 0.36 (0.36–0.36) | 147 |
| | dbt | 3.35 (3.31–4.69) | 1.03 (1.01–1.13) | 253 |
| 4 | Iresiphi | 0.36 (0.35–0.37) | 0.29 (0.29–0.30) | 122 |
| | DuckDB | 0.28 (0.28–0.31) | 0.16 (0.16–0.16) | 205 |
| | DuckDB with statuses | 0.29 (0.29–0.33) | 0.18 (0.17–0.19) | 212 |
| | dbt | 2.89 (2.86–4.26) | 0.74 (0.68–0.83) | 352 |

### FPL, 100 times

| Threads | Tool | From start, s | Warm, s | Peak memory, MiB |
| ---: | --- | ---: | ---: | ---: |
| 1 | Iresiphi | 97.2 (96.3–98.1) | 97.4 (97.3–98.3) | 3,637 |
| | DuckDB | 19.1 (19.1–19.5) | 19.2 (18.9–19.6) | 419 |
| | DuckDB with statuses | 19.7 (19.4–20.0) | 19.6 (19.3–19.8) | 447 |
| | dbt | 34.4 (33.6–35.5) | 31.6 (31.1–32.1) | 584 |
| 4 | Iresiphi | 84.9 (84.0–86.0) | 84.4 (84.4–85.2) | 3,727 |
| | DuckDB | 7.0 (6.8–7.0) | 6.8 (6.8–6.9) | 584 |
| | DuckDB with statuses | 7.2 (6.9–8.2) | 6.9 (6.8–7.0) | 662 |
| | dbt | 13.7 (13.5–15.1) | 11.3 (10.9–16.6) | 746 |

Iresiphi's time here grew about 235 times, with four threads, for 100 times the data. A
large part has one cause: with the default policy, opening a file checks it against the path
of every other file ([#286](https://github.com/andrew3stedall/iresiphi/issues/286)). Naming
the directory in `allowed_read_roots` instead brought one run with four threads down to 33 s.
That is still nearly five times DuckDB's time, and the outputs and their memory are the next
cost ([#289](https://github.com/andrew3stedall/iresiphi/issues/289)).

This size also passes Iresiphi's default limits. It needed at least `input_bytes`,
`anchor_rows` and `output_bytes` raised, and stopped at each in turn.

### Invoice, 100k lines

| Threads | Tool | From start, s | Warm, s | Peak memory, MiB |
| ---: | --- | ---: | ---: | ---: |
| 1 | Iresiphi | 1.73 (1.72–1.77) | 1.70 (1.69–1.75) | 136 |
| | DuckDB | 0.62 (0.61–0.64) | 0.53 (0.50–0.55) | 174 |
| | DuckDB with statuses | 0.65 (0.64–0.70) | 0.53 (0.52–0.55) | 172 |
| | dbt | 3.17 (3.15–4.55) | 0.93 (0.87–0.94) | 280 |
| 4 | Iresiphi | 0.66 (0.64–0.67) | 0.59 (0.59–0.59) | 191 |
| | DuckDB | 0.52 (0.50–0.56) | 0.39 (0.39–0.39) | 200 |
| | DuckDB with statuses | 0.54 (0.53–0.54) | 0.42 (0.42–0.44) | 211 |
| | dbt | 3.05 (3.04–4.46) | 0.84 (0.80–0.87) | 331 |

### Invoice, 400k lines

| Threads | Tool | From start, s | Warm, s | Peak memory, MiB |
| ---: | --- | ---: | ---: | ---: |
| 1 | Iresiphi | 6.98 (6.93–7.08) | 6.96 (6.93–7.01) | 252 |
| | DuckDB | 1.85 (1.83–1.90) | 1.76 (1.73–1.82) | 400 |
| | DuckDB with statuses | 2.01 (1.95–2.02) | 1.87 (1.82–1.90) | 370 |
| | dbt | 4.52 (4.46–5.92) | 2.17 (2.13–2.27) | 430 |
| 4 | Iresiphi | 2.46 (2.41–2.48) | 2.41 (2.39–2.44) | 332 |
| | DuckDB | 1.34 (1.31–1.36) | 1.20 (1.19–1.21) | 444 |
| | DuckDB with statuses | 1.39 (1.36–1.41) | 1.28 (1.23–1.31) | 454 |
| | dbt | 4.04 (3.97–5.42) | 1.83 (1.78–1.87) | 594 |

Iresiphi gains more from extra cores but uses about four times DuckDB's processor time
(8.6 s against 2.1 s). Adding statuses costs DuckDB little, so statuses do not explain the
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
  the files can be trusted. It was fastest in all but one of these comparisons, where the two
  were close.
- **dbt** when many models are kept by a team that knows SQL, and tests, documentation and
  scheduling matter. For one small pipeline its structure is most of the code and most of the
  run time.

## Limits of this evidence

- One laptop, two workloads and invented data. The invoice lines are very regular.
- The workloads are ones Iresiphi was built for, and its maintainers' agent chose them.
- The one-thread and four-thread runs ran in that order, not in turns.
- The 33 s run with one allowed directory, and the shared-rule check, were made once by hand
  and are not part of the runner.

## Run it again

On an otherwise idle machine, with a release wheel of Iresiphi:

```sh
python3.12 -m venv bench && bench/bin/pip install -r scripts/bench/tools/requirements.txt iresiphi-*.whl
bench/bin/python scripts/bench/tools/compare.py bench/work
```

It needs about 3 GB of disk and an hour and a quarter. `--sizes fpl-1 invoice-100k` takes a few
minutes. Then `bench/bin/python scripts/bench/tools/faults.py bench/work` repeats the bad
deliveries. DuckDB and dbt are needed only here, not by the package or the local checks.
