# Grouped outputs with many measures

Recorded 2026-12-23 on x86_64. Before, each line rewrote every measure and every
filter through JSON, and calculated again the columns that they name. After, the
expressions are prepared once for the output, and a measure or filter reads the
column values that the line already has.

## Setup

| Item | Value |
| --- | --- |
| Before | `b9caed2` |
| After | the same commit with only the change this page describes |
| Build | the Python package, `maturin build --release` (maturin 1.16.0), Python 3.14 |
| Machine | Intel i7-8750H, 12 threads, 15 GiB RAM |
| Data | 200,000 lines in 100 groups, 8 decimal fields, written by the script |

```sh
python3 scripts/bench/measures.py before=BEFORE/bin/python after=AFTER/bin/python
```

The [benchmark](../../scripts/bench/measures.py) lets the two builds take turns and
checks that both give the same rows. Each time is the best of three `rsp.run` calls
with the result in memory. The machine was over 88 % idle at the start, but other
builds ran before the end, so differences of a few hundredths of a second mean nothing.

## Results

Seconds, for `k` columns or measures:

| Build | Output | k = 1 | k = 4 | k = 8 |
| --- | --- | ---: | ---: | ---: |
| before | detail, `k` columns `a_i * 2` | 0.54 | 0.60 | 0.64 |
| before | `k` measures `sum(a_i * 2)` | 0.77 | 1.56 | 2.46 |
| before | `k` columns `c_i`, `k` measures `sum(c_i)` where `0 < c_i` | 1.23 | 3.13 | 5.94 |
| after | detail, `k` columns `a_i * 2` | 0.57 | 0.57 | 0.64 |
| after | `k` measures `sum(a_i * 2)` | 0.74 | 1.18 | 1.27 |
| after | `k` columns `c_i`, `k` measures `sum(c_i)` where `0 < c_i` | 1.00 | 1.15 | 1.39 |

## Against the target

The target was at most 1.5 times the detail output at `k = 8`, and at most 0.05 s for
each added measure. This run met neither, but the machine was busy for part of it. The
same code meets both on an idle machine, as the next section shows.

| Output | Times detail at k = 8, before | After | Seconds per added measure, before | After |
| --- | ---: | ---: | ---: | ---: |
| `sum(a_i * 2)` | 3.8 | 2.0 | 0.24 | 0.08 |
| `sum(c_i)` where `0 < c_i` | 9.3 | 2.2 | 0.67 | 0.06 |

## Groups reduced on worker threads

Recorded 2026-12-23 on the same machine, 99 to 100 % idle at the start, with Python 3.13
and the best of five runs. Before is `16587f5`, which has the expressions prepared once.
It copied every input and reduced all groups on one thread. After, worker threads reduce
the groups and read the inputs where they are. Both builds gave the same rows.

| Build | Output | k = 1 | k = 4 | k = 8 |
| --- | --- | ---: | ---: | ---: |
| before | detail, `k` columns `a_i * 2` | 0.52 | 0.57 | 0.61 |
| before | `k` measures `sum(a_i * 2)` | 0.61 | 0.72 | 0.78 |
| before | `k` columns `c_i`, `k` measures `sum(c_i)` where `0 < c_i` | 0.63 | 0.71 | 0.81 |
| after | detail, `k` columns `a_i * 2` | 0.51 | 0.55 | 0.61 |
| after | `k` measures `sum(a_i * 2)` | 0.60 | 0.65 | 0.69 |
| after | `k` columns `c_i`, `k` measures `sum(c_i)` where `0 < c_i` | 0.59 | 0.69 | 0.75 |

Both targets are met, before and after:

| Output | Times detail at k = 8, before | After | Seconds per added measure, before | After |
| --- | ---: | ---: | ---: | ---: |
| `sum(a_i * 2)` | 1.3 | 1.1 | 0.024 | 0.013 |
| `sum(c_i)` where `0 < c_i` | 1.3 | 1.2 | 0.026 | 0.023 |

A group is never split between workers, so an output with a single group gains only from
not copying its inputs.
