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
each added measure. **Neither is met.**

| Output | Times detail at k = 8, before | After | Seconds per added measure, before | After |
| --- | ---: | ---: | ---: | ---: |
| `sum(a_i * 2)` | 3.8 | 2.0 | 0.24 | 0.08 |
| `sum(c_i)` where `0 < c_i` | 9.3 | 2.2 | 0.67 | 0.06 |

Much of what remains is outside the expressions. In stack samples of the run's thread at
`k = 8` (84 and 145 samples, on a busy machine), reducing the groups took 11 to 21 % and
freeing the grouped lines up to 8 %. Both happen on one thread, after the workers have
finished. `engine/groups.rs` also copies every input before it reduces them. Reducing the
groups on the worker threads is the likely next step.
